//! Preserve a shared instance when a fold would switch a link or file provider.
use super::{Value, graph, pin, resolved};
use crate::{DocumentKind, Lockfile, peer};
use std::collections::{BTreeMap, HashSet};

#[derive(Hash, PartialEq, Eq)]
pub(crate) enum Instance<'a> {
    Directory(String),
    Snapshot(&'a str),
}

pub(crate) fn instance<'a>(
    doc: &'a Value,
    owner: &str,
    name: &str,
    raw: &str,
    scratch: &mut String,
) -> Option<Instance<'a>> {
    match raw.strip_prefix("link:") {
        Some(path) => Some(Instance::Directory(graph::linked_importer(owner, path))),
        None => resolved(doc, name, raw, scratch).map(Instance::Snapshot),
    }
}

fn local_reference(name: &str, raw: &str) -> bool {
    raw.starts_with("link:") || pin::file_pin(name, raw).is_some()
}

/// Two input records for the same immutable consumer can share a flat key
/// even though its external peer came from different files or a registry.
/// Return the native bindings only when these are the complete differences.
pub(crate) fn file_peer_changes<'a>(
    locks: [&'a Lockfile; 2],
    key: &str,
) -> Option<Vec<(&'a str, &'a str)>> {
    let [old, native] = locks.map(|lock| lock.project().expect("project sources"));
    let pkg = pin::package_key(key);
    let package = &native["packages"][pkg];
    if !package["resolution"]["integrity"].is_string()
        || !graph::same_package(&old["packages"][pkg], package)
        || !locks[0].same_project_peers(locks[1], key)
    {
        return None;
    }
    let mut changes = Vec::new();
    let mut scratch = String::new();
    let same = graph::matching_snapshot_edges(
        native["snapshots"].get(key)?,
        old["snapshots"].get(key)?,
        |_, name, chosen, previous| {
            let Some((a, b)) = instance(native, ".", name, chosen, &mut scratch).zip(instance(
                old,
                ".",
                name,
                previous,
                &mut scratch,
            )) else {
                return false;
            };
            if a == b {
                return match a {
                    Instance::Directory(_) => true,
                    Instance::Snapshot(k) => {
                        let release = pin::package_key(k);
                        graph::same_package(&native["packages"][release], &old["packages"][release])
                    }
                };
            }
            if !(local_reference(name, previous) || local_reference(name, chosen))
                || !graph::declares_peer(native, package, name)
            {
                return false;
            }
            changes.push((name, chosen));
            true
        },
    );
    if !same || changes.is_empty() {
        return None;
    }
    let mut peers = peer::Merger::from_locks(
        DocumentKind::Project,
        [Some(locks[0]), Some(locks[1]), None],
    );
    let direct = (0..2).all(|side| {
        if crate::model::schema::is_v13([old, native][side]) {
            peers.selected_peers(side, key).is_some_and(|roles| {
                changes
                    .iter()
                    .all(|(name, _)| roles.direct(name) == Some(true))
            })
        } else {
            peers
                .binding_context(side, key, &BTreeMap::new())
                .is_some_and(|bindings| {
                    changes.iter().all(|(name, _)| bindings.contains_key(*name))
                })
        }
    });
    direct.then_some(changes)
}

pub(super) fn displaced<'a>(
    [before, after]: [&'a Value; 2],
    [old, next]: [&str; 2],
    displaced: &mut HashSet<Instance<'a>>,
    scratch: &mut String,
) {
    let prior = &before["snapshots"][old];
    let package = &before["packages"][pin::package_key(old)];
    for name in graph::direct_peer_names(before, package, prior) {
        let Some((_, previous)) = graph::dependency(prior, name) else {
            continue;
        };
        let current = graph::dependency(&after["snapshots"][next], name).map(|(_, r)| r);
        let local = |raw: &str| local_reference(name, raw);
        if current == Some(previous)
            || !(local(previous) || current.is_some_and(local))
            || !graph::declares_peer(after, &after["packages"][pin::package_key(next)], name)
        {
            continue;
        }
        let original =
            instance(before, ".", name, previous, scratch).expect("validated provider reference");
        if current
            .and_then(|r| instance(after, ".", name, r, scratch))
            .as_ref()
            != Some(&original)
        {
            displaced.insert(original);
        }
    }
}

pub(super) fn retains_instance<'a>(
    docs: [&'a Value; 2],
    id: &str,
    inherit: bool,
    displaced: &HashSet<Instance<'a>>,
) -> bool {
    let [before, after] = docs;
    let mut scratch = String::new();
    // Root providers can also be visible to the adopter through pnpm's
    // resolvePeersFromWorkspaceRoot setting.
    if crate::peer::importer_scope(&before["importers"], id, inherit)
        .iter()
        .filter_map(|(name, r)| instance(before, ".", name, r, &mut scratch))
        .any(|p| displaced.contains(&p))
    {
        return true;
    }
    // A sibling may keep loading the old instance although the project never
    // declared that provider. Follow its actual group/alias path in both graphs.
    let mut pair = |owner: &str, name: &str, old: &str, next: &Value| {
        let new = next.as_str()?;
        instance(before, owner, name, old, &mut scratch).zip(instance(
            after,
            owner,
            name,
            new,
            &mut scratch,
        ))
    };
    let mut pending = Vec::new();
    for group in crate::model::schema::DEPENDENCY_GROUPS {
        for (name, entry) in graph::section(&before["importers"][id], group)
            .into_iter()
            .flatten()
        {
            let previous = entry["version"].as_str().expect("importer pin");
            pending.extend(pair(
                id,
                name,
                previous,
                &after["importers"][id][group][name]["version"],
            ));
        }
    }
    let mut seen = HashSet::new();
    while let Some((old, next)) = pending.pop() {
        if old == next && displaced.contains(&old) {
            return true;
        }
        if let (Instance::Snapshot(old), Instance::Snapshot(next)) = (old, next)
            && seen.insert((old, next))
        {
            for (group, name, value) in graph::dep_edges(&before["snapshots"][old]) {
                pending.extend(pair(
                    ".",
                    name,
                    value.as_str().expect("snapshot pin"),
                    &after["snapshots"][next][group][name],
                ));
            }
        }
    }
    false
}
