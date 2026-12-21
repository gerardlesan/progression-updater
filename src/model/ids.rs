//! Strongly typed, normalized domain identifiers (`PackageId`, `WorkshopId`).
//!
//! Enforcing normalization at construction eliminates case-sensitivity mismatches,
//! `_steam` suffix duplication, and `0`-as-sentinel Workshop ID bugs at compile time.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU64;
use std::ops::Deref;
use std::str::FromStr;

/// A RimWorld mod `packageId`, guaranteed trimmed and ASCII-lowercased.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageId(String);

impl PackageId {
    /// Normalizes `raw` (trim + ASCII lowercase) into a `PackageId`.
    pub fn new(raw: impl AsRef<str>) -> Self {
        Self(raw.as_ref().trim().to_ascii_lowercase())
    }

    /// Normalizes `raw`, returning `None` if empty after trimming.
    pub fn try_new(raw: impl AsRef<str>) -> Option<Self> {
        let id = Self::new(raw);
        (!id.is_empty()).then_some(id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Base ID without RimWorld's optional `_steam` suffix.
    pub fn base_without_steam(&self) -> &str {
        strip_steam_suffix(&self.0)
    }

    /// Returns the `_steam`-toggled twin (`foo.bar` ↔ `foo.bar_steam`).
    pub fn steam_twin(&self) -> Self {
        let base = self.base_without_steam();
        if base.len() != self.0.len() {
            Self(base.to_string())
        } else {
            Self(format!("{base}_steam"))
        }
    }

    /// True if `self` and `other` refer to the same mod, ignoring an optional `_steam` suffix.
    pub fn matches_steam_variant(&self, other: &Self) -> bool {
        self.base_without_steam() == other.base_without_steam()
    }
}

/// A set of normalized [`PackageId`]s whose membership lookups automatically match
/// RimWorld's optional `_steam` suffix in both directions (`foo.bar` ↔ `foo.bar_steam`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageSet {
    exact: HashSet<PackageId>,
}

impl PackageSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            exact: HashSet::with_capacity(cap),
        }
    }

    pub fn insert(&mut self, id: PackageId) -> bool {
        self.exact.insert(id)
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }

    pub fn len(&self) -> usize {
        self.exact.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &PackageId> {
        self.exact.iter()
    }

    /// True if `id` or its `_steam` twin is in the set.
    pub fn contains(&self, id: &PackageId) -> bool {
        self.active_spelling_lower(id.as_str()).is_some()
    }

    /// True if `raw` (trimmed & lowercased) or its `_steam` twin is in the set.
    pub fn contains_str(&self, raw: &str) -> bool {
        self.active_spelling(raw).is_some()
    }

    /// Returns the exact spelling stored in the set matching `pkg` (or its `_steam` twin),
    /// with zero allocation on the exact lowercased match path.
    pub fn active_spelling(&self, pkg: &str) -> Option<&str> {
        let trimmed = pkg.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
            return self.active_spelling_lower(trimmed);
        }
        let lower = trimmed.to_ascii_lowercase();
        self.active_spelling_lower(&lower)
    }

    fn active_spelling_lower(&self, lower: &str) -> Option<&str> {
        if let Some(hit) = self.exact.get(lower) {
            return Some(hit.as_str());
        }
        let base = strip_steam_suffix(lower);
        if base.len() != lower.len() {
            return self.exact.get(base).map(PackageId::as_str);
        }
        let with_steam = format!("{base}_steam");
        self.exact.get(with_steam.as_str()).map(PackageId::as_str)
    }
}

impl FromIterator<PackageId> for PackageSet {
    fn from_iter<T: IntoIterator<Item = PackageId>>(iter: T) -> Self {
        Self {
            exact: iter.into_iter().collect(),
        }
    }
}

impl Extend<PackageId> for PackageSet {
    fn extend<T: IntoIterator<Item = PackageId>>(&mut self, iter: T) {
        self.exact.extend(iter);
    }
}

/// A map keyed by canonical (`_steam`-stripped, lowercased) [`PackageId`] so
/// lookups automatically match RimWorld's optional `_steam` suffix in both
/// directions (`foo.bar` ↔ `foo.bar_steam`) with zero allocation on `get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMap<V> {
    inner: HashMap<String, V>,
}

impl<V> Default for PackageMap<V> {
    fn default() -> Self {
        Self {
            inner: HashMap::new(),
        }
    }
}

impl<V> PackageMap<V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            inner: HashMap::with_capacity(cap),
        }
    }

    pub fn insert(&mut self, id: &PackageId, value: V) -> Option<V> {
        self.inner.insert(id.base_without_steam().to_string(), value)
    }

    pub fn get(&self, id: &PackageId) -> Option<&V> {
        self.inner.get(id.base_without_steam())
    }

    pub fn get_mut(&mut self, id: &PackageId) -> Option<&mut V> {
        self.inner.get_mut(id.base_without_steam())
    }

    pub fn contains_key(&self, id: &PackageId) -> bool {
        self.inner.contains_key(id.base_without_steam())
    }

    pub fn remove(&mut self, id: &PackageId) -> Option<V> {
        self.inner.remove(id.base_without_steam())
    }

    pub fn entry_or_default(&mut self, id: &PackageId) -> &mut V
    where
        V: Default,
    {
        self.inner
            .entry(id.base_without_steam().to_string())
            .or_default()
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.inner.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.inner.values()
    }
}

/// Strips RimWorld's optional `_steam` packageId suffix (single source of truth).
pub fn strip_steam_suffix(lower_pkg: &str) -> &str {
    lower_pkg.strip_suffix("_steam").unwrap_or(lower_pkg)
}

/// Returns the exact spelling of `pkg` present in an already-lowercased `active` set,
/// matching both `<base>` and `<base>_steam` with zero allocation on the exact-match path.
pub fn active_spelling<'a>(pkg: &str, active: &'a HashSet<String>) -> Option<&'a str> {
    let trimmed = pkg.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
        return active_spelling_lower(trimmed, active);
    }
    let lower = trimmed.to_ascii_lowercase();
    active_spelling_lower(&lower, active)
}

fn active_spelling_lower<'a>(lower: &str, active: &'a HashSet<String>) -> Option<&'a str> {
    if let Some(hit) = active.get(lower) {
        return Some(hit.as_str());
    }
    let base = strip_steam_suffix(lower);
    if base.len() != lower.len() {
        return active.get(base).map(String::as_str);
    }
    let with_steam = format!("{base}_steam");
    active.get(&with_steam).map(String::as_str)
}

/// True if `pkg` (or its `_steam` / non-`_steam` twin) is present in `active`.
pub fn set_contains_package(active: &HashSet<String>, pkg: &str) -> bool {
    active_spelling(pkg, active).is_some()
}

impl Deref for PackageId {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for PackageId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for PackageId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for PackageId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for PackageId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl PartialEq<str> for PackageId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for PackageId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for PackageId {
    fn eq(&self, other: &String) -> bool {
        self.0 == *other
    }
}

impl PartialEq<PackageId> for &str {
    fn eq(&self, other: &PackageId) -> bool {
        *self == other.0
    }
}

impl Serialize for PackageId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PackageId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::new(raw))
    }
}

/// A non-zero Steam Workshop published file ID.
/// Uses `NonZeroU64` so `Option<WorkshopId>` is 8 bytes and `0` can never act as a sentinel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkshopId(NonZeroU64);

impl WorkshopId {
    pub const fn new(raw: u64) -> Option<Self> {
        match NonZeroU64::new(raw) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for WorkshopId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.get())
    }
}

impl From<WorkshopId> for u64 {
    fn from(value: WorkshopId) -> Self {
        value.0.get()
    }
}

impl TryFrom<u64> for WorkshopId {
    type Error = &'static str;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value).ok_or("Steam Workshop ID must be non-zero")
    }
}

impl FromStr for WorkshopId {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = s.trim().parse::<u64>().map_err(|_| "invalid Workshop ID")?;
        Self::try_from(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_id_always_normalizes_and_round_trips_json() {
        let a = PackageId::new("  Ludeon.RimWorld.Biotech ");
        let b: PackageId = "ludeon.rimworld.biotech".into();
        assert_eq!(a, b);
        assert_eq!(a.as_str(), "ludeon.rimworld.biotech");

        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, "\"ludeon.rimworld.biotech\"");
        let parsed: PackageId = serde_json::from_str("\"Ludeon.RimWorld.Biotech\"").unwrap();
        assert_eq!(parsed, b);
    }

    #[test]
    fn package_id_steam_variant_matching_works_both_ways() {
        let mut active = HashSet::new();
        active.insert("author.coolmod_steam".to_string());
        active.insert("author.localonly".to_string());

        assert_eq!(
            active_spelling("Author.CoolMod", &active),
            Some("author.coolmod_steam")
        );
        assert_eq!(
            active_spelling("author.localonly_steam", &active),
            Some("author.localonly")
        );
        assert_eq!(active_spelling("author.missing", &active), None);
    }

    #[test]
    fn workshop_id_rejects_zero_and_round_trips_json() {
        assert_eq!(WorkshopId::new(0), None);
        assert!("0".parse::<WorkshopId>().is_err());

        let id: WorkshopId = "2009463077".parse().unwrap();
        assert_eq!(id.get(), 2009463077);
        assert_eq!(serde_json::to_string(&id).unwrap(), "2009463077");
        let back: WorkshopId = serde_json::from_str("2009463077").unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<WorkshopId>("0").is_err());
    }

    #[test]
    fn property_package_set_matches_steam_variants_symmetrically() {
        let mut seed: u64 = 0x243f_6a88_85a3_08d3;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        let bases = ["author.alpha", "ludeon.rimworld", "mod.with.dots", "x.y_z"];
        for _ in 0..200 {
            let mut set = PackageSet::new();
            let mut included_bases = Vec::new();
            for base in bases {
                if next() % 2 == 0 {
                    let stored = if next() % 2 == 0 {
                        format!("  {}_STEAM\t", base.to_ascii_uppercase())
                    } else {
                        base.to_ascii_uppercase()
                    };
                    let id = PackageId::new(&stored);
                    assert_eq!(id.as_str(), id.as_str().trim().to_ascii_lowercase());
                    assert_eq!(id.steam_twin().steam_twin(), id);
                    set.insert(id);
                    included_bases.push(base);
                }
            }
            for base in bases {
                let expected = included_bases.contains(&base);
                let plain = PackageId::new(base);
                let steam = PackageId::new(format!("{base}_steam"));
                assert_eq!(set.contains(&plain), expected);
                assert_eq!(set.contains(&steam), expected);
                assert_eq!(set.contains_str(&format!(" {} ", base.to_ascii_uppercase())), expected);
                assert_eq!(
                    set.contains_str(&format!("{}_STEAM", base.to_ascii_uppercase())),
                    expected
                );
                assert!(plain.matches_steam_variant(&steam));
                assert!(steam.matches_steam_variant(&plain));
            }
        }
    }

    #[test]
    fn property_package_map_matches_steam_variants_symmetrically() {
        let mut seed: u64 = 0x517c_c1b7_2722_0a95;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        let bases = ["author.alpha", "ludeon.rimworld", "ferny.loadthemlast", "x.y_z"];
        for _ in 0..200 {
            let mut map: PackageMap<u64> = PackageMap::new();
            let mut expected: HashMap<&str, u64> = HashMap::new();
            for base in bases {
                if next() % 2 == 0 {
                    let val = next();
                    let id = if next() % 2 == 0 {
                        PackageId::new(format!(" {base}_STEAM "))
                    } else {
                        PackageId::new(base.to_ascii_uppercase())
                    };
                    map.insert(&id, val);
                    expected.insert(base, val);
                }
            }
            assert_eq!(map.len(), expected.len());
            for base in bases {
                let want = expected.get(base);
                let plain = PackageId::new(base);
                let steam = PackageId::new(format!("{base}_steam"));
                assert_eq!(map.get(&plain), want);
                assert_eq!(map.get(&steam), want);
                assert_eq!(map.contains_key(&plain), want.is_some());
                assert_eq!(map.contains_key(&steam), want.is_some());
            }
        }
    }
}
