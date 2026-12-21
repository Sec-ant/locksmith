//! Keep an installed layout when both versions of an ordinary dependency
//! coexist, but the peer instances beneath them changed between installations.
use super::{Contexts, instance, same_artifact};
use crate::{
    Lockfile, Value, WorkspaceConfig,
    model::{graph, pin},
    peer,
    resolve::locked_subtree,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(super) fn witnessed(
    locks: [&Lockfile; 2],
    parent: &str,
    alias: &str,
    old: &str,
    new: &str,
    configs: [&WorkspaceConfig; 2],
) -> bool {
    let mut inputs = Contexts::new(locks);
    let docs = inputs.docs;
    if old == new
        || [old, new].into_iter().any(|k| {
            k != pin::package_key(k)
                || !same_artifact(docs, k, k)
                || docs.iter().any(|doc| doc["snapshots"].get(k).is_none())
        })
    {
        return false;
    }
    let common: BTreeSet<_> = graph::transitive(&docs[0]["snapshots"][old]).collect();
    let after: BTreeSet<_> = graph::transitive(&docs[1]["snapshots"][new]).collect();
    if common.is_empty()
        || !common.is_subset(&after)
        || common == after
        || common != graph::transitive(&docs[1]["snapshots"][old]).collect()
        || after != graph::transitive(&docs[0]["snapshots"][new]).collect()
        || docs.into_iter().any(|doc| {
            let local = super::local_peer_names(doc, &doc["snapshots"][parent]);
            local.contains(alias)
                || pin::package_parts(old).is_some_and(|(name, _)| local.contains(name))
        })
        || !crate::resolve::platform::accepts((docs[0], old), (docs[1], new))
        || !inputs
            .bindings(0, parent)
            .zip(inputs.bindings(1, parent))
            .is_some_and(|(a, b)| a == b)
    {
        return false;
    }
    let mut changed = false;
    for name in &common {
        let Some((before, now)) = inputs
            .terminal_bindings(0, old, name, false)
            .zip(inputs.terminal_bindings(1, old, name, false))
        else {
            return false;
        };
        if before == now {
            continue;
        }
        // The common peer release is the same artifact. Only its concrete
        // nested assignment moved; this is not a witness for changing versions.
        if before.len() != 1
            || now.len() != 1
            || !before
                .first()
                .copied()
                .flatten()
                .zip(now.first().copied().flatten())
                .is_some_and(|(a, b)| same_artifact(docs, a, b))
        {
            return false;
        }
        changed = true;
    }
    let added = after.difference(&common).copied().collect();
    changed
        && (0..2).all(|side| {
            let doc = docs[side];
            let live = graph::reachable_snapshots_from(
                doc,
                graph::section(doc, "importers").into_iter().flatten(),
            );
            if !live.contains(old) || !live.contains(new) {
                return false;
            }
            // Compare releases inside a single install. The edge being considered
            // cannot be the independent required sibling that witnesses itself.
            let mut local = Contexts::new([locks[side]; 2]);
            let required = graph::section(&doc["snapshots"][parent], "dependencies");
            let mut own = HashSet::new();
            let mut stable = HashSet::new();
            for (alias, raw) in required.into_iter().flatten() {
                let Some(k) = raw.as_str().and_then(|v| instance(doc, alias, v)) else {
                    continue;
                };
                own.insert(k);
                if docs[1 - side]["snapshots"][parent]["dependencies"][alias]
                    .as_str()
                    .and_then(|v| instance(docs[1 - side], alias, v))
                    == Some(k)
                {
                    stable.insert(k);
                }
            }
            let mut same_install = HashSet::new();
            let mut same_sibling = HashSet::new();
            local
                .keeps_unbound_transitives(parent, old, new, |key| {
                    if own.contains(key) {
                        key != old
                            && key != new
                            && stable.contains(key)
                            && locked_subtree::immutable_subtree(
                                locks[side],
                                locks[1 - side],
                                key,
                                &mut same_sibling,
                            )
                    } else {
                        locked_subtree::immutable_subtree(
                            locks[side],
                            locks[side],
                            key,
                            &mut same_install,
                        )
                    }
                })
                .is_some()
                && unbound_above(doc, &[old, new, parent], &common, configs[side], &live)
                && unbound_above(doc, &[new, parent], &added, configs[side], &live)
        })
}

fn unbound_above(
    doc: &Value,
    roots: &[&str],
    names: &BTreeSet<&str>,
    config: &WorkspaceConfig,
    live: &HashSet<pin::SnapshotKey<&str>>,
) -> bool {
    let ancestors = graph::affected_by(doc, |key| roots.contains(&key));
    if ancestors
        .iter()
        .filter(|key| live.contains(key.as_str()))
        .any(|key| {
            pin::package_parts(pin::package_key(key)).is_some_and(|(n, _)| names.contains(n))
                || graph::dep_edges(&doc["snapshots"][key]).any(|(_, n, v)| {
                    names.contains(n.as_str())
                        || v.as_str()
                            .is_some_and(|v| names.contains(peer::canonical_binding(n, v).0))
                })
        })
    {
        return false;
    }
    let wanted = names.iter().map(|n| n.to_string()).collect();
    let mut scratch = String::new();
    graph::section(doc, "importers")
        .into_iter()
        .flatten()
        .all(|(id, project)| {
            !graph::references(
                project,
                crate::DocumentKind::Project,
                "importers",
                id,
                true,
                &mut Vec::new(),
            )
            .into_iter()
            .any(|(_, alias, pin)| {
                locked_subtree::resolved(doc, alias, pin, &mut scratch)
                    .is_some_and(|k| ancestors.contains(k))
            }) || peer::peer_provider_subset(
                &doc["importers"],
                id,
                config.resolution.workspace_root_peers,
                &wanted,
            )
            .is_empty()
        })
}

// Leave an independently selected ordinary release alone. Replaying the
// installed assignment may change only the concrete contexts of children
// that forward one of this release's inherited peers.
fn only_inherited_bindings(
    contexts: &mut Contexts<'_>,
    key: &str,
    allowed: &BTreeSet<&str>,
) -> bool {
    let [prior, installed] = contexts.docs;
    let old = &prior["snapshots"][key];
    let new = &installed["snapshots"][key];
    graph::matching_snapshot_edges(old, new, |_, alias, a, b| {
        let left = instance(prior, alias, a);
        let right = instance(installed, alias, b);
        if left == right {
            return left.is_some() || a == b;
        }
        let Some((left, right)) = left.zip(right) else {
            return false;
        };
        if !same_artifact([prior, installed], left, right) {
            return false;
        }
        let Some((before, after)) = contexts.bindings(0, left).zip(contexts.bindings(1, right))
        else {
            return false;
        };
        before != after
            && before.keys().eq(after.keys())
            && before.iter().all(|(name, old)| {
                let new = &after[name];
                old == new
                    || (allowed.contains(name.as_str())
                        && instance(prior, name, old)
                            .zip(instance(installed, name, new))
                            .is_some_and(|(a, b)| same_artifact([prior, installed], a, b)))
            })
    })
}

/// Preserve the original installed bindings of each coexisting release.
///
/// An independently retained importer can have kept a baseline body at the
/// same key. All referenced subtrees must match the installation in the
/// proposed graph, including when two such releases share descendants.
pub(crate) fn apply(
    result: &mut Lockfile,
    donor: &Lockfile,
    baseline: &Value,
    choices: &[(super::super::unbound::Assignment, crate::Conflict)],
    config: &WorkspaceConfig,
) -> Result<bool, crate::LockfileError> {
    if choices.iter().all(|(choice, _)| choice.versions.is_empty()) {
        return Ok(true);
    }
    let prior = result.project().expect("assembled project");
    let native = donor.project().expect("installed project");
    let live = graph::reachable_snapshots_from(
        prior,
        graph::section(prior, "importers").into_iter().flatten(),
    );
    let mut required = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut scopes = Vec::new();
    for (choice, conflict) in choices {
        let parent = conflict.path[1].as_str();
        if !live.contains(parent) {
            continue;
        }
        for (old, new) in &choice.versions {
            let common: BTreeSet<_> = graph::transitive(&native["snapshots"][old]).collect();
            for key in [old, new] {
                required
                    .entry(key)
                    .and_modify(|names| names.retain(|n| common.contains(n)))
                    .or_insert_with(|| common.clone());
            }
            scopes.push((parent, old.as_str(), new.as_str()));
        }
    }
    if required.is_empty() {
        return Ok(true);
    }
    let mut out = result.clone();
    let mut edited = false;
    let mut contexts = Contexts::new([&*result, donor]);
    for (&key, allowed) in &required {
        let wanted = &native["snapshots"][key];
        if !graph::same_snapshot(&prior["snapshots"][key], wanted) {
            if !graph::same_snapshot(&prior["snapshots"][key], &baseline["snapshots"][key])
                || !only_inherited_bindings(&mut contexts, key, allowed)
            {
                return Ok(false);
            }
            edited = true;
            out.document_mut(crate::DocumentKind::Project)
                .expect("assembled project")["snapshots"][key] = wanted.clone();
        }
    }
    let mut verified = HashSet::new();
    if !required
        .keys()
        .all(|key| locked_subtree::immutable_subtree(&out, donor, key, &mut verified))
    {
        return Ok(false);
    }
    let doc = out.project().expect("verified project");
    let current_live = graph::reachable_snapshots_from(
        doc,
        graph::section(doc, "importers").into_iter().flatten(),
    );
    for (parent, old, new) in scopes {
        let common: BTreeSet<_> = graph::transitive(&native["snapshots"][old]).collect();
        let added = graph::transitive(&native["snapshots"][new])
            .filter(|name| !common.contains(name))
            .collect();
        // Coexistence is evidence for this assignment on the next convergence.
        // An independently retained importer may have dropped the last owner.
        if !current_live.contains(old)
            || !current_live.contains(new)
            || !unbound_above(doc, &[old, new, parent], &common, config, &current_live)
            || !unbound_above(doc, &[new, parent], &added, config, &current_live)
        {
            return Ok(false);
        }
    }
    if !edited {
        return Ok(true);
    }
    graph::prune_scoped(
        out.document_mut(crate::DocumentKind::Project)
            .expect("assembled project"),
        crate::DocumentKind::Project,
        prior,
        Some(config),
    )?;
    *result = out;
    Ok(true)
}
