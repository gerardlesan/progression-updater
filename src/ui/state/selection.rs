use std::collections::HashSet;

/// Checkbox selection for one grid: click, Shift+click ranges and drag painting.
///
/// Keys are domain identities (Workshop ID or packageId), so a selection
/// survives sorting, filtering and refreshes. Positions passed in are indices
/// into the grid's current visible order.
#[derive(Debug, Default, Clone)]
pub struct Selection {
    selected: HashSet<String>,
    anchor: Option<String>,
    paint: Option<bool>,
}

impl Selection {
    pub fn contains(&self, key: &str) -> bool {
        self.selected.contains(key)
    }

    /// Raw count including keys currently filtered out of view; test-only so
    /// production UI code must query visibility-aware counts via [`super::GridData`].
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.selected.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn is_painting(&self) -> bool {
        self.paint.is_some()
    }

    /// Mouse down on a checkbox. Without Shift it toggles the row and starts a
    /// drag paint with the new state; with Shift it sets every row between the
    /// anchor and this one to the new state of the clicked row. Returns the
    /// keys whose state changed.
    pub fn press(&mut self, order: &[&str], pos: usize, shift: bool) -> Vec<String> {
        let Some(&key) = order.get(pos) else {
            return Vec::new();
        };
        let mut changed = Vec::new();
        let target = !self.selected.contains(key);
        let anchor_pos = self
            .anchor
            .as_deref()
            .and_then(|a| order.iter().position(|k| *k == a));
        match (shift, anchor_pos) {
            (true, Some(anchor)) => {
                let (lo, hi) = (anchor.min(pos), anchor.max(pos));
                for k in &order[lo..=hi] {
                    if self.set(k, target) {
                        changed.push((*k).to_string());
                    }
                }
            }
            _ => {
                self.set(key, target);
                changed.push(key.to_string());
                self.paint = Some(target);
            }
        }
        self.anchor = Some(key.to_string());
        changed
    }

    /// The pointer moved over a row while the button is held. Returns whether anything changed.
    pub fn paint_over(&mut self, key: &str) -> bool {
        match self.paint {
            Some(target) => self.set(key, target),
            None => false,
        }
    }

    pub fn end_paint(&mut self) {
        self.paint = None;
    }

    /// Header checkbox: select every row in `order`, or clear them if all are already selected.
    pub fn toggle_all(&mut self, order: &[&str]) {
        if self.all_selected(order) {
            for k in order {
                self.selected.remove(*k);
            }
        } else {
            for k in order {
                self.selected.insert((*k).to_string());
            }
        }
    }

    pub fn all_selected(&self, order: &[&str]) -> bool {
        !order.is_empty() && order.iter().all(|k| self.selected.contains(*k))
    }

    pub fn any_selected(&self, order: &[&str]) -> bool {
        order.iter().any(|k| self.selected.contains(*k))
    }

    /// Drops keys that no longer exist in the grid.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.selected.retain(|k| keep(k));
        if self.anchor.as_deref().is_some_and(|a| !keep(a)) {
            self.anchor = None;
        }
    }

    pub fn insert_all<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>) {
        for k in keys {
            self.selected.insert(k.to_string());
        }
    }

    /// Replaces the current selection with `key` without starting a drag-paint
    /// (used by right-click when the clicked row is not already selected).
    pub fn select_single(&mut self, key: &str) {
        self.selected.clear();
        self.selected.insert(key.to_string());
        self.anchor = Some(key.to_string());
    }

    /// Toggles a single key without starting a drag-paint (used by double-click on a row).
    pub fn toggle_single(&mut self, key: &str) -> bool {
        let on = !self.selected.contains(key);
        self.set(key, on);
        self.anchor = Some(key.to_string());
        on
    }

    fn set(&mut self, key: &str, on: bool) -> bool {
        if on {
            self.selected.insert(key.to_string())
        } else {
            self.selected.remove(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: &[&str] = &["a", "b", "c", "d", "e"];

    #[test]
    fn click_toggles_and_shift_click_selects_a_range() {
        let mut s = Selection::default();
        s.press(ORDER, 1, false);
        s.end_paint();
        assert!(s.contains("b"));
        let changed = s.press(ORDER, 3, true);
        assert_eq!(changed, vec!["c".to_string(), "d".to_string()]);
        assert_eq!(s.len(), 3);
        assert!(s.contains("b") && s.contains("c") && s.contains("d"));
    }

    #[test]
    fn shift_range_follows_the_anchor_key_after_reordering() {
        let mut s = Selection::default();
        s.press(ORDER, 0, false);
        s.end_paint();
        let reordered = ["e", "d", "c", "b", "a"];
        s.press(&reordered, 2, true);
        assert!(s.contains("a") && s.contains("b") && s.contains("c"));
        assert!(!s.contains("d"));
    }

    #[test]
    fn drag_paint_applies_the_state_of_the_first_row() {
        let mut s = Selection::default();
        s.insert_all(["c"]);
        s.press(ORDER, 0, false);
        assert!(s.paint_over("b"));
        assert!(!s.paint_over("c"), "c was already selected");
        s.end_paint();
        assert!(!s.paint_over("d"));
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn toggle_all_selects_then_clears() {
        let mut s = Selection::default();
        s.insert_all(["a"]);
        s.toggle_all(ORDER);
        assert!(s.all_selected(ORDER));
        s.toggle_all(ORDER);
        assert!(s.is_empty());
    }

    #[test]
    fn retain_drops_missing_keys_and_anchor() {
        let mut s = Selection::default();
        s.press(ORDER, 4, false);
        s.end_paint();
        s.retain(|k| k != "e");
        assert!(s.is_empty());
        s.press(ORDER, 0, true);
        assert_eq!(s.len(), 1, "no anchor left, so Shift acts as a plain click");
    }

    #[test]
    fn select_single_replaces_existing_selection() {
        let mut s = Selection::default();
        s.insert_all(["a", "b", "c"]);
        assert_eq!(s.len(), 3);

        s.select_single("d");
        assert_eq!(s.len(), 1);
        assert!(s.contains("d"));
        assert!(!s.contains("a") && !s.contains("b") && !s.contains("c"));
    }

    #[test]
    fn fuzz_selection_invariants_across_random_actions() {
        let mut seed: u64 = 0xdead_beef_cafe_1234;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        let mut s = Selection::default();
        for _ in 0..500 {
            let idx = (next() as usize) % ORDER.len();
            let key = ORDER[idx];
            match next() % 6 {
                0 => {
                    s.press(ORDER, idx, false);
                    s.end_paint();
                }
                1 => {
                    s.press(ORDER, idx, true);
                    s.end_paint();
                }
                2 => {
                    s.select_single(key);
                    assert_eq!(s.len(), 1);
                    assert!(s.contains(key));
                }
                3 => {
                    let was = s.contains(key);
                    let now = s.toggle_single(key);
                    assert_eq!(now, !was);
                    assert_eq!(s.contains(key), now);
                }
                4 => {
                    s.toggle_all(ORDER);
                }
                _ => {
                    let keep_mask = next();
                    s.retain(|k| {
                        ORDER
                            .iter()
                            .position(|&x| x == k)
                            .is_some_and(|p| (keep_mask >> p) & 1 == 1)
                    });
                    for (p, &k) in ORDER.iter().enumerate() {
                        if (keep_mask >> p) & 1 == 0 {
                            assert!(!s.contains(k));
                        }
                    }
                }
            }
            assert!(s.len() <= ORDER.len());
        }
    }
}
