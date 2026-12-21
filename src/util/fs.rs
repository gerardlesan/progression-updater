//! Filesystem traversal and case-insensitive lookup helpers shared across domains.

use std::fs;
use std::path::{Path, PathBuf};

/// Finds a direct child entry in `dir` matching `target_lower` ASCII case-insensitively.
pub fn find_child_ci(dir: &Path, target_lower: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case(target_lower) {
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

/// Recursively walks `dir`, invoking `on_file` in sorted path order for every
/// file matching `ext_lower`.
pub fn collect_files_by_ext(dir: &Path, ext_lower: &str, on_file: &mut impl FnMut(PathBuf)) {
    let mut found = Vec::new();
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
                .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext_lower))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    for path in found {
        on_file(path);
    }
}

/// Recursively sums file sizes under `dir`, returning `None` if empty or unreadable.
pub fn dir_size_bytes(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    (total > 0).then_some(total)
}

/// Locates `About/About.xml` inside a mod folder (case-insensitively on Linux).
pub fn find_about_xml(mod_dir: &Path) -> Option<PathBuf> {
    let fast = mod_dir.join("About").join("About.xml");
    if fast.is_file() {
        return Some(fast);
    }
    let about_dir = find_child_ci(mod_dir, "about")?;
    find_child_ci(&about_dir, "about.xml").filter(|p| p.is_file())
}
