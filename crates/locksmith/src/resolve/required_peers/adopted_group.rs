//! Compare a group of consumers with the installation that supplied their unique
//! adopter. An existing issue on another path can survive only at its unchanged
//! concrete instance, reached via the same dependency groups and aliases.
use super::{PeerChecks, linked};
use crate::{
    DocumentKind, Lockfile, WorkspaceConfig,
    model::{graph, patch, pin},
    resolve::{WorkspaceProjects, locked_subtree::resolved},
};
use std::collections::{BTreeSet, HashSet};

pub(crate) fn preserves_adopted_group(
    [previous, native, result]: [&Lockfile; 3],
    roots: &BTreeSet<&str>,
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> bool {
    let docs = [previous, native, result].map(|lock| lock.project().expect("project lock"));
    let wires = [previous, native, result].map(|lock| lock.peer_selections(DocumentKind::Project));
    let [before, source, staged] = docs;
    let mut checks = PeerChecks::new(source, staged, config, projects);
    let mut pending: Vec<_> = roots
        .iter()
        .map(|&key| (Some(key), Some(key), key))
        .collect();
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    let mut displaced = HashSet::new();
    while let Some(state @ (old, recorded, next)) = pending.pop() {
        if !seen.insert(state) {
            continue;
        }
        let prior_keys = [old, recorded];
        // The group only replaces bodies of existing keys. Package metadata,
        // the reference lookup index and all other snapshot bodies stay fixed.
        let unchanged = old == Some(next)
            && before["snapshots"][next] == staged["snapshots"][next]
            && previous.same_project_peers(result, next);
        if !unchanged {
            checks.inspect(1, next);
            if !checks.issues[1][next].is_empty() {
                let Some(prior) = recorded else { return false };
                let release = pin::package_key(next);
                if pin::package_key(prior) != release
                    || patch::hash_in_key(prior) != patch::hash_in_key(next)
                    || source["packages"][release] != staged["packages"][release]
                {
                    return false;
                }
                checks.inspect(0, prior);
                if !checks.issues[1][next].iter().all(|issue| {
                    let provider = |side: usize, key: &str, scratch: &mut String| {
                        graph::dependency(&docs[side]["snapshots"][key], issue.name).and_then(
                            |(_, raw)| linked::instance(docs[side], ".", issue.name, raw, scratch),
                        )
                    };
                    let declared = provider(1, prior, &mut scratch);
                    let actual = provider(2, next, &mut scratch);
                    checks.issues[0][prior].contains(issue)
                        && declared == actual
                        && match actual {
                            Some(linked::Instance::Snapshot(key)) => {
                                let package = pin::package_key(key);
                                source["packages"][package] == staged["packages"][package]
                                    && native.same_project_peers(result, key)
                            }
                            _ => true,
                        }
                }) {
                    return false;
                }
            }
            for (doc, prior) in [(before, old), (source, recorded)] {
                if let Some(prior) = prior {
                    linked::displaced([doc, staged], [prior, next], &mut displaced, &mut scratch);
                }
            }
            if !displaced.is_empty() {
                return false;
            }
        }
        for (group, name, raw) in graph::dep_edges(&staged["snapshots"][next]) {
            if let Some(child) = raw
                .as_str()
                .and_then(|v| resolved(staged, name, v, &mut scratch))
            {
                let children = [0, 1].map(|i| {
                    prior_keys[i].and_then(|key| {
                        docs[i]["snapshots"][key][group][name]
                            .as_str()
                            .and_then(|v| resolved(docs[i], name, v, &mut scratch))
                    })
                });
                pending.push((children[0], children[1], child));
            }
        }
        for (name, binding) in wires[2].and_then(|w| w.get(next)).into_iter().flatten() {
            if let Some(child) = binding
                .below()
                .and_then(|v| resolved(staged, name, v, &mut scratch))
            {
                let children = [0, 1].map(|i| {
                    let raw = wires[i]?.get(prior_keys[i]?)?.get(name)?.below()?;
                    resolved(docs[i], name, raw, &mut scratch)
                });
                pending.push((children[0], children[1], child));
            }
        }
    }
    true
}
