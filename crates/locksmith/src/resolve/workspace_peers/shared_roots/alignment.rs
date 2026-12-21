//! Compare concrete instances reached through the same importer group, alias and dependency path.
use super::{Owner, SharedRootEdits, resolve};
use crate::{
    DocumentKind, Lockfile, Value,
    model::{graph, pin, schema},
};
use std::collections::{HashMap, HashSet};

pub(super) fn visit<'a, const N: usize>(
    docs: [&'a Value; N],
    wires: Option<[Option<&'a graph::PeerSelections>; N]>,
    mut visit: impl FnMut(Owner<'a, N>, [&'a str; N]) -> bool,
) -> bool {
    let mut scratch = String::new();
    let mut aligned = |name: &str, refs: [Option<&str>; N]| {
        let targets = std::array::from_fn(|i| {
            resolve(docs[i], name, refs[i]?, &mut scratch).map(|(key, _)| key)
        });
        let first = pin::package_parts(targets[0]?)?.0;
        targets
            .iter()
            .all(|k| {
                k.and_then(pin::package_parts)
                    .is_some_and(|(n, _)| n == first)
            })
            .then(|| targets.map(|k| k.expect("aligned instances")))
    };
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    for (id, imp) in graph::section(docs[N - 1], "importers")
        .into_iter()
        .flatten()
    {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, _) in graph::section(imp, group).into_iter().flatten() {
                let refs = docs.map(|d| d["importers"][id][group][name]["version"].as_str());
                if let Some(keys) = aligned(name, refs) {
                    if !visit(Owner::Importer(id), keys) {
                        return false;
                    }
                    if seen.insert(keys) {
                        pending.push(keys);
                    }
                }
            }
        }
    }
    while let Some(parent) = pending.pop() {
        let bodies: [&Value; N] = std::array::from_fn(|i| &docs[i]["snapshots"][parent[i]]);
        let mut edge = |name: &str, raw: [Option<&str>; N]| {
            if let Some(keys) = aligned(name, raw) {
                if !visit(Owner::Snapshot(parent), keys) {
                    return false;
                }
                if seen.insert(keys) {
                    pending.push(keys);
                }
            }
            true
        };
        for (group, name, _) in graph::dep_edges(bodies[N - 1]) {
            if !edge(name, bodies.map(|b| b[group][name].as_str())) {
                return false;
            }
        }
        if let Some(tables) = wires
            && let Some(roles) = tables[N - 1].and_then(|m| m.get(parent[N - 1]))
        {
            for name in roles.keys() {
                let raw = std::array::from_fn(|i| match tables[i]?.get(parent[i])?.get(name)? {
                    graph::PeerBinding::Below(v) => Some(v.as_str()),
                    _ => None,
                });
                if !edge(name, raw) {
                    return false;
                }
            }
        }
    }
    true
}

impl SharedRootEdits {
    /// Two paths shared in both inputs and in the current result must stay shared.
    /// Two paths separated in all three must remain distinct in the proposed result.
    pub(crate) fn keeps_ordinary_relations(locks: [&Lockfile; 4]) -> bool {
        let mut forward = HashMap::new();
        let mut reverse = HashMap::<&str, HashSet<[&str; 3]>>::new();
        visit(
            locks.map(|l| l.project().expect("assembled project")),
            Some(locks.map(|l| l.peer_selections(DocumentKind::Project))),
            |_, [b, c, o, proposed]| {
                let from = [b, c, o];
                if forward
                    .insert(from, proposed)
                    .is_some_and(|prior| prior != proposed)
                {
                    return false;
                }
                let others = reverse.entry(proposed).or_default();
                if !others.contains(&from)
                    && others.iter().any(|&[x, y, z]| x != b && y != c && z != o)
                {
                    return false;
                }
                others.insert(from);
                true
            },
        )
    }
}
