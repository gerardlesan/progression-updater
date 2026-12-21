//! `ModsConfig.xml` parsing, atomic saving, rotating backups, and load-order
//! constraint planning (`order`).

use crate::app_meta::is_protected_package_id;
use crate::model::ids::{PackageId, PackageSet};
use anyhow::{Context, Result, bail};
use chrono::Local;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs;
use std::path::{Path, PathBuf};

mod order;
#[cfg(test)]
mod tests;

pub use order::{
    ConflictKind, InsertionPlan, LoadOrderConflict, LoadOrderContext, ModOrderHints,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModsConfig {
    pub version: String,
    pub active_mods: Vec<PackageId>,
    pub known_expansions: Vec<String>,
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
                    b"activeMods" | b"knownExpansions" => section = Section::None,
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

        // Deduplicate active_mods canonically (including `_steam` twins), preserving first occurrence.
        let mut seen = PackageSet::new();
        active_mods.retain(|id| {
            if seen.contains(id) {
                false
            } else {
                seen.insert(id.clone());
                true
            }
        });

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
            out.push_str(&xml_escape(id.as_str()));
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

    /// True if `package_id` or its `_steam` twin is active in `ModsConfig.xml`.
    pub fn contains(&self, package_id: &str) -> bool {
        let Some(needle) = PackageId::try_new(package_id) else {
            return false;
        };
        self.active_mods
            .iter()
            .any(|m| m.matches_steam_variant(&needle))
    }

    /// Removes `package_id` (matching `_steam` twins) unless it is a protected Core/DLC ID.
    pub fn remove_package(&mut self, package_id: &str) -> Result<bool> {
        let lower = PackageId::new(package_id);
        if is_protected_package_id(&lower) {
            bail!("cannot remove protected Core/DLC package '{lower}'");
        }
        let before = self.active_mods.len();
        self.active_mods
            .retain(|m| !m.matches_steam_variant(&lower));
        Ok(self.active_mods.len() < before)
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
