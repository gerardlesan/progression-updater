//! Architectural invariants enforced on every `cargo test` run via `syn` AST inspection.
//!
//! Structural constraints live here as executable checks rather than prose so violations
//! fail deterministically with actionable guidance to the right module.
//! If a rule here fights a legitimate change, do not bypass or suppress it —
//! ask the user to change the architectural decision.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, ExprCall, ExprMethodCall, ExprPath, ExprStruct, ImplItemFn, Item, ItemFn, ItemMod,
    ItemUse, Meta, Path as SynPath, TypePath, UseTree,
};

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

struct ParsedFile {
    rel: String,
    text: String,
    ast: syn::File,
    is_test_only_file: bool,
}

fn parse_all_src_files() -> Vec<ParsedFile> {
    let mut out = Vec::new();
    for path in rs_files(&src_root()) {
        let rel = rel_src(&path);
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let ast = syn::parse_file(&text)
            .unwrap_or_else(|e| panic!("failed to parse {rel} with syn: {e}"));
        let is_test_only_file = path.file_name().is_some_and(|n| n == "tests.rs");
        out.push(ParsedFile {
            rel,
            text,
            ast,
            is_test_only_file,
        });
    }
    out
}

fn is_cfg_test_attr(attr: &Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let mut found_test = false;
    let _ = attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("test") {
            found_test = true;
        }
        Ok(())
    });
    found_test
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(is_cfg_test_attr)
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::TraitAlias(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// Returns the 1-based line numbers belonging to `#[cfg(test)]` items in `file`.
fn test_item_lines(file: &syn::File) -> BTreeSet<usize> {
    struct TestLineCollector {
        lines: BTreeSet<usize>,
    }
    impl<'ast> Visit<'ast> for TestLineCollector {
        fn visit_item(&mut self, item: &'ast Item) {
            let attrs = item_attrs(item);
            if has_cfg_test(attrs) {
                let mut start = item.span().start().line;
                for attr in attrs {
                    start = start.min(attr.span().start().line);
                }
                let end = item.span().end().line;
                for line in start..=end {
                    self.lines.insert(line);
                }
                return;
            }
            visit::visit_item(self, item);
        }
    }
    let mut c = TestLineCollector {
        lines: BTreeSet::new(),
    };
    c.visit_file(file);
    c.lines
}

/// Returns production `(1-based line_no, text)` pairs for a file, excluding any
/// `#[cfg(test)]` items anywhere in the file (even if items follow `mod tests`).
fn prod_lines(file: &ParsedFile) -> Vec<(usize, String)> {
    if file.is_test_only_file {
        return Vec::new();
    }
    let skip = test_item_lines(&file.ast);
    file.text
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let line_no = idx + 1;
            (!skip.contains(&line_no)).then(|| (line_no, line.to_string()))
        })
        .collect()
}

/// Strips `//` comments outside string literals on a single line.
fn strip_line_comment(line: &str) -> &str {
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

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    for (idx, _) in haystack.match_indices(word) {
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_';
        let after = idx + wlen;
        let after_ok =
            after >= bytes.len() || !bytes[after].is_ascii_alphanumeric() && bytes[after] != b'_';
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// Every `*/tests.rs` file must only be declared under `#[cfg(test)] mod tests;`
/// in its sibling `mod.rs`, preventing production code from hiding in `tests.rs`.
#[test]
fn tests_rs_files_are_strictly_cfg_test_only() {
    let files = parse_all_src_files();
    let by_rel: HashMap<&str, &ParsedFile> = files.iter().map(|f| (f.rel.as_str(), f)).collect();
    let mut offenders = Vec::new();

    for f in &files {
        if !f.is_test_only_file {
            continue;
        }
        let parent_mod = match f.rel.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/mod.rs"),
            None => "lib.rs".to_string(),
        };
        let Some(parent) = by_rel.get(parent_mod.as_str()) else {
            offenders.push(format!(
                "  {}: missing parent module `{parent_mod}`",
                f.rel
            ));
            continue;
        };
        let mut found_cfg_test = false;
        let mut found_unconditional = false;
        for item in &parent.ast.items {
            if let Item::Mod(ItemMod {
                attrs,
                ident,
                content: None,
                ..
            }) = item
                && ident == "tests"
            {
                if has_cfg_test(attrs) {
                    found_cfg_test = true;
                } else {
                    found_unconditional = true;
                }
            }
        }
        if found_unconditional || !found_cfg_test {
            offenders.push(format!(
                "  {}: `{parent_mod}` must declare `#[cfg(test)] mod tests;`",
                f.rel
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "test-only files not gated by #[cfg(test)]:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn folder_mod_rs_layout_enforced() {
    let mut offenders = Vec::new();
    for path in rs_files(&src_root()) {
        if path.file_name().is_some_and(|n| n == "mod.rs") {
            continue;
        }
        let sibling_dir = path.with_extension("");
        if sibling_dir.is_dir() {
            offenders.push(format!(
                "  {} exists alongside directory {}/ — use {}/mod.rs instead",
                rel_src(&path),
                rel_src(&sibling_dir),
                rel_src(&sibling_dir)
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "folder/mod.rs layout violation:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_production_file_exceeds_800_lines() {
    const MAX_PROD_LINES: usize = 800;
    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        let lines = prod_lines(&f);
        if lines.len() > MAX_PROD_LINES {
            offenders.push(format!(
                "  {} ({} prod lines > {MAX_PROD_LINES}) — split into folder/mod.rs",
                f.rel,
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
fn no_production_function_exceeds_250_lines() {
    const MAX_FN_LINES: usize = 250;
    struct FnLenChecker<'a> {
        rel: &'a str,
        offenders: &'a mut Vec<String>,
    }
    impl<'ast> Visit<'ast> for FnLenChecker<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if has_cfg_test(item_attrs(item)) {
                return;
            }
            visit::visit_item(self, item);
        }
        fn visit_item_fn(&mut self, f: &'ast ItemFn) {
            if has_cfg_test(&f.attrs) {
                return;
            }
            let start = f.sig.span().start().line;
            let end = f.block.span().end().line;
            let len = end.saturating_sub(start) + 1;
            if len > MAX_FN_LINES {
                self.offenders.push(format!(
                    "  {}:{start} fn {} ({len} lines > {MAX_FN_LINES})",
                    self.rel, f.sig.ident
                ));
            }
            visit::visit_item_fn(self, f);
        }
        fn visit_impl_item_fn(&mut self, f: &'ast ImplItemFn) {
            if has_cfg_test(&f.attrs) {
                return;
            }
            let start = f.sig.span().start().line;
            let end = f.block.span().end().line;
            let len = end.saturating_sub(start) + 1;
            if len > MAX_FN_LINES {
                self.offenders.push(format!(
                    "  {}:{start} fn {} ({len} lines > {MAX_FN_LINES})",
                    self.rel, f.sig.ident
                ));
            }
            visit::visit_impl_item_fn(self, f);
        }
    }

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file {
            continue;
        }
        let mut checker = FnLenChecker {
            rel: &f.rel,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "production functions exceed the hard {MAX_FN_LINES}-line AST limit (Clippy enforces 120 in CI):\n{}",
        offenders.join("\n")
    );
}

fn collect_use_tree_roots(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<(usize, Vec<String>)>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            collect_use_tree_roots(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Name(n) => {
            let mut full = prefix.clone();
            full.push(n.ident.to_string());
            out.push((n.span().start().line, full));
        }
        UseTree::Rename(r) => {
            let mut full = prefix.clone();
            full.push(r.ident.to_string());
            out.push((r.span().start().line, full));
        }
        UseTree::Glob(g) => {
            let mut full = prefix.clone();
            full.push("*".to_string());
            out.push((g.span().start().line, full));
        }
        UseTree::Group(g) => {
            for item in &g.items {
                collect_use_tree_roots(item, prefix, out);
            }
        }
    }
}

#[test]
fn domain_dag_is_acyclic_and_respected() {
    let allowed_deps: HashMap<&str, &[&str]> = HashMap::from([
        ("app_meta", &[][..]),
        ("util", &[][..]),
        ("model", &["app_meta", "util"][..]),
        ("platform", &["app_meta", "util", "model"][..]),
        ("rimworld", &["app_meta", "util", "model", "platform"][..]),
        ("steam", &["app_meta", "util", "model", "platform"][..]),
        ("safety", &["app_meta", "util", "model", "platform", "rimworld"][..]),
        (
            "core",
            &["app_meta", "util", "model", "platform", "rimworld", "steam", "safety"][..],
        ),
        (
            "ui",
            &[
                "app_meta", "util", "model", "platform", "rimworld", "steam", "safety", "core",
            ][..],
        ),
    ]);

    struct ImportChecker<'a> {
        rel: &'a str,
        domain: &'a str,
        allowed: &'a [&'a str],
        all_domains: &'a HashMap<&'a str, &'a [&'a str]>,
        offenders: &'a mut Vec<String>,
    }

    impl ImportChecker<'_> {
        fn check_segments(&mut self, line: usize, segs: &[String]) {
            if segs.first().map(String::as_str) == Some("gpui_kit") && self.domain != "ui" {
                self.offenders.push(format!(
                    "  {}:{line}: non-UI domain `{}` must not depend on `gpui_kit`",
                    self.rel, self.domain
                ));
                return;
            }
            if segs.first().map(String::as_str) == Some("crate")
                && let Some(target) = segs.get(1).map(String::as_str)
                && self.all_domains.contains_key(target)
                && target != self.domain
                && !self.allowed.contains(&target)
            {
                self.offenders.push(format!(
                    "  {}:{line}: `{}` must not depend on `crate::{target}` (allowed: {:?})",
                    self.rel, self.domain, self.allowed
                ));
            }
        }

        fn check_syn_path(&mut self, path: &SynPath) {
            let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            self.check_segments(path.span().start().line, &segs);
        }
    }

    impl<'ast> Visit<'ast> for ImportChecker<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if has_cfg_test(item_attrs(item)) {
                return;
            }
            visit::visit_item(self, item);
        }
        fn visit_item_use(&mut self, u: &'ast ItemUse) {
            if has_cfg_test(&u.attrs) {
                return;
            }
            let mut prefix = Vec::new();
            let mut expanded = Vec::new();
            collect_use_tree_roots(&u.tree, &mut prefix, &mut expanded);
            for (line, segs) in expanded {
                self.check_segments(line, &segs);
            }
        }
        fn visit_expr_path(&mut self, p: &'ast ExprPath) {
            self.check_syn_path(&p.path);
            visit::visit_expr_path(self, p);
        }
        fn visit_type_path(&mut self, p: &'ast TypePath) {
            self.check_syn_path(&p.path);
            visit::visit_type_path(self, p);
        }
    }

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file || f.rel == "lib.rs" || f.rel == "main.rs" {
            continue;
        }
        let domain = f
            .rel
            .split('/')
            .next()
            .unwrap_or("")
            .trim_end_matches(".rs");
        let Some(&allowed) = allowed_deps.get(domain) else {
            offenders.push(format!(
                "  {}: unknown top-level domain `{domain}` — register it in tests/architecture.rs",
                f.rel
            ));
            continue;
        };
        let mut checker = ImportChecker {
            rel: &f.rel,
            domain,
            allowed,
            all_domains: &allowed_deps,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "domain DAG violations:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_wildcard_super_or_internal_glob_imports() {
    struct GlobChecker<'a> {
        rel: &'a str,
        offenders: &'a mut Vec<String>,
    }
    impl<'ast> Visit<'ast> for GlobChecker<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if has_cfg_test(item_attrs(item)) {
                return;
            }
            visit::visit_item(self, item);
        }
        fn visit_item_use(&mut self, u: &'ast ItemUse) {
            if has_cfg_test(&u.attrs) {
                return;
            }
            let mut prefix = Vec::new();
            let mut expanded = Vec::new();
            collect_use_tree_roots(&u.tree, &mut prefix, &mut expanded);
            for (line, segs) in expanded {
                if segs.last().map(String::as_str) != Some("*") {
                    continue;
                }
                let path_str = segs.join("::");
                let allowed_external = path_str == "gpui_kit::*"
                    || path_str == "windows_sys::Win32::System::Console::*";
                if !allowed_external {
                    self.offenders.push(format!(
                        "  {}:{line}: wildcard import `use {path_str};` is forbidden in production code — use explicit imports",
                        self.rel
                    ));
                }
            }
        }
    }

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file {
            continue;
        }
        let mut checker = GlobChecker {
            rel: &f.rel,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "wildcard imports found in production code:\n{}",
        offenders.join("\n")
    );
}

const BANNED_SUPPRESSION_LINTS: &[&str] = &[
    "dead_code",
    "unused_imports",
    "unused_variables",
    "unreachable_code",
    "clippy::all",
    "clippy::too_many_lines",
    "clippy::too_many_arguments",
    "clippy::cognitive_complexity",
    "clippy::unwrap_used",
    "clippy::expect_used",
    "clippy::todo",
    "clippy::dbg_macro",
];
const VAGUE_SUPPRESSION_REASONS: &[&str] = &[
    "temporary",
    "temp",
    "todo",
    "small",
    "later",
    "fixme",
    "hack",
    "quick",
];

fn inspect_lint_list(
    rel: &str,
    line: usize,
    attr_name: &str,
    meta: &Meta,
    offenders: &mut Vec<String>,
) {
    let Meta::List(list) = meta else { return };
    let tokens_str = list.tokens.to_string();
    let compact: String = tokens_str.chars().filter(|c| !c.is_whitespace()).collect();
    for lint in BANNED_SUPPRESSION_LINTS {
        if compact.contains(lint) {
            offenders.push(format!(
                "  {rel}:{line}: `{attr_name}({lint})` is forbidden in production code — fix the root cause"
            ));
            return;
        }
    }
    let mut reason: Option<String> = None;
    let _ = list.parse_nested_meta(|nested| {
        if nested.path.is_ident("reason")
            && let Ok(val) = nested.value()
            && let Ok(lit) = val.parse::<syn::LitStr>()
        {
            reason = Some(lit.value());
        }
        Ok(())
    });
    match reason {
        None => offenders.push(format!(
            "  {rel}:{line}: `{attr_name}(...)` requires an explicit `reason = \"...\"` explaining the permanent invariant"
        )),
        Some(r) => {
            let lower = r.to_ascii_lowercase();
            if let Some(bad) = VAGUE_SUPPRESSION_REASONS
                .iter()
                .find(|w| contains_ascii_word(&lower, w))
            {
                offenders.push(format!(
                    "  {rel}:{line}: `{attr_name}` reason contains vague word `{bad}` — fix the code instead"
                ));
            }
        }
    }
}

struct SuppressionAttrChecker<'a> {
    rel: &'a str,
    offenders: &'a mut Vec<String>,
}

impl SuppressionAttrChecker<'_> {
    fn check_attr(&mut self, attr: &Attribute) {
        let line = attr.span().start().line;
        if attr.path().is_ident("allow") {
            inspect_lint_list(self.rel, line, "allow", &attr.meta, self.offenders);
        } else if attr.path().is_ident("expect") {
            inspect_lint_list(self.rel, line, "expect", &attr.meta, self.offenders);
        } else if attr.path().is_ident("cfg_attr")
            && let Meta::List(list) = &attr.meta
        {
            let mut idx = 0usize;
            let _ = list.parse_nested_meta(|nested| {
                if idx > 0
                    && (nested.path.is_ident("allow") || nested.path.is_ident("expect"))
                {
                    let name = nested
                        .path
                        .get_ident()
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    let inner_tokens = nested
                        .input
                        .parse::<proc_macro2::TokenStream>()
                        .unwrap_or_default();
                    let synth: syn::Result<Meta> =
                        syn::parse_str(&format!("{name}{inner_tokens}"));
                    if let Ok(m) = synth {
                        inspect_lint_list(self.rel, line, &name, &m, self.offenders);
                    } else {
                        self.offenders.push(format!(
                            "  {}:{line}: `cfg_attr(..., {name}(...))` is forbidden without a valid permanent reason",
                            self.rel
                        ));
                    }
                }
                idx += 1;
                Ok(())
            });
        }
    }
}

impl<'ast> Visit<'ast> for SuppressionAttrChecker<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        if has_cfg_test(item_attrs(item)) {
            return;
        }
        visit::visit_item(self, item);
    }
    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        self.check_attr(attr);
        visit::visit_attribute(self, attr);
    }
}

#[test]
fn no_unjustified_allow_or_expect_suppressions() {
    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file {
            continue;
        }
        let mut checker = SuppressionAttrChecker {
            rel: &f.rel,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "forbidden or unjustified lint suppressions:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn os_cfg_stays_in_leaf_files() {
    const ALLOWED: &[&str] = &[
        "main.rs",
        "platform/paths.rs",
        "platform/process.rs",
        "steam/ugc/mod.rs",
    ];
    const OS_TOKENS: &[&str] = &["windows", "unix", "linux", "macos", "target_os"];

    struct OsCfgChecker<'a> {
        rel: &'a str,
        offenders: &'a mut Vec<String>,
    }
    impl<'ast> Visit<'ast> for OsCfgChecker<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if has_cfg_test(item_attrs(item)) {
                return;
            }
            visit::visit_item(self, item);
        }
        fn visit_attribute(&mut self, attr: &'ast Attribute) {
            if (attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr"))
                && let Meta::List(list) = &attr.meta
            {
                let tokens = list.tokens.to_string();
                if let Some(tok) = OS_TOKENS.iter().find(|t| contains_ascii_word(&tokens, t)) {
                    self.offenders.push(format!(
                        "  {}:{}: OS-specific cfg (`{tok}`) belongs in platform/ or steam/ugc/mod.rs",
                        self.rel,
                        attr.span().start().line
                    ));
                }
            }
            visit::visit_attribute(self, attr);
        }
    }

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file || ALLOWED.contains(&f.rel.as_str()) {
            continue;
        }
        let mut checker = OsCfgChecker {
            rel: &f.rel,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "OS cfg leaked out of leaf files:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn single_source_of_truth_patterns() {
    let rules: &[(&str, &[&str], &str)] = &[
        (
            "strip_suffix(\"_steam\")",
            &["model/ids.rs"],
            "use crate::model::ids::{active_spelling, set_contains_package, strip_steam_suffix}",
        ),
        (
            "strip_prefix('\\u{feff}')",
            &["util/xml.rs"],
            "use crate::util::xml::strip_bom",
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
            "appmanifest_{",
            &["platform/paths.rs"],
            "use ResolvedPaths::appmanifest_path()",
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
            &["util/fs.rs"],
            "use crate::util::fs::find_child_ci",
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
        (
            "by_package_id.get(",
            &["rimworld/local_mods/mod.rs"],
            "use LocalModIndex::get_by_package(&PackageId) so _steam twins resolve consistently",
        ),
        (
            "by_package_id.contains_key(",
            &["rimworld/local_mods/mod.rs"],
            "use LocalModIndex::get_by_package(&PackageId).is_some() so _steam twins resolve consistently",
        ),
    ];

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        for (n, raw) in prod_lines(&f) {
            let code = strip_line_comment(&raw);
            for (needle, allowed, advice) in rules {
                if code.contains(needle) && !allowed.contains(&f.rel.as_str()) {
                    offenders.push(format!("  {}:{n}: found `{needle}` — {advice}", f.rel));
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

fn expr_is_raw_px(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Call(c) => {
            if let syn::Expr::Path(p) = &*c.func {
                p.path.segments.last().is_some_and(|s| s.ident == "px")
            } else {
                false
            }
        }
        syn::Expr::Lit(_) => true,
        _ => false,
    }
}

/// GPUI cannot clip to a rounded shape, so every UI radius must go through
/// `theme::shape::Round` / `Shape::flush` (except `.rounded_full()` for circular pills).
#[test]
fn ui_sets_radii_only_through_round() {
    struct RadiusChecker<'a> {
        rel: &'a str,
        offenders: &'a mut Vec<String>,
    }
    impl<'ast> Visit<'ast> for RadiusChecker<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if has_cfg_test(item_attrs(item)) {
                return;
            }
            visit::visit_item(self, item);
        }
        fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
            let name = call.method.to_string();
            if name.starts_with("rounded") && name != "rounded_full" {
                self.offenders.push(format!(
                    "  {}:{}: raw `.{name}(...)` — use `Shape::round`/`Shape::flush` and `Round`",
                    self.rel,
                    call.method.span().start().line
                ));
            } else if name == "corner_radii" && call.args.iter().any(expr_is_raw_px) {
                self.offenders.push(format!(
                    "  {}:{}: raw `.corner_radii(px(...))` — pass a `Round` value instead",
                    self.rel,
                    call.method.span().start().line
                ));
            }
            visit::visit_expr_method_call(self, call);
        }
        fn visit_expr_call(&mut self, call: &'ast ExprCall) {
            if let syn::Expr::Path(p) = &*call.func {
                let segs: Vec<String> =
                    p.path.segments.iter().map(|s| s.ident.to_string()).collect();
                if segs.ends_with(&["Corners".to_string(), "all".to_string()])
                    && call.args.iter().any(expr_is_raw_px)
                {
                    self.offenders.push(format!(
                        "  {}:{}: raw `Corners::all(px(...))` — pass a `Round` value instead",
                        self.rel,
                        p.span().start().line
                    ));
                }
            }
            visit::visit_expr_call(self, call);
        }
        fn visit_expr_struct(&mut self, s: &'ast ExprStruct) {
            if s.path.segments.last().is_some_and(|seg| seg.ident == "Corners") && s.rest.is_none() {
                self.offenders.push(format!(
                    "  {}:{}: raw `Corners {{ ... }}` — use `Round` from `ui/theme/shape.rs`",
                    self.rel,
                    s.span().start().line
                ));
            }
            visit::visit_expr_struct(self, s);
        }
    }

    let mut offenders = Vec::new();
    for f in parse_all_src_files() {
        if f.is_test_only_file || !f.rel.starts_with("ui/") || f.rel == "ui/theme/shape.rs" {
            continue;
        }
        let mut checker = RadiusChecker {
            rel: &f.rel,
            offenders: &mut offenders,
        };
        checker.visit_file(&f.ast);
    }
    assert!(
        offenders.is_empty(),
        "UI sets radii outside `theme::shape::Round`:\n{}",
        offenders.join("\n")
    );
}
