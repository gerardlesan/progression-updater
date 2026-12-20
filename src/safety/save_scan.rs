//! Layer 3: Fast single-pass RimWorld `.rws` save-file discovery and
//! cross-reference scanner.
//!
//! Discovers `*.rws` files next to `Config/ModsConfig.xml` (`../Saves/*.rws`),
//! extracts `<meta><modIds>` and scans `<game>` in one linear byte pass for
//! candidate removal mods' `defName`s (`>name<` and `defName="name"`) and C#
//! Scribe `Class="Namespace.Type"` entries.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFileInfo {
    /// File name without directory (e.g. `"Starlance.rws"`).
    pub file_name: String,
    /// Display stem without `.rws` (e.g. `"Starlance"`).
    pub display_name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix: i64,
}

#[derive(Debug, Clone, Default)]
pub struct SaveScanOutput {
    pub save_name: String,
    /// Lowercased `packageId`s listed in the save's `<meta><modIds>`.
    pub meta_mod_ids: HashSet<String>,
    /// Counts of matched `defName` hits inside `<game>`.
    pub def_hits: HashMap<String, usize>,
    /// The part of `def_hits` that sits inside a `<components>` block
    /// (game, world or map components) as anything but a `<def>` element:
    /// other mods' bookkeeping, such as a trade-price table keyed by every
    /// tradeable `ThingDef`, rather than a thing, pawn or hediff in the world.
    pub component_def_hits: HashMap<String, usize>,
    /// Counts of matched `Class="..."` hits inside `<game>`.
    pub class_hits: HashMap<String, usize>,
}

/// Returns `true` for backup `.rws` files left behind by save-cleaning or
/// recovery tools (e.g. `Colony.orig.20260825_222945.rws`, `Colony.bak.rws`).
fn is_backup_save_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower.contains(".orig.")
        || lower.ends_with(".orig")
        || lower.contains(".bak.")
        || lower.ends_with(".bak")
        || lower.contains(".backup.")
        || lower.ends_with(".backup")
        || lower.contains(".old.")
        || lower.ends_with(".old")
}

/// Lists all `.rws` save files in `saves_dir`, newest-modified first, skipping
/// backup files such as `*.orig.*.rws` or `*.bak.rws`.
pub fn discover_saves(saves_dir: &Path) -> Vec<SaveFileInfo> {
    let Ok(rd) = fs::read_dir(saves_dir) else {
        return Vec::new();
    };
    let mut saves: Vec<SaveFileInfo> = rd
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let ext = path.extension()?.to_str()?;
            if !ext.eq_ignore_ascii_case("rws") {
                return None;
            }
            let file_name = path.file_name()?.to_str()?.to_string();
            let display_name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&file_name)
                .to_string();
            if is_backup_save_stem(&display_name) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let modified_unix = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            Some(SaveFileInfo {
                file_name,
                display_name,
                path,
                size_bytes: meta.len(),
                modified_unix,
            })
        })
        .collect();
    saves.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    saves
}

/// Scans `save_path` in a single linear pass over the file bytes for all
/// `wanted_defs` (`>defName<` and `defName="defName"`) and `wanted_classes`
/// (`Class="Namespace.Type"`), plus extracts `<meta><modIds>`.
pub fn scan_save_file(
    save_path: &Path,
    wanted_defs: &HashSet<String>,
    wanted_classes: &HashSet<String>,
) -> Option<SaveScanOutput> {
    let bytes = fs::read(save_path).ok()?;
    let save_name = save_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("save.rws")
        .to_string();
    Some(scan_save_bytes(
        &save_name,
        &bytes,
        wanted_defs,
        wanted_classes,
    ))
}

pub fn scan_save_bytes(
    save_name: &str,
    bytes: &[u8],
    wanted_defs: &HashSet<String>,
    wanted_classes: &HashSet<String>,
) -> SaveScanOutput {
    let mut out = SaveScanOutput {
        save_name: save_name.to_string(),
        ..Default::default()
    };

    let game_start = find_subslice(bytes, b"<game>").unwrap_or(bytes.len());
    let meta_bytes = &bytes[..game_start];
    out.meta_mod_ids = extract_meta_mod_ids(meta_bytes);

    if game_start >= bytes.len() || (wanted_defs.is_empty() && wanted_classes.is_empty()) {
        return out;
    }

    let def_needles: HashSet<&[u8]> = wanted_defs.iter().map(|s| s.as_bytes()).collect();
    let class_needles: HashSet<&[u8]> = wanted_classes.iter().map(|s| s.as_bytes()).collect();
    let max_def_len = def_needles.iter().map(|b| b.len()).max().unwrap_or(0);
    let max_class_len = class_needles.iter().map(|b| b.len()).max().unwrap_or(0);

    let game = &bytes[game_start..];
    let len = game.len();
    let mut i = 0usize;
    // Depth of open `<components>` elements around the cursor.
    let mut components_depth = 0usize;

    while i < len {
        let b = game[i];
        if b == b'<' {
            let rest = &game[i + 1..];
            if rest.starts_with(b"components>") {
                components_depth += 1;
            } else if rest.starts_with(b"/components>") {
                components_depth = components_depth.saturating_sub(1);
            }
            i += 1;
        } else if b == b'>' {
            // Fast path for `>defName<`: skip whitespace/newlines immediately.
            let start = i + 1;
            if max_def_len > 0 && start < len {
                let first = game[start];
                if !first.is_ascii_whitespace() && first != b'<' {
                    let limit = (start + max_def_len + 1).min(len);
                    let mut j = start;
                    while j < limit && game[j] != b'<' && !game[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && game[j] == b'<' {
                        let token = &game[start..j];
                        if def_needles.contains(token)
                            && let Ok(s) = std::str::from_utf8(token)
                        {
                            *out.def_hits.entry(s.to_string()).or_insert(0) += 1;
                            if components_depth > 0 && open_tag_name(&game[..i]) != b"def" {
                                *out.component_def_hits.entry(s.to_string()).or_insert(0) += 1;
                            }
                        }
                        i = j + 1;
                        continue;
                    }
                }
            }
            i += 1;
        } else if b == b'=' && i + 2 < len && game[i + 1] == b'"' {
            // Check for ` Class="..."` or ` defName="..."`
            if max_class_len > 0 && i >= 6 && &game[i - 5..i] == b"Class" && game[i - 6].is_ascii_whitespace() {
                let start = i + 2;
                let limit = (start + max_class_len + 1).min(len);
                let mut j = start;
                while j < limit && game[j] != b'"' {
                    j += 1;
                }
                if j < len && game[j] == b'"' {
                    let token = &game[start..j];
                    if class_needles.contains(token)
                        && let Ok(s) = std::str::from_utf8(token)
                    {
                        *out.class_hits.entry(s.to_string()).or_insert(0) += 1;
                    }
                    i = j + 1;
                    continue;
                }
            } else if max_def_len > 0
                && i >= 8
                && &game[i - 7..i] == b"defName"
                && game[i - 8].is_ascii_whitespace()
            {
                let start = i + 2;
                let limit = (start + max_def_len + 1).min(len);
                let mut j = start;
                while j < limit && game[j] != b'"' {
                    j += 1;
                }
                if j < len && game[j] == b'"' {
                    let token = &game[start..j];
                    if def_needles.contains(token)
                        && let Ok(s) = std::str::from_utf8(token)
                    {
                        *out.def_hits.entry(s.to_string()).or_insert(0) += 1;
                        if components_depth > 0 {
                            *out.component_def_hits.entry(s.to_string()).or_insert(0) += 1;
                        }
                    }
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }

    out
}

/// Name of the element whose start tag ends `before` (which ends just before
/// its closing `>`), e.g. `def` for `...<def`.
fn open_tag_name(before: &[u8]) -> &[u8] {
    let Some(lt) = before.iter().rposition(|&c| c == b'<') else {
        return b"";
    };
    let tag = &before[lt + 1..];
    let end = tag
        .iter()
        .position(|c| c.is_ascii_whitespace() || *c == b'/')
        .unwrap_or(tag.len());
    &tag[..end]
}

fn extract_meta_mod_ids(meta: &[u8]) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Some(start) = find_subslice(meta, b"<modIds>") else {
        return ids;
    };
    let rest = &meta[start + 8..];
    let end = find_subslice(rest, b"</modIds>").unwrap_or(rest.len());
    let slice = &rest[..end];
    let mut pos = 0usize;
    while let Some(li_open) = find_subslice(&slice[pos..], b"<li>") {
        let val_start = pos + li_open + 4;
        if let Some(li_close) = find_subslice(&slice[val_start..], b"</li>") {
            let raw = &slice[val_start..val_start + li_close];
            if let Ok(s) = std::str::from_utf8(raw) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    ids.insert(trimmed.to_ascii_lowercase());
                }
            }
            pos = val_start + li_close + 5;
        } else {
            break;
        }
    }
    ids
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_meta_mods_and_counts_def_and_class_hits() {
        let rws = br#"<?xml version="1.0" encoding="utf-8"?>
<savegame>
  <meta>
    <modIds>
      <li>ludeon.rimworld</li>
      <li>mlie.skunks</li>
      <li>unlimitedhugs.allowtool</li>
    </modIds>
  </meta>
  <game>
    <components>
      <li Class="AllowTool.Settings.WorldSettings" />
    </components>
    <maps>
      <li>
        <things>
          <thing Class="Pawn"><def>Skunk</def></thing>
          <thing Class="ThingWithComps"><def>Meat_Skunk</def></thing>
          <thing Class="ThingWithComps"><def>Meat_Skunk</def></thing>
        </things>
        <priorities>
          <li defName="HaulingUrgent">3</li>
        </priorities>
      </li>
    </maps>
  </game>
</savegame>"#;

        let defs: HashSet<String> = ["Skunk", "Meat_Skunk", "HaulingUrgent", "UnusedDef"]
            .into_iter()
            .map(String::from)
            .collect();
        let classes: HashSet<String> = ["AllowTool.Settings.WorldSettings", "NoSuch.Class"]
            .into_iter()
            .map(String::from)
            .collect();

        let out = scan_save_bytes("Test.rws", rws, &defs, &classes);
        assert!(out.meta_mod_ids.contains("mlie.skunks"));
        assert!(!out.meta_mod_ids.contains("not.installed"));
        assert_eq!(out.def_hits.get("Skunk"), Some(&1));
        assert_eq!(out.def_hits.get("Meat_Skunk"), Some(&2));
        assert_eq!(out.def_hits.get("HaulingUrgent"), Some(&1));
        assert_eq!(out.def_hits.get("UnusedDef"), None);
        assert_eq!(out.class_hits.get("AllowTool.Settings.WorldSettings"), Some(&1));
    }

    #[test]
    fn tells_component_tables_from_things_in_the_world() {
        let rws = br#"<savegame><meta><modIds><li>drilled.head</li></modIds></meta>
  <game>
    <components>
      <li Class="VanillaTradingExpanded.TradingManager">
        <priceModifiers><keys><li>Cathouse_A</li></keys></priceModifiers>
        <priceHistoryRecorders><values><li><thingDef>Cathouse_A</thingDef></li></values></priceHistoryRecorders>
        <storedThings><li Class="Building"><def>Doghouse_A</def></li></storedThings>
      </li>
      <components />
    </components>
    <maps><li>
      <components><li Class="SomeMap.Component"><wanted>Doghouse_A</wanted></li></components>
      <things><thing Class="Building"><def>Doghouse_A</def></thing></things>
    </li></maps>
  </game>
</savegame>"#;
        let defs: HashSet<String> = ["Cathouse_A", "Doghouse_A"].into_iter().map(String::from).collect();
        let out = scan_save_bytes("T.rws", rws, &defs, &HashSet::new());
        assert_eq!(out.def_hits.get("Cathouse_A"), Some(&2));
        assert_eq!(out.component_def_hits.get("Cathouse_A"), Some(&2));
        // One deep-saved inside a component, one on the map: both real; the
        // map component's `<wanted>` entry is bookkeeping.
        assert_eq!(out.def_hits.get("Doghouse_A"), Some(&3));
        assert_eq!(out.component_def_hits.get("Doghouse_A"), Some(&1));
    }

    #[test]
    #[ignore = "reads a local save: PU_SAVE=<path.rws> PU_DEFS=a,b cargo test -- --ignored"]
    fn scan_local_save() {
        let path = std::env::var("PU_SAVE").unwrap();
        let defs: HashSet<String> = std::env::var("PU_DEFS").unwrap().split(',').map(String::from).collect();
        let out = scan_save_file(Path::new(&path), &defs, &HashSet::new()).unwrap();
        eprintln!("all: {:?}\nin components: {:?}", out.def_hits, out.component_def_hits);
    }

    #[test]
    fn skips_backup_save_stems() {
        assert!(is_backup_save_stem("Starforgers.orig.20260825_222945"));
        assert!(is_backup_save_stem("Colony.ORIG"));
        assert!(is_backup_save_stem("Colony.bak.1"));
        assert!(is_backup_save_stem("Colony.backup"));
        assert!(is_backup_save_stem("Colony.old"));
        assert!(!is_backup_save_stem("Starforgers"));
        assert!(!is_backup_save_stem("Autosave-5"));
        assert!(!is_backup_save_stem("original colony"));
    }
}
