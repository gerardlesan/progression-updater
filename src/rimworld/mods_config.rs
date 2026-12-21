use crate::app_meta::is_protected_package_id;
use crate::model::ids::{PackageId, PackageSet};
use crate::rimworld::local_mods::{LocalModIndex, load_last_packages};
use anyhow::{Context, Result, bail};
use chrono::Local;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModsConfig {
    pub version: String,
    pub active_mods: Vec<PackageId>,
    pub known_expansions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ModOrderHints {
    pub package_id: PackageId,
    pub name: Option<String>,
    pub load_after: Vec<PackageId>,
    pub load_before: Vec<PackageId>,
}

/// Precomputed ordering context over the active modlist so inserting new mods
/// respects forward + reverse `About.xml` rules (`modDependencies`, `loadAfter`,
/// `forceLoadAfter`, `loadBefore`, `forceLoadBefore`), official Core/DLC ordering,
/// `ferny.loadthemlast` `<loadLast>` rules, and RimWorld's topological tier +
/// alphabetical placement.
#[derive(Debug, Clone, Default)]
pub struct LoadOrderContext {
    /// Display name (lowercased) by packageId for alphabetical tie-breaking inside a tier.
    names_lower: HashMap<PackageId, String>,
    /// Forward `must_after` edges for known mods: pkg -> set of packageIds it must load after.
    forward_after: HashMap<PackageId, HashSet<PackageId>>,
    /// Forward `must_before` edges for known mods: pkg -> set of packageIds it must load before.
    forward_before: HashMap<PackageId, HashSet<PackageId>>,
    /// Reverse index: target -> mods that declare `loadAfter`/`dependencies` on target (so target must load BEFORE them).
    rev_before: HashMap<PackageId, HashSet<PackageId>>,
    /// Reverse index: target -> mods that declare `loadBefore` on target (so target must load AFTER them).
    rev_after: HashMap<PackageId, HashSet<PackageId>>,
    /// PackageIds that must stay at the very end (`ferny.loadthemlast` `<loadLast>` + bottom performance mods).
    load_bottom: PackageSet,
    /// Active Core + official DLC packageIds (`ludeon.rimworld*`) that normal mods must load after.
    core_dlcs: Vec<PackageId>,
}

impl LoadOrderContext {
    pub fn build(mods_config: &ModsConfig, local_index: &LocalModIndex) -> Self {
        let ver = mods_config.major_minor();
        let load_bottom = load_last_packages(local_index, ver.as_deref());
        let core_dlcs: Vec<PackageId> = mods_config
            .active_mods
            .iter()
            .filter(|pkg| is_protected_package_id(pkg))
            .cloned()
            .collect();
        let mut ctx = Self {
            load_bottom,
            core_dlcs,
            ..Self::default()
        };
        for info in local_index.by_package_id.values() {
            ctx.register_hints(&info.order_hints());
        }
        ctx
    }

    /// Registers (or updates) one mod's ordering metadata so subsequent insertions
    /// in the same batch see its forward and reverse constraints.
    pub fn register_hints(&mut self, hints: &ModOrderHints) {
        let pkg = &hints.package_id;
        if pkg.is_empty() {
            return;
        }
        let name_lower = hints
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(pkg.as_str())
            .to_ascii_lowercase();
        self.names_lower.insert(pkg.clone(), name_lower);

        let after_set = self.forward_after.entry(pkg.clone()).or_default();
        for a in &hints.load_after {
            if !a.is_empty() && a != pkg {
                after_set.insert(a.clone());
                self.rev_before
                    .entry(a.clone())
                    .or_default()
                    .insert(pkg.clone());
            }
        }

        let before_set = self.forward_before.entry(pkg.clone()).or_default();
        for b in &hints.load_before {
            if !b.is_empty() && b != pkg {
                before_set.insert(b.clone());
                self.rev_after
                    .entry(b.clone())
                    .or_default()
                    .insert(pkg.clone());
            }
        }
    }

    fn display_name_lower<'a>(&'a self, pkg: &'a PackageId) -> &'a str {
        self.names_lower
            .get(pkg)
            .map(String::as_str)
            .unwrap_or(pkg.as_str())
    }

    fn must_after(
        &self,
        pkg: &PackageId,
        extra_after: &[PackageId],
        extra_before: &[PackageId],
    ) -> HashSet<PackageId> {
        let mut out: HashSet<PackageId> = HashSet::new();
        if let Some(s) = self.forward_after.get(pkg) {
            out.extend(s.iter().cloned());
        }
        for a in extra_after {
            if !a.is_empty() {
                out.insert(a.clone());
            }
        }
        if let Some(s) = self.rev_after.get(pkg) {
            out.extend(s.iter().cloned());
        }

        // Check if this mod explicitly loads before Core or any official DLC.
        let loads_before_core = self
            .forward_before
            .get(pkg)
            .is_some_and(|s| s.iter().any(|b| is_protected_package_id(b)))
            || extra_before.iter().any(|b| is_protected_package_id(b))
            || self
                .rev_before
                .get(pkg)
                .is_some_and(|s| s.iter().any(|b| is_protected_package_id(b)));

        if !is_protected_package_id(pkg) && !loads_before_core {
            if self.core_dlcs.is_empty() {
                out.insert(PackageId::new("ludeon.rimworld"));
            } else {
                for core_pkg in &self.core_dlcs {
                    out.insert(core_pkg.clone());
                }
            }
        }
        out.remove(pkg);
        out
    }

    fn must_before(
        &self,
        pkg: &PackageId,
        must_after: &HashSet<PackageId>,
        extra_before: &[PackageId],
    ) -> HashSet<PackageId> {
        let mut out: HashSet<PackageId> = HashSet::new();
        if let Some(s) = self.forward_before.get(pkg) {
            out.extend(s.iter().cloned());
        }
        for b in extra_before {
            if !b.is_empty() {
                out.insert(b.clone());
            }
        }
        if let Some(s) = self.rev_before.get(pkg) {
            out.extend(s.iter().cloned());
        }

        // Keep regular mods ahead of `LoadThemLast` / bottom-tier performance mods
        // unless this mod itself belongs at the bottom or explicitly loads after one.
        if !self.load_bottom.contains(pkg) {
            for b in self.load_bottom.iter() {
                if !must_after.contains(b) {
                    out.insert(b.clone());
                }
            }
        }
        out.remove(pkg);
        out
    }

    /// Computes longest-path topological depth in one left-to-right pass over the
    /// current active load order (cycles automatically break along existing order).
    fn active_depths(&self, active_mods: &[PackageId]) -> HashMap<PackageId, usize> {
        let mut depths: HashMap<PackageId, usize> = HashMap::with_capacity(active_mods.len());
        for pkg in active_mods {
            let mut d = 0usize;
            let ma = self.must_after(pkg, &[], &[]);
            for a in &ma {
                if let Some(&ad) = depths.get(a) {
                    d = d.max(ad + 1);
                }
            }
            depths.insert(pkg.clone(), d);
        }
        depths
    }
}

const MAX_MODS_CONFIG_BACKUPS: usize = 2;

impl ModsConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed reading ModsConfig.xml at {}", path.display()))?;
        Self::parse_xml(&raw)
    }

    pub fn parse_xml(raw: &str) -> Result<Self> {
        let content = crate::util::xml::strip_bom(raw);
        let mut reader = Reader::from_str(content);
        reader.config_mut().trim_text(false);

        let mut version = String::new();
        let mut active_mods = Vec::new();
        let mut known_expansions = Vec::new();

        #[derive(PartialEq)]
        enum Section {
            None,
            Version,
            ActiveMods,
            ActiveModLi,
            KnownExpansions,
            KnownExpansionLi,
        }

        let mut section = Section::None;
        let mut text_buf = String::new();
        let mut buf = Vec::new();

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => match e.name().as_ref() {
                    b"version" => {
                        section = Section::Version;
                        text_buf.clear();
                    }
                    b"activeMods" => section = Section::ActiveMods,
                    b"knownExpansions" => section = Section::KnownExpansions,
                    b"li" if section == Section::ActiveMods => {
                        section = Section::ActiveModLi;
                        text_buf.clear();
                    }
                    b"li" if section == Section::KnownExpansions => {
                        section = Section::KnownExpansionLi;
                        text_buf.clear();
                    }
                    _ => {}
                },
                Ok(Event::End(e)) => match e.name().as_ref() {
                    b"version" if section == Section::Version => {
                        let trimmed = text_buf.trim();
                        if !trimmed.is_empty() {
                            version = trimmed.to_string();
                        }
                        text_buf.clear();
                        section = Section::None;
                    }
                    b"activeMods" => section = Section::None,
                    b"knownExpansions" => section = Section::None,
                    b"li" if section == Section::ActiveModLi => {
                        if let Some(id) = PackageId::try_new(&text_buf) {
                            active_mods.push(id);
                        }
                        text_buf.clear();
                        section = Section::ActiveMods;
                    }
                    b"li" if section == Section::KnownExpansionLi => {
                        let trimmed = text_buf.trim();
                        if !trimmed.is_empty() {
                            known_expansions.push(trimmed.to_ascii_lowercase());
                        }
                        text_buf.clear();
                        section = Section::KnownExpansions;
                    }
                    _ => {}
                },
                Ok(Event::Text(e)) => {
                    if matches!(
                        section,
                        Section::Version | Section::ActiveModLi | Section::KnownExpansionLi
                    ) {
                        let text = e.unescape().context("invalid XML text in ModsConfig.xml")?;
                        text_buf.push_str(&text);
                    }
                }
                Ok(Event::CData(e)) => {
                    if matches!(
                        section,
                        Section::Version | Section::ActiveModLi | Section::KnownExpansionLi
                    ) {
                        text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => bail!("XML parse error in ModsConfig.xml: {e}"),
                _ => {}
            }
            buf.clear();
        }

        // Deduplicate active_mods preserving first occurrence
        let mut seen = HashSet::new();
        active_mods.retain(|id| seen.insert(id.clone()));

        Ok(Self {
            version,
            active_mods,
            known_expansions,
        })
    }

    pub fn to_xml(&self) -> String {
        let mut out = String::with_capacity(self.active_mods.len() * 36 + 256);
        out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        out.push_str("<ModsConfigData>\n");
        out.push_str("  <version>");
        out.push_str(&xml_escape(&self.version));
        out.push_str("</version>\n");
        out.push_str("  <activeMods>\n");
        for id in &self.active_mods {
            out.push_str("    <li>");
            out.push_str(&xml_escape(&id.to_ascii_lowercase()));
            out.push_str("</li>\n");
        }
        out.push_str("  </activeMods>\n");
        out.push_str("  <knownExpansions>\n");
        for id in &self.known_expansions {
            out.push_str("    <li>");
            out.push_str(&xml_escape(&id.to_ascii_lowercase()));
            out.push_str("</li>\n");
        }
        out.push_str("  </knownExpansions>\n");
        out.push_str("</ModsConfigData>\n");
        out
    }

    /// Copies `ModsConfig.xml` into `backups_dir` and rotates so at most 2
    /// newest backups are kept, keeping RimWorld's `Config/` directory clean.
    pub fn backup_file(path: &Path, backups_dir: &Path) -> Result<PathBuf> {
        fs::create_dir_all(backups_dir).with_context(|| {
            format!(
                "failed creating ModsConfig backup directory {}",
                backups_dir.display()
            )
        })?;
        let stamp = Local::now().format("%Y%m%d-%H%M%S-%3f");
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ModsConfig.xml");
        let prefix = format!("{file_name}.bak-");
        let base_name = format!("{prefix}{stamp}");
        let mut next_suffix: Option<u32> = None;
        if let Ok(rd) = fs::read_dir(backups_dir) {
            for entry in rd.flatten() {
                if let Ok(name) = entry.file_name().into_string() {
                    if name == base_name {
                        next_suffix = Some(next_suffix.unwrap_or(0).max(1));
                    } else if let Some(rest) = name.strip_prefix(&format!("{base_name}-"))
                        && let Ok(n) = rest.parse::<u32>()
                    {
                        next_suffix = Some(next_suffix.unwrap_or(0).max(n + 1));
                    }
                }
            }
        }
        let backup_name = match next_suffix {
            Some(n) => format!("{base_name}-{n}"),
            None => base_name,
        };
        let backup_path = backups_dir.join(&backup_name);
        fs::copy(path, &backup_path).with_context(|| {
            format!(
                "failed creating ModsConfig backup at {}",
                backup_path.display()
            )
        })?;
        prune_old_backups(backups_dir, &prefix, MAX_MODS_CONFIG_BACKUPS, &backup_path);
        Ok(backup_path)
    }

    pub fn save_with_backup(&self, path: &Path, backups_dir: &Path) -> Result<Option<PathBuf>> {
        let backup = if path.exists() {
            Some(Self::backup_file(path, backups_dir)?)
        } else {
            None
        };
        self.save_without_backup(path)?;
        Ok(backup)
    }

    /// Atomically writes `ModsConfig.xml` without creating an additional backup
    /// (used for incremental checkpoints inside a sync that already created a backup).
    pub fn save_without_backup(&self, path: &Path) -> Result<()> {
        let xml = self.to_xml();
        crate::util::atomic_fs::atomic_write(path, xml.as_bytes(), true)
            .with_context(|| format!("failed writing ModsConfig at {}", path.display()))?;
        Ok(())
    }

    /// Extracts `"major.minor"` (e.g. `"1.7"`) from `<version>1.7.5021 rev1365</version>`.
    pub fn major_minor(&self) -> Option<String> {
        let first = self.version.split_whitespace().next()?;
        let mut parts = first.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next()?.parse::<u32>().ok()?;
        Some(format!("{major}.{minor}"))
    }

    pub fn contains(&self, package_id: &str) -> bool {
        let lower = PackageId::new(package_id);
        self.active_mods.iter().any(|m| m == &lower)
    }

    pub fn remove_package(&mut self, package_id: &str) -> Result<bool> {
        let lower = PackageId::new(package_id);
        if is_protected_package_id(&lower) {
            bail!("cannot remove protected Core/DLC package '{lower}'");
        }
        let before = self.active_mods.len();
        self.active_mods.retain(|m| m != &lower);
        Ok(self.active_mods.len() < before)
    }

    /// Inserts a packageId using full forward + reverse `About.xml` constraints,
    /// Core/DLC + `LoadThemLast` bounds, and RimWorld's topological-tier alphabetical
    /// placement, without reordering any existing mod.
    /// Returns true if inserted, false if already active.
    pub fn insert_with_context(
        &mut self,
        hints: &ModOrderHints,
        ctx: &mut LoadOrderContext,
    ) -> bool {
        let pkg = hints.package_id.clone();
        if pkg.is_empty() || self.contains(&pkg) {
            return false;
        }

        let index_map: HashMap<&PackageId, usize> = self
            .active_mods
            .iter()
            .enumerate()
            .map(|(idx, id)| (id, idx))
            .collect();

        let must_after = ctx.must_after(&pkg, &hints.load_after, &hints.load_before);
        let must_before = ctx.must_before(&pkg, &must_after, &hints.load_before);

        let lo = must_after
            .iter()
            .filter_map(|a| index_map.get(a).copied())
            .max()
            .map(|idx| idx + 1)
            .unwrap_or(0);

        let hi = must_before
            .iter()
            .filter_map(|b| index_map.get(b).copied())
            .min()
            .unwrap_or(self.active_mods.len());

        let insert_at = if lo > hi {
            // Rare conflicting rules: prefer satisfying `loadAfter`/dependencies (`lo`).
            lo.min(self.active_mods.len())
        } else {
            let depths = ctx.active_depths(&self.active_mods);
            let my_depth = must_after
                .iter()
                .filter_map(|a| depths.get(a).copied())
                .max()
                .map(|d| d + 1)
                .unwrap_or(0);
            let my_name = hints
                .name
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(pkg.as_str())
                .to_ascii_lowercase();

            // Place alphabetically among existing mods in the same topological tier within `[lo, hi)`.
            let mut last_same_tier: Option<usize> = None;
            let mut alpha_slot: Option<usize> = None;
            let mut first_deeper: Option<usize> = None;

            for (i, other) in self.active_mods.iter().enumerate().take(hi).skip(lo) {
                let d = depths.get(other).copied().unwrap_or(0);
                if d == my_depth {
                    last_same_tier = Some(i);
                    if alpha_slot.is_none() && ctx.display_name_lower(other) > my_name.as_str() {
                        alpha_slot = Some(i);
                    }
                } else if d > my_depth && first_deeper.is_none() {
                    first_deeper = Some(i);
                }
            }

            if let Some(pos) = alpha_slot {
                pos
            } else if let Some(last) = last_same_tier {
                (last + 1).min(hi)
            } else if let Some(deeper) = first_deeper {
                deeper
            } else {
                hi
            }
        };

        let clamped = insert_at.min(self.active_mods.len());
        self.active_mods.insert(clamped, pkg);
        ctx.register_hints(hints);
        true
    }
}

fn prune_old_backups(backups_dir: &Path, prefix: &str, keep: usize, protect: &Path) {
    let Ok(rd) = fs::read_dir(backups_dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.starts_with(prefix) {
                return None;
            }
            let path = e.path();
            path.is_file().then_some((name, path))
        })
        .collect();
    if entries.len() <= keep {
        return;
    }
    entries.sort_by_key(|(a, _)| backup_sort_key(a, prefix));
    let mut to_remove = entries.len().saturating_sub(keep);
    for (_, path) in entries {
        if to_remove == 0 {
            break;
        }
        if path == protect {
            continue;
        }
        let _ = fs::remove_file(path);
        to_remove -= 1;
    }
}

fn backup_sort_key(name: &str, prefix: &str) -> (String, u32) {
    let rest = name.strip_prefix(prefix).unwrap_or(name);
    // Formats: `YYYYMMDD-HHMMSS-mmm[-N]` (19 chars) or legacy `YYYYMMDD-HHMMSS[-N]` (15 chars).
    for base_len in [19usize, 15usize] {
        if rest.len() > base_len + 1
            && rest.as_bytes().get(base_len) == Some(&b'-')
            && let Ok(n) = rest[base_len + 1..].parse::<u32>()
        {
            return (rest[..base_len].to_string(), n);
        }
    }
    (rest.to_string(), 0)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const SAMPLE_XML: &str = "\u{feff}<?xml version='1.0' encoding='utf-8'?>
<ModsConfigData>
  <version>1.6.4400 rev1</version>
  <activeMods>
    <li>brrainz.harmony</li>
    <li>ludeon.rimworld</li>
    <li>ludeon.rimworld.biotech</li>
    <li>vanillaexpanded.backgrounds</li>
    <li>taranchuk.performanceoptimizer</li>
  </activeMods>
  <knownExpansions>
    <li>ludeon.rimworld.biotech</li>
  </knownExpansions>
</ModsConfigData>
";

    #[test]
    fn parses_bom_and_roundtrips() {
        let cfg = ModsConfig::parse_xml(SAMPLE_XML).unwrap();
        assert_eq!(cfg.version, "1.6.4400 rev1");
        assert_eq!(cfg.active_mods.len(), 5);
        assert_eq!(cfg.known_expansions, vec!["ludeon.rimworld.biotech"]);

        let re = ModsConfig::parse_xml(&cfg.to_xml()).unwrap();
        assert_eq!(cfg, re);
    }

    #[test]
    fn context_insertion_honors_reverse_constraints_load_last_and_alphabetical_tier() {
        let mut cfg = ModsConfig {
            version: "1.7.5021 rev1365".into(),
            active_mods: vec![
                "brrainz.harmony".into(),
                "ludeon.rimworld".into(),
                "ludeon.rimworld.biotech".into(),
                "alpha.animals".into(),
                "zebra.hats".into(),
                "ferny.betterarchitect".into(),
                "taranchuk.performanceoptimizer".into(),
                "vr.missilegirl".into(),
            ],
            known_expansions: vec![],
        };

        let mut ctx = LoadOrderContext {
            load_bottom: [
                PackageId::new("taranchuk.performanceoptimizer"),
                PackageId::new("vr.missilegirl"),
            ]
            .into_iter()
            .collect(),
            core_dlcs: vec![
                PackageId::new("ludeon.rimworld"),
                PackageId::new("ludeon.rimworld.biotech"),
            ],
            ..LoadOrderContext::default()
        };
        ctx.register_hints(&ModOrderHints {
            package_id: "brrainz.harmony".into(),
            name: Some("Harmony".into()),
            load_after: vec![],
            load_before: vec!["ludeon.rimworld".into()],
        });
        ctx.register_hints(&ModOrderHints {
            package_id: "alpha.animals".into(),
            name: Some("Alpha Animals".into()),
            load_after: vec!["ludeon.rimworld".into()],
            load_before: vec![],
        });
        ctx.register_hints(&ModOrderHints {
            package_id: "zebra.hats".into(),
            name: Some("Zebra Hats".into()),
            load_after: vec!["ludeon.rimworld".into()],
            load_before: vec![],
        });
        // Existing mod `ferny.betterarchitect` declares loadAfter on `ferny.progressionverticality`!
        ctx.register_hints(&ModOrderHints {
            package_id: "ferny.betterarchitect".into(),
            name: Some("Better Architect Menu".into()),
            load_after: vec!["ludeon.rimworld".into(), "ferny.progressionverticality".into()],
            load_before: vec![],
        });

        // 1. Regular mod with no explicit anchors still goes AFTER Biotech, BEFORE bottom mods,
        //    and alphabetically between "Alpha Animals" and "Zebra Hats"!
        assert!(cfg.insert_with_context(
            &ModOrderHints {
                package_id: "mod.middle".into(),
                name: Some("Middle Mod".into()),
                load_after: vec![],
                load_before: vec![],
            },
            &mut ctx
        ));
        let pos_alpha = cfg.active_mods.iter().position(|x| x == "alpha.animals").unwrap();
        let pos_mid = cfg.active_mods.iter().position(|x| x == "mod.middle").unwrap();
        let pos_zebra = cfg.active_mods.iter().position(|x| x == "zebra.hats").unwrap();
        assert!(pos_alpha < pos_mid && pos_mid < pos_zebra);

        // 2. Mod referenced by an existing mod's `loadAfter` (`Better Architect Menu`) MUST land before it,
        //    and before Performance Optimizer / MissileGirl!
        assert!(cfg.insert_with_context(
            &ModOrderHints {
                package_id: "ferny.progressionverticality".into(),
                name: Some("Progression: Verticality".into()),
                load_after: vec!["ludeon.rimworld".into()],
                load_before: vec![],
            },
            &mut ctx
        ));
        let pos_vert = cfg
            .active_mods
            .iter()
            .position(|x| x == "ferny.progressionverticality")
            .unwrap();
        let pos_arch = cfg
            .active_mods
            .iter()
            .position(|x| x == "ferny.betterarchitect")
            .unwrap();
        let pos_perf = cfg
            .active_mods
            .iter()
            .position(|x| x == "taranchuk.performanceoptimizer")
            .unwrap();
        assert!(pos_vert < pos_arch && pos_arch < pos_perf);

        // 3. Out-of-order batch: dependent added first, then its dependency -> reverse constraint places dependency BEFORE dependent!
        assert!(cfg.insert_with_context(
            &ModOrderHints {
                package_id: "batch.child".into(),
                name: Some("Aardvark Patch".into()),
                load_after: vec!["batch.parent".into()],
                load_before: vec![],
            },
            &mut ctx
        ));
        assert!(cfg.insert_with_context(
            &ModOrderHints {
                package_id: "batch.parent".into(),
                name: Some("Zeta Library".into()),
                load_after: vec![],
                load_before: vec![],
            },
            &mut ctx
        ));
        let pos_parent = cfg.active_mods.iter().position(|x| x == "batch.parent").unwrap();
        let pos_child = cfg.active_mods.iter().position(|x| x == "batch.child").unwrap();
        assert!(pos_parent < pos_child);

        // 4. Bottom-tier `LoadThemLast` mods remain at the very end.
        assert_eq!(cfg.active_mods.last().unwrap(), "vr.missilegirl");
    }

    #[test]
    fn protects_core_and_creates_rotating_backups_in_subfolder() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("ModsConfig.xml");
        let backups_dir = tmp.path().join("backups");
        fs::write(&path, SAMPLE_XML).unwrap();

        let mut cfg = ModsConfig::load(&path).unwrap();
        assert!(cfg.remove_package("ludeon.rimworld").is_err());
        assert!(cfg.remove_package("ludeon.rimworld.biotech").is_err());
        assert!(cfg.remove_package("vanillaexpanded.backgrounds").unwrap());

        for _ in 0..4 {
            let backup = cfg.save_with_backup(&path, &backups_dir).unwrap().unwrap();
            assert!(backup.starts_with(&backups_dir));
            assert!(backup.exists());
        }

        // Only 2 newest backups remain in `backups_dir`, and zero `.bak-*` beside `ModsConfig.xml`.
        let bak_count = fs::read_dir(&backups_dir).unwrap().count();
        assert_eq!(bak_count, 2);
        let root_baks = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".bak-"))
            .count();
        assert_eq!(root_baks, 0);

        let reloaded = ModsConfig::load(&path).unwrap();
        assert!(!reloaded.contains("vanillaexpanded.backgrounds"));
        assert!(reloaded.contains("ludeon.rimworld"));
    }

    #[test]
    fn property_mutations_preserve_core_and_uniqueness() {
        let mut seed: u64 = 0xa076_1d64_78bd_642f;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed
        };
        let pool = [
            "ludeon.rimworld",
            "ludeon.rimworld.biotech",
            "brrainz.harmony",
            "mod.alpha",
            "mod.beta",
            "mod.gamma",
            "mod.delta",
        ];
        let mut cfg = ModsConfig {
            version: "1.6.4400".into(),
            active_mods: vec!["ludeon.rimworld".into(), "ludeon.rimworld.biotech".into()],
            known_expansions: vec!["ludeon.rimworld.biotech".into()],
        };
        let mut ctx = LoadOrderContext::build(&cfg, &LocalModIndex::default());
        for _ in 0..300 {
            let pkg = pool[(next() as usize) % pool.len()];
            if next() % 2 == 0 {
                let after = pool[(next() as usize) % pool.len()];
                let hints = ModOrderHints {
                    package_id: pkg.into(),
                    name: Some(pkg.into()),
                    load_after: vec![after.into()],
                    load_before: vec![],
                };
                cfg.insert_with_context(&hints, &mut ctx);
            } else {
                let _ = cfg.remove_package(pkg);
            }
            assert!(cfg.contains("ludeon.rimworld"));
            assert!(cfg.contains("ludeon.rimworld.biotech"));
            let uniq: HashSet<&str> = cfg.active_mods.iter().map(PackageId::as_str).collect();
            assert_eq!(uniq.len(), cfg.active_mods.len());
        }
    }

    #[test]
    fn fuzz_xml_comments_inside_tags_do_not_split_ids() {
        let mut seed: u64 = 0x9988_7766_5544_3322;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        let split = |s: &str, n: u64| -> String {
            let idx = 1 + (n as usize % (s.len() - 1));
            format!("{}<!-- split -->{}", &s[..idx], &s[idx..])
        };
        for _ in 0..80 {
            let xml = format!(
                "<ModsConfigData><version>{}</version><activeMods><li>{}</li><li>{}</li></activeMods><knownExpansions><li>{}</li></knownExpansions></ModsConfigData>",
                split("1.6.4400 rev1", next()),
                split("Ludeon.RimWorld", next()),
                split("Author.MyMod_Steam", next()),
                split("Ludeon.RimWorld.Biotech", next()),
            );
            let cfg = ModsConfig::parse_xml(&xml).unwrap();
            assert_eq!(cfg.version, "1.6.4400 rev1");
            assert_eq!(
                cfg.active_mods,
                vec![
                    PackageId::new("ludeon.rimworld"),
                    PackageId::new("author.mymod_steam"),
                ]
            );
            assert_eq!(cfg.known_expansions, vec!["ludeon.rimworld.biotech"]);
        }
    }
}
