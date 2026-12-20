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
use crate::config::{AppDirs, ResolvedPaths};
use crate::progress::{self, BATCH, BatchEstimate, Progress, STEAM_OPEN, Tracker, UPDATE_CHECK, UPDATE_FINISH};
use crate::state_store::WorkshopItemMeta;
use crate::steam_ugc::SteamUgcSession;
use crate::steam_web::SteamWebClient;
use crate::vdf::Vdf;
use anyhow::{Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long one item may sit without download progress before it is given up.
const PER_ITEM_TIMEOUT: Duration = Duration::from_secs(120);
/// Reuse `MetadataCache` entries fetched within this window (e.g. from Refresh)
/// instead of re-querying Steam Web API for the same items seconds later.
const FRESH_CACHE_AGE_SECS: i64 = 300;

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
/// `skip_current` holds `(wid -> web_time_updated)` pairs that Steam already
/// confirmed had nothing to download in this session (only skipped when Steam's
/// own `.acf` records do not flag the item as outdated).
pub fn find_outdated(
    installed: &HashMap<u64, InstalledItem>,
    web_versions: &HashMap<u64, WebVersion>,
    skip_current: &HashMap<u64, i64>,
) -> Vec<u64> {
    let mut out: Vec<u64> = installed
        .iter()
        .filter(|(wid, item)| {
            let web = web_versions.get(wid);
            if !item.is_outdated(web) {
                return false;
            }
            if !item.steam_knows_outdated()
                && let (Some(seen_ts), Some(w)) = (skip_current.get(wid), web)
                && w.time_updated <= *seen_ts
            {
                return false;
            }
            true
        })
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
    /// Web API `time_updated` for every checked item (used to remember items
    /// Steam confirmed are already current).
    pub web_times: HashMap<u64, i64>,
    /// Why the Web API could not be asked; Steam's own records were used alone.
    pub web_error: Option<String>,
}

/// Compares every installed Workshop item against Steam's records and the Web API,
/// reusing any fresh `cached` entries (fetched within [`FRESH_CACHE_AGE_SECS`]).
pub fn check_outdated(
    paths: &ResolvedPaths,
    client: Option<&SteamWebClient>,
    cached: Option<&HashMap<u64, Arc<WorkshopItemMeta>>>,
) -> Result<OutdatedCheck> {
    check_outdated_filtered(paths, client, cached, &HashMap::new())
}

/// Like [`check_outdated`], skipping items in `skip_current` that Steam already
/// confirmed had nothing newer for that Web API timestamp.
pub fn check_outdated_filtered(
    paths: &ResolvedPaths,
    client: Option<&SteamWebClient>,
    cached: Option<&HashMap<u64, Arc<WorkshopItemMeta>>>,
    skip_current: &HashMap<u64, i64>,
) -> Result<OutdatedCheck> {
    let acf = appworkshop_path(paths);
    let text = fs::read_to_string(&acf)
        .with_context(|| format!("could not read {}", acf.display()))?;
    let mut installed = parse_installed_items(&text);
    // Only items whose folder is really there; the manifest can lag behind deletes.
    installed.retain(|wid, _| paths.workshop_content_dir.join(wid.to_string()).is_dir());

    let mut web_versions: HashMap<u64, WebVersion> = HashMap::new();
    let mut web_times: HashMap<u64, i64> = HashMap::new();
    let mut titles: HashMap<u64, String> = HashMap::new();
    let mut ids_to_fetch: Vec<u64> = Vec::new();
    let fresh_cutoff = Utc::now() - ChronoDuration::seconds(FRESH_CACHE_AGE_SECS);

    for &wid in installed.keys() {
        if let Some(meta) = cached.and_then(|c| c.get(&wid))
            && meta.fetched_at >= fresh_cutoff
            && meta.content_manifest.is_some()
        {
            if meta.time_updated > 0 {
                web_times.insert(wid, meta.time_updated);
            }
            web_versions.insert(
                wid,
                WebVersion {
                    time_updated: meta.time_updated,
                    manifest: meta.content_manifest.clone(),
                },
            );
            titles.insert(wid, meta.title.clone());
        } else {
            ids_to_fetch.push(wid);
        }
    }

    let mut web_error = None;
    if !ids_to_fetch.is_empty() {
        let fetched = match client {
            Some(c) => c.fetch_file_details(&ids_to_fetch),
            None => SteamWebClient::new().and_then(|c| c.fetch_file_details(&ids_to_fetch)),
        };
        match fetched {
            Ok((live, _dead)) => {
                for (wid, meta) in live {
                    if meta.time_updated > 0 {
                        web_times.insert(wid, meta.time_updated);
                    }
                    web_versions.insert(
                        wid,
                        WebVersion {
                            time_updated: meta.time_updated,
                            manifest: meta.content_manifest,
                        },
                    );
                    titles.insert(wid, meta.title);
                }
            }
            Err(e) => web_error = Some(format!("{e:#}")),
        }
    }

    let outdated = find_outdated(&installed, &web_versions, skip_current)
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
        web_times,
        web_error,
    })
}

#[derive(Debug, Clone, Default)]
pub struct UpdateOutcome {
    /// Items Steam downloaded a newer version of.
    pub updated: Vec<(u64, String)>,
    /// Items the Web API called newer but Steam had nothing to download for,
    /// paired with the Web API `time_updated` seen when confirmed current.
    pub already_current: Vec<(u64, i64)>,
    pub failed: Vec<(u64, String, String)>,
    /// True only when the Web API check completed without errors (used to gate
    /// caching a clean check so outages never suppress Launch updates).
    pub web_ok: bool,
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
    dirs: &AppDirs,
    client: Option<&SteamWebClient>,
    cached: Option<&HashMap<u64, Arc<WorkshopItemMeta>>>,
    skip_current: &HashMap<u64, i64>,
    first_label: &str,
    emit: impl FnMut(Progress) + Send + 'static,
) -> Result<UpdateOutcome> {
    let timings = progress::timings(dirs);
    let mut tracker = Tracker::new(&timings, &[UPDATE_CHECK, STEAM_OPEN, BATCH, UPDATE_FINISH], emit);
    tracker.set_secs(BATCH, timings.get(progress::ITEM_DOWNLOAD) * 3.0);
    tracker.enter(UPDATE_CHECK, first_label);
    let check = check_outdated_filtered(paths, client, cached, skip_current)?;
    if let Some(err) = &check.web_error {
        tracing::warn!("Workshop Web API unavailable, using Steam's records only: {err}");
    }
    let mut outcome = UpdateOutcome {
        web_ok: check.web_error.is_none(),
        ..UpdateOutcome::default()
    };
    if check.outdated.is_empty() {
        tracker.close();
        if outcome.web_ok {
            progress::learn(dirs, &tracker.measured());
        }
        return Ok(outcome);
    }

    let n = check.outdated.len();
    let wids: Vec<u64> = check.outdated.iter().map(|(w, _)| *w).collect();
    let sizes = cached.map(|c| crate::sync::known_sizes(c, wids.iter().copied())).unwrap_or_default();
    let estimate = BatchEstimate::from_timings(&timings, sizes);
    tracker.set_secs(BATCH, estimate.batch_secs(0, &[], &wids));
    tracker.enter(
        STEAM_OPEN,
        format!("Connecting to Steam to update {n} {}…", if n == 1 { "mod" } else { "mods" }),
    );
    let session = SteamUgcSession::open(&paths.steam_api_so_path)?;
    let titles: HashMap<u64, String> = check.outdated.iter().cloned().collect();
    tracker.enter_keep_label(BATCH);
    let stats = session.update_batch(
        &check.outdated,
        PER_ITEM_TIMEOUT,
        estimate.clone(),
        |step, label| tracker.step(step, label),
        |wid, result| {
            let title = titles.get(&wid).cloned().unwrap_or_else(|| wid.to_string());
            match result {
                Ok(true) => outcome.updated.push((wid, title)),
                Ok(false) => {
                    let ts = check.web_times.get(&wid).copied().unwrap_or(0);
                    outcome.already_current.push((wid, ts));
                }
                Err(e) => outcome.failed.push((wid, title, format!("{e:#}"))),
            }
        },
    );
    tracker.enter_keep_label(UPDATE_FINISH);
    // Ends the helper, so Steam stops counting RimWorld as running.
    drop(session);
    tracker.complete("Done!");
    if outcome.failed.is_empty() && outcome.web_ok {
        let mut samples = tracker.measured();
        samples.extend(stats.measured(&estimate));
        progress::learn(dirs, &samples);
    }
    Ok(outcome)
}

/// Modification time of `appworkshop_294100.acf`, used to detect whether Steam
/// touched installed Workshop items since the last clean update check.
pub fn appworkshop_mtime(paths: &ResolvedPaths) -> Option<std::time::SystemTime> {
    fs::metadata(appworkshop_path(paths)).ok()?.modified().ok()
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
        let empty = HashMap::new();
        // 100: Steam's own records; 300: only the Web API knows (no manifest -> time_updated fallback).
        let web = HashMap::from([
            (200, WebVersion { time_updated: 2000, manifest: Some("m200".into()) }),
            (300, WebVersion { time_updated: 3500, manifest: None }),
        ]);
        assert_eq!(find_outdated(&items, &web, &empty), vec![100, 300]);
        // Without the Web API, Steam's records still catch 100.
        assert_eq!(find_outdated(&items, &HashMap::new(), &empty), vec![100]);
        // An older web timestamp never downgrades.
        assert!(!items[&200].is_outdated(Some(&WebVersion { time_updated: 1500, manifest: None })));
        // Description/tag-only edit: newer time_updated but IDENTICAL manifest -> NOT outdated!
        assert!(!items[&200].is_outdated(Some(&WebVersion {
            time_updated: 9999,
            manifest: Some("m200".into()),
        })));
        // Manifest changed -> outdated even if time_updated didn't move.
        assert!(items[&200].is_outdated(Some(&WebVersion {
            time_updated: 2000,
            manifest: Some("m200-new".into()),
        })));
        // Session skip_current suppresses legacy false positives once confirmed current.
        let skip = HashMap::from([(300, 3500)]);
        assert_eq!(find_outdated(&items, &web, &skip), vec![100]);
        // A newer upload (timestamp > skipped) re-triggers the check.
        let web_newer = HashMap::from([
            (300, WebVersion { time_updated: 3600, manifest: None }),
        ]);
        assert_eq!(find_outdated(&items, &web_newer, &skip), vec![100, 300]);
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

    #[test]
    fn check_outdated_reuses_fresh_cached_manifests_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let workshop = tmp.path().join("workshop");
        let content = workshop.join("content").join("294100");
        fs::create_dir_all(content.join("200")).unwrap();
        fs::create_dir_all(content.join("300")).unwrap();
        let acf = r#"
"AppWorkshop"
{
    "WorkshopItemsInstalled"
    {
        "200" { "timeupdated" "2000" "manifest" "m200" }
        "300" { "timeupdated" "3000" "manifest" "m300" }
    }
}
"#;
        fs::write(workshop.join(format!("appworkshop_{RIMWORLD_APP_ID}.acf")), acf).unwrap();

        let paths = ResolvedPaths {
            rimworld_dir: tmp.path().to_path_buf(),
            rimworld_data_dir: tmp.path().join("Data"),
            workshop_content_dir: content,
            local_mods_dir: tmp.path().join("Mods"),
            mods_config_path: tmp.path().join("ModsConfig.xml"),
            saves_dir: tmp.path().join("Saves"),
            steam_api_so_path: tmp.path().join("libsteam_api.so"),
            steam_bin: "steam".into(),
        };
        let now = Utc::now();
        let make_meta = |wid: u64, manifest: &str, ts: i64| {
            Arc::new(WorkshopItemMeta {
                workshop_id: wid,
                title: format!("Mod {wid}"),
                description: String::new(),
                preview_url: None,
                file_size: 1,
                time_updated: ts,
                time_created: 1,
                subscriptions: 1,
                tags: vec![],
                creator_steam_id: None,
                creator_name: None,
                content_manifest: Some(manifest.into()),
                fetched_at: now,
            })
        };
        let cached = HashMap::from([
            (200, make_meta(200, "m200", 9999)),     // same manifest -> current
            (300, make_meta(300, "m300-new", 3000)), // new manifest -> outdated
        ]);

        // Both installed mods are freshly cached, so zero HTTP requests are made.
        let check = check_outdated_filtered(&paths, None, Some(&cached), &HashMap::new()).unwrap();
        assert_eq!(check.checked, 2);
        assert_eq!(check.web_error, None);
        assert_eq!(check.outdated, vec![(300, "Mod 300".into())]);
    }
}
