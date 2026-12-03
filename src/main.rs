mod app_meta;
mod config;
mod diff;
mod local_mods;
mod mods_config;
mod process_guard;
mod state_store;
mod steam_ugc;
mod steam_web;
mod sync;
mod ui;

use app_meta::APP_NAME;
use gpui_kit::*;
use std::borrow::Cow;
use ui::ProgressionApp;
use ui::theme::apply_dark_pinkish_purple_theme;

const APP_LOGO_SVG: &[u8] = include_bytes!("../assets/progressionupdticon-dark.svg");

/// Composite asset source combining our app logo with GPUI Kit's bundled icons.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "app/logo.svg" {
            return Ok(Some(Cow::Borrowed(APP_LOGO_SVG)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        if "app/logo.svg".starts_with(path) {
            items.push("app/logo.svg".into());
        }
        Ok(items)
    }
}

fn run_readonly_check() -> anyhow::Result<()> {
    let dirs = config::AppDirs::discover()?;
    let cfg = config::Config::load(&dirs)?;
    let paths = cfg.resolve_paths();
    let hidden = state_store::HiddenStore::load(&dirs).unwrap_or_default();
    let mods_cfg = mods_config::ModsConfig::load(&paths.mods_config_path)?;
    let local_index = local_mods::LocalModIndex::scan(&paths);
    let guard = process_guard::RuntimeGuardStatus::probe();

    let client = steam_web::SteamWebClient::new()?;
    let raw_upstream = client.fetch_collections_recursive(&cfg.collection_ids)?;
    let (live_map, dead_set) = client.fetch_file_details(&raw_upstream)?;
    let upstream_live_ids: std::collections::HashSet<u64> = live_map.keys().copied().collect();

    let snap = diff::compute_snapshot(
        &upstream_live_ids,
        dead_set.len(),
        &mods_cfg,
        &local_index,
        &hidden,
        &live_map,
        &dirs.thumbnails_dir,
    );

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
        "Upstream collections ({}): {} live, {} dead skipped",
        cfg.collection_ids.len(),
        snap.upstream_live_ids.len(),
        snap.dead_upstream_count
    );
    println!(
        "Local state: {} active, {} disabled on disk, {} hidden",
        snap.active.len(),
        snap.disabled.len(),
        snap.hidden.len()
    );
    println!(
        "Pending delta: {} total (+{} additions, -{} removals)",
        snap.pending.len(),
        snap.pending_additions_count(),
        snap.pending_removals_count()
    );
    for item in &snap.pending {
        let sym = match item.kind {
            state_store::ChangeKind::Add => "+",
            state_store::ChangeKind::Remove => "-",
        };
        println!("  [{sym}] {} ({})", item.title, item.workshop_id);
    }
    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "progressionupdt=info".into()),
        )
        .init();

    if std::env::args().any(|a| a == "--check") {
        if let Err(e) = run_readonly_check() {
            eprintln!("Check failed: {e:#}");
            std::process::exit(1);
        }
        return;
    }

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            apply_dark_pinkish_purple_theme(cx);

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    None,
                    size(px(1280.), px(780.)),
                    cx,
                )),
                window_min_size: Some(size(px(960.), px(600.))),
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
