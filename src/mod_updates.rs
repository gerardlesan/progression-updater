//! Keeps the RimWorld that Steam starts current: every installed Workshop mod at
//! its newest version, and the game itself on Steam's stable (`public`) branch.
//!
//! Steam only refreshes Workshop items lazily, and with ~1,500 subscriptions it
//! routinely leaves some stale for months. Outdated items are found two ways:
//! Steam's own bookkeeping (`latest_*` newer than what is installed in
//! `appworkshop_294100.acf`) and the Web API's `time_updated` being newer than
//! the installed copy. Each one is then pulled with `ISteamUGC::DownloadItem`
//! through the Steamworks helper (see `steam_ugc`).
//!
//! The game build is Steam's job: launching through `steam://rungameid` makes
//! Steam install a pending RimWorld update first. What this module adds is
//! reading `appmanifest_294100.acf` to say when that will happen, and whether
//! the selected branch is a beta rather than stable.

use crate::app_meta::RIMWORLD_APP_ID;
use crate::config::ResolvedPaths;
use crate::steam_ugc::SteamUgcSession;
use crate::steam_web::SteamWebClient;
use crate::vdf::Vdf;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one item may sit without download progress before it is given up.
const PER_ITEM_TIMEOUT: Duration = Duration::from_secs(120);

// ─── Workshop items ───

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledItem {
    /// `timeupdated` of the copy on disk.
    pub time_updated: i64,
    pub manifest: String,
    /// What Steam last heard is the newest version (`WorkshopItemDetails`).
    pub latest_time_updated: i64,
    pub latest_manifest: String,
}

impl InstalledItem {
    /// Steam's own records, or the Web API's newer `time_updated`, say a newer
    /// version exists than the one on disk.
    pub fn is_outdated(&self, web_time_updated: Option<i64>) -> bool {
        let steam_knows = self.latest_time_updated > self.time_updated
            || (!self.latest_manifest.is_empty()
                && !self.manifest.is_empty()
                && self.latest_manifest != self.manifest);
        let web_knows = web_time_updated.is_some_and(|web| web > self.time_updated);
        steam_knows || web_knows
    }
}

pub fn appworkshop_path(paths: &ResolvedPaths) -> PathBuf {
    paths
        .workshop_content_dir
        .parent()
        .and_then(Path::parent)
        .map(|w| w.join(format!("appworkshop_{RIMWORLD_APP_ID}.acf")))
        .unwrap_or_default()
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

/// Outdated items, oldest Workshop ID first so runs are reproducible.
pub fn find_outdated(
    installed: &HashMap<u64, InstalledItem>,
    web_time_updated: &HashMap<u64, i64>,
) -> Vec<u64> {
    let mut out: Vec<u64> = installed
        .iter()
        .filter(|(wid, item)| item.is_outdated(web_time_updated.get(wid).copied()))
        .map(|(wid, _)| *wid)
        .collect();
    out.sort_unstable();
    out
}

#[derive(Debug, Clone, Default)]
pub struct OutdatedCheck {
    /// Installed Workshop items looked at.
    pub checked: usize,
    pub outdated: Vec<(u64, String)>,
    /// Why the Web API could not be asked; Steam's own records were used alone.
    pub web_error: Option<String>,
}

/// Compares every installed Workshop item against Steam's records and the Web API.
pub fn check_outdated(paths: &ResolvedPaths, client: Option<&SteamWebClient>) -> Result<OutdatedCheck> {
    let acf = appworkshop_path(paths);
    let text = fs::read_to_string(&acf)
        .with_context(|| format!("could not read {}", acf.display()))?;
    let mut installed = parse_installed_items(&text);
    // Only items whose folder is really there; the manifest can lag behind deletes.
    installed.retain(|wid, _| paths.workshop_content_dir.join(wid.to_string()).is_dir());

    let ids: Vec<u64> = installed.keys().copied().collect();
    let mut web_times: HashMap<u64, i64> = HashMap::new();
    let mut titles: HashMap<u64, String> = HashMap::new();
    let mut web_error = None;
    let fetched = match client {
        Some(c) => c.fetch_file_details(&ids),
        None => SteamWebClient::new().and_then(|c| c.fetch_file_details(&ids)),
    };
    match fetched {
        Ok((live, _dead)) => {
            for (wid, meta) in live {
                if meta.time_updated > 0 {
                    web_times.insert(wid, meta.time_updated);
                }
                titles.insert(wid, meta.title);
            }
        }
        Err(e) => web_error = Some(format!("{e:#}")),
    }

    let outdated = find_outdated(&installed, &web_times)
        .into_iter()
        .map(|wid| {
            let title = titles
                .remove(&wid)
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    let dir = paths.workshop_content_dir.join(wid.to_string());
                    crate::local_mods::parse_mod_folder(&dir, crate::local_mods::ModSource::Workshop, Some(wid))
                        .map(|info| info.name)
                })
                .unwrap_or_else(|| wid.to_string());
            (wid, title)
        })
        .collect();
    Ok(OutdatedCheck {
        checked: installed.len(),
        outdated,
        web_error,
    })
}

#[derive(Debug, Clone, Default)]
pub struct UpdateOutcome {
    /// Items Steam downloaded a newer version of.
    pub updated: Vec<(u64, String)>,
    /// Items the Web API called newer but Steam had nothing to download for.
    pub already_current: usize,
    pub failed: Vec<(u64, String, String)>,
}

impl UpdateOutcome {
    /// One line for a toast or log, or `None` when there is nothing to say.
    pub fn summary(&self) -> Option<String> {
        let noun = |n: usize| if n == 1 { "mod" } else { "mods" };
        let updated = self.updated.len();
        let failed = self.failed.len();
        match (updated, failed) {
            (0, 0) => None,
            (u, 0) => Some(format!("Updated {u} {} to the newest version", noun(u))),
            (0, f) => Some(format!("{f} {} could not be updated: {}", noun(f), self.failed[0].2)),
            (u, f) => Some(format!("Updated {u} {}, {f} could not be updated", noun(u))),
        }
    }
}

/// Finds outdated Workshop mods and has Steam download their newest versions.
/// Steam must be running and RimWorld must not be loading mods yet.
pub fn update_mods(
    paths: &ResolvedPaths,
    client: Option<&SteamWebClient>,
    mut on_progress: impl FnMut(f32, String),
) -> Result<UpdateOutcome> {
    on_progress(0.03, "Checking Workshop mods for updates…".into());
    let check = check_outdated(paths, client)?;
    if let Some(err) = &check.web_error {
        tracing::warn!("Workshop Web API unavailable, using Steam's records only: {err}");
    }
    let mut outcome = UpdateOutcome::default();
    if check.outdated.is_empty() {
        return Ok(outcome);
    }

    let n = check.outdated.len();
    on_progress(0.08, format!("Connecting to Steam to update {n} {}…", if n == 1 { "mod" } else { "mods" }));
    let session = SteamUgcSession::open(&paths.steam_api_so_path)?;
    let titles: HashMap<u64, String> = check.outdated.iter().cloned().collect();
    session.update_batch(
        &check.outdated,
        PER_ITEM_TIMEOUT,
        |frac, label| on_progress(0.08 + 0.9 * frac, label),
        |wid, result| {
            let title = titles.get(&wid).cloned().unwrap_or_else(|| wid.to_string());
            match result {
                Ok(true) => outcome.updated.push((wid, title)),
                Ok(false) => outcome.already_current += 1,
                Err(e) => outcome.failed.push((wid, title, format!("{e:#}"))),
            }
        },
    );
    // Ends the helper, so Steam stops counting RimWorld as running.
    drop(session);
    Ok(outcome)
}

// ─── The game build ───

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameBuild {
    pub build_id: u64,
    /// The branch chosen in Steam (`public` is stable).
    pub branch: String,
    /// Steam has a newer build (or another branch) to install before launch.
    pub update_pending: bool,
}

impl GameBuild {
    pub fn on_stable(&self) -> bool {
        self.branch.eq_ignore_ascii_case("public")
    }

    /// What to tell the user before a launch, if anything.
    pub fn launch_note(&self) -> Option<String> {
        if !self.on_stable() {
            Some(format!(
                "RimWorld is on the `{}` beta, not stable: choose None in Steam → RimWorld → Properties → Betas",
                self.branch
            ))
        } else if self.update_pending {
            Some("Steam installs the newest RimWorld build before the game starts".into())
        } else {
            None
        }
    }
}

pub fn appmanifest_path(paths: &ResolvedPaths) -> PathBuf {
    // <library>/steamapps/common/RimWorld → <library>/steamapps
    paths
        .rimworld_dir
        .parent()
        .and_then(Path::parent)
        .map(|steamapps| steamapps.join(format!("appmanifest_{RIMWORLD_APP_ID}.acf")))
        .unwrap_or_default()
}

// Steam `EAppState` bits that mean an update is due or under way.
const STATE_UPDATE_REQUIRED: i64 = 2;
const STATE_UPDATE_RUNNING: i64 = 256;
const STATE_UPDATE_PAUSED: i64 = 512;
const STATE_UPDATE_STARTED: i64 = 1024;

pub fn parse_game_build(text: &str) -> Option<GameBuild> {
    let root = Vdf::parse(text);
    let app = root.get("AppState")?;
    let branch_of = |section: &str| {
        app.path(&[section, "BetaKey"])
            .and_then(|v| match v {
                Vdf::Value(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                _ => None,
            })
            .unwrap_or_else(|| "public".into())
    };
    let selected = branch_of("UserConfig");
    let mounted = branch_of("MountedConfig");
    let build_id = app.int("buildid").unwrap_or(0).max(0) as u64;
    let target = app.int("TargetBuildID").unwrap_or(0).max(0) as u64;
    let flags = app.int("StateFlags").unwrap_or(0);
    let update_flags =
        STATE_UPDATE_REQUIRED | STATE_UPDATE_RUNNING | STATE_UPDATE_PAUSED | STATE_UPDATE_STARTED;
    let update_pending = flags & update_flags != 0
        || (target != 0 && target != build_id)
        || !selected.eq_ignore_ascii_case(&mounted);
    Some(GameBuild {
        build_id,
        branch: selected,
        update_pending,
    })
}

pub fn read_game_build(paths: &ResolvedPaths) -> Option<GameBuild> {
    parse_game_build(&fs::read_to_string(appmanifest_path(paths)).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKSHOP_ACF: &str = r#"
"AppWorkshop"
{
	"appid"		"294100"
	"NeedsUpdate"		"1"
	"WorkshopItemsInstalled"
	{
		"100"
		{
			"size"		"10"
			"timeupdated"		"1000"
			"manifest"		"m-old"
		}
		"200"
		{
			"timeupdated"		"2000"
			"manifest"		"m200"
		}
		"300"
		{
			"timeupdated"		"3000"
			"manifest"		"m300"
		}
	}
	"WorkshopItemDetails"
	{
		"100"
		{
			"manifest"		"m-old"
			"timeupdated"		"1000"
			"latest_timeupdated"		"1500"
			"latest_manifest"		"m-new"
		}
		"200"
		{
			"manifest"		"m200"
			"timeupdated"		"2000"
			"latest_timeupdated"		"2000"
			"latest_manifest"		"m200"
		}
		"999"
		{
			"latest_timeupdated"		"9"
		}
	}
}
"#;

    #[test]
    fn reads_installed_and_latest_versions() {
        let items = parse_installed_items(WORKSHOP_ACF);
        assert_eq!(items.len(), 3, "details for uninstalled items are ignored");
        assert_eq!(items[&100].time_updated, 1000);
        assert_eq!(items[&100].latest_manifest, "m-new");
        assert_eq!(items[&300].latest_time_updated, 0);
    }

    #[test]
    fn outdated_when_steam_or_web_knows_a_newer_version() {
        let items = parse_installed_items(WORKSHOP_ACF);
        // 100: Steam's own records; 300: only the Web API knows.
        let web = HashMap::from([(200, 2000), (300, 3500)]);
        assert_eq!(find_outdated(&items, &web), vec![100, 300]);
        // Without the Web API, Steam's records still catch 100.
        assert_eq!(find_outdated(&items, &HashMap::new()), vec![100]);
        // An older web timestamp never downgrades.
        assert!(!items[&200].is_outdated(Some(1500)));
    }

    #[test]
    fn reads_game_branch_and_pending_updates() {
        let stable = r#""AppState" { "buildid" "27117547" "StateFlags" "4" "TargetBuildID" "0"
            "UserConfig" { "BetaKey" "public" } "MountedConfig" { "BetaKey" "public" } }"#;
        let b = parse_game_build(stable).unwrap();
        assert!(b.on_stable());
        assert!(!b.update_pending);
        assert_eq!(b.launch_note(), None);

        let no_key = r#""AppState" { "buildid" "5" "StateFlags" "6" "UserConfig" { "language" "english" } }"#;
        let b = parse_game_build(no_key).unwrap();
        assert!(b.on_stable(), "no BetaKey means the default branch");
        assert!(b.update_pending, "StateFlags 2 = update required");

        let beta = r#""AppState" { "buildid" "5" "StateFlags" "4"
            "UserConfig" { "BetaKey" "unstable" } "MountedConfig" { "BetaKey" "unstable" } }"#;
        let b = parse_game_build(beta).unwrap();
        assert!(!b.on_stable());
        assert!(b.launch_note().unwrap().contains("unstable"));

        let switching = r#""AppState" { "buildid" "5" "StateFlags" "4"
            "UserConfig" { "BetaKey" "public" } "MountedConfig" { "BetaKey" "unstable" } }"#;
        assert!(parse_game_build(switching).unwrap().update_pending);
    }

    #[test]
    fn summarizes_outcomes() {
        let mut o = UpdateOutcome::default();
        assert_eq!(o.summary(), None);
        o.updated.push((1, "A".into()));
        assert_eq!(o.summary().unwrap(), "Updated 1 mod to the newest version");
        o.failed.push((2, "B".into(), "timed out".into()));
        assert_eq!(o.summary().unwrap(), "Updated 1 mod, 1 could not be updated");
    }
}
