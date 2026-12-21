    use super::*;
    use crate::rimworld::mods_config::ModOrderHints;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn build_order_context_ignores_removed_workshop_folders_still_on_disk() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("workshop");
        let removed_about = ws.join("999").join("About");
        fs::create_dir_all(&removed_about).unwrap();
        // A removed mod that asks to load AFTER `mod.new` (reverse constraint pushing `mod.new` earlier).
        fs::write(
            removed_about.join("About.xml"),
            r#"<ModMetaData>
                <name>Removed</name>
                <packageId>mod.removed</packageId>
                <loadAfter><li>mod.new</li></loadAfter>
            </ModMetaData>"#,
        )
        .unwrap();

        let paths = ResolvedPaths {
            rimworld_dir: tmp.path().to_path_buf(),
            rimworld_data_dir: tmp.path().join("Data"),
            workshop_content_dir: ws,
            local_mods_dir: tmp.path().join("Mods"),
            mods_config_path: tmp.path().join("ModsConfig.xml"),
            saves_dir: tmp.path().join("Saves"),
            steam_api_lib_path: tmp.path().join("libsteam_api.so"),
            steam_bin: "steam".into(),
        };

        let mut cfg_with_stale = ModsConfig {
            version: "1.5.4104".into(),
            active_mods: vec!["ludeon.rimworld".into(), "mod.removed".into()],
            known_expansions: vec![],
        };
        let mut cfg_filtered = cfg_with_stale.clone();
        let new_hints = ModOrderHints {
            package_id: "mod.new".into(),
            name: Some("Zeta Mod".into()),
            load_after: vec![],
            load_before: vec![],
        };

        // Without filtering 999, `mod.removed`'s loadAfter pushes `mod.new` before `mod.removed`.
        let mut ctx_stale = build_order_context(&paths, &cfg_with_stale, Some("1.5"), &HashSet::new());
        cfg_with_stale.insert_with_context(&new_hints, &mut ctx_stale);
        assert_eq!(cfg_with_stale.active_mods, vec!["ludeon.rimworld", "mod.new", "mod.removed"]);

        // With 999 in removed_wids, its lingering folder on disk is ignored.
        let removed = HashSet::from([999u64]);
        let mut ctx_clean = build_order_context(&paths, &cfg_filtered, Some("1.5"), &removed);
        cfg_filtered.insert_with_context(&new_hints, &mut ctx_clean);
        assert_eq!(cfg_filtered.active_mods, vec!["ludeon.rimworld", "mod.removed", "mod.new"]);
    }
