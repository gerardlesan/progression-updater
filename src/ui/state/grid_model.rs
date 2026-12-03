use crate::diff::{DiffSnapshot, ModPreviewData};
use crate::local_mods::ModSource;
use crate::state_store::ChangeKind;
use std::cmp::Ordering;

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
                Column::Author,
                Column::Size,
                Column::Updated,
            ],
            GridKind::Hidden => &[
                Column::Change,
                Column::Title,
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
        matches!(self, Column::Change | Column::Source | Column::Pack)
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
#[derive(Debug, Clone)]
pub struct GridRow {
    /// Selection identity: the Workshop ID for Delta and Hidden, the packageId otherwise.
    pub key: String,
    /// Index into the snapshot list the row came from.
    pub src_idx: usize,
    pub title: String,
    pub title_lower: String,
    pub author: String,
    pub change: Option<ChangeKind>,
    pub source: Option<ModSource>,
    pub in_pack: bool,
    pub load_order: Option<usize>,
    pub size: Option<u64>,
    pub updated: Option<i64>,
    pub has_warning: bool,
    /// Hidden rows that are no longer part of the delta.
    pub settled: bool,
    /// Core and DLC rows in the Entire List cannot be disabled.
    pub locked: bool,
    pub workshop_id: Option<u64>,
    pub package_id: Option<String>,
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

    pub fn visible_keys(&self) -> Vec<&str> {
        self.order.iter().map(|&i| self.rows[i].key.as_str()).collect()
    }

    pub fn row_by_key(&self, key: &str) -> Option<&GridRow> {
        self.rows.iter().find(|r| r.key == key)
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

fn base_row(key: String, src_idx: usize, title: &str, preview: &ModPreviewData) -> GridRow {
    GridRow {
        key,
        src_idx,
        title: title.to_string(),
        title_lower: title.to_lowercase(),
        author: preview.author.clone().unwrap_or_default(),
        change: preview.change_kind,
        source: None,
        in_pack: false,
        load_order: None,
        size: preview.file_size,
        updated: preview.time_updated,
        has_warning: !preview.warnings.is_empty(),
        settled: false,
        locked: false,
        workshop_id: preview.workshop_id,
        package_id: preview.package_id.clone(),
    }
}

/// Builds the rows of one grid from the snapshot.
pub fn build_rows(kind: GridKind, snapshot: &DiffSnapshot) -> Vec<GridRow> {
    match kind {
        GridKind::Delta => snapshot
            .pending
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut row = base_row(p.workshop_id.to_string(), i, &p.title, &p.preview);
                row.change = Some(p.kind);
                row.has_warning = !p.warnings.is_empty();
                row.workshop_id = Some(p.workshop_id);
                row.package_id = p.package_id.clone();
                row
            })
            .collect(),
        GridKind::Hidden => snapshot
            .hidden
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let mut row = base_row(h.workshop_id.to_string(), i, &h.title, &h.preview);
                row.change = Some(h.kind);
                row.settled = !h.still_in_delta;
                row.workshop_id = Some(h.workshop_id);
                row
            })
            .collect(),
        GridKind::Disabled => snapshot
            .disabled
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let mut row = base_row(d.package_id.clone(), i, &d.title, &d.preview);
                row.source = Some(d.source);
                row.in_pack = d.in_upstream_pack;
                row.workshop_id = d.workshop_id;
                row.package_id = Some(d.package_id.clone());
                row
            })
            .collect(),
        GridKind::Entire => snapshot
            .active
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut row = base_row(a.package_id.clone(), i, &a.title, &a.preview);
                if row.author.is_empty() {
                    row.author = a.author.clone();
                }
                row.change = None;
                row.source = Some(a.source);
                row.in_pack = a.in_upstream_pack;
                row.load_order = Some(a.load_order_index);
                row.locked = !a.can_disable;
                row.workshop_id = a.workshop_id;
                row.package_id = Some(a.package_id.clone());
                row
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, title: &str, change: Option<ChangeKind>, size: Option<u64>) -> GridRow {
        GridRow {
            key: key.into(),
            src_idx: 0,
            title: title.into(),
            title_lower: title.to_lowercase(),
            author: String::new(),
            change,
            source: None,
            in_pack: false,
            load_order: None,
            size,
            updated: None,
            has_warning: false,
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
}
