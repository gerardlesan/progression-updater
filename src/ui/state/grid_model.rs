use super::Selection;
use crate::core::diff::DiffSnapshot;
use crate::core::state_store::ChangeKind;
use crate::model::ids::PackageId;
use crate::rimworld::local_mods::ModSource;
use crate::safety::{SafetyReport, SafetyTier};
use gpui_kit::SharedString;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// The three views of the main window, in tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Delta,
    Hidden,
    Disabled,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Delta, Tab::Hidden, Tab::Disabled];

    pub fn grid(self) -> GridKind {
        match self {
            Tab::Delta => GridKind::Delta,
            Tab::Hidden => GridKind::Hidden,
            Tab::Disabled => GridKind::Disabled,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Tab::Delta => 0,
            Tab::Hidden => 1,
            Tab::Disabled => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Delta => "Delta",
            Tab::Hidden => "Hidden",
            Tab::Disabled => "Disabled",
        }
    }
}

/// Every grid in the app: the three tabs plus the Entire List popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GridKind {
    Delta,
    Hidden,
    Disabled,
    Entire,
}

impl GridKind {
    pub const ALL: [GridKind; 4] = [
        GridKind::Delta,
        GridKind::Hidden,
        GridKind::Disabled,
        GridKind::Entire,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            GridKind::Delta => "delta",
            GridKind::Hidden => "hidden",
            GridKind::Disabled => "disabled",
            GridKind::Entire => "entire",
        }
    }

    pub fn columns(self) -> &'static [Column] {
        match self {
            GridKind::Delta => &[
                Column::Change,
                Column::Title,
                Column::Safety,
                Column::Author,
                Column::Size,
                Column::Updated,
            ],
            GridKind::Hidden => &[
                Column::Change,
                Column::Title,
                Column::Safety,
                Column::Author,
                Column::Status,
                Column::Updated,
            ],
            GridKind::Disabled => &[
                Column::Source,
                Column::Title,
                Column::Author,
                Column::Pack,
                Column::Updated,
            ],
            GridKind::Entire => &[
                Column::LoadOrder,
                Column::Source,
                Column::Title,
                Column::Author,
                Column::Pack,
                Column::Updated,
            ],
        }
    }

    pub fn default_sort(self) -> SortSpec {
        let column = match self {
            GridKind::Delta | GridKind::Hidden => Column::Change,
            GridKind::Disabled => Column::Title,
            GridKind::Entire => Column::LoadOrder,
        };
        SortSpec {
            column,
            descending: false,
        }
    }

    /// Rows can be dragged out of these grids onto a tab.
    pub fn draggable(self) -> bool {
        matches!(self, GridKind::Delta | GridKind::Hidden)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    LoadOrder,
    Change,
    Source,
    Title,
    Safety,
    Author,
    Pack,
    Status,
    Size,
    Updated,
}

impl Column {
    pub fn label(self) -> &'static str {
        match self {
            Column::LoadOrder => "#",
            Column::Change => "",
            Column::Source => "",
            Column::Title => "Title",
            Column::Safety => "Safety",
            Column::Author => "Author",
            Column::Pack => "Pack",
            Column::Status => "Status",
            Column::Size => "Size",
            Column::Updated => "Last Updated",
        }
    }

    /// What an icon-only header means, for its tooltip.
    pub fn description(self) -> &'static str {
        match self {
            Column::LoadOrder => "Load order",
            Column::Change => "Addition or removal",
            Column::Source => "Workshop, local, DLC, or missing",
            Column::Title => "Title",
            Column::Safety => "Removal safety confidence",
            Column::Author => "Author",
            Column::Pack => "Part of the Progression pack",
            Column::Status => "Whether the change is still pending",
            Column::Size => "Download size",
            Column::Updated => "Last updated on the Workshop",
        }
    }

    /// Fixed width in pixels; `None` is the flexible title column.
    pub fn width(self) -> Option<f32> {
        match self {
            Column::LoadOrder => Some(52.),
            Column::Change | Column::Source => Some(40.),
            Column::Title => None,
            Column::Safety => Some(104.),
            Column::Author => Some(150.),
            Column::Pack => Some(56.),
            Column::Status => Some(86.),
            Column::Size => Some(82.),
            Column::Updated => Some(108.),
        }
    }

    pub fn align_end(self) -> bool {
        matches!(self, Column::Size | Column::LoadOrder)
    }

    pub fn centered(self) -> bool {
        matches!(
            self,
            Column::Change | Column::Source | Column::Pack | Column::Safety
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortSpec {
    pub column: Column,
    pub descending: bool,
}

impl SortSpec {
    /// Header click: same column flips direction, a new column sorts ascending.
    pub fn clicked(self, column: Column) -> SortSpec {
        if self.column == column {
            SortSpec {
                column,
                descending: !self.descending,
            }
        } else {
            SortSpec {
                column,
                descending: false,
            }
        }
    }
}

/// One row of a grid, flattened from the diff snapshot.
/// Uses `SharedString` for display fields so 100fps row rendering is zero-copy.
#[derive(Debug, Clone)]
pub struct GridRow {
    /// Selection identity: the Workshop ID for Delta and Hidden, the packageId otherwise.
    pub key: SharedString,
    /// Preview pane identity (`ws:<wid>` or `pkg:<pkg>`), cached to avoid per-row lookups.
    pub preview_key: SharedString,
    /// Index into the snapshot list the row came from.
    pub src_idx: usize,
    pub title: SharedString,
    pub title_lower: String,
    pub author: SharedString,
    pub change: Option<ChangeKind>,
    pub source: Option<ModSource>,
    pub in_pack: bool,
    pub load_order: Option<usize>,
    pub size: Option<u64>,
    pub updated: Option<i64>,
    pub has_warning: bool,
    /// True for Delta removals and still-active Hidden removals.
    pub eligible_for_safety: bool,
    /// Computed removal safety tier (when available for eligible removal rows).
    pub safety: Option<SafetyTier>,
    /// Hidden rows that are no longer part of the delta.
    pub settled: bool,
    /// Core and DLC rows in the Entire List cannot be disabled.
    pub locked: bool,
    pub workshop_id: Option<u64>,
    pub package_id: Option<PackageId>,
}

/// Canonical rule deciding whether a row/preview receives a removal safety score:
/// Delta removals, or Hidden removals that are still active in `ModsConfig.xml`.
pub fn is_removal_safety_eligible(kind: ChangeKind, is_active: bool) -> bool {
    kind == ChangeKind::Remove && is_active
}

/// Rows of one grid plus the visible order (sorted, and filtered for the Entire List).
#[derive(Debug, Clone)]
pub struct GridData {
    pub rows: Vec<GridRow>,
    pub order: Vec<usize>,
    pub sort: SortSpec,
}

impl GridData {
    pub fn new(kind: GridKind) -> Self {
        Self {
            rows: Vec::new(),
            order: Vec::new(),
            sort: kind.default_sort(),
        }
    }

    pub fn visible_row(&self, pos: usize) -> Option<&GridRow> {
        self.order.get(pos).and_then(|&i| self.rows.get(i))
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &GridRow> {
        self.order.iter().filter_map(|&i| self.rows.get(i))
    }

    pub fn selected_visible_rows<'a>(
        &'a self,
        selection: &'a Selection,
    ) -> impl Iterator<Item = &'a GridRow> {
        self.visible_rows()
            .filter(move |r| selection.contains(r.key.as_ref()))
    }

    /// Number of currently visible rows that are selected (ignores filtered-out keys).
    pub fn visible_selected_count(&self, selection: &Selection) -> usize {
        self.selected_visible_rows(selection).count()
    }

    /// True if at least one currently visible row is selected.
    pub fn has_visible_selection(&self, selection: &Selection) -> bool {
        self.selected_visible_rows(selection).next().is_some()
    }

    /// Total download bytes of currently visible selected `Add` rows.
    pub fn selected_visible_add_bytes(&self, selection: &Selection) -> u64 {
        self.selected_visible_rows(selection)
            .filter(|r| r.change == Some(ChangeKind::Add))
            .filter_map(|r| r.size)
            .sum()
    }

    pub fn has_any_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn visible_keys(&self) -> Vec<&str> {
        self.order.iter().map(|&i| self.rows[i].key.as_ref()).collect()
    }

    pub fn row_by_key(&self, key: &str) -> Option<&GridRow> {
        self.rows.iter().find(|r| r.key.as_ref() == key)
    }

    pub fn sort_rows(&mut self) {
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        let sort = self.sort;
        let rows = &self.rows;
        order.sort_by(|&a, &b| compare(&rows[a], &rows[b], sort));
        self.order = order;
    }
}

fn compare(a: &GridRow, b: &GridRow, sort: SortSpec) -> Ordering {
    let primary = match sort.column {
        Column::Title => Ordering::Equal,
        Column::LoadOrder => a.load_order.cmp(&b.load_order),
        Column::Change => change_rank(a.change).cmp(&change_rank(b.change)),
        Column::Source => source_rank(a.source).cmp(&source_rank(b.source)),
        Column::Author => a.author.to_lowercase().cmp(&b.author.to_lowercase()),
        Column::Safety => {
            // Keep unrated rows (additions / settled hidden) at the bottom in both sort directions.
            let ord = match (a.safety, b.safety) {
                (Some(x), Some(y)) => {
                    let c = x.cmp(&y);
                    if sort.descending { c.reverse() } else { c }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            return ord.then_with(|| a.title_lower.cmp(&b.title_lower));
        }
        Column::Pack => b.in_pack.cmp(&a.in_pack),
        Column::Status => a.settled.cmp(&b.settled),
        Column::Size => none_last(a.size, b.size),
        Column::Updated => none_last(b.updated, a.updated),
    };
    let primary = if sort.descending {
        primary.reverse()
    } else {
        primary
    };
    let title = a.title_lower.cmp(&b.title_lower);
    if sort.column == Column::Title && sort.descending {
        primary.then(title.reverse())
    } else {
        primary.then(title)
    }
}

fn none_last<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn change_rank(c: Option<ChangeKind>) -> u8 {
    match c {
        Some(ChangeKind::Add) => 0,
        Some(ChangeKind::Remove) => 1,
        None => 2,
    }
}

fn source_rank(s: Option<ModSource>) -> u8 {
    match s {
        Some(ModSource::Dlc) => 0,
        Some(ModSource::Workshop) => 1,
        Some(ModSource::Local) => 2,
        Some(ModSource::Missing) => 3,
        None => 4,
    }
}

/// Builds the rows of one grid from the slim diff snapshot.
pub fn build_rows(
    kind: GridKind,
    snapshot: &DiffSnapshot,
    safety_reports: &HashMap<u64, Arc<SafetyReport>>,
) -> Vec<GridRow> {
    match kind {
        GridKind::Delta => snapshot
            .pending
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let eligible = is_removal_safety_eligible(p.kind, true);
                let safety = eligible
                    .then(|| safety_reports.get(&p.workshop_id).map(|r| r.tier))
                    .flatten();
                GridRow {
                    key: SharedString::from(p.workshop_id.to_string()),
                    preview_key: SharedString::from(p.preview_key.clone()),
                    src_idx: i,
                    title: SharedString::from(p.title.clone()),
                    title_lower: p.title.to_lowercase(),
                    author: SharedString::from(p.author.clone()),
                    change: Some(p.kind),
                    source: None,
                    in_pack: false,
                    load_order: None,
                    size: p.file_size,
                    updated: p.time_updated,
                    has_warning: !p.warnings.is_empty(),
                    eligible_for_safety: eligible,
                    safety,
                    settled: false,
                    locked: false,
                    workshop_id: Some(p.workshop_id),
                    package_id: p.package_id.clone(),
                }
            })
            .collect(),
        GridKind::Hidden => snapshot
            .hidden
            .iter()
            .enumerate()
            .map(|(i, h)| {
                // Only still-active hidden removals receive a removal safety score.
                let eligible = is_removal_safety_eligible(h.kind, h.is_active);
                let safety = eligible
                    .then(|| safety_reports.get(&h.workshop_id).map(|r| r.tier))
                    .flatten();
                GridRow {
                    key: SharedString::from(h.workshop_id.to_string()),
                    preview_key: SharedString::from(h.preview_key.clone()),
                    src_idx: i,
                    title: SharedString::from(h.title.clone()),
                    title_lower: h.title.to_lowercase(),
                    author: SharedString::from(h.author.clone()),
                    change: Some(h.kind),
                    source: None,
                    in_pack: false,
                    load_order: None,
                    size: None,
                    updated: h.time_updated,
                    has_warning: false,
                    eligible_for_safety: eligible,
                    safety,
                    settled: !h.still_in_delta,
                    locked: false,
                    workshop_id: Some(h.workshop_id),
                    package_id: h.package_id.clone(),
                }
            })
            .collect(),
        GridKind::Disabled => snapshot
            .disabled
            .iter()
            .enumerate()
            .map(|(i, d)| GridRow {
                key: SharedString::from(d.package_id.as_str().to_string()),
                preview_key: SharedString::from(d.preview_key.clone()),
                src_idx: i,
                title: SharedString::from(d.title.clone()),
                title_lower: d.title.to_lowercase(),
                author: SharedString::from(d.author.clone()),
                change: None,
                source: Some(d.source),
                in_pack: d.in_upstream_pack,
                load_order: None,
                size: None,
                updated: d.time_updated,
                has_warning: !d.warnings.is_empty(),
                eligible_for_safety: false,
                safety: None,
                settled: false,
                locked: false,
                workshop_id: d.workshop_id,
                package_id: Some(d.package_id.clone()),
            })
            .collect(),
        GridKind::Entire => snapshot
            .active
            .iter()
            .enumerate()
            .map(|(i, a)| GridRow {
                key: SharedString::from(a.package_id.as_str().to_string()),
                preview_key: SharedString::from(a.preview_key.clone()),
                src_idx: i,
                title: SharedString::from(a.title.clone()),
                title_lower: a.title.to_lowercase(),
                author: SharedString::from(a.author.clone()),
                change: None,
                source: Some(a.source),
                in_pack: a.in_upstream_pack,
                load_order: Some(a.load_order_index),
                size: None,
                updated: a.time_updated,
                has_warning: !a.warnings.is_empty(),
                eligible_for_safety: false,
                safety: None,
                settled: false,
                locked: !a.can_disable,
                workshop_id: a.workshop_id,
                package_id: Some(a.package_id.clone()),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, title: &str, change: Option<ChangeKind>, size: Option<u64>) -> GridRow {
        GridRow {
            key: SharedString::from(key.to_string()),
            preview_key: SharedString::from(key.to_string()),
            src_idx: 0,
            title: SharedString::from(title.to_string()),
            title_lower: title.to_lowercase(),
            author: SharedString::default(),
            change,
            source: None,
            in_pack: false,
            load_order: None,
            size,
            updated: None,
            has_warning: false,
            eligible_for_safety: false,
            safety: None,
            settled: false,
            locked: false,
            workshop_id: None,
            package_id: None,
        }
    }

    fn sorted_keys(data: &GridData) -> Vec<&str> {
        data.visible_keys()
    }

    #[test]
    fn delta_default_sort_puts_additions_first_then_title() {
        let mut data = GridData::new(GridKind::Delta);
        data.rows = vec![
            row("1", "zeta", Some(ChangeKind::Remove), None),
            row("2", "Beta", Some(ChangeKind::Add), None),
            row("3", "alpha", Some(ChangeKind::Add), None),
        ];
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["3", "2", "1"]);
    }

    #[test]
    fn size_sort_keeps_unknown_sizes_last_and_header_click_flips() {
        let mut data = GridData::new(GridKind::Delta);
        data.rows = vec![
            row("a", "a", None, Some(50)),
            row("b", "b", None, None),
            row("c", "c", None, Some(10)),
        ];
        data.sort = data.sort.clicked(Column::Size);
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["c", "a", "b"]);
        data.sort = data.sort.clicked(Column::Size);
        assert!(data.sort.descending);
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["b", "a", "c"]);
    }

    #[test]
    fn title_sort_descending_reverses_titles() {
        let mut data = GridData::new(GridKind::Disabled);
        data.rows = vec![row("a", "a", None, None), row("b", "b", None, None)];
        data.sort = data.sort.clicked(Column::Title);
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["b", "a"]);
    }

    #[test]
    fn safety_sort_orders_tiers_and_keeps_unrated_rows_last() {
        let mut data = GridData::new(GridKind::Delta);
        let mut r_add = row("add", "alpha", Some(ChangeKind::Add), None);
        r_add.safety = None;
        let mut r_unsafe = row("u", "beta", Some(ChangeKind::Remove), None);
        r_unsafe.safety = Some(SafetyTier::Unsafe);
        let mut r_safe = row("s", "gamma", Some(ChangeKind::Remove), None);
        r_safe.safety = Some(SafetyTier::Safe);
        let mut r_likely = row("l", "delta", Some(ChangeKind::Remove), None);
        r_likely.safety = Some(SafetyTier::LikelySafe);
        data.rows = vec![r_add, r_unsafe, r_safe, r_likely];

        data.sort = data.sort.clicked(Column::Safety);
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["s", "l", "u", "add"]);

        data.sort = data.sort.clicked(Column::Safety);
        data.sort_rows();
        assert_eq!(sorted_keys(&data), vec!["u", "l", "s", "add"]);
    }

    #[test]
    fn fuzz_visible_selection_queries_ignore_filtered_out_rows() {
        let mut seed: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        let mut data = GridData::new(GridKind::Delta);
        for i in 0..12 {
            let change = if i % 2 == 0 {
                Some(ChangeKind::Add)
            } else {
                Some(ChangeKind::Remove)
            };
            let size = (i % 3 != 0).then_some((i as u64 + 1) * 100);
            data.rows.push(row(&format!("k{i}"), &format!("Mod {i}"), change, size));
        }
        let mut sel = Selection::default();
        for _ in 0..300 {
            // Randomly pick a visible subset into `data.order`.
            data.order.clear();
            for i in 0..data.rows.len() {
                if next() % 2 == 0 {
                    data.order.push(i);
                }
            }
            let vis_keys: Vec<String> = data
                .visible_keys()
                .into_iter()
                .map(str::to_string)
                .collect();
            let vis_refs: Vec<&str> = vis_keys.iter().map(String::as_str).collect();
            match next() % 4 {
                0 if !vis_refs.is_empty() => {
                    let pos = (next() as usize) % vis_refs.len();
                    sel.press(&vis_refs, pos, next() % 3 == 0);
                    sel.end_paint();
                }
                1 => sel.toggle_all(&vis_refs),
                2 => {
                    let all_idx = (next() as usize) % data.rows.len();
                    sel.toggle_single(data.rows[all_idx].key.as_ref());
                }
                _ => {
                    if !vis_refs.is_empty() {
                        let pos = (next() as usize) % vis_refs.len();
                        sel.select_single(vis_refs[pos]);
                    }
                }
            }

            let expected_count = data
                .order
                .iter()
                .filter(|&&i| sel.contains(data.rows[i].key.as_ref()))
                .count();
            let expected_bytes: u64 = data
                .order
                .iter()
                .map(|&i| &data.rows[i])
                .filter(|r| sel.contains(r.key.as_ref()) && r.change == Some(ChangeKind::Add))
                .filter_map(|r| r.size)
                .sum();
            assert_eq!(data.visible_selected_count(&sel), expected_count);
            assert_eq!(data.has_visible_selection(&sel), expected_count > 0);
            assert_eq!(data.selected_visible_add_bytes(&sel), expected_bytes);
            assert!(data.visible_selected_count(&sel) <= data.order.len());
            assert!(data.visible_selected_count(&sel) <= sel.len());
        }
    }
}
