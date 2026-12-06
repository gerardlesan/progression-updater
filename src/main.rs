// A GUI app on Windows: no console window behind it.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app_meta;
mod atomic_fs;
mod autoload_mod;
mod config;
mod diff;
mod local_mods;
mod mod_updates;
mod mods_config;
mod process_guard;
mod safety;
mod state_store;
mod steam_ugc;
mod steam_web;
mod sync;
mod ui;
mod vdf;

use app_meta::APP_NAME;
use gpui_kit::*;
use ui::ProgressionApp;
use ui::theme::{MetalAssets, apply_theme};

fn run_readonly_check() -> anyhow::Result<()> {
    let dirs = config::AppDirs::discover()?;
    let cfg = config::Config::load(&dirs)?;
    let paths = cfg.resolve_paths();
    let hidden = state_store::HiddenStore::load(&dirs).unwrap_or_default();
    let mods_cfg = mods_config::ModsConfig::load(&paths.mods_config_path)?;
    let target_ver = mods_cfg.major_minor();
    let local_index = local_mods::LocalModIndex::scan_for_version(&paths, target_ver.as_deref());
    let guard = process_guard::RuntimeGuardStatus::probe();

    let client = steam_web::SteamWebClient::new()?;
    let raw_upstream = client.fetch_collections_recursive(&cfg.collection_ids)?;
    let raw_upstream_ids: std::collections::HashSet<u64> = raw_upstream.iter().copied().collect();
    let (live_map, dead_set) = client.fetch_file_details(&raw_upstream)?;
    let live_arc_map: std::collections::HashMap<u64, std::sync::Arc<state_store::WorkshopItemMeta>> =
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

    let snap = diff::compute_snapshot(
        &upstream_live_ids,
        &raw_upstream_ids,
        dead_unreachable,
        &mods_cfg,
        &local_index,
        &hidden,
        &live_arc_map,
        &dirs.thumbnails_dir,
    );
    let missing_active = snap
        .active
        .iter()
        .filter(|a| a.source == local_mods::ModSource::Missing)
        .count();

    println!(
        "{} v{} — Read-Only Check",
        app_meta::APP_NAME,
        app_meta::APP_VERSION
    );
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
    let candidates =
        safety::collect_removal_candidates(&snap, &mods_cfg, &local_index, &live_arc_map);
    let save_sel = safety::SaveSelection::from_config_value(cfg.safety_save.as_deref());
    let (safety_batch, _) = safety::analyze_removals(
        &candidates,
        &mods_cfg,
        &local_index,
        &paths.saves_dir,
        &save_sel,
        None,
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
    match mod_updates::read_game_build(&paths) {
        Some(build) => println!(
            "RimWorld: build {} on branch `{}`{}",
            build.build_id,
            build.branch,
            build
                .launch_note()
                .map(|n| format!(" — {n}"))
                .unwrap_or_default()
        ),
        None => println!("RimWorld: no Steam app manifest found"),
    }
    println!(
        "Automatic mod updates: {} (Steam launch option {})",
        if cfg.auto_update_mods { "on" } else { "off" },
        if mod_updates::wrapper_installed(&paths.steam_root) { "set" } else { "not set" }
    );
    match mod_updates::check_outdated(&paths, Some(&client)) {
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
    for item in &snap.pending {
        let sym = match item.kind {
            state_store::ChangeKind::Add => "+",
            state_store::ChangeKind::Remove => "-",
        };
        if let Some(rep) = safety_batch.reports.get(&item.workshop_id) {
            println!(
                "  [{sym}] {} ({}) — {} ({})",
                item.title,
                item.workshop_id,
                rep.tier.label(),
                rep.summary
            );
        } else {
            println!("  [{sym}] {} ({})", item.title, item.workshop_id);
        }
    }
    Ok(())
}

/// The Progression Modpack emblem as the window icon.
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    const PNG: &[u8] = include_bytes!("../assets/icons/progressionupdticon-128.png");
    image::load_from_memory(PNG)
        .ok()
        .map(|img| std::sync::Arc::new(img.to_rgba8()))
}

fn main() {
    // What Steam gave a game it launches, before the next line overwrites it.
    let launch_env = process_guard::SteamLaunchEnv::capture();
    // Must run before `tracing` or GPUI spawns threads (POSIX `setenv` data-race safety).
    steam_ugc::init_steam_app_id_env();

    // The Steamworks helper (see `steam_ugc::run_host`) talks over stdout, so it
    // starts before `tracing`, which logs there.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(steam_ugc::HOST_FLAG) {
        let so_path = std::path::PathBuf::from(args.get(2).cloned().unwrap_or_default());
        std::process::exit(steam_ugc::run_host(&so_path));
    }
    // Steam launch option `"<exe>" --prelaunch %command%`: no window, no stdout
    // (the game owns it); the wrapper writes `prelaunch.log` instead.
    if args.get(1).map(String::as_str) == Some(mod_updates::PRELAUNCH_FLAG) {
        std::process::exit(mod_updates::run_prelaunch(&args[2..], &launch_env));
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

            gpui_kit::open_window(window_options, cx, |window, cx| {
                cx.new(|cx| ProgressionApp::new(window, cx))
            })
            .expect("failed to open Progression Updater window");
        });
}
