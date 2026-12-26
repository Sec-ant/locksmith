//! Adopt a native importer root when retaining its older publication would
//! require a joint sibling projection with no witness for that publication.
use super::{FinalScope, Pin, Providers};
use crate::{
    Value, WorkspaceConfig,
    model::{graph, pin, schema},
    peer,
};
use std::collections::{BTreeSet, HashSet};

/// A provider edit can add or remove an automatically supplied peer of
/// several siblings. A partial projection has no witness for that group.
/// Accept its installed root only when the same importer selected it, all
/// immediate artifacts agree and only inherited, implicit names changed shape.
pub(super) fn coupled_root<'a>(
    docs: [&'a Value; 2],
    id: &str,
    root: &Pin,
    [prior, witness]: [&str; 2],
    [desired, observed]: [&Providers; 2],
    scope: &FinalScope<'_>,
) -> Option<&'a str> {
    use crate::resolve::ordinary::shared::{reader_children::targets, same_artifact};
    let [base, native] = docs;
    let raw = native["importers"][id][root.group][&root.name]["version"].as_str()?;
    let before = &base["snapshots"][prior];
    let after = &native["snapshots"][witness];
    let mut scratch = String::new();
    (graph::snapshot_key(&root.name, raw, graph::section(native, "snapshots")) == witness
        && same_artifact(docs, prior, witness)
        && [(desired, observed, before), (observed, desired, after)]
            .into_iter()
            .all(|(left, right, body)| {
                left.keys().all(|name| {
                    right.contains_key(name)
                        || !scope.bindings.contains_key(name)
                            && graph::transitive(body).any(|peer| peer == name)
                })
            })
        && graph::matching_snapshot_edges(before, after, |_, alias, old, new| {
            targets(docs, alias, [old, new], &mut scratch)
                .is_some_and(|[a, b]| same_artifact(docs, a, b))
        }))
    .then_some(raw)
}

pub(super) fn different_release<'a>(
    docs: [&'a Value; 2],
    id: &str,
    root: &Pin,
    current: &str,
    config: Option<&WorkspaceConfig>,
) -> Option<(&'a str, &'a str)> {
    let entry = &docs[1]["importers"][id][root.group][&root.name];
    let spec = entry.get("specifier")?.as_str()?;
    if docs[0]["importers"][id][root.group][&root.name]["specifier"] != spec {
        return None;
    }
    let raw = entry.get("version")?.as_str()?;
    let (key, _) = schema::resolve_snapshot_record(
        &root.name,
        pin::SnapshotLocator::from_raw(raw)?,
        graph::section(docs[1], "snapshots"),
        &mut String::new(),
    )?;
    let key = key.into_str();
    let (name, old) = pin::package_parts(pin::package_key(current))?;
    let (next, version) = pin::package_parts(pin::package_key(key))?;
    let inferred = WorkspaceConfig::default();
    let config = config.unwrap_or(&inferred);
    let (requested, range) = config.registry_request(&root.name, spec);
    (name == next
        && requested == name
        && old != version
        && config.valid_version(old)
        && config.version_matches(range, Some(version))
        && [(&docs[0], current), (&docs[1], key)]
            .into_iter()
            .all(|(d, k)| {
                d["packages"][pin::package_key(k)]["resolution"]["integrity"].is_string()
            }))
    .then_some((raw, key))
}

pub(super) fn fits_scope(
    peers: &mut peer::Merger<'_>,
    doc: &Value,
    root: (&str, &str, &str),
    previous: &[Providers; 2],
    scope: &FinalScope<'_>,
) -> bool {
    let (name, reference, key) = root;
    let mut declarations = scope.declared.clone();
    declarations.insert(name.into(), reference.into());
    let final_scope = peer::canonical_providers(&declarations);
    let changed = |a: &Providers, b: &Providers| {
        a.keys()
            .chain(b.keys())
            .filter(|name| a.get(*name) != b.get(*name))
            .cloned()
            .collect::<BTreeSet<_>>()
    };
    let mixed = changed(&previous[1], &final_scope);
    let replaced = changed(&previous[0], &final_scope);
    let snapshots = graph::section(doc, "snapshots");
    let mut scratch = String::new();
    let mut seen = HashSet::new();
    let mut pending = vec![(key, true)];
    while let Some((key, ordinary_path)) = pending.pop() {
        if !seen.insert((key, ordinary_path)) {
            continue;
        }
        let package = &doc["packages"][pin::package_key(key)];
        let record = &doc["snapshots"][key];
        if graph::peer_names(doc, package, record)
            .iter()
            .any(|name| mixed.contains(*name))
            || peer::explicit_bindings(key).is_some_and(|b| b.keys().any(|n| mixed.contains(*n)))
        {
            return false;
        }
        for (_, dep, value) in graph::dep_edges(record) {
            let Some(raw) = value.as_str() else {
                return false;
            };
            let actual = peer::canonical_binding(dep, raw).0;
            let declared = graph::declares_peer(doc, package, dep);
            if declared && mixed.contains(actual) {
                return false;
            }
            // Peer providers keep their own locked subtrees. Ordinary descent
            // stays in the importer's scope, including optional dependencies.
            let direct = if !ordinary_path || !declared {
                false
            } else if let Some(wire) = peers.selected_peers(1, key) {
                wire.direct(dep) == Some(true)
            } else {
                // A cycle may shorten one provider's token while leaving the
                // others nested. Verify this edge against its actual reference.
                let Ok(direct) =
                    crate::resolve::published::verified_peer_binding(key, dep, Some(raw), || {
                        peers.recorded_bindings(1, key).map(|b| (*b).clone())
                    })
                else {
                    return false;
                };
                direct
            };
            if ordinary_path
                && direct
                && (replaced.contains(dep) || replaced.contains(actual))
                && let Some(wanted) =
                    peer::bound_reference(dep, raw, |n| final_scope.get(n).map(String::as_str))
                && !super::super::snapshot_equivalence::same_reference(
                    dep,
                    (raw, 1),
                    (&wanted, 1),
                    [snapshots; 2],
                    false,
                )
            {
                return false;
            }
            if let Some(locator) = pin::SnapshotLocator::from_raw(raw)
                && let Some((child, _)) =
                    schema::resolve_snapshot_record(dep, locator, snapshots, &mut scratch)
            {
                pending.push((child.into_str(), ordinary_path && !direct));
            }
        }
    }
    true
}
