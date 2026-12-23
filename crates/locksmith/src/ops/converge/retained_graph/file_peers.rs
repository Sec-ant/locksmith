//! A flattened consumer can name the same peer version from two different sources.
use crate::{
    Conflict, Lockfile, Value,
    model::{graph, pin, schema},
    peer,
    resolve::required_peers::{file_peer_changes, instance},
};
use std::collections::HashSet;

pub(super) fn shared_by_adopter(
    locks: [&Lockfile; 2],
    result: &Lockfile,
    adopted: &Value,
    conflicts: &[Conflict],
    inherit_root: bool,
) -> bool {
    let [base, native] = locks.map(|l| l.project().expect("project inputs"));
    let out = result.project().expect("assembled project");
    conflicts.iter().all(|conflict| {
        // All conflicts here come from shared_conflict(section, key, old, new).
        let key = conflict.path[1].as_str();
        let installed = &native["snapshots"][key];
        if conflict.path[0] != "snapshots"
            || !graph::same_snapshot(conflict.ours.as_ref().unwrap(), &base["snapshots"][key])
            || !graph::same_snapshot(conflict.theirs.as_ref().unwrap(), installed)
            || !graph::same_snapshot(&out["snapshots"][key], installed)
            || !result.same_project_peers(locks[1], key)
        {
            return false;
        }
        let Some(changes) = file_peer_changes(locks, key) else {
            return false;
        };
        adopted.as_object().unwrap().iter().any(|(id, roots)| {
            let scopes =
                [native, out].map(|doc| peer::importer_scope(&doc["importers"], id, inherit_root));
            let mut scratch = String::new();
            changes.iter().all(|&(name, raw)| {
                let expected = instance(native, ".", name, raw, &mut scratch)
                    .expect("file peer change resolved in native lock");
                [native, out].into_iter().zip(&scopes).all(|(doc, scope)| {
                    scope
                        .get(name)
                        .and_then(|r| instance(doc, ".", name, r, &mut scratch))
                        .as_ref()
                        == Some(&expected)
                })
            }) && reaches_consumer([base, native, out], id, roots, &changes, key)
        })
    })
}

/// The selected root and every edge leading to the consumer must still load
/// the native instance. The provider's own subtree cannot witness itself.
fn reaches_consumer(
    [base, native, out]: [&Value; 3],
    id: &str,
    roots: &Value,
    changes: &[(&str, &str)],
    consumer: &str,
) -> bool {
    let [old_rows, native_rows, out_rows] =
        [base, native, out].map(|d| graph::section(d, "snapshots"));
    let mut scratch = String::new();
    let mut previous = String::new();
    let mut shared = |alias: &str, native_ref: &Value, out_ref: &Value| {
        let left = pin::SnapshotLocator::from_raw(native_ref.as_str()?)?;
        let right = pin::SnapshotLocator::from_raw(out_ref.as_str()?)?;
        let (a, _) = schema::resolve_snapshot_record(alias, left, native_rows, &mut scratch)?;
        let (b, _) = schema::resolve_snapshot_record(alias, right, out_rows, &mut scratch)?;
        (a == b).then(|| a.into_str())
    };
    let mut pending = Vec::new();
    for group in schema::DEPENDENCY_GROUPS {
        for (alias, entry) in graph::section(roots, group).into_iter().flatten() {
            let raw = &entry["version"];
            if entry == &native["importers"][id][group][alias]
                && let Some(key) =
                    shared(alias, raw, &out["importers"][id][group][alias]["version"])
            {
                let previous_key = base["importers"][id][group][alias]["version"]
                    .as_str()
                    .and_then(pin::SnapshotLocator::from_raw)
                    .and_then(|r| {
                        schema::resolve_snapshot_record(alias, r, old_rows, &mut previous)
                    });
                if previous_key.is_none_or(|(old, _)| old.as_str() != key)
                    && !changes.iter().any(|&(name, native_raw)| {
                        pin::SnapshotLocator::from_raw(native_raw)
                            .and_then(|r| {
                                schema::resolve_snapshot_record(name, r, native_rows, &mut previous)
                            })
                            .is_some_and(|(provider, _)| provider.as_str() == key)
                    })
                {
                    pending.push(key);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    while let Some(key) = pending.pop() {
        if key == consumer {
            return true;
        }
        if seen.insert(key) {
            for (group, name, raw) in graph::dep_edges(&native["snapshots"][key]) {
                pending.extend(shared(name, raw, &out["snapshots"][key][group][name]));
            }
        }
    }
    false
}
