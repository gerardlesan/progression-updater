use crate::diff::ActiveModItem;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

/// Ultra-fast fuzzy search over all active mods (~1,500+ items) using `nucleo-matcher`.
/// Matches against title, packageId, author, and Workshop ID. Returns indices into `active` sorted by score.
pub fn fuzzy_filter_active_mods(active: &[ActiveModItem], query: &str) -> Vec<usize> {
    let q = query.trim();
    if q.is_empty() {
        return (0..active.len()).collect();
    }

    let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
    let pattern = Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, usize)> = Vec::with_capacity(active.len().min(256));

    for (idx, item) in active.iter().enumerate() {
        let mut best: Option<u32> = None;

        // Score title (highest priority boost)
        if let Some(s) = pattern.score(Utf32Str::new(&item.title, &mut buf), &mut matcher) {
            best = Some(s.saturating_add(40));
        }
        // Score packageId
        if let Some(s) = pattern.score(Utf32Str::new(&item.package_id, &mut buf), &mut matcher) {
            best = Some(best.map_or(s, |prev| prev.max(s)));
        }
        // Score author
        if !item.author.is_empty()
            && let Some(s) = pattern.score(Utf32Str::new(&item.author, &mut buf), &mut matcher)
        {
            best = Some(best.map_or(s, |prev| prev.max(s)));
        }
        // Score workshop ID exact/prefix
        if let Some(wid) = item.workshop_id {
            let ws = wid.to_string();
            if let Some(s) = pattern.score(Utf32Str::new(&ws, &mut buf), &mut matcher) {
                best = Some(best.map_or(s, |prev| prev.max(s)));
            }
        }

        if let Some(score) = best {
            scored.push((score, idx));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::ModPreviewData;
    use crate::local_mods::ModSource;

    fn dummy_active(idx: usize, title: &str, pkg: &str, author: &str, wid: Option<u64>) -> ActiveModItem {
        ActiveModItem {
            load_order_index: idx,
            package_id: pkg.into(),
            title: title.into(),
            author: author.into(),
            source: ModSource::Workshop,
            workshop_id: wid,
            can_disable: true,
            in_upstream_pack: true,
            preview: ModPreviewData {
                key: pkg.into(),
                title: title.into(),
                workshop_id: wid,
                package_id: Some(pkg.into()),
                author: Some(author.into()),
                description: String::new(),
                source_label: "Workshop".into(),
                status_label: "Active".into(),
                change_kind: None,
                file_size: None,
                time_updated: None,
                subscriptions: None,
                supported_versions: vec![],
                tags: vec![],
                dependencies: vec![],
                warnings: vec![],
                preview_image_path: None,
                preview_url: None,
                workshop_url: None,
            },
        }
    }

    #[test]
    fn fuzzy_matches_title_pkg_author_and_id() {
        let items = vec![
            dummy_active(1, "Harmony", "brrainz.harmony", "Andreas Pardeike", Some(2009463077)),
            dummy_active(2, "Allow Tool", "unlimitedhugs.allowtool", "UnlimitedHugs", Some(761421485)),
            dummy_active(3, "Progression: Bionics", "ferny.progressionbionics", "Ferny", Some(3521299999)),
        ];

        assert_eq!(fuzzy_filter_active_mods(&items, ""), vec![0, 1, 2]);
        assert_eq!(fuzzy_filter_active_mods(&items, "alwtl"), vec![1]);
        assert_eq!(fuzzy_filter_active_mods(&items, "ferny"), vec![2]);
        assert_eq!(fuzzy_filter_active_mods(&items, "2009463"), vec![0]);
    }
}
