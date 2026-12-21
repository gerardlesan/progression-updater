//! Parsing and fallback selection for RimWorld `MAJOR.MINOR` version tags.

use std::collections::BTreeMap;

/// Parses `"1.6"`, `"v1.7"`, `"V1.5"` into `(major, minor)`, returning `(0, 0)` on invalid input.
pub fn parse_version_key(tag: &str) -> (u32, u32) {
    let stripped = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = stripped.split('.');
    let Some(major) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return (0, 0);
    };
    let Some(minor) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return (0, 0);
    };
    (major, minor)
}

/// Selects the bucket matching `target_version` (exact match, else highest `<= target`,
/// else highest overall).
pub fn pick_version_bucket<'a, T>(
    buckets: &'a BTreeMap<String, Vec<T>>,
    target_version: Option<&str>,
) -> Option<&'a Vec<T>> {
    if buckets.is_empty() {
        return None;
    }
    if let Some(target) = target_version {
        let target_key = parse_version_key(target);
        if let Some((_, list)) = buckets
            .iter()
            .find(|(k, _)| parse_version_key(k) == target_key)
        {
            return Some(list);
        }
        if let Some((_, list)) = buckets
            .iter()
            .filter(|(k, _)| parse_version_key(k) <= target_key)
            .max_by_key(|(k, _)| parse_version_key(k))
        {
            return Some(list);
        }
    }
    buckets
        .iter()
        .max_by_key(|(k, _)| parse_version_key(k))
        .map(|(_, list)| list)
}
