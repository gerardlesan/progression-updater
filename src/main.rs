// A GUI app on Windows: no console window behind it.
#![cfg_attr(windows, windows_subsystem = "windows")]

use progressionupdt::app_meta::{self, APP_NAME};
use progressionupdt::{core, platform, rimworld, safety, steam, ui};
use gpui_kit::*;
use ui::ProgressionApp;
use ui::theme::{MetalAssets, apply_theme};

fn run_readonly_check() -> anyhow::Result<()> {
    let dirs = platform::paths::AppDirs::discover()?;
    let cfg = platform::paths::Config::load(&dirs)?;
    let paths = cfg.resolve_paths();
    let hidden = core::state_store::HiddenStore::load(&dirs).unwrap_or_default();
    let mods_cfg = rimworld::mods_config::ModsConfig::load(&paths.mods_config_path)?;
    let target_ver = mods_cfg.major_minor();
    let local_index = rimworld::local_mods::LocalModIndex::scan_for_version(&paths, target_ver.as_deref());
    let guard = platform::process::RuntimeGuardStatus::probe();

    let client = steam::web::SteamWebClient::new()?;
    let raw_upstream = client.fetch_collections_recursive(&cfg.collection_ids)?;
    let raw_upstream_ids: std::collections::HashSet<u64> = raw_upstream.iter().copied().collect();
    let (live_map, dead_set) = client.fetch_file_details(&raw_upstream)?;
    let live_arc_map: std::collections::HashMap<u64, std::sync::Arc<core::state_store::WorkshopItemMeta>> =
        live_map
            .into_iter()
            .map(|(wid, m)| (wid, std::sync::Arc::new(m)))
            .collect();
    let upstream_live_ids: std::collections::HashSet<u64> = live_arc_map.keys().copied().collect();
    let unlisted_installed = dead_set
        .iter()
        .filter(|wid| local_index.by_workshop_id.contains_key(wid))
        .count();
    let dead_unreachable = dead_set.len().saturating_sub(unlisted_installed);

    let snap = core::diff::compute_snapshot(
        &upstream_live_ids,
        &raw_upstream_ids,
        dead_unreachable,
        &mods_cfg,
        &local_index,
        &hidden,
        &live_arc_map,
    );
    let candidates =
        core::diff::collect_removal_candidates(&snap, &mods_cfg, &local_index, &live_arc_map);
    let save_sel = safety::SaveSelection::from_config_value(cfg.safety_save.as_deref());
    let (safety_batch, _) = safety::analyze_removals(
        &candidates,
        &mods_cfg,
        &local_index,
        &paths.saves_dir,
        &save_sel,
        None,
    );
    print_readonly_report(
        &cfg,
        &paths,
        &guard,
        unlisted_installed,
        &snap,
        &safety_batch,
    );
    print_workshop_updates(&paths, &client, &live_arc_map);
    Ok(())
}

fn print_readonly_report(
    cfg: &platform::paths::Config,
    paths: &platform::paths::ResolvedPaths,
    guard: &platform::process::RuntimeGuardStatus,
    unlisted_installed: usize,
    snap: &core::diff::DiffSnapshot,
    safety_batch: &safety::SafetyBatchResult,
) {
    let missing_active = snap
        .active
        .iter()
        .filter(|a| a.source == rimworld::local_mods::ModSource::Missing)
        .count();

    println!("{} v{} — Read-Only Check", app_meta::APP_NAME, app_meta::APP_VERSION);
    println!("ModsConfig.xml: {}", paths.mods_config_path.display());
    println!(
        "Guards: steam={} rimworld={} rimsort={}",
        guard.steam_running, guard.rimworld_running, guard.rimsort_running
    );
    println!(
        "Upstream collections ({}): {} total ({} public, {} unlisted on disk, {} dead skipped)",
        cfg.collection_ids.len(),
        snap.raw_upstream_ids.len(),
        snap.upstream_live_ids.len(),
        unlisted_installed,
        snap.dead_upstream_count
    );
    println!(
        "Local state: {} active ({} missing on disk), {} disabled on disk, {} hidden",
        snap.active.len(),
        missing_active,
        snap.disabled.len(),
        snap.hidden.len()
    );
    println!(
        "Pending delta: {} total (+{} additions, -{} removals)",
        snap.pending.len(),
        snap.pending_additions_count(),
        snap.pending_removals_count()
    );
    if let Some(save_name) = &safety_batch.scanned_save {
        println!("Removal safety save: {save_name}");
    } else {
        println!("Removal safety mode: static only");
    }
    match steam::updates::read_game_build(paths) {
        Some(build) => println!(
            "RimWorld: build {} on branch `{}`{}",
            build.build_id,
            build.branch,
            build.launch_note().map(|n| format!(" — {n}")).unwrap_or_default()
        ),
        None => println!("RimWorld: no Steam app manifest found"),
    }
    println!("Automatic mod updates: {}", if cfg.auto_update_mods { "on" } else { "off" });
    for item in &snap.pending {
        let sym = match item.kind {
            core::state_store::ChangeKind::Add => "+",
            core::state_store::ChangeKind::Remove => "-",
        };
        if let Some(rep) = safety_batch.reports.get(&item.workshop_id) {
            println!("  [{sym}] {} ({}) — {} ({})", item.title, item.workshop_id, rep.tier.label(), rep.summary);
        } else {
            println!("  [{sym}] {} ({})", item.title, item.workshop_id);
        }
    }
}

fn print_workshop_updates(
    paths: &platform::paths::ResolvedPaths,
    client: &steam::web::SteamWebClient,
    live_arc_map: &std::collections::HashMap<u64, std::sync::Arc<core::state_store::WorkshopItemMeta>>,
) {
    match steam::updates::check_outdated(paths, Some(client), Some(live_arc_map)) {
        Ok(check) => {
            println!(
                "Workshop mods: {} installed, {} with a newer version{}",
                check.checked,
                check.outdated.len(),
                check
                    .web_error
                    .as_ref()
                    .map(|e| format!(" (Steam records only: {e})"))
                    .unwrap_or_default()
            );
            for (wid, title) in &check.outdated {
                println!("  [^] {title} ({wid})");
            }
        }
        Err(e) => println!("Workshop mods: update check failed: {e:#}"),
    }
}

/// The Progression Modpack emblem as the window icon.
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    const PNG: &[u8] = include_bytes!("../assets/icons/progressionupdticon-128.png");
    image::load_from_memory(PNG)
        .ok()
        .map(|img| std::sync::Arc::new(img.to_rgba8()))
}

fn main() {
    // Must run before `tracing` or GPUI spawns threads (POSIX `setenv` data-race safety).
    steam::ugc::init_steam_app_id_env();

    // The Steamworks helper (see `steam::ugc::run_host`) talks over stdout, so it
    // starts before `tracing`, which logs there.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(steam::ugc::HOST_FLAG) {
        let so_path = std::path::PathBuf::from(args.get(2).cloned().unwrap_or_default());
        std::process::exit(steam::ugc::run_host(&so_path));
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "progressionupdt=info".into()),
        )
        .init();

    if std::env::args().any(|a| a == "--check") {
        // The GUI subsystem has no console; borrow the one `--check` was run from,
        // unless the output is already redirected to a file or pipe.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Console::*;
            if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
        if let Err(e) = run_readonly_check() {
            eprintln!("Check failed: {e:#}");
            std::process::exit(1);
        }
        return;
    }

    gpui_kit::application()
        .with_assets(MetalAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            apply_theme(cx);
            ui::bind_keys(cx);

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    None,
                    size(px(1280.), px(780.)),
                    cx,
                )),
                window_min_size: Some(size(px(960.), px(600.))),
                // Matches the .desktop file, so docks show the Progression emblem.
                app_id: Some(app_meta::APP_SLUG.into()),
                icon: window_icon(),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_NAME.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            if let Err(e) = gpui_kit::open_window(window_options, cx, |window, cx| {
                cx.new(|cx| ProgressionApp::new(window, cx))
            }) {
                tracing::error!("failed to open Progression Updater window: {e:#}");
            }
        });
}
