use crate::{
    Conflict, ConvergeOptions, DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    resolve::{WorkspaceProjects, immutable_subtree, ordinary, published::HookWitness},
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

/// Ordinary children were selected before these installed parents were rebound.
/// Their final peer identities can now witness an ordinary release in the baseline.
pub(super) fn fold_ordinary_children(
    parents: &BTreeSet<String>,
    baseline: &Lockfile,
    result: &mut Lockfile,
    config: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    projects: &WorkspaceProjects<'_>,
    hook: Option<&HookWitness<'_>>,
) -> Result<(), LockfileError> {
    if parents.is_empty() || config.auto_dedupe_for(result.project().expect("assembled project")) {
        return Ok(());
    }
    let previous = result.clone();
    if ordinary::fold_present(
        &mut ordinary::Target::new(baseline),
        result,
        [options.baseline_configuration.unwrap_or(config), config],
        options.registry,
        options.patches,
        projects,
        |key| parents.contains(key),
    )? {
        if let Some(hook) = hook
            && !hook.admits_fold(&previous, result)?
        {
            *result = previous;
        } else {
            graph::prune_scoped(
                result
                    .document_mut(DocumentKind::Project)
                    .expect("assembled project"),
                DocumentKind::Project,
                previous.project().expect("previous assembly"),
                options.configuration,
            )?;
        }
    }
    Ok(())
}

/// A rebind can shorten a peer reference on a cycle already shared by both
/// sources. Keep the recorded component if every final caller still selects it
/// in the same complete dependency tree as the installation.
pub(super) fn retain_unwitnessed(
    conflicts: &mut Vec<Conflict>,
    [base, native]: [&Lockfile; 2],
    result: &Lockfile,
) {
    let baseline = base.project().expect("baseline project");
    let installed = native.project().expect("installed project");
    let output = result.project().expect("assembled project");
    let owners = OnceCell::new();
    let mut common = HashSet::new();
    let mut installed_subtrees = HashSet::new();
    conflicts.retain(|conflict| {
        let name = &conflict.path[1];
        let Some((key, _)) =
            graph::section(baseline, "snapshots").and_then(|s| s.get_key_value(name))
        else {
            return true;
        };
        if !conflict
            .ours
            .as_ref()
            .is_some_and(|selected| graph::same_snapshot(selected, &installed["snapshots"][key]))
            || !immutable_subtree(base, native, key, &mut common)
        {
            return true;
        }
        let owners = owners.get_or_init(|| {
            graph::ReverseOwners::with_selections(
                output,
                result.peer_selections(DocumentKind::Project),
            )
        });
        let mut pending = vec![key.as_str()];
        let mut seen = HashSet::new();
        let mut owned = false;
        while let Some(parent) = pending.pop() {
            if !seen.insert(parent) {
                continue;
            }
            if !immutable_subtree(result, native, parent, &mut installed_subtrees) {
                return true;
            }
            for id in owners.importers_of(parent) {
                if !same_importer(output, installed, id) {
                    return true;
                }
                owned = true;
            }
            pending.extend(owners.parents_of(parent));
        }
        !owned
    });
}

fn same_importer(output: &Value, installed: &Value, id: &str) -> bool {
    let importer = &output["importers"][id];
    if importer != &installed["importers"][id] {
        return false;
    }
    let tables = [output, installed].map(|doc| graph::section(doc, "snapshots"));
    let mut scratch = String::new();
    schema::DEPENDENCY_GROUPS.into_iter().all(|group| {
        graph::section(importer, group)
            .into_iter()
            .flatten()
            .all(|(name, entry)| {
                let raw = entry["version"].as_str().expect("selected importer pin");
                let Some(locator) = pin::SnapshotLocator::from_raw(raw) else {
                    return true;
                };
                let [selected, source] = tables.map(|table| {
                    schema::resolve_snapshot_record(name, locator, table, &mut scratch)
                        .map(|(key, _)| key.into_str())
                });
                selected.is_some() && selected == source
            })
    })
}
