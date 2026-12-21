use crate::core::state_store::HiddenEntry;

/// A reversible change the user made from the grids.
#[derive(Debug, Clone)]
pub enum UndoOp {
    /// Pending changes moved to Hidden.
    Hide(Vec<HiddenEntry>),
    /// Hidden changes moved back to Delta.
    Unhide(Vec<HiddenEntry>),
    /// Active mods disabled in ModsConfig.xml (by packageId).
    Disable(Vec<String>),
    /// Disabled mods re-enabled in ModsConfig.xml (by packageId).
    Enable(Vec<String>),
}

impl UndoOp {
    pub fn inverse(&self) -> UndoOp {
        match self {
            UndoOp::Hide(e) => UndoOp::Unhide(e.clone()),
            UndoOp::Unhide(e) => UndoOp::Hide(e.clone()),
            UndoOp::Disable(p) => UndoOp::Enable(p.clone()),
            UndoOp::Enable(p) => UndoOp::Disable(p.clone()),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            UndoOp::Hide(e) | UndoOp::Unhide(e) => e.len(),
            UndoOp::Disable(p) | UndoOp::Enable(p) => p.len(),
        }
    }

    /// Past-tense summary for feedback, e.g. "Hid 3 mods".
    pub fn summary(&self) -> String {
        let n = self.len();
        let noun = if n == 1 { "mod" } else { "mods" };
        let verb = match self {
            UndoOp::Hide(_) => "Hid",
            UndoOp::Unhide(_) => "Unhid",
            UndoOp::Disable(_) => "Disabled",
            UndoOp::Enable(_) => "Re-enabled",
        };
        format!("{verb} {n} {noun}")
    }

    /// Whether running this op edits ModsConfig.xml (and so needs RimWorld and RimSort closed).
    pub fn touches_mods_config(&self) -> bool {
        matches!(self, UndoOp::Disable(_) | UndoOp::Enable(_))
    }
}

/// Undo and redo stacks. The caller runs the operation; the stack only
/// remembers what happened, and puts an op back if running it failed.
#[derive(Debug, Default)]
pub struct UndoStack {
    undo: Vec<UndoOp>,
    redo: Vec<UndoOp>,
}

const LIMIT: usize = 100;

impl UndoStack {
    /// Records a new user action. Clears the redo stack.
    pub fn record(&mut self, op: UndoOp) {
        if op.len() == 0 {
            return;
        }
        self.undo.push(op);
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The op to reverse next. Run its inverse, then call [`Self::undone`] or [`Self::undo_failed`].
    pub fn take_undo(&mut self) -> Option<UndoOp> {
        self.undo.pop()
    }

    pub fn undone(&mut self, op: UndoOp) {
        self.redo.push(op);
    }

    pub fn undo_failed(&mut self, op: UndoOp) {
        self.undo.push(op);
    }

    /// The op to repeat next. Run it, then call [`Self::redone`] or [`Self::redo_failed`].
    pub fn take_redo(&mut self) -> Option<UndoOp> {
        self.redo.pop()
    }

    pub fn redone(&mut self, op: UndoOp) {
        self.undo.push(op);
    }

    pub fn redo_failed(&mut self, op: UndoOp) {
        self.redo.push(op);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disable(p: &str) -> UndoOp {
        UndoOp::Disable(vec![p.to_string()])
    }

    #[test]
    fn undo_then_redo_round_trips() {
        let mut s = UndoStack::default();
        s.record(disable("a"));
        let op = s.take_undo().unwrap();
        assert!(matches!(op.inverse(), UndoOp::Enable(_)));
        s.undone(op);
        assert!(!s.can_undo() && s.can_redo());
        let op = s.take_redo().unwrap();
        s.redone(op);
        assert!(s.can_undo() && !s.can_redo());
    }

    #[test]
    fn new_action_clears_redo_and_empty_ops_are_ignored() {
        let mut s = UndoStack::default();
        s.record(disable("a"));
        let op = s.take_undo().unwrap();
        s.undone(op);
        s.record(UndoOp::Enable(vec![]));
        assert!(s.can_redo(), "empty op is not recorded");
        s.record(disable("b"));
        assert!(!s.can_redo());
    }

    #[test]
    fn failed_undo_keeps_the_op() {
        let mut s = UndoStack::default();
        s.record(disable("a"));
        let op = s.take_undo().unwrap();
        s.undo_failed(op);
        assert!(s.can_undo());
    }

    #[test]
    fn summary_reads_naturally() {
        assert_eq!(disable("a").summary(), "Disabled 1 mod");
        assert_eq!(
            UndoOp::Enable(vec!["a".into(), "b".into()]).summary(),
            "Re-enabled 2 mods"
        );
    }
}
