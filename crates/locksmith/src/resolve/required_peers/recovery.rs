//! Evidence for recovering an otherwise conflicting group from the checked installation.
use std::collections::{HashMap, HashSet};

use super::super::locked_subtree::resolved;
use crate::{
    Conflict, Lockfile, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    peer::range::PeerVersionMatching,
};

/// A directory without a supplied version has no positive or negative range
/// witness. A reported non-semver version is distinct from that lack of evidence.
fn accepts_provider<'a>(
    provider: &super::linked::Instance<'a>,
    alias: &'a str,
    doc: &'a Value,
    projects: &super::super::WorkspaceProjects<'a>,
    specifier: &str,
    mode: PeerVersionMatching,
) -> Option<bool> {
    super::accepts(
        super::provider_identity(provider, alias, doc, projects),
        specifier,
        mode,
    )
}

/// Called for snapshot collisions from the shared-closure loop, before any
/// generated-record or package conflicts enter the collection.
pub(crate) fn loses_required_peer(
    locks: [&Lockfile; 2],
    conflicts: &[Conflict],
    config: &WorkspaceConfig,
    projects: &super::super::WorkspaceProjects<'_>,
    adopted: impl Fn(&str) -> bool,
) -> bool {
    let [base, native] = locks.map(|l| l.project().expect("selected inputs"));
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut scratch = String::new();
    conflicts.iter().all(|c| {
        let key = &c.path[1];
        let release = pin::package_key(key);
        if !base["packages"][release]["resolution"]["integrity"].is_string()
            || !graph::same_package(&base["packages"][release], &native["packages"][release])
            || !locks[0].same_project_peers(locks[1], key)
            || !adopted(key)
        {
            return false;
        }
        let previous = &base["snapshots"][key];
        let chosen = c.theirs.as_ref().expect("selected shared snapshot");
        let installed = &native["snapshots"][key];
        let mut pairs = Vec::new();
        if !graph::matching_snapshot_edges(previous, chosen, |field, alias, old, new| {
            if old == new {
                return true;
            }
            if installed[field][alias] != new {
                return false;
            }
            let Some(pair) = resolved(native, alias, new, &mut scratch).zip(resolved(
                base,
                alias,
                old,
                &mut scratch,
            )) else {
                return false;
            };
            pairs.push(pair);
            true
        }) {
            return false;
        }
        let mut seen = HashSet::new();
        while let Some((from, to)) = pairs.pop() {
            if !seen.insert((from, to)) {
                continue;
            }
            let pkg = pin::package_key(from);
            let [a, b] = [&native["snapshots"][from], &base["snapshots"][to]];
            let package = &native["packages"][pkg];
            if pkg == pin::package_key(to)
                && package["resolution"]["integrity"].is_string()
                && graph::same_package(package, &base["packages"][pkg])
                && crate::model::patch::hash_in_key(from) == crate::model::patch::hash_in_key(to)
            {
                for (name, range) in graph::section(package, "peerDependencies")
                    .into_iter()
                    .flatten()
                {
                    if package["peerDependenciesMeta"][name]["optional"] == true {
                        continue;
                    }
                    let range = range.as_str().expect("validated peer declaration");
                    let satisfies = |side: usize, record: &Value, scratch: &mut String| {
                        let Some((_, raw)) = graph::dependency(record, name) else {
                            return Some(false);
                        };
                        let doc = [base, native][side];
                        let provider = super::linked::instance(doc, ".", name, raw, scratch)?;
                        accepts_provider(&provider, name, doc, projects, range, mode)
                    };
                    if satisfies(1, a, &mut scratch) == Some(true)
                        && satisfies(0, b, &mut scratch) == Some(false)
                    {
                        return true;
                    }
                }
            }
            for (field, alias, value) in graph::dep_edges(a) {
                let Some((x, y)) = value.as_str().zip(b[field][alias].as_str()) else {
                    continue;
                };
                if let Some(pair) = resolved(native, alias, x, &mut scratch).zip(resolved(
                    base,
                    alias,
                    y,
                    &mut scratch,
                )) && pin::package_parts(pin::package_key(pair.0))
                    .zip(pin::package_parts(pin::package_key(pair.1)))
                    .is_some_and(|((a, _), (b, _))| a == b)
                {
                    pairs.push(pair);
                }
            }
        }
        false
    })
}

fn selection_reference<'a>(
    wire: Option<&'a graph::PeerBinding>,
    edge: Option<(&str, &'a str)>,
) -> Option<&'a str> {
    match wire {
        Some(graph::PeerBinding::Below(raw)) => Some(raw),
        _ => edge.map(|(_, raw)| raw),
    }
}

/// Compare the final graph with the original installation on corresponding
/// importer, group and alias paths. A required declaration and its concrete
/// provider must agree even when both versions satisfy the range. A bound optional
/// peer may move to an admissible provider if its native users still share one instance.
pub(crate) fn keeps_native_peers(
    locks: [&Lockfile; 2],
    config: &WorkspaceConfig,
    projects: &super::super::WorkspaceProjects<'_>,
) -> bool {
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut shared = HashMap::new();
    let [native, result] = locks.map(|lock| lock.project().expect("checked project"));
    let selections = locks.map(|lock| lock.peer_selections(crate::DocumentKind::Project));
    let mut pending = Vec::new();
    let mut scratch = String::new();
    let mut align = |name: &str, from: Option<&str>, to: &str, pairs: &mut Vec<_>| {
        let previous = from.and_then(|raw| resolved(native, name, raw, &mut scratch));
        if let Some(next) = resolved(result, name, to, &mut scratch) {
            if from.is_some() && previous.is_none() {
                return false;
            }
            pairs.push((previous, next));
            true
        } else {
            from == Some(to)
        }
    };
    for (id, importer) in graph::section(result, "importers").into_iter().flatten() {
        for field in schema::DEPENDENCY_GROUPS {
            for (name, record) in graph::section(importer, field).into_iter().flatten() {
                let from = native["importers"][id][field][name]["version"].as_str();
                if !align(
                    name,
                    from,
                    record["version"].as_str().expect("checked importer"),
                    &mut pending,
                ) {
                    return false;
                }
            }
        }
    }
    let mut checked = HashSet::new();
    let mut provider_scratch = String::new();
    while let Some((a, b)) = pending.pop() {
        if !checked.insert((a, b)) {
            continue;
        }
        let from = a.map(|key| &native["snapshots"][key]);
        let to = &result["snapshots"][b];
        for (field, name, raw) in graph::dep_edges(to) {
            if !align(
                name,
                from.and_then(|r| r[field][name].as_str()),
                raw.as_str().expect("checked edge"),
                &mut pending,
            ) {
                return false;
            }
        }
        let new = &result["packages"][pin::package_key(b)];
        let Some((a, from)) = a.zip(from) else {
            // A retained release may have an additional ordinary branch. If
            // it makes no peer selection, every peer it affects is below it.
            if selections[1]
                .and_then(|m| m.get(b))
                .is_some_and(|bindings| !bindings.is_empty())
                || graph::direct_peer_names(result, new, to).any(|name| {
                    new["peerDependenciesMeta"][name]["optional"] != true
                        || graph::dependency(to, name).is_some()
                })
            {
                return false;
            }
            continue;
        };
        let old = &native["packages"][pin::package_key(a)];
        let wire = [(0, a), (1, b)].map(|(i, k)| selections[i].and_then(|m| m.get(k)));

        let required = |pkg: &Value, name: &str| {
            pkg["peerDependencies"].get(name).is_some()
                && pkg["peerDependenciesMeta"][name]["optional"] != true
        };
        for name in graph::direct_peer_names(native, old, from)
            .chain(graph::direct_peer_names(result, new, to))
            .chain(
                wire.into_iter()
                    .flatten()
                    .flat_map(|s| s.keys().map(String::as_str)),
            )
        {
            let [before, after] = [old, new].map(|pkg| required(pkg, name));
            let [left, right] = [from, to].map(|r| graph::dependency(r, name));
            let [original_wire, chosen_wire] = wire.map(|s| s.and_then(|m| m.get(name)));
            // An absent optional peer has no effect on this assignment. A
            // bound optional singleton has the same concrete identity contract.
            if !before
                && !after
                && left.is_none()
                && right.is_none()
                && original_wire.is_none()
                && chosen_wire.is_none()
            {
                continue;
            }
            let before_raw = selection_reference(original_wire, left);
            let after_raw = selection_reference(chosen_wire, right);
            let old_provider =
                before_raw.map(|r| resolved(native, name, r, &mut provider_scratch).unwrap_or(r));
            let new_provider =
                after_raw.map(|r| resolved(result, name, r, &mut provider_scratch).unwrap_or(r));
            if let Some(source) = old_provider {
                let Some(selected) = new_provider else {
                    return false;
                };
                if shared
                    .insert(source, selected)
                    .is_some_and(|prior| prior != selected)
                {
                    return false;
                }
            }
            if !before && !after {
                if old_provider != new_provider
                    || old["peerDependencies"][name] != new["peerDependencies"][name]
                {
                    let mut admissible = |doc: &Value, raw: Option<&str>, package: &Value| {
                        let provider =
                            super::linked::instance(doc, ".", name, raw?, &mut provider_scratch)?;
                        let range = package["peerDependencies"][name].as_str()?;
                        accepts_provider(&provider, name, doc, projects, range, mode)
                    };
                    if admissible(result, after_raw, new) != Some(true)
                        || (old_provider != new_provider
                            && old_provider.is_some()
                            && admissible(native, before_raw, old) != Some(true))
                    {
                        return false;
                    }
                }
                continue;
            }
            if before != after
                || old["peerDependencies"][name] != new["peerDependencies"][name]
                || left != right
                || original_wire != chosen_wire
            {
                return false;
            }
            if old_provider != new_provider
                || old_provider.is_some_and(|key| {
                    let release = pin::package_key(key);
                    !graph::same_package(&native["packages"][release], &result["packages"][release])
                })
            {
                return false;
            }
        }
    }
    true
}
