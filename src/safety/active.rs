//! What the active mods provide, and what they require.
//!
//! Removing mods takes away only what no remaining mod still provides, and
//! breaks only what a remaining mod still requires. Both questions are
//! answered from this index, built in one pass over every active mod (Core and
//! DLCs included) with the conditions each piece loads under, and asked per
//! removal scenario ([`Leaving`]). It is reused while the active mods and
//! their files stay the same.

use super::dotnet::read_assembly_header;
use super::load_folders::{Gate, gates_hold, resolve_active_load_folders};
use super::xml_inspect::{Gated, def_family, def_key, inspect_active_folders};
use crate::local_mods::{LocalModIndex, LocalModInfo};
use crate::mods_config::ModsConfig;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Def families whose defs live in save grids (see [`super::save_scan::Grid`]).
pub const GRID_FAMILIES: &[&str] = &[
    "TerrainDef",
    "BiomeDef",
    "TileMutatorDef",
    "RoadDef",
    "RiverDef",
    "RoofDef",
    "ThingDef",
];

/// An active mod, as named in evidence.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ModRef {
    /// Lowercased `packageId`.
    pub package_id: String,
    pub name: String,
}

/// A mod providing or requiring something, and the conditions under which it
/// does (`MayRequire`, `LoadFolders.xml` `IfModActive`).
#[derive(Debug)]
pub struct Provision {
    pub owner: Arc<ModRef>,
    pub gates: Vec<Gate>,
}

pub type Owners = HashMap<String, Vec<Provision>>;

/// The mods one removal scenario takes away: every pending removal, plus the
/// candidate being rated (which may be a Hidden one, not pending).
pub struct Leaving<'a> {
    /// Lowercased package IDs of the pending removals.
    pub pending: &'a HashSet<String>,
    /// Lowercased package ID of the candidate.
    pub candidate: &'a str,
}

impl Leaving<'_> {
    pub fn contains(&self, package_id: &str) -> bool {
        package_id == self.candidate || self.pending.contains(package_id)
    }
}

#[derive(Debug, Default)]
pub struct ActiveIndex {
    /// Identifies the active mods (and their files) this index was built from.
    pub fingerprint: u64,

    // ── Provided ──
    /// `def_key(family, defName)` -> mods loading that def.
    pub defs: Owners,
    /// Def `Name="..."` -> mods providing that inheritable parent.
    pub parents: Owners,
    /// Lowercased assembly name -> mods shipping it.
    pub assemblies: Owners,
    /// C# type (save spelling) -> mods defining it.
    pub types: Owners,
    /// Def family -> every loaded def name in it, for the families stored in
    /// save grids by short hash ([`super::save_scan::Grid`]): the set RimWorld
    /// hashed when the save was written.
    pub grid_family_defs: HashMap<String, HashSet<String>>,
    /// Def `Name="..."` -> (its `ParentName`, its own `<saveCompressible>`),
    /// to resolve what a def inherits from parents in other mods.
    pub named_defs: HashMap<String, (String, Option<bool>)>,

    // ── Required ──
    /// Lowercased assembly -> mods whose types inherit from it (boot fails without it).
    pub hard_assembly_refs: Owners,
    /// Lowercased assembly -> mods calling into it from method bodies only (optional compat).
    pub soft_assembly_refs: Owners,
    /// Def `ParentName` -> mods whose loaded defs inherit from it.
    pub parent_refs: Owners,
    /// C# type -> mods whose defs are built from it: a def's own type and its
    /// `<thingClass>`, `<workerClass>`, … fields. Without it the def breaks.
    pub class_fields: Owners,
    /// C# type -> mods listing it as an entry inside a def (comps,
    /// extensions). Without it that entry is dropped with an error.
    pub class_items: Owners,
}

impl ActiveIndex {
    /// Whether instances of `def` are saved in the compressed thing map
    /// (natural rock, ore and chunks): its own `<saveCompressible>`, or the
    /// nearest parent's that sets it.
    pub fn save_compressible(&self, def: &super::xml_inspect::FoundDef) -> bool {
        let mut setting = def.save_compressible;
        let mut parent = def.parent_name.as_str();
        for _ in 0..32 {
            if let Some(value) = setting {
                return value;
            }
            let Some((next, value)) = self.named_defs.get(parent) else {
                return false;
            };
            setting = *value;
            parent = next;
        }
        false
    }

    /// Mods in `owners[key]` that still provide or require it once `leaving`
    /// is gone: not a leaving mod, and not content that loads only while a
    /// leaving mod is active (its compatibility patches).
    pub fn remaining<'a>(
        owners: &'a Owners,
        key: &str,
        leaving: &'a Leaving<'a>,
    ) -> impl Iterator<Item = &'a ModRef> {
        owners
            .get(key)
            .into_iter()
            .flatten()
            .filter(move |p| {
                !leaving.contains(&p.owner.package_id)
                    && gates_hold(&p.gates, |pkg| leaving.contains(pkg))
            })
            .map(|p| p.owner.as_ref())
    }

    /// Whether a remaining mod still provides `key`.
    pub fn still_provided(owners: &Owners, key: &str, leaving: &Leaving) -> bool {
        Self::remaining(owners, key, leaving).next().is_some()
    }

    pub fn build(
        fingerprint: u64,
        mods_config: &ModsConfig,
        local_index: &LocalModIndex,
        target_version: Option<&str>,
    ) -> Self {
        let active: HashSet<String> = mods_config
            .active_mods
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect();
        let mods: Vec<&LocalModInfo> = mods_config
            .active_mods
            .iter()
            .filter_map(|p| local_index.by_package_id.get(p).map(Arc::as_ref))
            .collect();

        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk_size = mods.len().div_ceil(workers).max(1);
        let parts: Vec<Vec<ModFacts>> = std::thread::scope(|scope| {
            let handles: Vec<_> = mods
                .chunks(chunk_size)
                .map(|chunk| {
                    let active = &active;
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|info| ModFacts::gather(info, target_version, active))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        let mut index = ActiveIndex {
            fingerprint,
            ..Default::default()
        };
        for facts in parts.into_iter().flatten() {
            facts.record_into(&mut index);
        }
        index
    }
}

/// Keys with the conditions they load under. A key seen both gated and
/// ungated keeps only the ungated sighting, which always holds.
#[derive(Default)]
struct GatedSet(HashMap<String, Vec<Vec<Gate>>>);

impl GatedSet {
    fn insert(&mut self, key: String, gates: &[Gate]) {
        let sightings = self.0.entry(key).or_default();
        if sightings.iter().any(Vec::is_empty) {
            return;
        }
        if gates.is_empty() {
            sightings.clear();
        }
        sightings.push(gates.to_vec());
    }

    fn extend(&mut self, items: impl IntoIterator<Item = Gated<String>>) {
        for item in items {
            self.insert(item.value, &item.gates);
        }
    }

    fn contains(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
}

/// What one staying mod provides and requires.
struct ModFacts {
    owner: Arc<ModRef>,
    named_defs: Vec<super::xml_inspect::NamedDef>,
    /// (family, def name) for defs of grid-stored families.
    grid_family_defs: Vec<(String, String)>,
    defs: GatedSet,
    parents: GatedSet,
    assemblies: GatedSet,
    types: GatedSet,
    hard_assembly_refs: GatedSet,
    soft_assembly_refs: GatedSet,
    parent_refs: GatedSet,
    class_fields: GatedSet,
    class_items: GatedSet,
}

impl ModFacts {
    fn gather(info: &LocalModInfo, target_version: Option<&str>, active: &HashSet<String>) -> Self {
        let folders = resolve_active_load_folders(&info.folder_path, target_version, active);
        let xml = inspect_active_folders(&folders, active);

        let mut assemblies = GatedSet::default();
        let mut types = GatedSet::default();
        let mut hard = GatedSet::default();
        let mut soft = GatedSet::default();
        for dll in &xml.dlls {
            let Some(header) = read_assembly_header(&dll.value) else {
                continue;
            };
            let gates = &dll.gates;
            if let Some(name) = header.defined_name {
                assemblies.insert(name.to_ascii_lowercase(), gates);
            }
            for ty in header.defined_types {
                types.insert(ty, gates);
            }
            let external = |n: String| {
                Some(n.to_ascii_lowercase()).filter(|n| !is_system_or_runtime_assembly(n))
            };
            for name in header
                .hard_referenced_names
                .into_iter()
                .filter_map(external)
            {
                hard.insert(name, gates);
            }
            for name in header
                .soft_referenced_names
                .into_iter()
                .filter_map(external)
            {
                soft.insert(name, gates);
            }
        }
        // A mod never depends on itself.
        hard.0.retain(|a, _| !assemblies.contains(a));
        soft.0
            .retain(|a, _| !assemblies.contains(a) && !hard.contains(a));

        let grid_family_defs = xml
            .defs
            .iter()
            .map(|d| (def_family(&d.def_type), &d.def_name))
            .filter(|(family, _)| GRID_FAMILIES.contains(family))
            .map(|(family, name)| (family.to_string(), name.clone()))
            // RimWorld hashes the ThingDefs it derives (corpses, blueprints) too.
            .chain(
                xml.implicit_defs
                    .iter()
                    .map(|d| ("ThingDef".to_string(), d.def_name.clone())),
            )
            .collect();
        let mut defs = GatedSet::default();
        for d in &xml.defs {
            defs.insert(def_key(def_family(&d.def_type), &d.def_name), &d.gates);
        }
        for d in &xml.implicit_defs {
            defs.insert(def_key("ThingDef", &d.def_name), &d.gates);
        }
        let mut parents = GatedSet::default();
        parents.extend(xml.parent_names);
        let mut parent_refs = GatedSet::default();
        parent_refs.extend(
            xml.parent_refs
                .into_iter()
                .filter(|p| !parents.contains(&p.value)),
        );
        let mut class_fields = GatedSet::default();
        class_fields.extend(
            xml.class_fields
                .into_iter()
                .filter(|c| !types.contains(&c.value)),
        );
        let mut class_items = GatedSet::default();
        class_items.extend(
            xml.class_items
                .into_iter()
                .filter(|c| !types.contains(&c.value)),
        );

        ModFacts {
            owner: Arc::new(ModRef {
                package_id: info.package_id.to_ascii_lowercase(),
                name: info.name.clone(),
            }),
            grid_family_defs,
            named_defs: xml.named_defs.clone(),
            defs,
            parents,
            assemblies,
            types,
            hard_assembly_refs: hard,
            soft_assembly_refs: soft,
            parent_refs,
            class_fields,
            class_items,
        }
    }

    fn record_into(self, index: &mut ActiveIndex) {
        for named in self.named_defs {
            index
                .named_defs
                .entry(named.name)
                .or_insert((named.parent_name, named.save_compressible));
        }
        for (family, name) in self.grid_family_defs {
            index
                .grid_family_defs
                .entry(family)
                .or_default()
                .insert(name);
        }
        let owner = self.owner;
        let add = |map: &mut Owners, set: GatedSet| {
            for (key, sightings) in set.0 {
                let entries = map.entry(key).or_default();
                for gates in sightings {
                    entries.push(Provision {
                        owner: owner.clone(),
                        gates,
                    });
                }
            }
        };
        add(&mut index.defs, self.defs);
        add(&mut index.parents, self.parents);
        add(&mut index.assemblies, self.assemblies);
        add(&mut index.types, self.types);
        add(&mut index.hard_assembly_refs, self.hard_assembly_refs);
        add(&mut index.soft_assembly_refs, self.soft_assembly_refs);
        add(&mut index.parent_refs, self.parent_refs);
        add(&mut index.class_fields, self.class_fields);
        add(&mut index.class_items, self.class_items);
    }
}

/// Framework assemblies every mod references; never a mod dependency.
pub fn is_system_or_runtime_assembly(lower: &str) -> bool {
    matches!(
        lower,
        "mscorlib"
            | "netstandard"
            | "system"
            | "assembly-csharp"
            | "assembly-csharp-firstpass"
            | "unityengine"
            | "unity.textmeshpro"
            | "microsoft.csharp"
    ) || lower.starts_with("system.")
        || lower.starts_with("unityengine.")
        || lower.starts_with("unity.")
        || lower.starts_with("mono.")
        || lower.starts_with("microsoft.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provision(pkg: &str, gates: &[&[&str]]) -> Provision {
        Provision {
            owner: Arc::new(ModRef {
                package_id: pkg.into(),
                name: pkg.into(),
            }),
            gates: gates
                .iter()
                .map(|g| Gate::from(g.iter().map(|p| p.to_string()).collect::<Vec<_>>()))
                .collect(),
        }
    }

    #[::core::prelude::v1::test]
    fn a_provision_counts_only_if_it_outlives_the_removed_mod() {
        let mut owners: Owners = HashMap::new();
        owners.insert(
            "0harmony".into(),
            vec![
                provision("candidate", &[]),
                provision("compat", &[&["candidate"]]),
                provision("either", &[&["candidate", "other"]]),
            ],
        );
        let pending = HashSet::from(["pending".to_string()]);
        let leaving = Leaving {
            pending: &pending,
            candidate: "candidate",
        };
        let names: Vec<&str> = ActiveIndex::remaining(&owners, "0harmony", &leaving)
            .map(|m| m.package_id.as_str())
            .collect();
        // Not a leaving mod, not content gated on leaving mods alone; any-of
        // gates with a remaining member survive.
        assert_eq!(names, ["either"]);
        assert!(ActiveIndex::still_provided(&owners, "0harmony", &leaving));
        assert!(!ActiveIndex::still_provided(&owners, "missing", &leaving));
        owners
            .get_mut("0harmony")
            .unwrap()
            .push(provision("both", &[&["candidate", "pending"]]));
        assert_eq!(
            ActiveIndex::remaining(&owners, "0harmony", &leaving).count(),
            1
        );
    }
}
