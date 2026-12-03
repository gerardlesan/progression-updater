use crate::app_meta::is_protected_package_id;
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
    pub active_mods: Vec<String>,
    pub known_expansions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ModOrderHints {
    pub package_id: String,
    pub load_after: Vec<String>,
    pub load_before: Vec<String>,
}

impl ModsConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed reading ModsConfig.xml at {}", path.display()))?;
        Self::parse_xml(&raw)
    }

    pub fn parse_xml(raw: &str) -> Result<Self> {
        let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let mut reader = Reader::from_str(content);
        reader.config_mut().trim_text(true);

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
        let mut buf = Vec::new();

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => match e.name().as_ref() {
                    b"version" => section = Section::Version,
                    b"activeMods" => section = Section::ActiveMods,
                    b"knownExpansions" => section = Section::KnownExpansions,
                    b"li" if section == Section::ActiveMods => section = Section::ActiveModLi,
                    b"li" if section == Section::KnownExpansions => {
                        section = Section::KnownExpansionLi
                    }
                    _ => {}
                },
                Ok(Event::End(e)) => match e.name().as_ref() {
                    b"version" => section = Section::None,
                    b"activeMods" => section = Section::None,
                    b"knownExpansions" => section = Section::None,
                    b"li" if section == Section::ActiveModLi => section = Section::ActiveMods,
                    b"li" if section == Section::KnownExpansionLi => {
                        section = Section::KnownExpansions
                    }
                    _ => {}
                },
                Ok(Event::Text(e)) => {
                    let text = e.unescape().context("invalid XML text in ModsConfig.xml")?;
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match section {
                        Section::Version => version = trimmed.to_string(),
                        Section::ActiveModLi => active_mods.push(trimmed.to_ascii_lowercase()),
                        Section::KnownExpansionLi => {
                            known_expansions.push(trimmed.to_ascii_lowercase())
                        }
                        _ => {}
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

    pub fn backup_file(path: &Path) -> Result<PathBuf> {
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ModsConfig.xml");
        let backup_name = format!("{file_name}.bak-{stamp}");
        let mut backup_path = path.with_file_name(&backup_name);
        let mut suffix = 1u32;
        while backup_path.exists() {
            backup_path = path.with_file_name(format!("{backup_name}-{suffix}"));
            suffix += 1;
        }
        fs::copy(path, &backup_path).with_context(|| {
            format!(
                "failed creating ModsConfig backup at {}",
                backup_path.display()
            )
        })?;
        Ok(backup_path)
    }

    pub fn save_with_backup(&self, path: &Path) -> Result<Option<PathBuf>> {
        let backup = if path.exists() {
            Some(Self::backup_file(path)?)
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
        crate::atomic_fs::atomic_write(path, xml.as_bytes(), true)
            .with_context(|| format!("failed writing ModsConfig at {}", path.display()))?;
        Ok(())
    }

    pub fn contains(&self, package_id: &str) -> bool {
        let lower = package_id.to_ascii_lowercase();
        self.active_mods.iter().any(|m| m == &lower)
    }

    pub fn remove_package(&mut self, package_id: &str) -> Result<bool> {
        let lower = package_id.trim().to_ascii_lowercase();
        if is_protected_package_id(&lower) {
            bail!("cannot remove protected Core/DLC package '{lower}'");
        }
        let before = self.active_mods.len();
        self.active_mods.retain(|m| m != &lower);
        Ok(self.active_mods.len() < before)
    }

    /// Inserts a packageId respecting `loadAfter` and `loadBefore` anchors when present.
    /// Returns true if inserted, false if already active.
    pub fn insert_with_anchors(&mut self, hints: &ModOrderHints) -> bool {
        let pkg = hints.package_id.trim().to_ascii_lowercase();
        if pkg.is_empty() || self.contains(&pkg) {
            return false;
        }

        let index_map: HashMap<&str, usize> = self
            .active_mods
            .iter()
            .enumerate()
            .map(|(idx, id)| (id.as_str(), idx))
            .collect();

        // Highest index of any present `loadAfter` anchor
        let min_index: Option<usize> = hints
            .load_after
            .iter()
            .filter_map(|a| index_map.get(a.to_ascii_lowercase().as_str()).copied())
            .max()
            .map(|idx| idx + 1);

        // Lowest index of any present `loadBefore` anchor
        let max_index: Option<usize> = hints
            .load_before
            .iter()
            .filter_map(|b| index_map.get(b.to_ascii_lowercase().as_str()).copied())
            .min();

        let insert_at = match (min_index, max_index) {
            (Some(after_idx), Some(before_idx)) if after_idx <= before_idx => after_idx,
            (Some(after_idx), _) => after_idx,
            (None, Some(before_idx)) => before_idx,
            (None, None) => self.active_mods.len(),
        };

        let clamped = insert_at.min(self.active_mods.len());
        self.active_mods.insert(clamped, pkg);
        true
    }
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
    fn anchor_insertion_respects_load_after_and_before() {
        let mut cfg = ModsConfig::parse_xml(SAMPLE_XML).unwrap();

        assert!(cfg.insert_with_anchors(&ModOrderHints {
            package_id: "Example.AfterCore".into(),
            load_after: vec!["ludeon.rimworld".into(), "brrainz.harmony".into()],
            load_before: vec![],
        }));
        let pos_core = cfg
            .active_mods
            .iter()
            .position(|x| x == "ludeon.rimworld")
            .unwrap();
        let pos_new = cfg
            .active_mods
            .iter()
            .position(|x| x == "example.aftercore")
            .unwrap();
        assert_eq!(pos_new, pos_core + 1);

        // Load before performanceoptimizer
        assert!(cfg.insert_with_anchors(&ModOrderHints {
            package_id: "example.beforeperf".into(),
            load_after: vec![],
            load_before: vec!["taranchuk.performanceoptimizer".into()],
        }));
        let pos_bp = cfg
            .active_mods
            .iter()
            .position(|x| x == "example.beforeperf")
            .unwrap();
        let pos_perf = cfg
            .active_mods
            .iter()
            .position(|x| x == "taranchuk.performanceoptimizer")
            .unwrap();
        assert_eq!(pos_bp + 1, pos_perf);

        // No anchors -> appends at end
        assert!(cfg.insert_with_anchors(&ModOrderHints {
            package_id: "example.tail".into(),
            load_after: vec!["nonexistent.mod".into()],
            load_before: vec![],
        }));
        assert_eq!(cfg.active_mods.last().unwrap(), "example.tail");
    }

    #[test]
    fn protects_core_and_creates_backup_on_save() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("ModsConfig.xml");
        fs::write(&path, SAMPLE_XML).unwrap();

        let mut cfg = ModsConfig::load(&path).unwrap();
        assert!(cfg.remove_package("ludeon.rimworld").is_err());
        assert!(cfg.remove_package("ludeon.rimworld.biotech").is_err());
        assert!(cfg.remove_package("vanillaexpanded.backgrounds").unwrap());

        let backup = cfg.save_with_backup(&path).unwrap().unwrap();
        assert!(backup.exists());

        let reloaded = ModsConfig::load(&path).unwrap();
        assert!(!reloaded.contains("vanillaexpanded.backgrounds"));
        assert!(reloaded.contains("ludeon.rimworld"));
    }
}
