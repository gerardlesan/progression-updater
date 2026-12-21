use super::{DEPRIORITIZED_PACKAGE_SUBSTRINGS, DiscoveryCandidate};
use crate::core::diff::ActiveModItem;
use crate::rimworld::local_mods::{LocalModIndex, ModSource};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};


/// Builds the curated pool from the active mods: curious mods with artwork
/// first, then a sprinkling of thumbnailed libraries, then thumb-less mods only
/// when the pool is tiny.
pub fn build_candidates(
    active: &[ActiveModItem],
    local_index: &LocalModIndex,
    thumbnails_dir: &Path,
) -> Vec<DiscoveryCandidate> {
    let mut primary = Vec::new();
    let mut secondary_with_thumb = Vec::new();
    let mut fallback_no_thumb = Vec::new();

    for item in active {
        if matches!(item.source, ModSource::Dlc | ModSource::Missing) {
            continue;
        }
        let local = local_index.by_package_id.get(item.package_id.as_str());
        let cached_thumb = item
            .workshop_id
            .map(|wid| thumbnails_dir.join(format!("{wid}.img")))
            .filter(|p| p.is_file());
        let local_thumb = local.and_then(|l| l.preview_image_path.clone());
        let source_image_path = local_thumb.or(cached_thumb);
        let has_thumb = source_image_path.is_some();
        let curious = !is_deprioritized_library(&item.package_id, &item.title);

        let cand = DiscoveryCandidate::new(
            item.preview_key.clone(),
            item.title.clone(),
            item.author.clone(),
            source_image_path,
        );
        if has_thumb && curious {
            primary.push(cand);
        } else if has_thumb {
            secondary_with_thumb.push(cand);
        } else if curious {
            fallback_no_thumb.push(cand);
        }
    }

    let mut pool = primary;
    if pool.len() < 32 {
        pool.extend(secondary_with_thumb);
    } else {
        let extra = (secondary_with_thumb.len() / 10).min(12);
        pool.extend(secondary_with_thumb.into_iter().take(extra));
    }
    if pool.len() < 12 {
        pool.extend(fallback_no_thumb);
    }
    pool
}

/// Fingerprint of the active mod list so the pool is rebuilt only on changes.
pub fn fingerprint_active(active: &[ActiveModItem]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    active.len().hash(&mut h);
    for a in active {
        a.preview_key.hash(&mut h);
    }
    h.finish()
}

pub(super) fn is_deprioritized_library(package_id: &str, title: &str) -> bool {
    let pkg = package_id.to_ascii_lowercase();
    if DEPRIORITIZED_PACKAGE_SUBSTRINGS
        .iter()
        .any(|needle| pkg.contains(needle))
    {
        return true;
    }
    let t = title.to_ascii_lowercase();
    t.ends_with(" framework")
        || t.ends_with(" library")
        || t.ends_with(" lib")
        || t.starts_with("[patch]")
        || t.contains("compatibility patch")
}

/// CSS-style cubic Bézier timing curve through (0,0) and (1,1).
#[derive(Debug, Clone, Copy)]
pub(super) struct CubicBezier {
    pub(super) x1: f32,
    pub(super) y1: f32,
    pub(super) x2: f32,
    pub(super) y2: f32,
}

impl CubicBezier {
    pub(super) const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    pub(super) fn sample(a1: f32, a2: f32, s: f32) -> f32 {
        let inv = 1.0 - s;
        3.0 * inv * inv * s * a1 + 3.0 * inv * s * s * a2 + s * s * s
    }

    pub(super) fn slope(a1: f32, a2: f32, s: f32) -> f32 {
        let inv = 1.0 - s;
        3.0 * inv * inv * a1 + 6.0 * inv * s * (a2 - a1) + 3.0 * s * s * (1.0 - a2)
    }

    pub(super) fn ease(&self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        // Newton's method on x(s) = x, falling back to bisection.
        let mut s = x;
        for _ in 0..8 {
            let err = Self::sample(self.x1, self.x2, s) - x;
            if err.abs() < 1e-5 {
                return Self::sample(self.y1, self.y2, s);
            }
            let d = Self::slope(self.x1, self.x2, s);
            if d.abs() < 1e-6 {
                break;
            }
            s = (s - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        s = x;
        for _ in 0..24 {
            let xs = Self::sample(self.x1, self.x2, s);
            if (xs - x).abs() < 1e-5 {
                break;
            }
            if xs < x {
                lo = s;
            } else {
                hi = s;
            }
            s = (lo + hi) * 0.5;
        }
        Self::sample(self.y1, self.y2, s)
    }
}

pub(super) fn default_entropy_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let stack_addr = (&nanos as *const u64) as u64;
    nanos ^ stack_addr.rotate_left(17) ^ 0xa076_1d64_78bd_642f
}

/// Tiny deterministic SplitMix64 PRNG (zero extra crate dependencies).
#[derive(Debug, Clone)]
pub(super) struct Rng64 {
    pub(super) state: u64,
}

impl Rng64 {
    pub(super) fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    pub(super) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub(super) fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

