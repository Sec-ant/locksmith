//! Determine which importer peers can affect a retained snapshot or its descendants.
use crate::{
    Value,
    model::{graph, pin},
    peer,
    resolve::peer_names,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    rc::Rc,
};

pub(in crate::ops::converge) fn binding_names(doc: &Value, key: &str) -> BTreeSet<String> {
    let mut names = peer_names(doc, key);
    if key.contains('(')
        && let Some(bindings) = peer::explicit_bindings(key)
    {
        names.extend(
            bindings
                .into_keys()
                .filter(|n| *n != "patch_hash")
                .map(str::to_owned),
        );
    }
    names
}

/// Ordinary dependencies, including aliased providers, shadow the enclosing scope.
pub(super) fn local_names<'a>(
    body: &'a Value,
    package: &'a Value,
) -> impl Iterator<Item = &'a str> {
    ["dependencies", "optionalDependencies"]
        .into_iter()
        .flat_map(|group| graph::section(body, group).into_iter().flatten())
        .filter(|(name, _)| package["peerDependencies"].get(*name).is_none())
        .filter_map(|(name, value)| {
            Some([
                name.as_str(),
                peer::canonical_binding(name, value.as_str()?).0,
            ])
        })
        .flatten()
}

/// A scope distinguishes visits only when the selected package or a reachable
/// consumer can observe it. Propagate affected names backwards from consumers,
/// stopping each name at ordinary providers (including npm aliases).
pub(super) fn observable_names(
    doc: &Value,
    root: &str,
    changed: &BTreeSet<String>,
) -> Option<HashMap<String, Rc<BTreeSet<String>>>> {
    // Inherited requests have no provenance predicate. Carry it only in
    // the variant that actually observes concrete provider roles.
    type NoProvenance = fn(&str, &str, &str, &str) -> [bool; 1];
    observable_names_for(doc, root, Observable::<NoProvenance>::Inherited(changed))
        .map(|[index]| index)
}

/// Coincident local-provider provenance can change a projection only when a
/// source direct peer edge differs from the witness importer's concrete pin.
/// A witness-only name is irrelevant to provenance: the role decision iterates
/// source peer declarations. Do not stop at ordinary providers, since paired
/// fallback and sibling peer edges can reach a different scope.
pub(super) fn peer_observability(
    doc: &Value,
    root: &str,
    pins: &BTreeMap<String, String>,
    supported: impl FnMut(&str, &str, &str, &str) -> [bool; 2],
) -> Option<[HashMap<String, Rc<BTreeSet<String>>>; 2]> {
    observable_names_for(doc, root, Observable::Provenance(pins, supported))
}

enum Observable<'a, F> {
    Inherited(&'a BTreeSet<String>),
    Provenance(&'a BTreeMap<String, String>, F),
}

fn observable_names_for<const N: usize, F: FnMut(&str, &str, &str, &str) -> [bool; N]>(
    doc: &Value,
    root: &str,
    mut observable: Observable<'_, F>,
) -> Option<[HashMap<String, Rc<BTreeSet<String>>>; N]> {
    struct Node<const N: usize> {
        parents: Vec<usize>,
        local: BTreeSet<String>,
        needed: [BTreeSet<String>; N],
    }

    impl<const N: usize> Default for Node<N> {
        fn default() -> Self {
            Self {
                parents: Vec::new(),
                local: BTreeSet::new(),
                needed: std::array::from_fn(|_| BTreeSet::new()),
            }
        }
    }

    let snapshots = graph::section(doc, "snapshots")?;
    let mut indices = HashMap::from([(root.to_owned(), 0)]);
    let mut nodes = vec![Node::<N>::default()];
    let mut pending = vec![(root.to_owned(), 0)];
    let mut requests = Vec::new();
    while let Some((key, id)) = pending.pop() {
        let package = &doc["packages"][pin::package_key(&key)];
        let body = snapshots.get(&key)?;
        match &mut observable {
            Observable::Provenance(pins, supported) => {
                for (name, _) in graph::section(package, "peerDependencies")
                    .into_iter()
                    .flatten()
                {
                    if let Some(installed) = pins.get(name)
                        && let Some((_, old)) = graph::dependency(body, name)
                        && old != installed
                    {
                        for (slot, observed) in supported(&key, name, old, installed)
                            .into_iter()
                            .enumerate()
                        {
                            if observed {
                                requests.push((id, name.clone(), slot));
                            }
                        }
                    }
                }
            }
            Observable::Inherited(changed) => {
                for name in binding_names(doc, &key) {
                    if changed.contains(&name) {
                        requests.push((id, name, 0));
                    }
                }
                nodes[id].local.extend(
                    local_names(body, package)
                        .filter(|name| changed.contains(*name))
                        .map(str::to_owned),
                );
            }
        }
        for group in ["dependencies", "optionalDependencies"] {
            for (name, edge) in graph::section(body, group).into_iter().flatten() {
                let reference = edge.as_str()?;
                if reference.starts_with("link:") {
                    continue;
                }
                let child = graph::snapshot_key(name, reference, Some(snapshots));
                let child = *indices.entry(child).or_insert_with_key(|key| {
                    let id = nodes.len();
                    nodes.push(Node::default());
                    pending.push((key.clone(), id));
                    id
                });
                nodes[child].parents.push(id);
            }
        }
    }
    while let Some((id, name, slot)) = requests.pop() {
        if nodes[id].needed[slot].insert(name.clone()) {
            for &parent in &nodes[id].parents {
                if !nodes[parent].local.contains(&name) {
                    requests.push((parent, name.clone(), slot));
                }
            }
        }
    }
    let empty = Rc::new(BTreeSet::new());
    let mut indexes = std::array::from_fn(|_| HashMap::new());
    for (key, id) in indices {
        for (slot, index) in indexes.iter_mut().enumerate() {
            let names = std::mem::take(&mut nodes[id].needed[slot]);
            index.insert(
                key.clone(),
                if names.is_empty() {
                    empty.clone()
                } else {
                    Rc::new(names)
                },
            );
        }
    }
    Some(indexes)
}
