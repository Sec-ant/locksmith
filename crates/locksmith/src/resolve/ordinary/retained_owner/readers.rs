use std::collections::{HashMap, HashSet};

use crate::{
    Lockfile,
    model::{graph, pin, schema},
};

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Owner<'a> {
    Importer(&'a str),
    Release(&'a str),
}

type Slot<'a> = (Owner<'a>, &'a str, &'a str);

/// A complete parent cannot be restored if doing so separates its child from
/// another surviving consumer of that same baseline instance. Include peers
/// reached through explicit Below bindings alongside ordinary dependency maps.
pub(super) fn still_shared(
    base: &Lockfile,
    result: &Lockfile,
    old: &graph::ReverseOwners<'_>,
    final_owners: &graph::ReverseOwners<'_>,
    targets: &HashSet<String>,
) -> bool {
    let readers: HashSet<_> = targets
        .iter()
        .flat_map(|key| {
            old.importers_of(key).map(Owner::Importer).chain(
                old.parents_of(key)
                    .map(|parent| Owner::Release(pin::package_key(parent))),
            )
        })
        .collect();
    let mut required = HashMap::new();
    bindings(base, old, &readers, |slot, key| {
        let Some(key) = key.filter(|key| targets.contains(*key)) else {
            return true;
        };
        required
            .insert(slot, key)
            .is_none_or(|previous| previous == key)
    }) && bindings(result, final_owners, &readers, |slot, key| {
        required
            .get(&slot)
            .is_none_or(|expected| Some(*expected) == key)
    })
}

fn bindings<'a>(
    lock: &'a Lockfile,
    owners: &graph::ReverseOwners<'_>,
    readers: &HashSet<Owner<'_>>,
    mut visit: impl FnMut(Slot<'a>, Option<&'a str>) -> bool,
) -> bool {
    let doc = lock.project().expect("project graph");
    let snapshots = graph::section(doc, "snapshots");
    let mut scratch = String::new();
    let mut check = |owner, group, name: &'a str, raw: &str| {
        let key = pin::SnapshotLocator::from_raw(raw)
            .and_then(|pin| schema::resolve_snapshot_record(name, pin, snapshots, &mut scratch))
            .map(|(key, _)| key.into_str());
        visit((owner, group, name), key)
    };
    for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
        if !readers.contains(&Owner::Importer(id)) {
            continue;
        }
        for group in schema::DEPENDENCY_GROUPS {
            if !graph::section(importer, group)
                .into_iter()
                .flatten()
                .all(|(name, entry)| {
                    check(
                        Owner::Importer(id),
                        group,
                        name,
                        entry["version"].as_str().expect("importer pin"),
                    )
                })
            {
                return false;
            }
        }
    }
    for (key, body) in snapshots.into_iter().flatten() {
        if !readers.contains(&Owner::Release(pin::package_key(key)))
            || owners.parents_of(key).next().is_none() && owners.importers_of(key).next().is_none()
        {
            continue;
        }
        let owner = Owner::Release(pin::package_key(key));
        if !graph::dep_edges(body).all(|(group, name, raw)| {
            check(owner, group, name, raw.as_str().expect("snapshot pin"))
        }) {
            return false;
        }
        for (name, binding) in lock.project_peer_selection(key).into_iter().flatten() {
            if let graph::PeerBinding::Below(raw) = binding
                && !check(owner, "below", name, raw)
            {
                return false;
            }
        }
    }
    true
}
