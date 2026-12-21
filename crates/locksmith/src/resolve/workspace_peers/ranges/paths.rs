use std::collections::{BTreeMap, HashSet};

use crate::{
    Value,
    model::{graph, schema},
    resolve::locked_subtree::resolved,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Witness<'s, 'g> {
    pub(super) keys: [&'s str; 2],
    pub(super) importer: &'g str,
}

pub(super) fn children<'s, 'w>(
    docs: [&'s Value; 2],
    keys: [&str; 2],
    field: Option<&str>,
    name: &str,
    bindings: &impl Fn(usize, &str) -> Option<&'w graph::InstancePeers>,
    scratch: &mut String,
) -> Option<[&'s str; 2]> {
    let next = [0, 1].map(|i| {
        let raw = match field {
            Some(group) => docs[i]["snapshots"][keys[i]][group][name].as_str()?,
            None => bindings(i, keys[i])?.get(name)?.below()?,
        };
        resolved(docs[i], name, raw, scratch)
    });
    Some([next[0]?, next[1]?])
}

/// Align paths from each final importer, including the incoming group and alias.
/// A single importer can reach a flattened parent through multiple unrelated roots.
pub(super) fn source_children<'s, 'g, 'w>(
    sources: [&'s Value; 2],
    current: &'g Value,
    parent: &str,
    field: &str,
    alias: &str,
    wire: &impl Fn(usize, &str) -> Option<&'w graph::InstancePeers>,
) -> Vec<Witness<'s, 'g>> {
    // The v9 reverse index discards branches which cannot reach this parent.
    // A v13 Below entry is also a path, including when an ordinary dependency
    // under the same name points somewhere else.
    let ancestors = (!schema::is_v13(current)).then(|| {
        let reverse = graph::ReverseOwners::with_selections(current, None);
        let mut ancestors = HashSet::new();
        let mut stack = vec![parent];
        while let Some(key) = stack.pop() {
            if ancestors.insert(key) {
                stack.extend(reverse.parents_of(key));
            }
        }
        ancestors
    });
    let relevant = |key: &str| ancestors.as_ref().is_none_or(|a| a.contains(key));
    let mut pending = Vec::new();
    let mut scratch = String::new();
    for (id, record) in graph::section(current, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, entry) in graph::section(record, group).into_iter().flatten() {
                let Some(key) = entry["version"]
                    .as_str()
                    .and_then(|r| resolved(current, name, r, &mut scratch))
                else {
                    continue;
                };
                if !relevant(key) {
                    continue;
                }
                let roots = sources.map(|d| {
                    d["importers"][id][group][name]["version"]
                        .as_str()
                        .and_then(|r| resolved(d, name, r, &mut scratch))
                });
                if let [Some(a), Some(b)] = roots {
                    pending.push(([a, b], key, id.as_str()));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut result = BTreeMap::new();
    while let Some((pair, key, importer)) = pending.pop() {
        if !seen.insert((pair, key)) {
            continue;
        }
        if key == parent
            && let Some(roots) = children(sources, pair, Some(field), alias, wire, &mut scratch)
        {
            result.entry(roots).or_insert(importer);
        }
        let mut follow = |group: Option<&str>, name: &str, raw: &str| {
            if let Some(next) = resolved(current, name, raw, &mut scratch)
                && relevant(next)
                && let Some(roots) = children(sources, pair, group, name, wire, &mut scratch)
            {
                pending.push((roots, next, importer));
            }
        };
        for (group, name, raw) in graph::dep_edges(&current["snapshots"][key]) {
            follow(Some(group), name, raw.as_str().expect("snapshot reference"));
        }
        if schema::is_v13(current) {
            for (name, role) in wire(2, key).into_iter().flatten() {
                if let Some(raw) = role.below() {
                    follow(None, name, raw);
                }
            }
        }
    }
    result
        .into_iter()
        .map(|(keys, importer)| Witness { keys, importer })
        .collect()
}
