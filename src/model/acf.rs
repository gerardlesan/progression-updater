//! Parsed `appworkshop_<appid>.acf` records shared by RimWorld local indexing and Steam update checks.

use crate::util::vdf::Vdf;
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledItem {
    /// Installed size in bytes from `WorkshopItemsInstalled.size`.
    pub size: u64,
    /// `timeupdated` of the copy on disk.
    pub time_updated: i64,
    pub manifest: String,
    /// What Steam last heard is the newest version (`WorkshopItemDetails`).
    pub latest_time_updated: i64,
    pub latest_manifest: String,
}

/// Latest Workshop version reported by the Steam Web API.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebVersion {
    pub time_updated: i64,
    /// `hcontent_file` depot manifest GID when returned by Steam.
    pub manifest: Option<String>,
}

impl InstalledItem {
    /// Steam's own records, or the Web API's newer manifest / `time_updated`,
    /// say a newer version exists than the one on disk.
    ///
    /// When both the installed manifest (`appworkshop_*.acf`) and the Web API's
    /// `hcontent_file` manifest are known, comparing manifests directly ignores
    /// description/tag-only Workshop edits that bump `time_updated` without
    /// uploading new files.
    pub fn is_outdated(&self, web: Option<&WebVersion>) -> bool {
        let steam_knows = self.steam_knows_outdated();
        let web_knows = web.is_some_and(|w| match (self.manifest.as_str(), w.manifest.as_deref()) {
            (inst, Some(remote)) if !inst.is_empty() && !remote.is_empty() && remote != "0" => {
                remote != inst
            }
            _ => w.time_updated > self.time_updated,
        });
        steam_knows || web_knows
    }

    pub fn steam_knows_outdated(&self) -> bool {
        self.latest_time_updated > self.time_updated
            || (!self.latest_manifest.is_empty()
                && !self.manifest.is_empty()
                && self.latest_manifest != self.manifest)
    }
}

/// Installed Workshop items from `appworkshop_<appid>.acf`.
pub fn parse_installed_items(text: &str) -> HashMap<u64, InstalledItem> {
    let root = Vdf::parse(text);
    let Some(app) = root.get("AppWorkshop") else {
        return HashMap::new();
    };
    let mut items: HashMap<u64, InstalledItem> = HashMap::new();
    if let Some(installed) = app.get("WorkshopItemsInstalled") {
        for (key, node) in installed.entries() {
            let Ok(wid) = key.parse::<u64>() else { continue };
            let item = items.entry(wid).or_default();
            item.size = node.u64("size").unwrap_or(0);
            item.time_updated = node.int("timeupdated").unwrap_or(0);
            item.manifest = node.str("manifest").unwrap_or_default().to_string();
        }
    }
    if let Some(details) = app.get("WorkshopItemDetails") {
        for (key, node) in details.entries() {
            let Ok(wid) = key.parse::<u64>() else { continue };
            // Details for items no longer installed are not ours to update.
            let Some(item) = items.get_mut(&wid) else { continue };
            item.latest_time_updated = node.int("latest_timeupdated").unwrap_or(0);
            item.latest_manifest = node.str("latest_manifest").unwrap_or_default().to_string();
        }
    }
    items
}
