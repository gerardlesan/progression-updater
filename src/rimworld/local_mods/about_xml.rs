use super::{LocalModInfo, ModDependency, ModSource, dedup_preserve, has_ancestor};
use crate::model::ids::PackageId;
use crate::util::fs::{find_about_xml, find_child_ci};
use crate::util::version::pick_version_bucket;
use crate::util::xml::{strip_bom, unwind_tag_stack};
use anyhow::Result;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Reads only `<description>` from a mod's `About.xml` on demand when the
/// Steam Workshop cache doesn't have a description (e.g., local or unlisted mods).
pub fn read_about_description(mod_dir: &Path) -> String {
    let Some(about_path) = find_about_xml(mod_dir) else {
        return String::new();
    };
    let Ok(raw) = fs::read_to_string(&about_path) else {
        return String::new();
    };
    parse_about_xml_for_version(&raw, ModSource::Local, None, mod_dir, None)
        .map(|info| info.description)
        .unwrap_or_default()
}

pub fn find_preview_image(mod_dir: &Path) -> Option<PathBuf> {
    let about_dir = find_child_ci(mod_dir, "about")?;
    for name in ["preview.png", "preview.jpg", "preview.jpeg", "preview.webp"] {
        if let Some(p) = find_child_ci(&about_dir, name)
            && p.is_file()
        {
            return Some(p);
        }
    }
    None
}

pub fn parse_mod_folder(
    mod_dir: &Path,
    source: ModSource,
    workshop_id: Option<u64>,
) -> Option<LocalModInfo> {
    parse_mod_folder_for_version(mod_dir, source, workshop_id, None)
}

pub fn parse_mod_folder_for_version(
    mod_dir: &Path,
    source: ModSource,
    workshop_id: Option<u64>,
    target_version: Option<&str>,
) -> Option<LocalModInfo> {
    let about_path = find_about_xml(mod_dir)?;
    let raw = fs::read_to_string(&about_path).ok()?;
    let mut info =
        parse_about_xml_for_version(&raw, source, workshop_id, mod_dir, target_version).ok()?;
    info.preview_image_path = find_preview_image(mod_dir);
    info.disk_time_updated = file_mtime_unix(&about_path).or_else(|| file_mtime_unix(mod_dir));
    Some(info)
}

fn file_mtime_unix(path: &Path) -> Option<i64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs() as i64)
}

#[derive(Default)]
struct AboutXmlAcc {
    path_stack: Vec<String>,
    text_buf: String,
    package_id: String,
    name: String,
    author: String,
    description: String,
    supported_versions: Vec<String>,
    load_after: Vec<PackageId>,
    load_before: Vec<PackageId>,
    versioned_load_after: BTreeMap<String, Vec<PackageId>>,
    versioned_load_before: BTreeMap<String, Vec<PackageId>>,
    dependencies: Vec<ModDependency>,
    versioned_dependencies: BTreeMap<String, Vec<ModDependency>>,
    cur_dep_pkg: String,
    cur_dep_name: String,
    cur_dep_url: String,
    in_dep_li: bool,
    cur_dep_version: Option<String>,
}

impl AboutXmlAcc {
    fn on_start(&mut self, tag: String) {
        self.text_buf.clear();
        if tag == "li"
            && let Some(ver) = dep_container_version(&self.path_stack)
        {
            self.in_dep_li = true;
            self.cur_dep_version = ver;
            self.cur_dep_pkg.clear();
            self.cur_dep_name.clear();
            self.cur_dep_url.clear();
        }
        self.path_stack.push(tag);
    }

    fn on_text(&mut self, chunk: &str) {
        self.text_buf.push_str(chunk);
    }

    fn flush_leaf_text(&mut self) {
        let trimmed = self.text_buf.trim();
        if trimmed.is_empty() {
            self.text_buf.clear();
            return;
        }
        let value = trimmed.to_string();
        self.text_buf.clear();

        if self.in_dep_li {
            if let Some(last) = self.path_stack.last().map(String::as_str) {
                match last {
                    "packageid" => self.cur_dep_pkg.push_str(&value),
                    "displayname" => self.cur_dep_name.push_str(&value),
                    "steamworkshopurl" => self.cur_dep_url.push_str(&value),
                    _ => {}
                }
            }
            return;
        }
        if self.path_stack.len() == 2 && self.path_stack[0] == "modmetadata" {
            match self.path_stack[1].as_str() {
                "packageid" if self.package_id.is_empty() => self.package_id = value,
                "name" if self.name.is_empty() => self.name = value,
                "author" if self.author.is_empty() => self.author = value,
                "description" if self.description.is_empty() => self.description = value,
                _ => {}
            }
        } else if self.path_stack.last().map(String::as_str) == Some("li") {
            self.on_list_item(&value);
        }
    }

    fn on_end(&mut self, tag: &str) {
        self.flush_leaf_text();
        if tag == "li" && self.in_dep_li {
            self.in_dep_li = false;
            if let Some(pkg) = PackageId::try_new(&self.cur_dep_pkg) {
                let dep = ModDependency {
                    package_id: pkg,
                    display_name: (!self.cur_dep_name.trim().is_empty())
                        .then(|| self.cur_dep_name.trim().to_string()),
                    steam_workshop_url: (!self.cur_dep_url.trim().is_empty())
                        .then(|| self.cur_dep_url.trim().to_string()),
                };
                let target_list = match self.cur_dep_version.take() {
                    Some(ver) => self.versioned_dependencies.entry(ver).or_default(),
                    None => &mut self.dependencies,
                };
                if !target_list.iter().any(|d| d.package_id == dep.package_id) {
                    target_list.push(dep);
                }
            } else {
                self.cur_dep_version = None;
            }
        }
        unwind_tag_stack(&mut self.path_stack, tag);
    }

    fn on_list_item(&mut self, trimmed: &str) {
        if has_ancestor(&self.path_stack, "supportedversions") {
            self.supported_versions.push(trimmed.to_string());
        } else if has_ancestor(&self.path_stack, "loadafter")
            || has_ancestor(&self.path_stack, "forceloadafter")
        {
            if let Some(id) = PackageId::try_new(trimmed) {
                self.load_after.push(id);
            }
        } else if let Some(ver) = version_child_of(&self.path_stack, "loadafterbyversion")
            .or_else(|| version_child_of(&self.path_stack, "forceloadafterbyversion"))
        {
            if let Some(id) = PackageId::try_new(trimmed) {
                self.versioned_load_after.entry(ver).or_default().push(id);
            }
        } else if has_ancestor(&self.path_stack, "loadbefore")
            || has_ancestor(&self.path_stack, "forceloadbefore")
        {
            if let Some(id) = PackageId::try_new(trimmed) {
                self.load_before.push(id);
            }
        } else if let Some(ver) = version_child_of(&self.path_stack, "loadbeforebyversion")
            .or_else(|| version_child_of(&self.path_stack, "forceloadbeforebyversion"))
            && let Some(id) = PackageId::try_new(trimmed)
        {
            self.versioned_load_before.entry(ver).or_default().push(id);
        }
    }

    fn into_mod_info(
        mut self,
        source: ModSource,
        workshop_id: Option<u64>,
        folder_path: &Path,
        target_version: Option<&str>,
    ) -> LocalModInfo {
        if let Some(ver_deps) = pick_version_bucket(&self.versioned_dependencies, target_version) {
            for dep in ver_deps {
                if !self.dependencies.iter().any(|d| d.package_id == dep.package_id) {
                    self.dependencies.push(dep.clone());
                }
            }
        }
        if let Some(ver_after) = pick_version_bucket(&self.versioned_load_after, target_version) {
            self.load_after.extend(ver_after.iter().cloned());
        }
        if let Some(ver_before) = pick_version_bucket(&self.versioned_load_before, target_version) {
            self.load_before.extend(ver_before.iter().cloned());
        }
        let package_id = PackageId::try_new(&self.package_id).unwrap_or_else(|| {
            PackageId::new(
                folder_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown"),
            )
        });
        if self.name.is_empty() {
            self.name = package_id.as_str().to_string();
        }
        dedup_preserve(&mut self.supported_versions);
        dedup_preserve(&mut self.load_after);
        dedup_preserve(&mut self.load_before);
        LocalModInfo {
            package_id,
            name: self.name,
            author: self.author,
            description: self.description,
            supported_versions: self.supported_versions,
            dependencies: self.dependencies,
            load_after: self.load_after,
            load_before: self.load_before,
            source,
            workshop_id,
            folder_path: folder_path.to_path_buf(),
            preview_image_path: None,
            disk_size: None,
            disk_time_updated: None,
        }
    }
}

pub fn parse_about_xml_for_version(
    raw: &str,
    source: ModSource,
    workshop_id: Option<u64>,
    folder_path: &Path,
    target_version: Option<&str>,
) -> Result<LocalModInfo> {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut acc = AboutXmlAcc::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                acc.on_start(String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase());
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                acc.on_end(&tag);
            }
            Ok(Event::Text(e)) => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                acc.on_text(&text);
            }
            Ok(Event::CData(e)) => {
                acc.on_text(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(acc.into_mod_info(source, workshop_id, folder_path, target_version))
}

/// Returns `Some(None)` inside `<modDependencies>`, `Some(Some("v1.7"))` inside
/// `<modDependenciesByVersion><v1.7>`, and `None` elsewhere.
fn dep_container_version(stack: &[String]) -> Option<Option<String>> {
    if stack.last().map(String::as_str) == Some("moddependencies") {
        return Some(None);
    }
    if stack.len() >= 2 && stack[stack.len() - 2] == "moddependenciesbyversion" {
        return Some(Some(stack[stack.len() - 1].clone()));
    }
    None
}

/// Given a stack ending in `li`, returns the version tag directly under `container`
/// (e.g. `["modmetadata", "loadafterbyversion", "v1.7", "li"]` -> `Some("v1.7")`).
fn version_child_of(stack: &[String], container: &str) -> Option<String> {
    let idx = stack.iter().position(|t| t == container)?;
    let ver = stack.get(idx + 1)?;
    if ver == "li" {
        None
    } else {
        Some(ver.clone())
    }
}
