//! An ordinary child can change release while its resolver peer points back to
//! the same parent. pnpm may omit the resolver's nested context on just that edge.
use crate::{
    Value,
    model::{graph, pin, schema},
    peer,
    resolve::locked_subtree,
};
use std::collections::HashSet;

pub(super) fn witnessed(docs: [&Value; 2], parent: (&str, &str), old: &str, new: &str) -> bool {
    let [before, after] = [old, new].map(pin::package_key);
    let suffix = &old[before.len()..];
    if before == after
        || suffix.is_empty()
        || suffix != &new[after.len()..]
        || schema::is_v13(docs[1])
    {
        return false;
    }
    let prior = &docs[0]["packages"][before];
    let installed = &docs[1]["packages"][after];
    // Both releases passed registry_instance in the ordinary-edge selector.
    let mut metadata = prior.clone();
    metadata["resolution"] = installed["resolution"].clone();
    graph::same_package(&metadata, installed)
        && mixed_cycle_peers(docs[0], parent, old)
        && same_closure(docs, old, new)
}

fn mixed_cycle_peers(doc: &Value, (parent, parent_name): (&str, &str), child: &str) -> bool {
    let Some(tokens) = peer::explicit_bindings(child) else {
        return false;
    };
    let body = &doc["snapshots"][child];
    let package = &doc["packages"][pin::package_key(child)];
    let mut scratch = String::new();
    let mut nested = false;
    let mut cyclic = false;
    for (name, token) in &tokens {
        let Some((_, raw)) = graph::dependency(body, name) else {
            return false;
        };
        if !graph::declares_peer(doc, package, name) {
            return false;
        }
        if *token == raw {
            nested |= pin::context_tokens(raw).is_some_and(|peers| !peers.is_empty());
            continue;
        }
        // Every shortened token must have a concrete provider with a direct
        // peer edge back to the same parent that selected this child.
        if *token != pin::package_key(raw) {
            return false;
        }
        let Some(provider) = locked_subtree::resolved(doc, name, raw, &mut scratch) else {
            return false;
        };
        let Some((_, back)) = graph::dependency(&doc["snapshots"][provider], parent_name) else {
            return false;
        };
        if !graph::declares_peer(
            doc,
            &doc["packages"][pin::package_key(provider)],
            parent_name,
        ) || !matches!(
            crate::resolve::published::verified_peer_binding(
                provider,
                parent_name,
                Some(back),
                || None
            ),
            Ok(true)
        ) || locked_subtree::resolved(doc, parent_name, back, &mut scratch) != Some(parent)
        {
            return false;
        }
        cyclic = true;
    }
    nested
        && cyclic
        && graph::direct_peer_names(doc, package, body).all(|name| {
            tokens.contains_key(name)
                || (package["peerDependenciesMeta"][name]["optional"] == true
                    && graph::dependency(body, name).is_none())
        })
}

fn same_closure([base, native]: [&Value; 2], old: &str, new: &str) -> bool {
    let mut pending = vec![old];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some(left) = pending.pop() {
        if !seen.insert(left) {
            continue;
        }
        let right = if left == old { new } else { left };
        let release = pin::package_key(left);
        if left != old
            && (!base["packages"][release]["resolution"]["integrity"].is_string()
                || !graph::same_package(&base["packages"][release], &native["packages"][release]))
        {
            return false;
        }
        // Also compare shared keys: their stored dependencies can differ.
        if !graph::matching_snapshot_edges(
            &base["snapshots"][left],
            &native["snapshots"][right],
            |_, alias, a, b| {
                let Some(child) = locked_subtree::resolved(base, alias, a, &mut scratch) else {
                    return false;
                };
                let other = locked_subtree::resolved(native, alias, b, &mut scratch);
                // Only the selected release may be renamed. An independently
                // reachable instance of the new release must not be coalesced.
                if child == new || other != Some(if child == old { new } else { child }) {
                    return false;
                }
                pending.push(child);
                true
            },
        ) {
            return false;
        }
    }
    true
}
