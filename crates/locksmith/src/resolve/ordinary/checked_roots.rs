//! Reuse complete accepted importer subtrees when the ordinary range is unavailable.
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, patch, pin},
    peer,
    resolve::{
        SharedRootEdits,
        locked_subtree::{
            immutable_subtree,
            importers::{ImporterReference, ImporterSlots, restore_importer_closures},
            resolved,
        },
    },
};
use std::collections::{BTreeMap, HashSet};

pub(crate) fn restore(
    [baseline, native]: [&Lockfile; 2],
    selected: &Lockfile,
    previous: &Lockfile,
    config: &WorkspaceConfig,
) -> Option<Lockfile> {
    let [base, installed, staged, old] =
        [baseline, native, selected, previous].map(|lock| lock.project().expect("checked project"));
    let preserves = |from: &Lockfile, to: &Lockfile| {
        SharedRootEdits::keeps_ordinary_relations([baseline, native, from, to])
    };
    let mut working = if preserves(selected, previous) {
        previous.clone()
    } else {
        // Some roots of the checked installation were retained independently.
        // Moving their complete native closures together can recover the
        // sharing that this restoration lost, while preserving its other choices.
        let mut roots = ImporterSlots::new();
        for (id, importer) in graph::section(installed, "importers").into_iter().flatten() {
            for (group, alias, raw) in importer_edges(id, importer) {
                if old["importers"][id][group][alias]["version"]
                    .as_str()
                    .is_some_and(|prior| prior != raw)
                {
                    roots.insert((id.clone(), group, alias.to_owned()));
                }
            }
        }
        let rebuild = |slots: &ImporterSlots| {
            let restored = restore_importer_closures(
                slots,
                ImporterReference::FromSource,
                native,
                native,
                previous,
                config,
            )?;
            if !preserves(previous, &restored) || !preserves(selected, &restored) {
                return None;
            }
            for (id, group, name) in slots {
                let raw = installed["importers"][id][*group][name]["version"].as_str()?;
                let key = resolved(installed, name, raw, &mut String::new())?;
                let mut closure = HashSet::new();
                if !immutable_subtree(native, &restored, key, &mut closure)
                    || !same_scope(installed, &restored, id, &closure, config)
                {
                    return None;
                }
            }
            Some(restored)
        };
        let mut restored = rebuild(&roots)?;
        // Keep a previously accepted pin whenever its native replacement
        // is unnecessary to preserve the two checked assignments.
        for slot in roots.clone() {
            roots.remove(&slot);
            if let Some(smaller) = rebuild(&roots) {
                restored = smaller;
            } else {
                roots.insert(slot);
            }
        }
        restored
    };
    let mut scratch = String::new();
    for (id, importer) in graph::section(base, "importers").into_iter().flatten() {
        let mut roots = BTreeMap::new();
        for (group, alias, raw) in importer_edges(id, importer) {
            let staged_entry = &staged["importers"][id][group][alias];
            let native_entry = &installed["importers"][id][group][alias];
            if staged_entry != &importer[group][alias]
                || staged_entry["specifier"] != native_entry["specifier"]
            {
                continue;
            }
            let Some(key) = resolved(base, alias, raw, &mut scratch) else {
                continue;
            };
            let Some(other) = native_entry["version"]
                .as_str()
                .and_then(|pin| resolved(installed, alias, pin, &mut scratch))
            else {
                continue;
            };
            if pin::package_key(key) == pin::package_key(other)
                && patch::hash_in_key(key) == patch::hash_in_key(other)
                && graph::same_package(
                    &base["packages"][pin::package_key(key)],
                    &installed["packages"][pin::package_key(other)],
                )
            {
                roots.insert((id.clone(), group, alias.to_owned()), key);
            }
        }
        for ((_, group, alias), &key) in &roots {
            let current = working.project().expect("restored project");
            let current_pin = current["importers"][id][*group][alias]["version"].as_str();
            let mut closure = HashSet::new();
            if current_pin.and_then(|v| resolved(current, alias, v, &mut scratch)) == Some(key)
                || !immutable_subtree(baseline, selected, key, &mut closure)
            {
                continue;
            }
            // A cycle can expose other direct roots in this same closure.
            // Move them in the same transaction so independent readers are checked.
            let component = roots
                .iter()
                .filter(|(_, root)| closure.contains(**root))
                .map(|(slot, _)| slot.clone())
                .collect();
            let Some(proposal) = restore_importer_closures(
                &component,
                ImporterReference::FromSource,
                baseline,
                selected,
                &working,
                config,
            ) else {
                continue;
            };
            if same_scope(staged, &proposal, id, &closure, config) && preserves(&working, &proposal)
            {
                working = proposal;
            }
        }
    }
    Some(working)
}

fn importer_edges<'a>(id: &str, importer: &'a Value) -> Vec<(&'static str, &'a str, &'a str)> {
    graph::references(
        importer,
        DocumentKind::Project,
        "importers",
        id,
        true,
        &mut Vec::new(),
    )
}

fn same_scope(
    source: &Value,
    proposed: &Lockfile,
    id: &str,
    closure: &HashSet<&str>,
    config: &WorkspaceConfig,
) -> bool {
    let inherit = config.resolution.workspace_root_peers;
    let before = peer::importer_scope(&source["importers"], id, inherit);
    let after = peer::importer_scope(
        &proposed.project().expect("checked proposal")["importers"],
        id,
        inherit,
    );
    before == after
        || !closure
            .iter()
            .any(|key| observes(source, key, |name| before.get(name) != after.get(name)))
}

fn observes(doc: &Value, key: &str, changed: impl Fn(&str) -> bool) -> bool {
    let body = &doc["snapshots"][key];
    let package = &doc["packages"][pin::package_key(key)];
    graph::peer_names(doc, package, body)
        .into_iter()
        .any(|name| {
            changed(name)
                || graph::dependency(body, name)
                    .is_some_and(|(_, raw)| changed(peer::canonical_binding(name, raw).0))
        })
        || peer::explicit_bindings(key).is_some_and(|peers| peers.keys().any(|name| changed(name)))
}
