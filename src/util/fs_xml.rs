//! Small filesystem and lenient XML helpers shared by mod/safety parsers.

use std::fs;
use std::path::{Path, PathBuf};

/// Strips a leading UTF-8 BOM if present.
pub fn strip_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{feff}').unwrap_or(raw)
}

/// Finds a direct child entry in `dir` matching `target_lower` ASCII case-insensitively.
pub fn find_child_ci(dir: &Path, target_lower: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && name.eq_ignore_ascii_case(target_lower)
        {
            return Some(entry.path());
        }
    }
    None
}

/// Lists direct subdirectories of `dir`, sorted lexicographically.
pub fn read_dir_sorted(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Recursively walks `dir`, invoking `on_file` for every file matching `ext_lower`.
pub fn collect_files_by_ext(dir: &Path, ext_lower: &str, on_file: &mut impl FnMut(PathBuf)) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext_lower))
            {
                on_file(path);
            }
        }
    }
}

/// Leniently unwinds an XML tag stack to the nearest matching ancestor.
pub fn unwind_tag_stack(stack: &mut Vec<String>, tag: &str) {
    if let Some(pos) = stack.iter().rposition(|t| t == tag) {
        stack.truncate(pos);
    } else {
        stack.pop();
    }
}
