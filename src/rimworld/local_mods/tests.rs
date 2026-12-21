use super::*;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn parses_about_xml_with_bom_and_versioned_lists() {
    let xml = "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>
<ModMetaData>
  <name>Allow Tool</name>
  <author>UnlimitedHugs</author>
  <packageId>UnlimitedHugs.AllowTool</packageId>
  <supportedVersions>
    <li>1.5</li>
    <li>1.6</li>
  </supportedVersions>
  <modDependencies>
    <li>
      <packageId>brrainz.harmony</packageId>
      <displayName>Harmony</displayName>
      <steamWorkshopUrl>https://steamcommunity.com/sharedfiles/filedetails/?id=2009463077</steamWorkshopUrl>
    </li>
  </modDependencies>
  <loadAfterByVersion>
    <v1.6>
      <li>Ludeon.RimWorld</li>
      <li>brrainz.harmony</li>
    </v1.6>
  </loadAfterByVersion>
  <loadBefore>
    <li>taranchuk.performanceoptimizer</li>
  </loadBefore>
  <description>A collection of useful tools.</description>
</ModMetaData>";

    let info = parse_about_xml_for_version(
        xml,
        ModSource::Workshop,
        Some(761421485),
        Path::new("/tmp/761421485"),
        None,
    )
    .unwrap();

    assert_eq!(info.package_id, "unlimitedhugs.allowtool");
    assert_eq!(info.name, "Allow Tool");
    assert_eq!(info.author, "UnlimitedHugs");
    assert_eq!(info.supported_versions, vec!["1.5", "1.6"]);
    assert_eq!(info.dependencies.len(), 1);
    assert_eq!(info.dependencies[0].package_id, "brrainz.harmony");
    assert_eq!(
        info.load_after,
        vec![PackageId::new("ludeon.rimworld"), PackageId::new("brrainz.harmony")]
    );
    assert_eq!(
        info.load_before,
        vec![PackageId::new("taranchuk.performanceoptimizer")]
    );
}

#[test]
fn finds_case_insensitive_about_xml() {
    let tmp = tempdir().unwrap();
    let mod_dir = tmp.path().join("12345");
    fs::create_dir_all(mod_dir.join("about")).unwrap();
    fs::write(
        mod_dir.join("about").join("about.xml"),
        "<ModMetaData><packageId>test.lower</packageId><name>Lower Mod</name></ModMetaData>",
    )
    .unwrap();

    let info = parse_mod_folder(&mod_dir, ModSource::Workshop, Some(12345)).unwrap();
    assert_eq!(info.package_id, "test.lower");
    assert_eq!(info.name, "Lower Mod");
}

#[test]
fn parses_force_load_tags_and_selects_matching_version_bucket() {
    let xml = r#"<ModMetaData>
  <name>Versioned Mod</name>
  <packageId>Test.Versioned</packageId>
  <forceLoadAfter><li>force.after</li></forceLoadAfter>
  <forceLoadBefore><li>force.before</li></forceLoadBefore>
  <loadAfterByVersion>
    <v1.5><li>old.v15.only</li></v1.5>
    <v1.7><li>current.v17</li></v1.7>
  </loadAfterByVersion>
  <modDependenciesByVersion>
    <v1.5><li><packageId>old.dep</packageId></li></v1.5>
    <v1.7><li><packageId>new.dep</packageId><displayName>New Dep</displayName></li></v1.7>
  </modDependenciesByVersion>
</ModMetaData>"#;

    let info = parse_about_xml_for_version(
        xml,
        ModSource::Workshop,
        Some(123),
        Path::new("/tmp/123"),
        Some("1.7"),
    )
    .unwrap();

    assert!(info.load_after.contains(&PackageId::new("force.after")));
    assert!(info.load_after.contains(&PackageId::new("current.v17")));
    assert!(!info.load_after.contains(&PackageId::new("old.v15.only")));
    assert_eq!(info.load_before, vec![PackageId::new("force.before")]);
    assert_eq!(info.dependencies.len(), 1);
    assert_eq!(info.dependencies[0].package_id, "new.dep");
    let hints = info.order_hints();
    assert!(hints.load_after.contains(&PackageId::new("new.dep")));
    assert!(hints.load_after.contains(&PackageId::new("current.v17")));
}

#[test]
fn reads_load_them_last_settings_with_version_fallback() {
    let tmp = tempdir().unwrap();
    let ltl_dir = tmp.path().join("3714307386");
    fs::create_dir_all(ltl_dir.join("1.6")).unwrap();
    fs::write(
        ltl_dir.join("1.6").join("Settings.xml"),
        "<Settings><loadLast><li>sk.noambient</li><li>vr.<!-- split -->missilegirl</li></loadLast></Settings>",
    )
    .unwrap();

    let mut index = LocalModIndex::default();
    index.insert(LocalModInfo {
        package_id: "ferny.loadthemlast".into(),
        name: "Load Them Last".into(),
        author: "ferny".into(),
        description: String::new(),
        supported_versions: vec!["1.6".into(), "1.7".into()],
        dependencies: vec![],
        load_after: vec![],
        load_before: vec![PackageId::new("ludeon.rimworld")],
        source: ModSource::Workshop,
        workshop_id: Some(3714307386),
        folder_path: ltl_dir,
        preview_image_path: None,
        disk_size: None,
        disk_time_updated: None,
    });

    let bottom = load_last_packages(&index, Some("1.7"));
    assert!(bottom.contains_str("sk.noambient"));
    assert!(bottom.contains_str("vr.missilegirl"));
    assert!(bottom.contains_str("taranchuk.performanceoptimizer"));
}

#[test]
fn scan_clears_descriptions_and_shares_arc_while_lazy_reader_fetches_text() {
    let tmp = tempdir().unwrap();
    let mods_dir = tmp.path().join("Mods");
    let mod_dir = mods_dir.join("CustomMod");
    fs::create_dir_all(mod_dir.join("About")).unwrap();
    fs::write(
        mod_dir.join("About").join("About.xml"),
        r#"<ModMetaData>
  <name>Custom Mod</name>
  <packageId>me.custom</packageId>
  <author>Me</author>
  <description>Long mod description kept off the heap during bulk scans.</description>
</ModMetaData>"#,
    )
    .unwrap();

    let paths = ResolvedPaths {
        mods_config_path: tmp.path().join("ModsConfig.xml"),
        saves_dir: tmp.path().join("Saves"),
        workshop_content_dir: tmp.path().join("workshop"),
        local_mods_dir: mods_dir,
        rimworld_data_dir: tmp.path().join("Data"),
        rimworld_dir: tmp.path().to_path_buf(),
        steam_api_lib_path: tmp.path().join("libsteam_api.so"),
        steam_bin: "steam".into(),
    };
    let index = LocalModIndex::scan_for_version(&paths, Some("1.7"));
    let info = index.by_package_id.get("me.custom").unwrap();
    assert!(info.description.is_empty());
    assert!(Arc::ptr_eq(info, &index.all_installed[0]));
    assert_eq!(
        read_about_description(&info.folder_path),
        "Long mod description kept off the heap during bulk scans."
    );
}

#[test]
fn staying_copy_ignores_self_and_leaving_copies() {
    let make = |wid: Option<u64>, source: ModSource| LocalModInfo {
        package_id: "unlimitedhugs.hugslib".into(),
        name: format!("HugsLib {wid:?}"),
        author: String::new(),
        description: String::new(),
        supported_versions: vec![],
        dependencies: vec![],
        load_after: vec![],
        load_before: vec![],
        source,
        workshop_id: wid,
        folder_path: PathBuf::from("/tmp/mod"),
        preview_image_path: None,
        disk_size: None,
        disk_time_updated: None,
    };
    let mut index = LocalModIndex::default();
    index.insert(make(Some(1), ModSource::Workshop));
    index.insert(make(Some(2), ModSource::Workshop));
    let fork = Arc::clone(&index.by_workshop_id[&1]);

    assert_eq!(
        index.staying_copy(&fork, |_| false).and_then(|c| c.workshop_id),
        Some(2)
    );
    assert!(index.staying_copy(&fork, |w| w == 2).is_none());

    index.insert(make(None, ModSource::Local));
    assert_eq!(
        index.staying_copy(&fork, |w| w == 2).map(|c| c.source),
        Some(ModSource::Local)
    );
}

#[test]
fn fuzz_about_xml_with_injected_comments_matches_clean_parse() {
    let mut seed: u64 = 0x1337_cafe_babe_0001;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let split = |s: &str, n: u64| -> String {
        if s.len() < 2 {
            return s.to_string();
        }
        let idx = 1 + (n as usize % (s.len() - 1));
        format!("{}<!--c-->{}", &s[..idx], &s[idx..])
    };
    for _ in 0..80 {
        let pkg = "Author.ExampleMod";
        let name = "My Great Mod";
        let dep = "brrainz.harmony";
        let after = "Ludeon.RimWorld";
        let xml = format!(
            "<ModMetaData><packageId>{}</packageId><name>{}</name><author>Dev</author><modDependencies><li><packageId>{}</packageId></li></modDependencies><loadAfter><li>{}</li></loadAfter><description><![CDATA[Hello ]]><!--gap-->world</description></ModMetaData>",
            split(pkg, next()),
            split(name, next()),
            split(dep, next()),
            split(after, next()),
        );
        let info = parse_about_xml_for_version(&xml, ModSource::Local, None, Path::new("/tmp/m"), None)
            .unwrap();
        assert_eq!(info.package_id, "author.examplemod");
        assert_eq!(info.name, "My Great Mod");
        assert_eq!(info.dependencies.len(), 1);
        assert_eq!(info.dependencies[0].package_id, "brrainz.harmony");
        assert_eq!(info.load_after, vec![PackageId::new("ludeon.rimworld")]);
        assert_eq!(info.description, "Hello world");
    }
}
