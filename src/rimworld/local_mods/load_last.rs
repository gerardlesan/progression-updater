use super::{LocalModIndex, has_ancestor};
use crate::model::ids::{PackageId, PackageSet};
use crate::util::fs::read_dir_sorted;
use crate::util::version::parse_version_key;
use crate::util::xml::{strip_bom, unwind_tag_stack};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs;
use std::path::{Path, PathBuf};

/// Reads `<loadLast>` package IDs from `ferny.loadthemlast`'s `Settings.xml` (if installed),
/// combined with well-known end-of-list performance finalizers so newly added mods never
/// get placed behind mods that must load last.
pub fn load_last_packages(
    local_index: &LocalModIndex,
    target_version: Option<&str>,
) -> PackageSet {
    let mut bottom: PackageSet = [
        "vr.missilegirl",
        "krkr.rocketman",
        "notooshabby.rocketman",
        "taranchuk.performanceoptimizer",
        "dubwise.dubsperformanceanalyzer.steam",
    ]
    .into_iter()
    .map(PackageId::new)
    .collect();

    let ltl_pkg = PackageId::new("ferny.loadthemlast");
    if let Some(ltl) = local_index.get_by_package(&ltl_pkg)
        && let Some(settings_path) = find_load_them_last_settings(&ltl.folder_path, target_version)
        && let Ok(raw) = fs::read_to_string(&settings_path)
    {
        for pkg in parse_load_last_xml(&raw) {
            bottom.insert(pkg);
        }
    }

    bottom
}

fn find_load_them_last_settings(mod_dir: &Path, target_version: Option<&str>) -> Option<PathBuf> {
    if let Some(ver) = target_version {
        let exact = mod_dir.join(ver).join("Settings.xml");
        if exact.is_file() {
            return Some(exact);
        }
    }
    // Fall back to the highest numeric version subfolder (e.g. `1.6/Settings.xml` on RimWorld 1.7)
    let mut version_dirs: Vec<((u32, u32), PathBuf)> = read_dir_sorted(mod_dir)
        .into_iter()
        .filter_map(|dir| {
            let name = dir.file_name()?.to_str()?;
            let key = parse_version_key(name);
            if key == (0, 0) {
                return None;
            }
            let cand = dir.join("Settings.xml");
            cand.is_file().then_some((key, cand))
        })
        .collect();
    version_dirs.sort_by_key(|(k, _)| *k);
    if let Some(target) = target_version {
        let target_key = parse_version_key(target);
        if let Some((_, path)) = version_dirs
            .iter()
            .rev()
            .find(|(k, _)| *k <= target_key)
        {
            return Some(path.clone());
        }
    }
    if let Some((_, path)) = version_dirs.pop() {
        return Some(path);
    }
    let root = mod_dir.join("Settings.xml");
    root.is_file().then_some(root)
}

fn parse_load_last_xml(raw: &str) -> Vec<PackageId> {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();
    let mut out = Vec::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                text_buf.clear();
                stack.push(String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase());
            }
            Ok(Event::End(e)) => {
                if stack.last().map(String::as_str) == Some("li")
                    && has_ancestor(&stack, "loadlast")
                    && let Some(id) = PackageId::try_new(&text_buf)
                {
                    out.push(id);
                }
                text_buf.clear();
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                unwind_tag_stack(&mut stack, &tag);
            }
            Ok(Event::Text(e)) => {
                if let Ok(text) = e.unescape() {
                    text_buf.push_str(&text);
                }
            }
            Ok(Event::CData(e)) => {
                text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}
