use crate::state_store::{BlockKind, ChangeKind, HistoryStore};
use crate::sync::SyncActionItem;
use std::collections::HashSet;

/// Builds the inverse `SyncActionItem` list for a selected set of `(block_id, workshop_id)` keys.
/// Rolling back an Addition produces `ChangeKind::Remove`; rolling back a Removal produces `ChangeKind::Add`.
pub fn build_rollback_plan(
    history: &HistoryStore,
    selected: &HashSet<(String, u64)>,
) -> Vec<SyncActionItem> {
    let mut seen_wids = HashSet::new();
    let mut actions = Vec::new();

    for block in &history.blocks {
        for item in &block.items {
            if item.rolled_back {
                continue;
            }
            if !selected.contains(&(block.id.clone(), item.workshop_id)) {
                continue;
            }
            if !seen_wids.insert(item.workshop_id) {
                continue;
            }
            let inverse = match item.action {
                ChangeKind::Add => ChangeKind::Remove,
                ChangeKind::Remove => ChangeKind::Add,
            };
            actions.push(SyncActionItem {
                workshop_id: item.workshop_id,
                title: item.title.clone(),
                action: inverse,
                source_block_id: Some(block.id.clone()),
            });
        }
    }

    actions
}

pub fn block_kind_label(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Apply => "Update Applied",
        BlockKind::Rollback => "Rollback",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_store::HistoryItem;

    #[test]
    fn builds_inverse_rollback_actions_skipping_already_rolled_back() {
        let mut hist = HistoryStore::default();
        let bid = hist
            .record_apply(vec![
                HistoryItem {
                    workshop_id: 111,
                    package_id: Some("a.one".into()),
                    title: "Added Mod".into(),
                    action: ChangeKind::Add,
                    rolled_back: false,
                    rolled_back_at: None,
                },
                HistoryItem {
                    workshop_id: 222,
                    package_id: Some("b.two".into()),
                    title: "Removed Mod".into(),
                    action: ChangeKind::Remove,
                    rolled_back: false,
                    rolled_back_at: None,
                },
                HistoryItem {
                    workshop_id: 333,
                    package_id: Some("c.three".into()),
                    title: "Already Rolled Back".into(),
                    action: ChangeKind::Add,
                    rolled_back: true,
                    rolled_back_at: None,
                },
            ])
            .unwrap();

        let mut selected = HashSet::new();
        selected.insert((bid.clone(), 111));
        selected.insert((bid.clone(), 222));
        selected.insert((bid.clone(), 333));

        let plan = build_rollback_plan(&hist, &selected);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].workshop_id, 111);
        assert_eq!(plan[0].action, ChangeKind::Remove);
        assert_eq!(plan[1].workshop_id, 222);
        assert_eq!(plan[1].action, ChangeKind::Add);
    }
}
