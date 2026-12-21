//! Restore the baseline spelling of an otherwise identical, closed dependency cycle.
use super::{Restorations, Value, config, graph, pin, schema};
use crate::peer;
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

pub(super) fn equivalent<'a>(
    base: &'a Value,
    installed: &Value,
    current: &Value,
    policy: &config::ResolutionCompatibility<'_>,
    hook: Option<&crate::resolve::published::HookWitness<'_>>,
) -> Result<Restorations<'a>, crate::LockfileError> {
    let mut plan = Restorations::default();
    // The v13 wire records inherited selections explicitly. This proof
    // compares the transitive lists and readable instance suffixes of v9.
    if schema::is_v13(base)
        || schema::is_v13(current)
        || base.get("settings") != current.get("settings")
    {
        return Ok(plan);
    }
    let docs = [base, current];
    let owners = [OnceCell::new(), OnceCell::new()];
    let mut scratch = String::new();
    for (parent, previous) in graph::section(base, "snapshots").into_iter().flatten() {
        let Some(body) = current["snapshots"].get(parent) else {
            continue;
        };
        if graph::same_snapshot(previous, body) || !policy.unchanged(pin::package_key(parent)) {
            continue;
        }
        for (group, name, raw) in graph::dep_edges(previous) {
            let (Some(old), Some(new)) = (raw.as_str(), body[group][name].as_str()) else {
                continue;
            };
            if old == new || pin::package_key(old) != old || pin::package_key(new) == new {
                continue;
            }
            let [Some(a), Some(b)] =
                [(base, old), (current, new)].map(|(doc, r)| resolve(doc, name, r, &mut scratch))
            else {
                continue;
            };
            if a != pin::package_key(b)
                || a == b
                || crate::model::patch::hash_in_key(b).is_some()
                || !policy.unchanged(a)
                || current["snapshots"].get(a).is_some()
                || base["snapshots"].get(b).is_some()
                || !graph::same_snapshot(&current["snapshots"][b], &installed["snapshots"][b])
                || !graph::same_snapshot(body, &installed["snapshots"][parent])
                || pin::package_parts(a).is_none_or(|(_, v)| {
                    v.parse::<node_semver::Version>().is_err()
                        || current["snapshots"].get(v).is_some()
                })
                || !same_cycle(docs, [a, b], (parent, group, name), &mut scratch)
            {
                continue;
            }
            if ![a, b].into_iter().enumerate().all(|(i, node)| {
                let users =
                    owners[i].get_or_init(|| graph::ReverseOwners::through(docs[i], |_, _| true));
                users.parents_of(node).eq(std::iter::once(parent.as_str()))
                    && users.importers_of(node).next().is_none()
            }) {
                continue;
            }
            // Closing this cycle changes exactly the parent edge and the
            // child's snapshot identity. Check both identities before asking
            // for the publications processed by the target readPackage hook.
            if let Some(hook) = hook
                && (!hook.has_peer_identity(a, &base["snapshots"][a], None)
                    || !hook.has_peer_identity(parent, previous, None)
                    || !hook.admits(base, a)?
                    || !hook.admits(base, parent)?)
            {
                continue;
            }
            plan.edges
                .push(("snapshots", parent.clone(), group, name.clone(), old));
            plan.missing.insert(a.to_owned());
        }
    }
    Ok(plan)
}

fn resolve<'a>(doc: &'a Value, name: &str, raw: &str, scratch: &mut String) -> Option<&'a str> {
    schema::resolve_snapshot_record(
        name,
        pin::SnapshotLocator::from_raw(raw)?,
        graph::section(doc, "snapshots"),
        scratch,
    )
    .map(|(key, _)| key.into_str())
}

fn same_cycle(
    [base, current]: [&Value; 2],
    [bare, scoped]: [&str; 2],
    (parent, group, alias): (&str, &str, &str),
    scratch: &mut String,
) -> bool {
    let old_root = &base["snapshots"][bare];
    let new_root = &current["snapshots"][scoped];
    if graph::declares_peer(
        current,
        &current["packages"][pin::package_key(parent)],
        alias,
    ) || graph::direct_peer_names(current, &current["packages"][bare], new_root)
        .next()
        .is_some()
    {
        return false;
    }
    let (Some(bindings), Some(enclosing)) = (
        peer::explicit_bindings(scoped),
        peer::explicit_bindings(parent),
    ) else {
        return false;
    };
    let old: BTreeSet<_> = graph::transitive(old_root).collect();
    let new: BTreeSet<_> = graph::transitive(new_root).collect();
    if bindings.is_empty()
        || !old.is_subset(&new)
        || !new.difference(&old).copied().eq(bindings.keys().copied())
        || !bindings.iter().all(|(n, v)| enclosing.get(n) == Some(v))
    {
        return false;
    }
    let mut comparable = old_root.clone();
    comparable["transitivePeerDependencies"] = new_root["transitivePeerDependencies"].clone();
    let mut unwitnessed = bindings;
    let mut pending = vec![bare];
    let mut seen = HashSet::new();
    let mut closes = false;
    while let Some(a) = pending.pop() {
        if !seen.insert(a) {
            continue;
        }
        let b = if a == bare { scoped } else { a };
        let release = pin::package_key(a);
        if !base["packages"][release]["resolution"]["integrity"].is_string()
            || !graph::same_package(&base["packages"][release], &current["packages"][release])
        {
            return false;
        }
        let previous = if a == bare {
            &comparable
        } else {
            &base["snapshots"][a]
        };
        if !graph::matching_snapshot_edges(
            previous,
            &current["snapshots"][b],
            |field, name, x, y| {
                let Some((left, right)) =
                    resolve(base, name, x, scratch).zip(resolve(current, name, y, scratch))
                else {
                    return false;
                };
                if unwitnessed.get(name).is_some_and(|v| {
                    graph::declares_peer(base, &base["packages"][release], name)
                        && peer::token_matches(name, x, name, v)
                }) {
                    unwitnessed.remove(name);
                }
                if a == parent && field == group && name == alias {
                    closes = left == bare && right == scoped;
                    return closes;
                }
                if x != y || left != right {
                    return false;
                }
                pending.push(left);
                true
            },
        ) {
            return false;
        }
    }
    closes && unwitnessed.is_empty()
}
