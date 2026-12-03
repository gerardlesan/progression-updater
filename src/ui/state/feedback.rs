use std::collections::HashMap;
use std::time::{Duration, Instant};

const TOGGLE_WINDOW: Duration = Duration::from_millis(320);
const FLASH_WINDOW: Duration = Duration::from_millis(900);
const TOAST_LIFETIME: Duration = Duration::from_millis(3600);
const ERROR_TOAST_LIFETIME: Duration = Duration::from_millis(7000);

/// Short-lived motion bookkeeping: which checkboxes just toggled, which rows
/// just arrived, and which tab counts just changed. Each event gets a fresh
/// generation number so views can key a one-shot animation on it.
#[derive(Debug, Default)]
pub struct Feedback {
    next_gen: u64,
    toggles: HashMap<String, (u64, Instant)>,
    flashes: HashMap<String, (u64, Instant)>,
    tab_bumps: [u64; 3],
    last_counts: Option<[usize; 3]>,
}

impl Feedback {
    pub fn next_gen(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }

    pub fn toggled<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>) {
        let now = Instant::now();
        for key in keys {
            let generation = self.next_gen();
            self.toggles.insert(key.to_string(), (generation, now));
        }
    }

    pub fn toggle_gen(&self, key: &str) -> Option<u64> {
        self.toggles
            .get(key)
            .filter(|(_, at)| at.elapsed() < TOGGLE_WINDOW)
            .map(|(g, _)| *g)
    }

    /// Rows that just came back (unhide, undo) flash once so the eye finds them.
    pub fn flash<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>) {
        let now = Instant::now();
        let generation = self.next_gen();
        for key in keys {
            self.flashes.insert(key.to_string(), (generation, now));
        }
    }

    pub fn flash_gen(&self, key: &str) -> Option<u64> {
        self.flashes
            .get(key)
            .filter(|(_, at)| at.elapsed() < FLASH_WINDOW)
            .map(|(g, _)| *g)
    }

    /// Call with the tab counts after every rebuild; a changed count bumps its badge.
    pub fn note_counts(&mut self, counts: [usize; 3]) {
        if let Some(last) = self.last_counts {
            for i in 0..3 {
                if last[i] != counts[i] {
                    self.tab_bumps[i] = self.next_gen();
                }
            }
        }
        self.last_counts = Some(counts);
    }

    pub fn tab_bump(&self, index: usize) -> u64 {
        self.tab_bumps[index]
    }

    /// How long until the soonest active toggle or flash animation expires.
    pub fn next_expiry(&self) -> Option<Duration> {
        let mut soonest: Option<Duration> = None;
        for (_, at) in self.toggles.values() {
            let rem = TOGGLE_WINDOW.saturating_sub(at.elapsed());
            soonest = Some(soonest.map_or(rem, |p| p.min(rem)));
        }
        for (_, at) in self.flashes.values() {
            let rem = FLASH_WINDOW.saturating_sub(at.elapsed());
            soonest = Some(soonest.map_or(rem, |p| p.min(rem)));
        }
        soonest
    }

    /// Forgets expired events. Returns whether any were dropped.
    pub fn prune(&mut self) -> bool {
        let before = self.toggles.len() + self.flashes.len();
        self.toggles.retain(|_, (_, at)| at.elapsed() < TOGGLE_WINDOW);
        self.flashes.retain(|_, (_, at)| at.elapsed() < FLASH_WINDOW);
        before != self.toggles.len() + self.flashes.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Success,
    Info,
    Error,
}

/// A transient message above the footer.
#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub tone: Tone,
    /// Shows the undo shortcut next to the message.
    pub undoable: bool,
    pub shown_at: Instant,
}

impl Toast {
    pub fn remaining(&self) -> Duration {
        let lifetime = if self.tone == Tone::Error {
            ERROR_TOAST_LIFETIME
        } else {
            TOAST_LIFETIME
        };
        lifetime.saturating_sub(self.shown_at.elapsed())
    }

    pub fn expired(&self) -> bool {
        self.remaining().is_zero()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_changes_bump_only_after_the_first_snapshot() {
        let mut fx = Feedback::default();
        fx.note_counts([3, 0, 1]);
        assert_eq!(fx.tab_bump(1), 0);
        fx.note_counts([2, 1, 1]);
        assert!(fx.tab_bump(0) > 0 && fx.tab_bump(1) > 0);
        assert_eq!(fx.tab_bump(2), 0);
    }

    #[test]
    fn toggles_and_flashes_get_generations() {
        let mut fx = Feedback::default();
        fx.toggled(["a"]);
        fx.flash(["b", "c"]);
        assert!(fx.toggle_gen("a").is_some());
        assert_eq!(fx.flash_gen("b"), fx.flash_gen("c"));
        assert!(fx.toggle_gen("b").is_none());
    }
}
