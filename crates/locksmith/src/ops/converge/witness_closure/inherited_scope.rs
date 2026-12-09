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
    observable_names_for(doc, root, Observable::Inherited(changed), |_, _, _| false)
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
    supported: impl FnMut(&str, &str, &str) -> bool,
) -> Option<HashMap<String, Rc<BTreeSet<String>>>> {
    observable_names_for(doc, root, Observable::Provenance(pins), supported)
}

enum Observable<'a> {
    Inherited(&'a BTreeSet<String>),
    Provenance(&'a BTreeMap<String, String>),
}

fn observable_names_for(
    doc: &Value,
    root: &str,
    observable: Observable<'_>,
    mut supported: impl FnMut(&str, &str, &str) -> bool,
) -> Option<HashMap<String, Rc<BTreeSet<String>>>> {
    #[derive(Default)]
    struct Node {
        parents: Vec<usize>,
        local: BTreeSet<String>,
        needed: BTreeSet<String>,
    }

    let snapshots = graph::section(doc, "snapshots")?;
    let mut indices = HashMap::from([(root.to_owned(), 0)]);
    let mut nodes = vec![Node::default()];
    let mut pending = vec![(root.to_owned(), 0)];
    let mut requests = Vec::new();
    while let Some((key, id)) = pending.pop() {
        let package = &doc["packages"][pin::package_key(&key)];
        let body = snapshots.get(&key)?;
        match observable {
            Observable::Provenance(pins) => {
                for (name, _) in graph::section(package, "peerDependencies")
                    .into_iter()
                    .flatten()
                {
                    if pins.get(name).is_some_and(|installed| {
                        graph::dependency(body, name).is_some_and(|(_, old)| old != installed)
                            && supported(&key, name, installed)
                    }) {
                        requests.push((id, name.clone()));
                    }
                }
            }
            Observable::Inherited(changed) => {
                for name in binding_names(doc, &key) {
                    if changed.contains(&name) {
                        requests.push((id, name));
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
    while let Some((id, name)) = requests.pop() {
        if nodes[id].needed.insert(name.clone()) {
            for &parent in &nodes[id].parents {
                if !nodes[parent].local.contains(&name) {
                    requests.push((parent, name.clone()));
                }
            }
        }
    }
    let empty = Rc::new(BTreeSet::new());
    Some(
        indices
            .into_iter()
            .map(|(key, id)| {
                let names = std::mem::take(&mut nodes[id].needed);
                (
                    key,
                    if names.is_empty() {
                        empty.clone()
                    } else {
                        Rc::new(names)
                    },
                )
            })
            .collect(),
    )
}
