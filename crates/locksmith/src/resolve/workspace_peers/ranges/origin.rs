//! Follow each final importer path with the selected installation and, while
//! its group and alias still exist, the corresponding older consumer.
use crate::resolve::locked_subtree::paths::{Graph, Node};
use crate::{
    Value,
    model::{graph, pin},
};
use std::collections::HashSet;

/// A live path may enter the same workspace via its source or publish
/// directory. Both own the project but only the same physical link attests.
pub(super) fn new_caller<'w>(
    [before, installed, out]: [&Value; 3],
    target: &str,
    roles: &impl Fn(usize, &str) -> Option<&'w graph::InstancePeers>,
) -> bool {
    let base_roles = |k: &str| roles(0, k);
    let installed_roles = |k: &str| roles(1, k);
    let current_roles = |k: &str| roles(2, k);
    let base = Graph::new(before, &base_roles);
    let native = Graph::new(installed, &installed_roles);
    let current = Graph::new(out, &current_roles);
    let mut pending = Vec::new();
    for (id, _) in graph::section(out, "importers").into_iter().flatten() {
        let present = native.doc["importers"].get(id).is_some();
        let old = graph::section(base.doc, "importers")
            .and_then(|m| m.get_key_value(id))
            .map(|(k, _)| Node::Importer(k));
        pending.push((Node::Importer(id), present, old));
    }
    let mut seen = HashSet::new();
    let mut witnessed = false;
    let mut scratch = String::new();
    while let Some((node, mut matches, old)) = pending.pop() {
        if !seen.insert((node, matches, old)) {
            continue;
        }
        if let Node::Snapshot(key) = node {
            let release = pin::package_key(key);
            matches = matches
                && graph::same_package(&out["packages"][release], &native.doc["packages"][release])
                && current_roles(key) == installed_roles(key);
            if key == target {
                if !matches || old.is_some() {
                    return false;
                }
                witnessed = true;
            }
        }
        current.edges(node, |group, name, raw| {
            let Some(next) = current.resolve(node, name, raw, &mut scratch) else {
                return;
            };
            let agrees = matches && native.selects(node, group, name, raw, next, &mut scratch);
            let before = if agrees {
                old.and_then(|p| {
                    base.raw(p, group, name)
                        .and_then(|r| base.resolve(p, name, r, &mut scratch))
                })
            } else {
                None
            };
            pending.push((next, agrees, before));
        });
    }
    witnessed
}
