//! The progress bar as shown: it follows a job's real reports smoothly, keeps
//! moving through work that is under way (as fast as that work is expected to
//! go, slowing as it nears the end of it), never passes the work under way and
//! never goes back. Only a finished job takes it to 100%.

use crate::model::progress::Progress;
use std::time::Instant;

/// Seconds per e-fold while closing on the target.
const FOLLOW_TAU: f32 = 0.18;
/// Fastest catch-up, in bar shares per second.
const MAX_SPEED: f32 = 0.9;
/// The run to 100% once the job is done: fast, eased, and without a slow tail.
const FINISH_TAU: f32 = 0.06;
const FINISH_SPEED: f32 = 3.0;
const FINISH_MIN_SPEED: f32 = 0.6;
/// How the expected time shapes the creep through work under way: the
/// prediction covers x / (1 + x) of it, x = CREEP × elapsed / eta (2/3 at eta,
/// 10/11 at 5 × eta), so it slows near the end but does not stop dead.
const CREEP: f32 = 2.0;
/// Ahead of the prediction (a report came in behind the bar), the bar drifts
/// on into the work under way this many times slower than expected.
const DRIFT_STRETCH: f32 = 3.0;
/// A gap smaller than this is settled (below a pixel on any bar here).
const SETTLED: f32 = 0.001;
/// Longest frame step; after a long gap the bar animates instead of jumping.
const MAX_FRAME: f32 = 0.25;

#[derive(Debug, Clone)]
pub struct Meter {
    shown: f32,
    /// Real share done at the last report.
    base: f32,
    /// Share done once the work under way finishes.
    ceiling: f32,
    /// Seconds reaching `ceiling` should take.
    eta: f32,
    sampled_at: Option<Instant>,
    last_tick: Option<Instant>,
    label: String,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            shown: 0.0,
            base: 0.0,
            ceiling: 0.0,
            eta: 0.0,
            sampled_at: None,
            last_tick: None,
            label: String::new(),
        }
    }
}

impl Meter {
    /// A new job: the bar starts empty and takes `first` as its first report.
    pub fn restart(&mut self, first: &Progress, now: Instant) {
        *self = Self::default();
        self.last_tick = Some(now);
        self.sample(first, now);
    }

    /// Takes a real progress report.
    pub fn sample(&mut self, p: &Progress, now: Instant) {
        // Settle the motion so far under the old report before switching.
        self.tick(now);
        self.base = p.fraction.clamp(0.0, 1.0);
        self.ceiling = p.ceiling.clamp(self.base, 1.0);
        self.eta = p.eta.max(0.0);
        self.sampled_at = Some(now);
        self.label.clone_from(&p.label);
    }

    /// Where the job is expected to be by `now`, from the last report.
    fn predicted(&self, now: Instant) -> f32 {
        let Some(at) = self.sampled_at else {
            return self.base;
        };
        if self.ceiling <= self.base {
            return self.base;
        }
        if self.eta <= 0.0 {
            return self.ceiling;
        }
        let x = CREEP * now.saturating_duration_since(at).as_secs_f32() / self.eta;
        self.base + (self.ceiling - self.base) * (x / (1.0 + x))
    }

    /// Advances the shown bar to `now` and returns it.
    pub fn tick(&mut self, now: Instant) -> f32 {
        let dt = self
            .last_tick
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32())
            .min(MAX_FRAME);
        self.last_tick = Some(now);
        if dt <= 0.0 {
            return self.shown;
        }
        let target = self.predicted(now);
        let limit = self.shown.max(self.ceiling);
        let next = if self.shown < target {
            let gap = target - self.shown;
            let step = if self.base >= 1.0 {
                // Done: a short run with no slow tail.
                (gap * (1.0 - (-dt / FINISH_TAU).exp()))
                    .max(FINISH_MIN_SPEED * dt)
                    .min(FINISH_SPEED * dt)
            } else {
                (gap * (1.0 - (-dt / FOLLOW_TAU).exp())).min(MAX_SPEED * dt)
            };
            self.shown + step.min(gap)
        } else if self.shown < self.ceiling {
            let tau = self.eta.max(1.0) * DRIFT_STRETCH;
            self.shown + (self.ceiling - self.shown) * (1.0 - (-dt / tau).exp())
        } else {
            self.shown
        };
        self.shown = if self.base >= 1.0 && 1.0 - next < SETTLED {
            1.0
        } else {
            next.min(limit).clamp(0.0, 1.0)
        };
        self.shown
    }

    pub fn shown(&self) -> f32 {
        self.shown
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// There is somewhere left to move to (frames are worth drawing).
    pub fn is_moving(&self) -> bool {
        self.ceiling - self.shown > SETTLED
    }

    /// The job reported done and the bar has reached 100%.
    pub fn is_full(&self) -> bool {
        self.shown >= 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const FRAME: Duration = Duration::from_millis(16);

    fn report(fraction: f32, ceiling: f32, eta: f32) -> Progress {
        Progress {
            fraction,
            ceiling,
            eta,
            label: String::new(),
        }
    }

    /// Runs frames for `secs`, returning the shown value at each.
    fn run(m: &mut Meter, now: &mut Instant, secs: f32) -> Vec<f32> {
        let frames = (secs / FRAME.as_secs_f32()).round() as usize;
        (0..frames)
            .map(|_| {
                *now += FRAME;
                m.tick(*now)
            })
            .collect()
    }

    #[test]
    fn creeps_through_work_under_way_without_reaching_its_end() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.2, 0.5, 2.0), now);
        let shown = run(&mut m, &mut now, 12.0);
        // Still moving every second, never at the ceiling.
        for second in shown.chunks(62) {
            assert!(second.last().unwrap() > second.first().unwrap());
        }
        assert!(*shown.last().unwrap() < 0.5);
        // Roughly on pace: two thirds of the way after the expected 2 s.
        let at_eta = shown[124];
        assert!((0.36..0.45).contains(&at_eta), "{at_eta}");
    }

    #[test]
    fn nothing_under_way_means_no_motion() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.3, 0.3, 0.0), now);
        let shown = run(&mut m, &mut now, 3.0);
        assert!(shown.iter().all(|&v| v <= 0.3 + 1e-6));
        assert!(!m.is_moving());
    }

    #[test]
    fn catches_up_fast_but_never_teleports() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.0, 0.0, 0.0), now);
        now += FRAME;
        m.sample(&report(0.8, 0.8, 0.0), now);
        let shown = run(&mut m, &mut now, 1.5);
        let mut prev = 0.0;
        for &v in &shown {
            assert!(v - prev <= MAX_SPEED * FRAME.as_secs_f32() + 1e-5);
            prev = v;
        }
        assert!(shown[62] > 0.6, "{}", shown[62]);
        assert!((shown.last().unwrap() - 0.8).abs() < 0.01);
    }

    #[test]
    fn a_report_behind_the_bar_never_pulls_it_back() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.5, 0.6, 1.0), now);
        run(&mut m, &mut now, 2.0);
        let before = m.shown();
        m.sample(&report(0.3, 0.45, 2.0), now);
        let shown = run(&mut m, &mut now, 2.0);
        assert!(shown.iter().all(|&v| v >= before));
        // And it does not run past the larger of where it was and the new ceiling.
        assert!(shown.iter().all(|&v| v <= before.max(0.45) + 1e-6));
    }

    #[test]
    fn drifts_on_when_ahead_of_a_slower_report() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.4, 0.4, 0.0), now);
        run(&mut m, &mut now, 2.0);
        m.sample(&report(0.35, 0.6, 2.0), now);
        let a = m.shown();
        run(&mut m, &mut now, 1.0);
        assert!(m.shown() > a + 0.005, "{} vs {a}", m.shown());
    }

    #[test]
    fn done_runs_to_full_quickly() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.4, 0.5, 1.0), now);
        run(&mut m, &mut now, 0.5);
        m.sample(&Progress::at(1.0, "Done!"), now);
        run(&mut m, &mut now, 0.5);
        assert!(m.is_full(), "{}", m.shown());
        assert_eq!(m.label(), "Done!");
    }

    #[test]
    fn a_long_gap_between_frames_animates_instead_of_jumping() {
        let mut now = Instant::now();
        let mut m = Meter::default();
        m.restart(&report(0.0, 0.0, 0.0), now);
        now += Duration::from_secs(1);
        m.sample(&report(0.9, 0.9, 0.0), now);
        now += Duration::from_secs(10);
        let v = m.tick(now);
        assert!(v <= MAX_SPEED * MAX_FRAME + 1e-5, "{v}");
    }

    /// Tiny deterministic generator for the fuzz test.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
        }
    }

    /// Random report streams (jumps, stalls, reports behind the bar, odd
    /// etas, stuttering frames): the bar never goes back, never passes the
    /// work under way, never jumps, only fills on a finished job, and does
    /// fill then.
    #[test]
    fn fuzz_random_report_streams() {
        let mut rng = Lcg(0x5eed);
        for _case in 0..400 {
            let mut now = Instant::now();
            let mut m = Meter::default();
            m.restart(&report(0.0, rng.next() * 0.2, rng.next() * 3.0), now);
            let mut real = 0.0f32;
            let mut max_ceiling = m.ceiling;
            let mut prev = 0.0f32;
            let reports = 3 + (rng.next() * 40.0) as usize;
            for _ in 0..reports {
                // Usually forward, sometimes backwards (weights changed).
                real = (real + (rng.next() - 0.15) * 0.12).clamp(0.0, 0.99);
                let ceiling = (real + rng.next() * 0.3).min(0.99);
                let eta = if rng.next() < 0.1 {
                    0.0
                } else {
                    rng.next() * 20.0
                };
                m.sample(&report(real, ceiling, eta), now);
                let bound = prev.max(ceiling);
                max_ceiling = max_ceiling.max(ceiling);
                let frames = (rng.next() * 120.0) as usize;
                for _ in 0..frames {
                    let dt = if rng.next() < 0.05 {
                        0.4
                    } else {
                        0.004 + rng.next() * 0.03
                    };
                    now += Duration::from_secs_f32(dt);
                    let v = m.tick(now);
                    assert!(v >= prev, "went back {prev} -> {v}");
                    assert!(v <= bound + 1e-5, "passed work under way: {v} > {bound}");
                    assert!(
                        v - prev <= MAX_SPEED * MAX_FRAME + 1e-5,
                        "jumped {prev} -> {v}"
                    );
                    assert!(v < 1.0, "full before done");
                    prev = v;
                }
            }
            assert!(prev <= max_ceiling + 1e-5);
            m.sample(&Progress::at(1.0, "Done!"), now);
            for _ in 0..60 {
                now += FRAME;
                let v = m.tick(now);
                assert!(v >= prev);
                prev = v;
            }
            assert!(m.is_full(), "not full a second after done: {prev}");
        }
    }
}
