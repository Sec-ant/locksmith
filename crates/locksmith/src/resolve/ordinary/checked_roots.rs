//! Reuse complete accepted importer subtrees when the ordinary range is unavailable.
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, patch, pin},
    peer,
    resolve::{
        SharedRootEdits, WorkspaceProjects,
        locked_subtree::{
            immutable_subtree,
            importers::{ImporterReference, ImporterSlots, restore_importer_closures},
            resolved, verified_subtree,
        },
        platform,
        required_peers::{Adopter, PeerChecks},
    },
};
use std::collections::{BTreeMap, HashSet};

/// An ordinary dependency shared by pnpm may already be available in the
/// proposed graph. Reuse that exact subtree without disturbing its siblings.
pub(crate) fn shared_child<'a>(
    [native, selected]: [&'a Lockfile; 2],
    [parent, prior]: [&'a str; 2],
    alias: &str,
    target: &'a str,
) -> Option<(&'static str, &'a str)> {
    let [source, output] = [native, selected].map(|l| l.project().expect("checked project"));
    let release = pin::package_key(parent);
    if parent != prior
        || !native.same_project_peers(selected, parent)
        || !graph::same_package(&source["packages"][release], &output["packages"][release])
        || graph::declares_peer(source, &source["packages"][release], alias)
        || !verified_subtree(native, selected, target, &mut HashSet::new())
    {
        return None;
    }
    let (group, raw) = graph::dependency(&source["snapshots"][parent], alias)?;
    let name = pin::package_parts(target)?.0;
    for doc in [source, output] {
        let body = &doc["snapshots"][parent];
        let peers = super::local_peer_names(doc, body);
        if body[group].get(alias).is_none() || peers.contains(alias) || peers.contains(name) {
            return None;
        }
    }
    (resolved(output, alias, raw, &mut String::new()) == Some(target)).then_some((group, raw))
}

/// Each directly authorized importer slot maps to its installed and selected
/// releases. Restoring a shared parent may also reach unlisted slots.
pub(crate) type DirectUpdates<'a> = BTreeMap<(&'a str, &'static str, &'a str), [&'a str; 2]>;

/// An aligned edge for which the planner selected the ordinary release.
pub(crate) struct RetainedChild<'a> {
    pub(crate) parents: [&'a str; 2],
    pub(crate) alias: &'a str,
    pub(crate) children: [&'a str; 2],
}

/// Reuse the selected ordinary children before restoring an installed closure.
/// The parent artifact witnesses the edge across the two peer contexts. An
/// ancestor of another update, or a sibling's provider, cannot be detached.
fn restoration_source<'a>(
    locks @ [native, selected]: [&'a Lockfile; 2],
    roots: &ImporterSlots,
    affected: &HashSet<&str>,
    retained: &[RetainedChild<'a>],
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> Option<Lockfile> {
    let docs @ [source, output] = locks.map(|l| l.project().expect("checked project"));
    let mut closure = HashSet::new();
    let mut scratch = String::new();
    for (id, group, alias) in roots {
        let raw = source["importers"][id][*group][alias]["version"].as_str()?;
        let key = resolved(source, alias, raw, &mut scratch)?;
        verified_subtree(native, native, key, &mut closure).then_some(())?;
    }
    let mut contexts = super::Contexts::new([selected, native]);
    let mut checks = PeerChecks::new(source, output, config, projects);
    let mut edits = BTreeMap::new();
    let mut children = HashSet::new();
    for &RetainedChild {
        parents: [parent, prior],
        alias,
        children: [new, old],
    } in retained
    {
        if !closure.contains(parent)
            || affected.contains(new)
            || !super::shared::same_artifact(docs, parent, prior)
            || !contexts.ordinary_edge(0, prior, alias)
            || !contexts.ordinary_edge(1, parent, alias)
        {
            continue;
        }
        let name = pin::package_parts(old)?.0;
        let body = &source["snapshots"][parent];
        let previous = &output["snapshots"][prior];
        // Alignment also visits v13 below bindings. Only an actual ordinary
        // dependency in the same group on both sides may be rewritten.
        if let Some((group, raw)) = graph::dependency(previous, alias)
            && resolved(output, alias, raw, &mut scratch) == Some(old)
            && body[group][alias]
                .as_str()
                .and_then(|r| resolved(source, alias, r, &mut scratch))
                == Some(new)
            && [(source, body), (output, previous)]
                .into_iter()
                .all(|(doc, body)| {
                    let providers = super::local_peer_names(doc, body);
                    !providers.contains(alias) && !providers.contains(name)
                })
            && contexts.same(0, old, new, config)
            && platform::accepts((source, new), (output, old))
            && checks.preserves(new, old, Adopter::Parent(parent))
        {
            // Several selected contexts can collapse onto one repaired parent.
            let choice = edits.entry((parent, group, alias)).or_insert((raw, old));
            (choice.1 == old).then_some(())?;
            children.insert(old);
        }
    }
    if edits.is_empty() {
        return Some(native.clone());
    }
    let mut projected = SharedRootEdits::restore_missing(native, selected, &children)?;
    let doc = projected.document_mut(DocumentKind::Project)?;
    for ((parent, group, alias), (raw, old)) in edits {
        (resolved(doc, alias, raw, &mut scratch) == Some(old)).then_some(())?;
        doc["snapshots"][parent][group][alias] = raw.into();
    }
    let mut verified = HashSet::new();
    children
        .into_iter()
        .all(|key| verified_subtree(selected, &projected, key, &mut verified))
        .then_some(projected)
}

/// Restore the installed choices as a unit. Check the providers exposed
/// by each importer after restoring its dependencies, including aliases.
pub(crate) fn installed<'a>(
    [native, selected]: [&'a Lockfile; 2],
    seeds: &HashSet<&'a str>,
    config: &WorkspaceConfig,
    direct: &DirectUpdates<'_>,
    retained: &[RetainedChild<'a>],
    projects: &WorkspaceProjects<'_>,
) -> Result<Lockfile, crate::LockfileError> {
    let doc = native.project().expect("installed project");
    let output = selected.project().expect("converged project");
    let owners =
        graph::ReverseOwners::with_selections(doc, native.peer_selections(DocumentKind::Project));
    let mut affected = HashSet::new();
    let mut pending: Vec<_> = seeds.iter().copied().collect();
    while let Some(key) = pending.pop() {
        if affected.insert(key) {
            pending.extend(owners.parents_of(key));
        }
    }
    let mut roots = ImporterSlots::new();
    let mut scratch = String::new();
    for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
        for (group, alias, raw) in importer_edges(id, importer) {
            let Some(key) =
                resolved(doc, alias, raw, &mut scratch).filter(|k| affected.contains(k))
            else {
                continue;
            };
            // Sharing a child does not authorize a different direct release.
            // The previous parent may pin that child to its old version.
            let chosen = output["importers"][id][group][alias]["version"]
                .as_str()
                .and_then(|raw| resolved(output, alias, raw, &mut scratch));
            let installed = pin::package_key(key);
            if !chosen.is_some_and(|old| {
                let previous = pin::package_key(old);
                installed == previous
                    || direct.get(&(id.as_str(), group, alias)) == Some(&[installed, previous])
            }) {
                return Err(crate::model::error::missing(
                    &["importers", id, group, alias, "version"],
                    format!(
                        "preserving the shared update also requires changing {id}:{alias}. Keep its installed version explicitly to accept this change."
                    ),
                ));
            }
            roots.insert((id.clone(), group, alias.to_owned()));
        }
    }
    let error = || {
        crate::model::error::missing(
            &["snapshots"],
            "cannot preserve the installed dependency update without changing another dependency or its peer providers",
        )
    };
    let projected;
    let native = if retained.is_empty() {
        native
    } else {
        projected = restoration_source(
            [native, selected],
            &roots,
            &affected,
            retained,
            config,
            projects,
        )
        .ok_or_else(error)?;
        &projected
    };
    let doc = native.project().expect("projected installation");
    let restored = restore_importer_closures(
        &roots,
        ImporterReference::FromSource,
        native,
        native,
        selected,
        config,
    )
    .ok_or_else(error)?;
    for (id, group, alias) in &roots {
        let raw = doc["importers"][id][*group][alias]["version"]
            .as_str()
            .expect("checked reference");
        let key = resolved(doc, alias, raw, &mut scratch).expect("restored snapshot");
        let mut closure = HashSet::new();
        if !verified_subtree(native, &restored, key, &mut closure)
            || !same_scope(doc, &restored, id, &closure, config)
        {
            return Err(error());
        }
    }
    Ok(restored)
}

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
    let mut working = previous.clone();
    if !preserves(selected, previous) {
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
            (preserves(previous, &restored) && preserves(selected, &restored)).then_some(())?;
            for (id, group, name) in slots {
                let raw = installed["importers"][id][*group][name]["version"].as_str()?;
                let key = resolved(installed, name, raw, &mut String::new())?;
                let mut closure = HashSet::new();
                (immutable_subtree(native, &restored, key, &mut closure)
                    && same_scope(installed, &restored, id, &closure, config))
                .then_some(())?;
            }
            Some(restored)
        };
        working = rebuild(&roots)?;
        // Keep a previously accepted pin whenever its native replacement
        // is unnecessary to preserve the two checked assignments.
        for slot in roots.clone() {
            roots.remove(&slot);
            working = rebuild(&roots).unwrap_or_else(|| {
                roots.insert(slot);
                working
            });
        }
    }
    let mut scratch = String::new();
    for (id, importer) in graph::section(base, "importers").into_iter().flatten() {
        let roots: BTreeMap<_, _> = importer_edges(id, importer)
            .into_iter()
            .filter_map(|(group, alias, raw)| {
                let staged_entry = &staged["importers"][id][group][alias];
                let native_entry = &installed["importers"][id][group][alias];
                let [key, other] = super::shared::reader_children::targets(
                    [base, installed],
                    alias,
                    [raw, native_entry["version"].as_str()?],
                    &mut scratch,
                )?;
                (staged_entry == &importer[group][alias]
                    && staged_entry["specifier"] == native_entry["specifier"]
                    && pin::package_key(key) == pin::package_key(other)
                    && patch::hash_in_key(key) == patch::hash_in_key(other)
                    && graph::same_package(
                        &base["packages"][pin::package_key(key)],
                        &installed["packages"][pin::package_key(other)],
                    ))
                .then_some(((id.clone(), group, alias.to_owned()), key))
            })
            .collect();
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
            if let Some(proposal) = restore_importer_closures(
                &component,
                ImporterReference::FromSource,
                baseline,
                selected,
                &working,
                config,
            ) && same_scope(staged, &proposal, id, &closure, config)
                && preserves(&working, &proposal)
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
