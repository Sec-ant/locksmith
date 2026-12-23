//! Restore the ordinary supplier when rebinding its consumers would invalidate a peer.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{
    Lockfile, LockfileError, Value,
    model::{graph, pin},
    resolve::{
        locked_subtree::{resolved, verified_subtree},
        platform,
        published::HookWitness,
        required_peers::{Adopter, PeerChecks},
    },
};

/// Stop below a package that supplies the name itself. A consumer's own
/// concrete peer also establishes the scope below that consumer.
fn consumers<'a>(doc: &'a Value, owner: &str, name: &str) -> Option<BTreeMap<&'a str, &'a str>> {
    let mut seen = HashSet::new();
    let mut pending = vec![owner];
    let mut found = BTreeMap::new();
    let mut scratch = String::new();
    while let Some(key) = pending.pop() {
        if !seen.insert(key) {
            continue;
        }
        for (_, alias, value) in graph::dep_edges(&doc["snapshots"][key]) {
            if alias == name {
                continue;
            }
            let child = resolved(doc, alias, value.as_str()?, &mut scratch)?;
            let record = &doc["snapshots"][child];
            if let Some((_, raw)) = graph::dependency(record, name) {
                if graph::declares_peer(doc, &doc["packages"][pin::package_key(child)], name) {
                    found.insert(child, resolved(doc, name, raw, &mut scratch)?);
                }
            } else if graph::transitive(record).any(|peer| peer == name) {
                pending.push(child);
            }
        }
    }
    Some(found)
}

pub(super) fn restore(
    [result, source]: [&Lockfile; 2],
    (owners, paths): (&BTreeSet<&str>, &graph::ReverseOwners<'_>),
    name: &str,
    [supplier, replacement]: [&str; 2],
    checks: &mut PeerChecks<'_>,
    hook: Option<&HookWitness<'_>>,
) -> Result<Option<Vec<super::LocalEdit>>, LockfileError> {
    let [doc, native] = [result, source].map(|l| l.project().expect("project graph"));
    if !verified_subtree(result, source, replacement, &mut HashSet::new())
        || !platform::accepts((doc, supplier), (doc, replacement))
    {
        return Ok(None);
    }
    let mut edits = Vec::new();
    let mut scratch = String::new();
    let mut pending = owners.clone();
    let mut seen = HashSet::new();
    while let Some(parent) = pending.pop_first() {
        seen.insert(parent);
        let release = pin::package_key(parent);
        let meta = &doc["packages"][release];
        let body = &doc["snapshots"][parent];
        let witness = &native["snapshots"][parent];
        let Some((group, raw)) = graph::dependency(witness, name) else {
            return Ok(None);
        };
        if !meta["resolution"]["integrity"].is_string()
            || !graph::same_package(meta, &native["packages"][release])
            || !result.same_project_peers(source, parent)
            || resolved(native, name, raw, &mut scratch) != Some(replacement)
            || resolved(doc, name, raw, &mut scratch) != Some(replacement)
            || !checks.preserves(supplier, replacement, Adopter::Parent(parent))
        {
            return Ok(None);
        }
        // This one slot must restore the complete parent record from the
        // source, without changing the meaning of another alias or peer.
        let mut restored = body.clone();
        restored[group][name] = raw.into();
        if !graph::same_snapshot(&restored, witness)
            || !graph::dep_edges(witness).all(|(_, n, value)| {
                let raw = value.as_str().expect("checked dependency");
                resolved(doc, n, raw, &mut scratch) == resolved(native, n, raw, &mut scratch)
            })
        {
            return Ok(None);
        }
        if let Some(hook) = hook
            && (hook.installed["snapshots"][parent][group][name] != raw
                || !hook.admits(native, parent)?)
        {
            return Ok(None);
        }
        let Some(local) = consumers(doc, parent, name) else {
            return Ok(None);
        };
        if local.is_empty()
            || !local.values().all(|k| *k == replacement)
            || consumers(native, parent, name).as_ref() != Some(&local)
        {
            return Ok(None);
        }
        // Include the other parents of every shared consumer. Returning a
        // partial group would merely move the split to one of those parents.
        for key in local.keys() {
            let package = pin::package_key(key);
            if !graph::same_package(&doc["packages"][package], &native["packages"][package])
                || !result.same_project_peers(source, key)
                || super::local::sibling(doc, paths, key, name, |owner| {
                    if !seen.contains(owner) {
                        pending.insert(owner);
                    }
                }) != Some(supplier)
            {
                return Ok(None);
            }
        }
        edits.push((parent.to_owned(), group, name.to_owned(), raw.to_owned()));
    }
    Ok(Some(edits))
}
