//! Architectural invariants enforced on every `cargo test` run.
//!
//! Instead of relying on prose rules in `AGENTS.md`, structural constraints live
//! here so violations fail deterministically with guidance to the right module.
//! If a rule here fights a legitimate change, do not bypass or suppress it —
//! ask the user to change the architectural decision.

use std::fs;
use std::path::{Path, PathBuf};

fn src_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn rel_src(path: &Path) -> String {
    path.strip_prefix(src_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn prod_lines(path: &Path) -> Vec<(usize, String)> {
    if path.file_name().is_some_and(|n| n == "tests.rs") {
        return Vec::new();
    }
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let stop = lines
        .iter()
        .enumerate()
        .position(|(i, l)| {
            l.trim() == "#[cfg(test)]"
                && lines
                    .get(i + 1)
                    .is_some_and(|n| n.trim_start().starts_with("mod tests"))
        })
        .unwrap_or(lines.len());
    lines[..stop]
        .iter()
        .enumerate()
        .map(|(i, l)| (i + 1, (*l).to_string()))
        .collect()
}

fn strip_line_comment(line: &str) -> &str {
    // Keep URLs/strings simple: strip `//` outside quotes on single line.
    let mut in_str = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
    }
    line
}

#[test]
fn no_production_file_exceeds_800_lines() {
    const MAX_PROD_LINES: usize = 800;
    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let lines = prod_lines(&path);
        if lines.len() > MAX_PROD_LINES {
            offenders.push(format!(
                "  {} ({} prod lines > {MAX_PROD_LINES}) — split into folder/mod.rs",
                rel_src(&path),
                lines.len()
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "production files exceed the {MAX_PROD_LINES}-line cap:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_production_function_exceeds_400_lines() {
    const MAX_FN_LINES: usize = 400;
    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let lines = prod_lines(&path);
        let mut depth: i32 = 0;
        let mut fn_start: Option<(usize, String, i32)> = None;
        for (n, raw) in &lines {
            let code = strip_line_comment(raw);
            let trimmed = code.trim();
            if fn_start.is_none()
                && depth <= 1
                && !trimmed.ends_with(';')
                && (trimmed.starts_with("fn ")
                    || trimmed.starts_with("pub fn ")
                    || trimmed.starts_with("pub(crate) fn ")
                    || trimmed.starts_with("pub(super) fn "))
            {
                let name = trimmed
                    .split("fn ")
                    .nth(1)
                    .and_then(|r| r.split(['(', '<']).next())
                    .unwrap_or("?")
                    .to_string();
                fn_start = Some((*n, name, depth));
            }
            let opens = code.chars().filter(|&c| c == '{').count() as i32;
            let closes = code.chars().filter(|&c| c == '}').count() as i32;
            depth += opens - closes;
            if let Some((start, ref name, base_depth)) = fn_start
                && depth <= base_depth
                && (opens > 0 || closes > 0)
            {
                let len = n - start + 1;
                if len > MAX_FN_LINES {
                    offenders.push(format!(
                        "  {}:{start} fn {name} ({len} lines > {MAX_FN_LINES}) — extract cohesive helpers",
                        rel_src(&path)
                    ));
                }
                fn_start = None;
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "production functions exceed the hard {MAX_FN_LINES}-line limit (Clippy warns at 120):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn domain_boundaries_are_respected() {
    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let rel = rel_src(&path);
        let domain = rel.split('/').next().unwrap_or("");
        for (n, raw) in prod_lines(&path) {
            let code = strip_line_comment(&raw);
            if domain == "util" {
                for forbidden in [
                    "crate::core",
                    "crate::platform",
                    "crate::rimworld",
                    "crate::safety",
                    "crate::steam",
                    "crate::ui",
                ] {
                    if code.contains(forbidden) {
                        offenders.push(format!("  {rel}:{n}: util must not import {forbidden}"));
                    }
                }
            }
            if domain != "ui" && rel != "main.rs" {
                if code.contains("crate::ui") {
                    offenders.push(format!(
                        "  {rel}:{n}: non-UI production code must not import crate::ui"
                    ));
                }
                if code.contains("gpui_kit") {
                    offenders.push(format!(
                        "  {rel}:{n}: non-UI production code must not import gpui_kit"
                    ));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "layer boundary violations:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn single_source_of_truth_patterns() {
    let rules: &[(&str, &[&str], &str)] = &[
        (
            "strip_suffix(\"_steam\")",
            &["safety/load_folders.rs"],
            "use safety::load_folders::pkg_is_active / active_spelling",
        ),
        (
            "strip_prefix('\\u{feff}')",
            &["util/fs_xml.rs"],
            "use crate::util::fs_xml::strip_bom",
        ),
        (
            "impl ImageCache for",
            &["ui/widgets/image_cache.rs"],
            "reuse crate::ui::widgets::LruImageCache",
        ),
        (
            "appworkshop_{",
            &["platform/paths.rs"],
            "use ResolvedPaths::appworkshop_acf_path()",
        ),
        (
            "env_remove(\"SteamAppId\")",
            &["platform/process.rs"],
            "use crate::platform::process::spawn_detached",
        ),
        (
            "available_parallelism()",
            &["util/parallel.rs"],
            "use crate::util::parallel::parallel_map",
        ),
        (
            "fn find_child_ci(",
            &["util/fs_xml.rs"],
            "use crate::util::fs_xml::find_child_ci",
        ),
        (
            "fn parse_version_key(",
            &["util/version.rs"],
            "use crate::util::version::parse_version_key",
        ),
        (
            "fn pick_version_bucket",
            &["util/version.rs"],
            "use crate::util::version::pick_version_bucket",
        ),
        (
            "Command::new(",
            &["platform/process.rs"],
            "use crate::platform::process::hidden_command",
        ),
    ];

    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let rel = rel_src(&path);
        for (n, raw) in prod_lines(&path) {
            let code = strip_line_comment(&raw);
            for (needle, allowed, advice) in rules {
                if code.contains(needle) && !allowed.contains(&rel.as_str()) {
                    offenders.push(format!("  {rel}:{n}: found `{needle}` — {advice}"));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "duplicate patterns detected:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_unjustified_allow_or_expect_suppressions() {
    let banned_lints = [
        "dead_code",
        "unused_imports",
        "unused_variables",
        "unreachable_code",
        "clippy::too_many_lines",
        "clippy::cognitive_complexity",
        "clippy::todo",
        "clippy::dbg_macro",
    ];
    let allowed_existing = [
        ("platform/process.rs", "#[allow(unused_mut)]"),
        ("core/diff.rs", "#[allow(clippy::too_many_arguments)]"),
        ("ui/discovery/paint.rs", "#[allow(clippy::too_many_arguments)]"),
    ];
    let vague_reasons = [
        "temporary",
        "temp",
        "todo",
        "small",
        "later",
        "fixme",
        "hack",
        "quick",
    ];

    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let rel = rel_src(&path);
        for (n, raw) in prod_lines(&path) {
            let trimmed = strip_line_comment(&raw).trim();
            if !(trimmed.starts_with("#[allow(") || trimmed.starts_with("#[expect(")) {
                continue;
            }
            if allowed_existing
                .iter()
                .any(|(file, attr)| *file == rel && trimmed == *attr)
            {
                continue;
            }
            if let Some(lint) = banned_lints.iter().find(|l| trimmed.contains(**l)) {
                offenders.push(format!(
                    "  {rel}:{n}: suppressing `{lint}` is forbidden — fix the code instead"
                ));
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if let Some(bad) = vague_reasons.iter().find(|r| lower.contains(**r)) {
                offenders.push(format!(
                    "  {rel}:{n}: suppression contains vague reason `{bad}` — fix the code instead"
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "forbidden lint suppressions:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn os_cfg_stays_in_leaf_files() {
    let allowed = [
        "main.rs",
        "platform/paths.rs",
        "platform/process.rs",
        "steam/ugc/mod.rs",
    ];
    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        let rel = rel_src(&path);
        if allowed.contains(&rel.as_str()) {
            continue;
        }
        for (n, raw) in prod_lines(&path) {
            let code = strip_line_comment(&raw);
            if code.contains("cfg(windows)") || code.contains("cfg(not(windows))") {
                offenders.push(format!(
                    "  {rel}:{n}: OS-specific cfg belongs in platform/ or steam/ugc/mod.rs"
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "OS cfg leaked out of leaf files:\n{}",
        offenders.join("\n")
    );
}
