    use super::*;
    use tempfile::tempdir;

    #[test]
    fn skips_abstract_and_mote_defs_and_derives_animal_products() {
        let tmp = tempdir().unwrap();
        let defs_dir = tmp.path().join("Defs");
        fs::create_dir_all(&defs_dir).unwrap();
        fs::write(
            defs_dir.join("test.xml"),
            r#"<Defs>
                <ThingDef Name="BaseModAnimal" Abstract="True">
                    <defName>ShouldBeSkipped</defName>
                </ThingDef>
                <ThingDef>
                    <defName>MoteGlint</defName>
                    <category>Mote</category>
                    <isSaveable>false</isSaveable>
                </ThingDef>
                <ThingDef ParentName="AnimalThingBase">
                    <defName>Skunk</defName>
                    <race><herdAnimal>false</herdAnimal></race>
                </ThingDef>
                <FactionDef>
                    <defName>SkunkTribe</defName>
                </FactionDef>
            </Defs>"#,
        )
        .unwrap();

        let res = inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &PackageSet::new());
        assert!(!res.defs.iter().any(|d| d.def_name == "ShouldBeSkipped"));
        let mote = res.defs.iter().find(|d| d.def_name == "MoteGlint").unwrap();
        assert_eq!(mote.risk, DefRisk::NeverSaved);
        let skunk = res.defs.iter().find(|d| d.def_name == "Skunk").unwrap();
        assert_eq!(skunk.risk, DefRisk::Persistent);
        let faction = res.defs.iter().find(|d| d.def_name == "SkunkTribe").unwrap();
        assert_eq!(faction.risk, DefRisk::Structural);
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Meat_Skunk"));
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Leather_Skunk"));
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Corpse_Skunk"));
    }

    #[test]
    fn classifies_scalar_vs_structural_patches() {
        let tmp = tempdir().unwrap();
        let patches_dir = tmp.path().join("Patches");
        fs::create_dir_all(&patches_dir).unwrap();
        fs::write(
            patches_dir.join("patch.xml"),
            r#"<Patch>
                <Operation Class="PatchOperationReplace">
                    <xpath>Defs/Vehicles.VehicleDef/properties/nameable</xpath>
                    <value><nameable>true</nameable></value>
                </Operation>
            </Patch>"#,
        )
        .unwrap();

        let res = inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &PackageSet::new());
        assert_eq!(res.scalar_patch_ops, 1);
        assert_eq!(res.custom_structural_patch_ops, 0);
    }
    fn inspect_files(files: &[(&str, &str)], active: &[&str]) -> XmlInspection {
        let tmp = tempdir().unwrap();
        for (rel, content) in files {
            let path = tmp.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let active: PackageSet = active.iter().map(crate::model::ids::PackageId::new).collect();
        inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &active)
    }

    #[test]
    fn honours_may_require_and_records_gates() {
        let res = inspect_files(
            &[(
                "Defs/d.xml",
                r#"<Defs>
                    <ThingDef MayRequire="absent.mod"><defName>Skipped</defName></ThingDef>
                    <ThingDef MayRequire="present.mod"><defName>Gated</defName>
                        <comps><li MayRequire="absent.mod" Class="Absent.CompProps"/></comps>
                    </ThingDef>
                    <ThingDef><defName>Plain</defName><thingClass>My.Building_Lamp</thingClass></ThingDef>
                </Defs>"#,
            )],
            &["present.mod"],
        );
        let names: Vec<&str> = res.defs.iter().map(|d| d.def_name.as_str()).collect();
        assert_eq!(names, ["Gated", "Plain"]);
        let gated = &res.defs[0];
        assert!(!super::super::load_folders::gates_hold(&gated.gates, |p| p == "present.mod"));
        assert!(res.defs[1].gates.is_empty());
        assert!(res.class_items.is_empty(), "the gated comp is not loaded");
        assert_eq!(res.class_fields.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["My.Building_Lamp"]);
    }

    #[test]
    fn def_subclasses_belong_to_their_family() {
        assert_eq!(def_family("AlienRace.ThingDef_AlienRace"), "ThingDef");
        assert_eq!(def_family("HediffDef"), "HediffDef");
        assert_eq!(def_family("VEF.Things.ExpandableProjectileDef"), "ExpandableProjectileDef");
    }

    #[test]
    fn classifies_each_patch_operation_once_after_reading_its_value() {
        let res = inspect_files(
            &[(
                "Patches/p.xml",
                r#"<Patch>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/ThingDef[defName="Lamp"]/comps</xpath>
                        <value><li Class="MyMod.CompProperties_Glow"/></value>
                    </Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/ThingDef[defName="Lamp"]/comps</xpath>
                        <value><li Class="CompProperties_Flickable"/></value>
                    </Operation>
                    <Operation Class="PatchOperationSequence"><operations>
                        <li Class="PatchOperationReplace">
                            <xpath>Defs/ThingDef[defName="Lamp"]/label</xpath>
                            <value><label>lamp</label></value>
                        </li>
                    </operations></Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/BodyDef[defName="Human"]/corePart/parts</xpath>
                        <value><li><def>Tail</def></li></value>
                    </Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/BodyDef[defName="Human"]/corePart/parts/li[def="Neck"]/groups</xpath>
                        <value><li>FullHead</li></value>
                    </Operation>
                </Patch>"#,
            )],
            &[],
        );
        assert_eq!(res.custom_structural_patch_ops, 1, "{:?}", res.structural_patch_notes);
        assert_eq!(res.vanilla_comp_patch_ops, 1);
        // The label replacement, plus the two body patches (scalar by content).
        assert_eq!(res.scalar_patch_ops, 3);
        // Only the patch adding a part shifts body part indices.
        assert_eq!(res.body_patch_ops, 1);
    }

    #[test]
    fn parsers_survive_random_xml() {
        let alphabet = b"<>/=\"' !?-[]ABDdefNameClassli\nDefsPatchxpathThingDefMayRequire";
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..3000 {
            let len = (next() % 200) as usize;
            let body: String = (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize] as char).collect();
            for raw in [format!("<Defs>{body}"), format!("<Patch><Operation>{body}"), body.clone()] {
                let mut out = XmlInspection::default();
                let mut seen_defs = HashSet::new();
                let mut seen_implicit = HashSet::new();
                let empty_active = PackageSet::new();
                DefsFile {
                    active: &empty_active,
                    folder_gates: &[],
                    out: &mut out,
                    seen_defs: &mut seen_defs,
                    seen_implicit: &mut seen_implicit,
                }
                .parse(&raw);
                parse_patches_xml(&raw, &empty_active, &mut out);
            }
        }
    }

    #[test]
    fn records_non_utf8_defs_and_patches_xml_without_dropping_valid_files() {
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("Defs")).unwrap();
        fs::create_dir_all(tmp.path().join("Patches")).unwrap();
        fs::write(tmp.path().join("Defs/good.xml"), "<Defs><FactionDef><defName>ValidFac</defName></FactionDef></Defs>").unwrap();
        fs::write(tmp.path().join("Defs/bad.xml"), [0xff, 0xfe, b'<']).unwrap();
        fs::write(tmp.path().join("Patches/bad_patch.xml"), [0xff, 0xfe, b'<']).unwrap();

        let res = inspect_active_folders(
            &[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }],
            &PackageSet::new(),
        );
        assert!(res.defs.iter().any(|d| d.def_name == "ValidFac"));
        assert_eq!(res.unreadable_xml, vec!["Defs/bad.xml", "Patches/bad_patch.xml"]);
        assert!(res.has_any_code_or_xml());
    }

    #[test]
    fn distinct_load_folders_preserve_both_unreadable_paths_and_catch_malformed_utf8_xml() {
        let tmp = tempdir().unwrap();
        let common_defs = tmp.path().join("Common/Defs");
        let v16_defs = tmp.path().join("1.6/Defs");
        let v16_patches = tmp.path().join("1.6/Patches");
        fs::create_dir_all(&common_defs).unwrap();
        fs::create_dir_all(&v16_defs).unwrap();
        fs::create_dir_all(&v16_patches).unwrap();

        fs::write(common_defs.join("Broken.xml"), [0xff, 0xfe]).unwrap();
        fs::write(v16_defs.join("Broken.xml"), "<Defs><ThingDef attr=\"unclosed").unwrap();
        fs::write(v16_patches.join("Bad.xml"), "<Patch><Operation attr=\"unclosed").unwrap();

        let folders = vec![
            LoadFolder { path: tmp.path().join("Common"), gates: Vec::new() },
            LoadFolder { path: tmp.path().join("1.6"), gates: Vec::new() },
        ];
        let res = inspect_active_folders_in_root(Some(tmp.path()), &folders, &PackageSet::new());
        assert_eq!(
            res.unreadable_xml,
            vec![
                "1.6/Defs/Broken.xml",
                "1.6/Patches/Bad.xml",
                "Common/Defs/Broken.xml",
            ]
        );
    }

