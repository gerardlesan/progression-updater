//! Strongly typed, normalized domain identifiers (`PackageId`, `WorkshopId`).
//!
//! Enforcing normalization at construction eliminates case-sensitivity mismatches,
//! `_steam` suffix duplication, and `0`-as-sentinel Workshop ID bugs at compile time.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Borrow;
use std::collections::HashSet;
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

    /// True if `self` and `other` refer to the same mod, ignoring an optional `_steam` suffix.
    pub fn matches_steam_variant(&self, other: &Self) -> bool {
        self.base_without_steam() == other.base_without_steam()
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
}
