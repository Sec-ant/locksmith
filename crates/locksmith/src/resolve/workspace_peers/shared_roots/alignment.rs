//! Compare concrete instances reached through the same importer group, alias and dependency path.
use super::{Owner, SharedRootEdits, resolve};
use crate::{
    DocumentKind, Lockfile, Value,
    model::{graph, graph::impact::Site, pin, schema},
};
use std::collections::{HashMap, HashSet};

pub(super) fn visit<'a, const N: usize>(
    docs: [&'a Value; N],
    wires: Option<[Option<&'a graph::PeerSelections>; N]>,
    mut visit: impl FnMut(Owner<'a, N>, &'a str, [&'a str; N]) -> bool,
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
    let mut enqueue = |owner, name: &'a str, refs, pending: &mut Vec<_>| {
        let Some(keys) = aligned(name, refs) else {
            return true;
        };
        if !visit(owner, name, keys) {
            return false;
        }
        if seen.insert(keys) {
            pending.push(keys);
        }
        true
    };
    let mut accepted = graph::section(docs[N - 1], "importers")
        .into_iter()
        .flatten()
        .all(|(id, imp)| {
            schema::DEPENDENCY_GROUPS.into_iter().all(|group| {
                graph::section(imp, group)
                    .into_iter()
                    .flatten()
                    .all(|(name, _)| {
                        let refs =
                            docs.map(|d| d["importers"][id][group][name]["version"].as_str());
                        enqueue(Owner::Importer(id), name, refs, &mut pending)
                    })
            })
        });
    while accepted && let Some(parent) = pending.pop() {
        let bodies: [&Value; N] = std::array::from_fn(|i| &docs[i]["snapshots"][parent[i]]);
        let mut edge = |name, raw| enqueue(Owner::Snapshot(parent), name, raw, &mut pending);
        let ordinary = graph::dep_edges(bodies[N - 1])
            .map(|(group, name, _)| (name, bodies.map(|b| b[group][name].as_str())));
        let below = wires.into_iter().flat_map(|tables| {
            tables[N - 1]
                .and_then(|m| m.get(parent[N - 1]))
                .into_iter()
                .flatten()
                .filter_map(move |(name, role)| {
                    role.below()?;
                    Some((
                        name,
                        std::array::from_fn(|i| tables[i]?.get(parent[i])?.get(name)?.below()),
                    ))
                })
        });
        accepted = ordinary.chain(below).all(|(name, refs)| edge(name, refs));
    }
    accepted
}

impl SharedRootEdits {
    /// Match the same declared paths through both graphs, including peer
    /// cycles, retaining the parent identities for decision reports.
    pub(crate) fn compare_installation<'a>(
        locks: [&'a Lockfile; 2],
        mut compare: impl FnMut([Site<'a>; 2], &'a str, [&'a str; 2]),
    ) {
        visit(
            locks.map(|l| l.project().expect("assembled project")),
            Some(locks.map(|l| l.peer_selections(DocumentKind::Project))),
            |owner, name, pair| {
                compare(
                    match owner {
                        Owner::Importer(id) => [Site::Importer(id); 2],
                        Owner::Snapshot(keys) => keys.map(Site::Snapshot),
                    },
                    name,
                    pair,
                );
                true
            },
        );
    }

    /// Two paths shared in both inputs and in the current result must stay shared.
    /// Two paths separated in all three must remain distinct in the proposed result.
    pub(crate) fn keeps_ordinary_relations(locks: [&Lockfile; 4]) -> bool {
        let mut forward = HashMap::new();
        let mut reverse = HashMap::<&str, HashSet<[&str; 3]>>::new();
        visit(
            locks.map(|l| l.project().expect("assembled project")),
            Some(locks.map(|l| l.peer_selections(DocumentKind::Project))),
            |_, _, [b, c, o, proposed]| {
                let from = [b, c, o];
                let others = reverse.entry(proposed).or_default();
                if *forward.entry(from).or_insert(proposed) != proposed
                    || !others.contains(&from)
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
