//! Local RimWorld helper mod (`ProgressionUpdaterAutoload`) that enables
//! launching RimWorld directly into a chosen `.rws` save file without Dev Mode.
//!
//! Default-off: users install or uninstall it explicitly from Settings.
//! When installed, launching into a save writes a one-shot trigger file
//! (`Config/ProgressionUpdaterAutoload.txt`) beside `ModsConfig.xml`; the helper
//! mod reads and deletes it on startup and queues `PreLoadUtility.CheckVersionAndLoad`.

use crate::atomic_fs::atomic_write;
use crate::config::{AppDirs, ResolvedPaths};
use crate::local_mods::LocalModIndex;
use crate::mods_config::{LoadOrderContext, ModOrderHints, ModsConfig};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub const AUTOLOAD_MOD_PACKAGE_ID: &str = "progressionupdater.autoload";
pub const AUTOLOAD_MOD_FOLDER: &str = "ProgressionUpdaterAutoload";
const AUTOLOAD_DLL_NAME: &str = "ProgressionUpdaterAutoload.dll";
const AUTOLOAD_TRIGGER_FILE: &str = "ProgressionUpdaterAutoload.txt";

const AUTOLOAD_DLL_BYTES: &[u8] =
    include_bytes!("../assets/autoload-mod/ProgressionUpdaterAutoload.dll");

const ABOUT_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<ModMetaData>
  <name>Progression Updater Autoload</name>
  <author>Progression Updater</author>
  <packageId>progressionupdater.autoload</packageId>
  <supportedVersions>
    <li>1.4</li>
    <li>1.5</li>
    <li>1.6</li>
    <li>1.7</li>
  </supportedVersions>
  <loadAfter>
    <li>ludeon.rimworld</li>
  </loadAfter>
  <description>Minimal helper mod installed by Progression Updater to launch RimWorld directly into a chosen save file without enabling Dev Mode. Safe to uninstall at any time from Progression Updater Settings.</description>
</ModMetaData>
"#;

pub fn mod_dir(paths: &ResolvedPaths) -> PathBuf {
    paths.local_mods_dir.join(AUTOLOAD_MOD_FOLDER)
}

pub fn trigger_file_path(paths: &ResolvedPaths) -> PathBuf {
    paths
        .mods_config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(AUTOLOAD_TRIGGER_FILE)
}

/// True when the helper mod's files exist on disk AND it is active in `ModsConfig.xml`.
pub fn is_installed(paths: &ResolvedPaths, mods_config: Option<&ModsConfig>) -> bool {
    has_mod_files(paths) && mods_config.is_some_and(|cfg| cfg.contains(AUTOLOAD_MOD_PACKAGE_ID))
}

/// True when the helper mod's `About.xml` and `ProgressionUpdaterAutoload.dll` exist on disk.
pub fn has_mod_files(paths: &ResolvedPaths) -> bool {
    let dir = mod_dir(paths);
    dir.join("About").join("About.xml").is_file()
        && dir.join("Assemblies").join(AUTOLOAD_DLL_NAME).is_file()
}

/// Installs (or repairs/activates) the local autoload helper mod in `RimWorld/Mods/`
/// and enables it in `ModsConfig.xml`.
pub fn install(
    paths: &ResolvedPaths,
    dirs: &AppDirs,
    local_index: &LocalModIndex,
) -> Result<()> {
    let dir = mod_dir(paths);
    let about_dir = dir.join("About");
    let asm_dir = dir.join("Assemblies");
    fs::create_dir_all(&about_dir)
        .with_context(|| format!("failed creating {}", about_dir.display()))?;
    fs::create_dir_all(&asm_dir)
        .with_context(|| format!("failed creating {}", asm_dir.display()))?;

    atomic_write(&about_dir.join("About.xml"), ABOUT_XML.as_bytes(), false)
        .context("failed writing autoload mod About.xml")?;
    atomic_write(&asm_dir.join(AUTOLOAD_DLL_NAME), AUTOLOAD_DLL_BYTES, false)
        .context("failed writing autoload mod DLL")?;

    let mut mods_cfg = ModsConfig::load(&paths.mods_config_path)?;
    if !mods_cfg.contains(AUTOLOAD_MOD_PACKAGE_ID) {
        let mut ctx = LoadOrderContext::build(&mods_cfg, local_index);
        let hints = ModOrderHints {
            package_id: AUTOLOAD_MOD_PACKAGE_ID.into(),
            name: Some("Progression Updater Autoload".into()),
            load_after: vec!["ludeon.rimworld".into()],
            load_before: Vec::new(),
        };
        mods_cfg.insert_with_context(&hints, &mut ctx);
        mods_cfg.save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?;
    }

    clear_launch_save(paths);
    Ok(())
}

/// Removes the helper mod from `ModsConfig.xml`, deletes its folder from `RimWorld/Mods/`,
/// and removes any pending autoload trigger file.
pub fn uninstall(paths: &ResolvedPaths, dirs: &AppDirs) -> Result<()> {
    clear_launch_save(paths);

    if paths.mods_config_path.is_file() {
        let mut mods_cfg = ModsConfig::load(&paths.mods_config_path)?;
        if mods_cfg.remove_package(AUTOLOAD_MOD_PACKAGE_ID)? {
            mods_cfg.save_with_backup(&paths.mods_config_path, &dirs.backups_dir)?;
        }
    }

    let dir = mod_dir(paths);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .with_context(|| format!("failed removing {}", dir.display()))?;
    }
    Ok(())
}

/// Writes the one-shot save target (`display_name`, without `.rws`) beside `ModsConfig.xml`.
pub fn set_launch_save(paths: &ResolvedPaths, save_display_name: &str) -> Result<()> {
    let name = save_display_name.trim();
    let trigger = trigger_file_path(paths);
    atomic_write(&trigger, name.as_bytes(), false)
        .with_context(|| format!("failed writing autoload trigger at {}", trigger.display()))
}

/// Clears any pending one-shot save trigger so a normal launch opens the main menu.
pub fn clear_launch_save(paths: &ResolvedPaths) {
    let trigger = trigger_file_path(paths);
    let _ = fs::remove_file(trigger);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_env(tmp: &Path) -> (AppDirs, ResolvedPaths) {
        let dirs = AppDirs::from_root(&tmp.join("app"));
        dirs.ensure_all().unwrap();
        let config_dir = tmp.join("rimworld_user/Config");
        fs::create_dir_all(&config_dir).unwrap();
        let mods_config_path = config_dir.join("ModsConfig.xml");
        let cfg = ModsConfig {
            version: "1.6.4500 rev1".into(),
            active_mods: vec!["ludeon.rimworld".into(), "unlimitedhugs.hugslib".into()],
            known_expansions: vec![],
        };
        cfg.save_without_backup(&mods_config_path).unwrap();

        let local_mods_dir = tmp.join("rimworld_game/Mods");
        fs::create_dir_all(&local_mods_dir).unwrap();

        let paths = ResolvedPaths {
            mods_config_path,
            saves_dir: tmp.join("rimworld_user/Saves"),
            workshop_content_dir: tmp.join("workshop"),
            local_mods_dir,
            rimworld_data_dir: tmp.join("rimworld_game/Data"),
            rimworld_dir: tmp.join("rimworld_game"),
            steam_api_so_path: tmp.join("rimworld_game/libsteam_api.so"),
            steam_bin: "steam".into(),
            steam_root: tmp.join("steam"),
        };
        (dirs, paths)
    }

    #[test]
    fn install_trigger_and_uninstall_roundtrip() {
        let tmp = tempdir().unwrap();
        let (dirs, paths) = test_env(tmp.path());
        let local_index = LocalModIndex::default();

        let initial_cfg = ModsConfig::load(&paths.mods_config_path).unwrap();
        assert!(!is_installed(&paths, Some(&initial_cfg)));

        install(&paths, &dirs, &local_index).unwrap();
        let installed_cfg = ModsConfig::load(&paths.mods_config_path).unwrap();
        assert!(is_installed(&paths, Some(&installed_cfg)));
        assert!(installed_cfg.contains(AUTOLOAD_MOD_PACKAGE_ID));
        assert!(mod_dir(&paths).join("Assemblies").join(AUTOLOAD_DLL_NAME).is_file());

        set_launch_save(&paths, "Starlance").unwrap();
        assert_eq!(
            fs::read_to_string(trigger_file_path(&paths)).unwrap(),
            "Starlance"
        );
        clear_launch_save(&paths);
        assert!(!trigger_file_path(&paths).exists());

        set_launch_save(&paths, "Autosave-1").unwrap();
        uninstall(&paths, &dirs).unwrap();
        let removed_cfg = ModsConfig::load(&paths.mods_config_path).unwrap();
        assert!(!is_installed(&paths, Some(&removed_cfg)));
        assert!(!removed_cfg.contains(AUTOLOAD_MOD_PACKAGE_ID));
        assert!(!mod_dir(&paths).exists());
        assert!(!trigger_file_path(&paths).exists());
    }
}
