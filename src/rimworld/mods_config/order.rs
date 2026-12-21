//! `_steam`-aware load-order constraint solver for inserting mods into
//! [`ModsConfig`] without reordering existing active mods.

use super::ModsConfig;
use crate::app_meta::is_protected_package_id;
use crate::model::ids::{PackageId, PackageMap, PackageSet};
use crate::rimworld::local_mods::{LocalModIndex, load_last_packages};

#[derive(Debug, Clone, Default)]
pub struct ModOrderHints {
    pub package_id: PackageId,
    pub name: Option<String>,
    pub load_after: Vec<PackageId>,
    pub load_before: Vec<PackageId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    MustLoadBefore,
    LoadLastViolation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadOrderConflict {
    pub package_id: PackageId,
    pub against: PackageId,
    pub kind: ConflictKind,
    pub reason: String,
}

/// Result of planning an insertion into [`ModsConfig::active_mods`] without
/// mutating either `ModsConfig` or `LoadOrderContext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertionPlan {
    pub package_id: PackageId,
    pub insert_index: usize,
    pub lower_bound: usize,
    pub upper_bound: usize,
    pub after_neighbor: Option<PackageId>,
    pub before_neighbor: Option<PackageId>,
    pub in_load_bottom: bool,
    pub conflicts: Vec<LoadOrderConflict>,
}

/// Precomputed ordering context over the active modlist so inserting new mods
/// respects forward + reverse `About.xml` rules (`modDependencies`, `loadAfter`,
/// `forceLoadAfter`, `loadBefore`, `forceLoadBefore`), official Core/DLC ordering,
/// `ferny.loadthemlast` `<loadLast>` rules, and RimWorld's topological tier +
/// alphabetical placement.
///
/// All internal maps and sets are keyed canonically (`base_without_steam()`),
/// so `author.lib` and `author.lib_steam` match transparently.
#[derive(Debug, Clone, Default)]
pub struct LoadOrderContext {
    /// Display name (lowercased) by canonical packageId for alphabetical tie-breaking.
    names_lower: PackageMap<String>,
    /// Forward `must_after` edges for known mods: pkg -> set of packageIds it must load after.
    forward_after: PackageMap<PackageSet>,
    /// Forward `must_before` edges for known mods: pkg -> set of packageIds it must load before.
    forward_before: PackageMap<PackageSet>,
    /// Reverse index: target -> mods declaring `loadAfter`/`dependencies` on target.
    rev_before: PackageMap<PackageSet>,
    /// Reverse index: target -> mods declaring `loadBefore` on target.
    rev_after: PackageMap<PackageSet>,
    /// PackageIds that must stay at the very end (`ferny.loadthemlast` `<loadLast>` + bottom mods).
    pub(super) load_bottom: PackageSet,
    /// Active Core + official DLC packageIds (`ludeon.rimworld*`) normal mods load after.
    pub(super) core_dlcs: Vec<PackageId>,
}

impl LoadOrderContext {
    pub fn build(mods_config: &ModsConfig, local_index: &LocalModIndex) -> Self {
        let ver = mods_config.major_minor();
        let load_bottom = load_last_packages(local_index, ver.as_deref());
        let core_dlcs: Vec<PackageId> = mods_config
            .active_mods
            .iter()
            .filter(|pkg| is_protected_package_id(pkg))
            .cloned()
            .collect();
        let mut ctx = Self {
            load_bottom,
            core_dlcs,
            ..Self::default()
        };
        // Register only currently active mods so disabled mods' stale hints
        // cannot affect ordering constraints for newly inserted mods.
        for pkg in &mods_config.active_mods {
            if let Some(info) = local_index.get_by_package(pkg) {
                ctx.register_hints(&info.order_hints());
            }
        }
        ctx
    }

    pub fn is_load_bottom(&self, pkg: &PackageId) -> bool {
        self.load_bottom.contains(pkg)
    }

    /// Registers (or updates) one mod's ordering metadata so subsequent insertions
    /// in the same batch see its forward and reverse constraints.
    pub fn register_hints(&mut self, hints: &ModOrderHints) {
        let pkg = &hints.package_id;
        if pkg.is_empty() {
            return;
        }
        let name_lower = hints
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(pkg.as_str())
            .to_ascii_lowercase();
        self.names_lower.insert(pkg, name_lower);

        let after_set = self.forward_after.entry_or_default(pkg);
        for a in &hints.load_after {
            if !a.is_empty() && !a.matches_steam_variant(pkg) {
                after_set.insert(a.clone());
            }
        }
        for a in &hints.load_after {
            if !a.is_empty() && !a.matches_steam_variant(pkg) {
                self.rev_before.entry_or_default(a).insert(pkg.clone());
            }
        }

        let before_set = self.forward_before.entry_or_default(pkg);
        for b in &hints.load_before {
            if !b.is_empty() && !b.matches_steam_variant(pkg) {
                before_set.insert(b.clone());
            }
        }
        for b in &hints.load_before {
            if !b.is_empty() && !b.matches_steam_variant(pkg) {
                self.rev_after.entry_or_default(b).insert(pkg.clone());
            }
        }
    }

    fn display_name_lower<'a>(&'a self, pkg: &'a PackageId) -> &'a str {
        self.names_lower
            .get(pkg)
            .map(String::as_str)
            .unwrap_or(pkg.as_str())
    }

    fn must_after(
        &self,
        pkg: &PackageId,
        extra_after: &[PackageId],
        extra_before: &[PackageId],
    ) -> PackageSet {
        let mut out = PackageSet::new();
        if let Some(s) = self.forward_after.get(pkg) {
            out.extend(s.iter().cloned());
        }
        for a in extra_after {
            if !a.is_empty() {
                out.insert(a.clone());
            }
        }
        if let Some(s) = self.rev_after.get(pkg) {
            out.extend(s.iter().cloned());
        }

        let loads_before_core = self
            .forward_before
            .get(pkg)
            .is_some_and(|s| s.iter().any(|b| is_protected_package_id(b)))
            || extra_before.iter().any(|b| is_protected_package_id(b))
            || self
                .rev_before
                .get(pkg)
                .is_some_and(|s| s.iter().any(|b| is_protected_package_id(b)));

        if !is_protected_package_id(pkg) && !loads_before_core {
            if self.core_dlcs.is_empty() {
                out.insert(PackageId::new("ludeon.rimworld"));
            } else {
                for core_pkg in &self.core_dlcs {
                    out.insert(core_pkg.clone());
                }
            }
        }
        out.iter()
            .filter(|id| !id.matches_steam_variant(pkg))
            .cloned()
            .collect()
    }

    fn must_before(
        &self,
        pkg: &PackageId,
        must_after: &PackageSet,
        extra_before: &[PackageId],
    ) -> PackageSet {
        let mut out = PackageSet::new();
        if let Some(s) = self.forward_before.get(pkg) {
            out.extend(s.iter().cloned());
        }
        for b in extra_before {
            if !b.is_empty() {
                out.insert(b.clone());
            }
        }
        if let Some(s) = self.rev_before.get(pkg) {
            out.extend(s.iter().cloned());
        }

        // Keep regular mods ahead of `LoadThemLast` / bottom-tier performance mods
        // unless this mod itself belongs at the bottom or explicitly loads after one.
        if !self.load_bottom.contains(pkg) {
            for b in self.load_bottom.iter() {
                if !must_after.contains(b) {
                    out.insert(b.clone());
                }
            }
        }
        out.iter()
            .filter(|id| !id.matches_steam_variant(pkg))
            .cloned()
            .collect()
    }

    /// Computes longest-path topological depth in one left-to-right pass over the
    /// current active load order (cycles automatically break along existing order).
    fn active_depths(&self, active_mods: &[PackageId]) -> PackageMap<usize> {
        let mut depths: PackageMap<usize> = PackageMap::with_capacity(active_mods.len());
        for pkg in active_mods {
            let mut d = 0usize;
            let ma = self.must_after(pkg, &[], &[]);
            for a in ma.iter() {
                if let Some(&ad) = depths.get(a) {
                    d = d.max(ad + 1);
                }
            }
            depths.insert(pkg, d);
        }
        depths
    }
}

impl ModsConfig {
    /// Plans where `hints.package_id` would be inserted into `self.active_mods`
    /// without mutating either `self` or `ctx`. Returns `None` if the package ID
    /// is empty or already active (matching across `_steam` twins).
    pub fn plan_insertion(
        &self,
        hints: &ModOrderHints,
        ctx: &LoadOrderContext,
    ) -> Option<InsertionPlan> {
        let pkg = hints.package_id.clone();
        if pkg.is_empty() || self.contains(&pkg) {
            return None;
        }

        let mut index_map: PackageMap<usize> = PackageMap::with_capacity(self.active_mods.len());
        for (idx, id) in self.active_mods.iter().enumerate() {
            index_map.insert(id, idx);
        }

        let must_after = ctx.must_after(&pkg, &hints.load_after, &hints.load_before);
        let must_before = ctx.must_before(&pkg, &must_after, &hints.load_before);

        let lo = must_after
            .iter()
            .filter_map(|a| index_map.get(a).copied())
            .max()
            .map(|idx| idx + 1)
            .unwrap_or(0);

        let hi = must_before
            .iter()
            .filter_map(|b| index_map.get(b).copied())
            .min()
            .unwrap_or(self.active_mods.len());

        let mut conflicts = Vec::new();
        let insert_at = if lo > hi {
            collect_conflicts(&pkg, &must_before, &index_map, lo, ctx, &mut conflicts);
            // Rare conflicting rules: prefer satisfying `loadAfter`/dependencies (`lo`).
            lo.min(self.active_mods.len())
        } else {
            pick_tier_slot(&self.active_mods, hints, &must_after, lo, hi, ctx)
        };

        let clamped = insert_at.min(self.active_mods.len());
        let after_neighbor = clamped
            .checked_sub(1)
            .and_then(|i| self.active_mods.get(i))
            .cloned();
        let before_neighbor = self.active_mods.get(clamped).cloned();

        Some(InsertionPlan {
            in_load_bottom: ctx.is_load_bottom(&pkg),
            package_id: pkg,
            insert_index: clamped,
            lower_bound: lo,
            upper_bound: hi,
            after_neighbor,
            before_neighbor,
            conflicts,
        })
    }

    /// Inserts a packageId using full forward + reverse `About.xml` constraints,
    /// Core/DLC + `LoadThemLast` bounds, and RimWorld's topological-tier alphabetical
    /// placement, without reordering any existing mod.
    /// Returns true if inserted, false if already active (including `_steam` twins).
    pub fn insert_with_context(
        &mut self,
        hints: &ModOrderHints,
        ctx: &mut LoadOrderContext,
    ) -> bool {
        let Some(plan) = self.plan_insertion(hints, ctx) else {
            return false;
        };
        self.active_mods.insert(plan.insert_index, plan.package_id);
        ctx.register_hints(hints);
        true
    }
}

fn collect_conflicts(
    pkg: &PackageId,
    must_before: &PackageSet,
    index_map: &PackageMap<usize>,
    lo: usize,
    ctx: &LoadOrderContext,
    out: &mut Vec<LoadOrderConflict>,
) {
    let mut violated: Vec<(usize, PackageId)> = must_before
        .iter()
        .filter_map(|b| {
            let pos = *index_map.get(b)?;
            (pos < lo).then(|| (pos, b.clone()))
        })
        .collect();
    violated.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, against) in violated {
        let (kind, reason) = if ctx.is_load_bottom(&against) {
            (
                ConflictKind::LoadLastViolation,
                format!(
                    "{pkg} must load after dependencies past load-last mod {against}"
                ),
            )
        } else {
            (
                ConflictKind::MustLoadBefore,
                format!(
                    "{pkg} must load before {against}, but its loadAfter constraints place it later"
                ),
            )
        };
        out.push(LoadOrderConflict {
            package_id: pkg.clone(),
            against,
            kind,
            reason,
        });
    }
}

fn pick_tier_slot(
    active_mods: &[PackageId],
    hints: &ModOrderHints,
    must_after: &PackageSet,
    lo: usize,
    hi: usize,
    ctx: &LoadOrderContext,
) -> usize {
    let depths = ctx.active_depths(active_mods);
    let my_depth = must_after
        .iter()
        .filter_map(|a| depths.get(a).copied())
        .max()
        .map(|d| d + 1)
        .unwrap_or(0);
    let my_name = hints
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(hints.package_id.as_str())
        .to_ascii_lowercase();

    // Place alphabetically among existing mods in the same topological tier within `[lo, hi)`.
    let mut last_same_tier: Option<usize> = None;
    let mut alpha_slot: Option<usize> = None;
    let mut first_deeper: Option<usize> = None;

    for (i, other) in active_mods.iter().enumerate().take(hi).skip(lo) {
        let d = depths.get(other).copied().unwrap_or(0);
        if d == my_depth {
            last_same_tier = Some(i);
            if alpha_slot.is_none() && ctx.display_name_lower(other) > my_name.as_str() {
                alpha_slot = Some(i);
            }
        } else if d > my_depth && first_deeper.is_none() {
            first_deeper = Some(i);
        }
    }

    if let Some(pos) = alpha_slot {
        pos
    } else if let Some(last) = last_same_tier {
        (last + 1).min(hi)
    } else if let Some(deeper) = first_deeper {
        deeper
    } else {
        hi
    }
}
