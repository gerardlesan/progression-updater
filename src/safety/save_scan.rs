//! Layer 3: RimWorld `.rws` save discovery and cross-referencing.
//!
//! Discovers `*.rws` files next to `Config/ModsConfig.xml` (`../Saves/*.rws`),
//! reads `<meta><modIds>`, and walks `<game>` once looking for the defs and
//! C# types a removal would take away. A name in a save is not yet a problem:
//! what its loss costs depends on *where* it sits, so every reference is
//! counted under a [`Place`] — something that exists in the world, something
//! carried by off-map world pawns, or a settings/bookkeeping record.
//!
//! Floors, biomes, roofs and a few other defs never appear as text: maps and
//! the world keep them in compressed grids of def short hashes ([`Grid`]).
//! Those grids are decoded too, so their use is evidence like any other.

use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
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

/// Where a reference sits in `<game>`, which decides what losing it costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// On a map or in the world proper: things, colonists, world objects,
    /// ideoligions, factions. Losing the def loses the thing.
    World,
    /// Only on mothballed or dead world pawns (far-away NPCs) or in quest
    /// previews. RimWorld strips missing gear, traits and hediffs from them
    /// with a load error. Active world pawns (caravans, faction leaders,
    /// kidnapped colonists) count as [`Place::World`].
    OffMap,
    /// Settings and bookkeeping: policies, stockpile and bill filters,
    /// research progress, tales, logs, trader stock, other mods' game
    /// components. A missing def costs one load error and the entry is dropped.
    Record,
}

/// References to one name, counted by [`Place`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HitCounts {
    pub world: usize,
    pub off_map: usize,
    pub records: usize,
}

impl HitCounts {
    fn add(&mut self, place: Place) {
        match place {
            Place::World => self.world += 1,
            Place::OffMap => self.off_map += 1,
            Place::Record => self.records += 1,
        }
    }
}

/// A map or world grid RimWorld saves as a compressed array of def short hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Grid {
    /// Map floors and terrain (`TerrainDef`).
    Terrain,
    /// World tiles and map biome patches (`BiomeDef`).
    Biome,
    /// World tile features (`TileMutatorDef`).
    TileMutator,
    /// World roads (`RoadDef`).
    Road,
    /// World rivers (`RiverDef`).
    River,
    /// Map roofs (`RoofDef`).
    Roof,
    /// Map deep-drill resources (`ThingDef` with `deepCommonality`).
    DeepResource,
    /// Natural rock and ore on maps (`saveCompressible` `ThingDef`s).
    CompressedThings,
}

impl Grid {
    /// The grid an element holds, by the element's name.
    fn of_element(name: &[u8]) -> Option<Grid> {
        Some(match name {
            b"topGridDeflate" | b"underGridDeflate" | b"foundationGridDeflate" | b"tempGridDeflate" => Grid::Terrain,
            b"tileBiomeDeflate" | b"biomeGridDeflate" => Grid::Biome,
            b"tileMutatorDefsDeflate" => Grid::TileMutator,
            b"tileRoadDefDeflate" => Grid::Road,
            b"tileRiverDefDeflate" => Grid::River,
            b"roofsDeflate" => Grid::Roof,
            b"defGridDeflate" => Grid::DeepResource,
            b"compressedThingMapDeflate" => Grid::CompressedThings,
            _ => return None,
        })
    }

    /// The def family whose short hashes this grid holds.
    pub fn def_family(self) -> &'static str {
        match self {
            Grid::Terrain => "TerrainDef",
            Grid::Biome => "BiomeDef",
            Grid::TileMutator => "TileMutatorDef",
            Grid::Road => "RoadDef",
            Grid::River => "RiverDef",
            Grid::Roof => "RoofDef",
            Grid::DeepResource | Grid::CompressedThings => "ThingDef",
        }
    }
}

/// The short hash RimWorld gives a def before resolving collisions
/// (`ShortHashGiver`): `GenText.StableStringHash(defName) % 65535` in C#
/// integer arithmetic, cast to `ushort`. A def whose hash is already taken in
/// its family gets the next free one, so a shared hash is ambiguous.
pub fn short_hash(def_name: &str) -> u16 {
    let mut hash: i32 = 23;
    for unit in def_name.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    // Rust's `%` truncates like C#'s, and `as u16` wraps like its `(ushort)`.
    (hash % 65535) as u16
}

/// Largest decompressed grid accepted (a 1000×1000 map of `ushort`s is 2 MB;
/// the world grid of a large planet ~4 MB). Guards against corrupt input.
const MAX_GRID_BYTES: u64 = 64 << 20;

/// Decodes one grid element's base64 text into cell counts per short hash.
fn decode_grid(text: &[u8]) -> Option<HashMap<u16, usize>> {
    let compact: Vec<u8> = text.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
    let deflated = base64::engine::general_purpose::STANDARD.decode(compact).ok()?;
    let mut raw = Vec::new();
    flate2::read::DeflateDecoder::new(deflated.as_slice())
        .take(MAX_GRID_BYTES)
        .read_to_end(&mut raw)
        .ok()?;
    let mut cells = HashMap::new();
    for pair in raw.chunks_exact(2) {
        *cells.entry(u16::from_le_bytes([pair[0], pair[1]])).or_insert(0) += 1;
    }
    Some(cells)
}

#[derive(Debug, Clone, Default)]
pub struct SaveScanOutput {
    pub save_name: String,
    /// Lowercased `packageId`s listed in the save's `<meta><modIds>`.
    pub meta_mod_ids: HashSet<String>,
    /// `defName` references inside `<game>` (`<x>Name</x>` and `defName="Name"`).
    pub def_hits: HashMap<String, HitCounts>,
    /// `Class="Name"` attributes inside `<game>`.
    pub class_hits: HashMap<String, HitCounts>,
    /// Cells per short hash in every decoded grid, by grid.
    pub grid_cells: HashMap<Grid, HashMap<u16, usize>>,
}

/// Elements holding settings or bookkeeping rather than things that exist.
const RECORD_CONTAINERS: &[&[u8]] = &[
    b"components",
    b"allowedDefs",
    b"disallowedSpecialFilters",
    b"foodRestrictionDatabase",
    b"outfitDatabase",
    b"drugPolicyDatabase",
    b"readingPolicyDatabase",
    b"autoSlaughterManager",
    b"researchManager",
    b"taleManager",
    b"battleLog",
    b"playLog",
    b"history",
    b"hiddenItemsManager",
    b"entityCodex",
    b"lastFireTicks",
    b"recentRandomIncidents",
    b"discoveredThingDefNames",
    b"discoveredFactionDefNames",
    b"discoveredXenotypeDefNames",
    b"worldGenerationData",
    // What settlements and passing ships have for sale.
    b"stock",
    b"passingShipManager",
];

/// Elements holding pawns far from the player: mothballed and dead world
/// pawns, and the pawns quest previews generate.
const OFF_MAP_CONTAINERS: &[&[u8]] = &[b"pawnsMothballed", b"pawnsDead", b"questManager"];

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

/// Scans `save_path` for `wanted_defs` and `wanted_classes`.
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
    Some(scan_save_bytes(&save_name, &bytes, wanted_defs, wanted_classes))
}

pub fn scan_save_bytes(
    save_name: &str,
    bytes: &[u8],
    wanted_defs: &HashSet<String>,
    wanted_classes: &HashSet<String>,
) -> SaveScanOutput {
    let game_start = find_subslice(bytes, b"<game>").unwrap_or(bytes.len());
    let mut out = SaveScanOutput {
        save_name: save_name.to_string(),
        meta_mod_ids: extract_meta_mod_ids(&bytes[..game_start]),
        ..Default::default()
    };
    if wanted_defs.is_empty() && wanted_classes.is_empty() {
        return out;
    }
    let mut walker = GameWalker {
        defs: wanted_defs.iter().map(|s| s.as_bytes()).collect(),
        classes: wanted_classes.iter().map(|s| s.as_bytes()).collect(),
        open: Vec::new(),
        record_depth: 0,
        off_map_depth: 0,
        out: &mut out,
    };
    walker.walk(&bytes[game_start..]);
    out
}

/// One pass over `<game>`, tracking the open elements so every hit can be
/// given its [`Place`]. Tolerates malformed input: unbalanced tags just end
/// the affected elements early, nothing panics.
struct GameWalker<'a, 'o> {
    defs: HashSet<&'a [u8]>,
    classes: HashSet<&'a [u8]>,
    /// Open elements, innermost last: (name, opens a record, opens off-map).
    open: Vec<(&'a [u8], bool, bool)>,
    record_depth: usize,
    off_map_depth: usize,
    out: &'o mut SaveScanOutput,
}

impl<'a> GameWalker<'a, '_> {
    fn place_of(&self) -> Place {
        if self.record_depth > 0 {
            Place::Record
        } else if self.off_map_depth > 0 {
            Place::OffMap
        } else {
            Place::World
        }
    }

    fn hit_def(&mut self, name: &[u8]) {
        if self.defs.contains(name)
            && let Ok(name) = std::str::from_utf8(name)
        {
            let place = self.place_of();
            self.out.def_hits.entry(name.to_string()).or_default().add(place);
        }
    }

    fn hit_class(&mut self, name: &[u8]) {
        if self.classes.contains(name)
            && let Ok(name) = std::str::from_utf8(name)
        {
            let place = self.place_of();
            self.out.class_hits.entry(name.to_string()).or_default().add(place);
        }
    }

    fn add_grid(&mut self, grid: Grid, text: &[u8]) {
        if let Some(cells) = decode_grid(text) {
            let total = self.out.grid_cells.entry(grid).or_default();
            for (hash, count) in cells {
                *total.entry(hash).or_insert(0) += count;
            }
        }
    }

    fn push(&mut self, name: &'a [u8]) {
        let record = RECORD_CONTAINERS.contains(&name);
        let off_map = OFF_MAP_CONTAINERS.contains(&name);
        self.record_depth += record as usize;
        self.off_map_depth += off_map as usize;
        self.open.push((name, record, off_map));
    }

    fn pop(&mut self) {
        if let Some((_, record, off_map)) = self.open.pop() {
            self.record_depth -= record as usize;
            self.off_map_depth -= off_map as usize;
        }
    }

    fn walk(&mut self, game: &'a [u8]) {
        let mut i = 0;
        while let Some(rel) = game[i..].iter().position(|&c| c == b'<') {
            let lt = i + rel;
            // Text before a tag belongs to the innermost open element. RimWorld
            // writes def references unpadded, so any whitespace means prose.
            let text = &game[i..lt];
            if !text.is_empty()
                && let Some(&(element, _, _)) = self.open.last()
            {
                if let Some(grid) = Grid::of_element(element) {
                    self.add_grid(grid, text);
                } else if !text.iter().any(u8::is_ascii_whitespace) {
                    self.hit_def(text);
                }
            }
            i = match game.get(lt + 1) {
                Some(b'/') => {
                    self.pop();
                    skip_past(game, lt, b">")
                }
                Some(b'!') if game[lt..].starts_with(b"<!--") => skip_past(game, lt, b"-->"),
                Some(b'!') if game[lt..].starts_with(b"<![CDATA[") => skip_past(game, lt, b"]]>"),
                Some(b'!') => skip_past(game, lt, b">"),
                Some(b'?') => skip_past(game, lt, b"?>"),
                Some(_) => self.start_tag(game, lt + 1),
                None => game.len(),
            };
        }
    }

    /// Reads the start tag whose name begins at `at`, checking its `Class`
    /// and `defName` attributes. Returns the index just past the tag.
    fn start_tag(&mut self, game: &'a [u8], at: usize) -> usize {
        let name_end = game[at..]
            .iter()
            .position(|&c| c.is_ascii_whitespace() || c == b'>' || c == b'/')
            .map_or(game.len(), |p| at + p);
        let name = &game[at..name_end];
        let mut j = name_end;
        while j < game.len() {
            match game[j] {
                b'>' => {
                    if game[j - 1] != b'/' && !name.is_empty() {
                        self.push(name);
                    }
                    return j + 1;
                }
                quote @ (b'"' | b'\'') => {
                    let value_start = j + 1;
                    let value_end = game[value_start..]
                        .iter()
                        .position(|&c| c == quote)
                        .map_or(game.len(), |p| value_start + p);
                    let value = &game[value_start..value_end];
                    match attribute_name_before(game, at, j) {
                        b"Class" => self.hit_class(value),
                        b"defName" => self.hit_def(value),
                        _ => {}
                    }
                    j = value_end + 1;
                }
                _ => j += 1,
            }
        }
        game.len()
    }
}

/// The attribute name in `name="` whose opening quote is at `quote`.
fn attribute_name_before(tag: &[u8], tag_start: usize, quote: usize) -> &[u8] {
    let mut end = quote;
    while end > tag_start && (tag[end - 1] == b'=' || tag[end - 1].is_ascii_whitespace()) {
        end -= 1;
    }
    let mut start = end;
    while start > tag_start && !tag[start - 1].is_ascii_whitespace() {
        start -= 1;
    }
    &tag[start..end]
}

/// Index just past the first `terminator` at or after `from`, or the end.
fn skip_past(haystack: &[u8], from: usize, terminator: &[u8]) -> usize {
    find_subslice(&haystack[from..], terminator).map_or(haystack.len(), |p| from + p + terminator.len())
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

    fn names(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn counts(world: usize, off_map: usize, records: usize) -> Option<HitCounts> {
        Some(HitCounts { world, off_map, records })
    }

    #[test]
    fn reads_meta_mods_and_counts_def_and_class_hits() {
        let rws = br#"<?xml version="1.0" encoding="utf-8"?>
<savegame>
  <meta><modIds><li>ludeon.rimworld</li><li>mlie.skunks</li></modIds></meta>
  <game>
    <components><li Class="AllowTool.Settings.WorldSettings" /></components>
    <maps><li>
      <things>
        <thing Class="Pawn"><def>Skunk</def></thing>
        <thing Class="ThingWithComps"><def>Meat_Skunk</def></thing>
        <thing Class="ThingWithComps"><def>Meat_Skunk</def></thing>
      </things>
      <priorities><li defName="HaulingUrgent">3</li></priorities>
    </li></maps>
  </game>
</savegame>"#;
        let out = scan_save_bytes(
            "Test.rws",
            rws,
            &names(&["Skunk", "Meat_Skunk", "HaulingUrgent", "UnusedDef"]),
            &names(&["AllowTool.Settings.WorldSettings", "NoSuch.Class"]),
        );
        assert!(out.meta_mod_ids.contains("mlie.skunks"));
        assert_eq!(out.def_hits.get("Skunk").copied(), counts(1, 0, 0));
        assert_eq!(out.def_hits.get("Meat_Skunk").copied(), counts(2, 0, 0));
        assert_eq!(out.def_hits.get("HaulingUrgent").copied(), counts(1, 0, 0));
        assert_eq!(out.def_hits.get("UnusedDef"), None);
        assert_eq!(
            out.class_hits.get("AllowTool.Settings.WorldSettings").copied(),
            counts(0, 0, 1)
        );
    }

    #[test]
    fn places_hits_by_where_they_sit() {
        let rws = br#"<savegame><meta><modIds></modIds></meta>
  <game>
    <components>
      <li Class="VanillaTradingExpanded.TradingManager">
        <priceModifiers><keys><li>Cathouse_A</li></keys></priceModifiers>
        <storedThings><li Class="Building"><def>Doghouse_A</def></li></storedThings>
      </li>
    </components>
    <foodRestrictionDatabase><foodRestrictions><li><filter><allowedDefs>
      <li>Cathouse_A</li>
    </allowedDefs></filter></li></foodRestrictions></foodRestrictionDatabase>
    <maps><li>
      <things><thing Class="Building"><def>Doghouse_A</def><stuff>Cathouse_A</stuff></thing></things>
      <!-- <def>Doghouse_A</def> -->
    </li></maps>
    <world><worldPawns><pawnsMothballed><li>
      <apparel><wornApparel><innerList><li><def>Cathouse_A</def></li></innerList></wornApparel></apparel>
    </li></pawnsMothballed></worldPawns></world>
  </game>
</savegame>"#;
        let out = scan_save_bytes("T.rws", rws, &names(&["Cathouse_A", "Doghouse_A"]), &HashSet::new());
        // Price table and food policy are records; the stuff of a real thing
        // is world; the mothballed world pawn's apparel is off-map.
        assert_eq!(out.def_hits.get("Cathouse_A").copied(), counts(1, 1, 2));
        // A thing on the map counts; one kept in a component is that
        // component's record; the comment is nothing.
        assert_eq!(out.def_hits.get("Doghouse_A").copied(), counts(1, 0, 1));
    }

    #[test]
    fn short_hashes_match_rimworld() {
        // Values read back from a real save's grids.
        assert_eq!(short_hash("Ocean"), 27374);
        assert_eq!(short_hash("Desert"), 11658);
        assert_eq!(short_hash("Soil"), 34465);
        // A negative StableStringHash: C# keeps the sign through `%`.
        assert_eq!(short_hash("TemperateForest"), 54643);
    }

    #[test]
    fn decodes_compressed_grids() {
        use flate2::{Compression, write::DeflateEncoder};
        use std::io::Write as _;
        let cells: Vec<u8> = [short_hash("Soil"), short_hash("Soil"), short_hash("Ocean")]
            .iter()
            .flat_map(|h| h.to_le_bytes())
            .collect();
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&cells).unwrap();
        let text = base64::engine::general_purpose::STANDARD.encode(enc.finish().unwrap());
        let rws = format!(
            "<savegame><meta></meta><game><maps><li><terrainGrid><topGridDeflate>\n{text}\n</topGridDeflate></terrainGrid></li></maps></game></savegame>"
        );
        let out = scan_save_bytes("g.rws", rws.as_bytes(), &names(&["Unused"]), &HashSet::new());
        let terrain = &out.grid_cells[&Grid::Terrain];
        assert_eq!(terrain.get(&short_hash("Soil")), Some(&2));
        assert_eq!(terrain.get(&short_hash("Ocean")), Some(&1));
        // Garbage in a grid element is ignored, not fatal.
        let bad = b"<game><topGridDeflate>!!notbase64!!</topGridDeflate><tileBiomeDeflate>AAAA</tileBiomeDeflate></game>";
        let _ = scan_save_bytes("bad.rws", bad, &names(&["Unused"]), &HashSet::new());
    }

    #[test]
    fn survives_malformed_and_truncated_input() {
        let defs = names(&["A", "B"]);
        let classes = names(&["X.Y"]);
        for rws in [
            &b"<game>"[..],
            b"<game><",
            b"<game></",
            b"<game><thing Class=\"X.Y",
            b"<game><thing Class='X.Y'><def>A",
            b"<game></a></b></c><def>A</def>",
            b"<game><!-- unterminated <def>A</def>",
            b"<game><![CDATA[<def>A</def>",
            b"<game><a =\"\" Class=\"X.Y\"/><def>B</def>",
            b"<game><>A</><def>B</def></game>",
        ] {
            let _ = scan_save_bytes("bad.rws", rws, &defs, &classes);
        }
        // Pseudo-random bytes drawn from XML punctuation must never panic.
        let alphabet = b"<>/=\"' !?-[]ABXY.defClassName\n";
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..2000 {
            let mut rws = b"<game>".to_vec();
            for _ in 0..64 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                rws.push(alphabet[(seed % alphabet.len() as u64) as usize]);
            }
            let _ = scan_save_bytes("fuzz.rws", &rws, &defs, &classes);
        }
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

    #[test]
    #[ignore = "reads a local save: PU_SAVE=<path.rws> PU_DEFS=a,b cargo test -- --ignored"]
    fn scan_local_save() {
        let path = std::env::var("PU_SAVE").unwrap();
        let defs: HashSet<String> = std::env::var("PU_DEFS").unwrap().split(',').map(String::from).collect();
        let out = scan_save_file(Path::new(&path), &defs, &HashSet::new()).unwrap();
        eprintln!("{:#?}", out.def_hits);
    }
}
