//! Assemble peer-bound instances from an ordinary dependency graph and its locked witness.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{
    Value,
    model::{graph, pin},
    resolve::peer_names,
};

/// Select ordinary package records from the source and change only edges
/// for which the other lock records a new instance in the selected peer scope.
pub(super) fn project(
    doc: &Value,
    key: &str,
    other: &Value,
    witness: &str,
    changed_peer: impl Fn(&str) -> bool,
    supplied: &mut Vec<String>,
) -> Option<BTreeMap<String, Value>> {
    let mut records = BTreeMap::new();
    let mut pending = vec![(key.to_owned(), Some(witness.to_owned()))];
    let mut seen = HashSet::new();
    while let Some(pair) = pending.pop() {
        if !seen.insert(pair.clone()) {
            continue;
        }
        let (left, right) = pair;
        let package = &doc["packages"][pin::package_key(&left)];
        let target = right.as_deref().unwrap_or(&left);
        if left != target
            && !graph::same_package(package, &other["packages"][pin::package_key(target)])
        {
            return None;
        }
        let original = doc["snapshots"].get(&left)?;
        let candidate = right.as_deref().and_then(|key| other["snapshots"].get(key));
        let mut body = original.clone();
        for group in ["dependencies", "optionalDependencies"] {
            // Ordinary declarations and their releases come from the source. A
            // corresponding edge can witness a changed peer suffix on that release.
            for (name, value) in graph::section(original, group).into_iter().flatten() {
                if changed_peer(name)
                    && package["peerDependencies"].get(name).is_some()
                    && Some(value) != candidate.and_then(|r| r[group].get(name))
                {
                    continue;
                }
                let reference = value.as_str()?;
                if reference.starts_with("link:") {
                    continue;
                }
                let witness = candidate
                    .and_then(|r| r[group][name].as_str())
                    .and_then(|next| {
                        graph::matching_child_instances([doc, other], name, reference, next)
                    });
                if let Some((old, new)) = witness {
                    if old != new {
                        body[group][name] = pin::reference(name, &new).into();
                    }
                    pending.push((old, Some(new)));
                } else {
                    let old =
                        graph::snapshot_key(name, reference, graph::section(doc, "snapshots"));
                    if peer_names(doc, &old).iter().any(|n| changed_peer(n)) {
                        return None;
                    }
                    pending.push((old, None));
                }
            }
            for (name, _) in graph::section(package, "peerDependencies")
                .into_iter()
                .flatten()
                .filter(|(name, _)| changed_peer(name))
            {
                let before = original[group].get(name);
                let after = candidate?.get(group).and_then(|d| d.get(name));
                if before == after {
                    continue;
                }
                if !graph::same_package(package, &other["packages"][pin::package_key(target)]) {
                    return None;
                }
                if let Some(value) = after {
                    body[group][name] = value.clone();
                    let reference = value.as_str()?;
                    if !reference.starts_with("link:") {
                        supplied.push(graph::snapshot_key(
                            name,
                            reference,
                            graph::section(other, "snapshots"),
                        ));
                    }
                } else if let Some(entries) = body[group].as_object_mut() {
                    entries.remove(name);
                    if entries.is_empty() && candidate?.get(group).is_none() {
                        body.as_object_mut()?.remove(group);
                    }
                }
            }
        }
        if let Some(record) = candidate {
            // Only the changed inherited providers belong to this projection.
            let field = "transitivePeerDependencies";
            if graph::transitive(original)
                .filter(|n| changed_peer(n))
                .ne(graph::transitive(record).filter(|n| changed_peer(n)))
            {
                let names: BTreeSet<_> = graph::transitive(original)
                    .filter(|n| !changed_peer(n))
                    .chain(graph::transitive(record).filter(|n| changed_peer(n)))
                    .collect();
                if names.is_empty() {
                    body.as_object_mut()?.remove(field);
                } else {
                    body[field] = names.into_iter().collect();
                }
            }
        }
        match records.entry(target.to_owned()) {
            std::collections::btree_map::Entry::Occupied(entry) if entry.get() != &body => {
                return None;
            }
            entry => {
                entry.or_insert(body);
            }
        }
    }
    Some(records)
}
