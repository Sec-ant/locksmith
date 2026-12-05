//! Retain reachable records and update optional flags after graph changes.
use std::collections::BTreeSet;

use super::{
    DEPENDENCIES, DependencyClosure, LinkedProjects, Traversal, check_catalogs, check_overrides,
    check_package_record, closure, closure_with_snapshots, keys, section,
};
use crate::{DocumentKind, LockfileError, Value, model::error::issue, model::schema};

/// Shared completion policy for convergence and merges.
/// Only reachable graph conflicts survive pruning; other conflicts remain atomic.
pub(crate) fn complete(
    document: &mut Value,
    kind: DocumentKind,
    baseline: Option<&Value>,
    config: Option<&crate::WorkspaceConfig>,
    conflicts: &mut Vec<crate::Conflict>,
) -> Result<(), LockfileError> {
    if conflicts.iter().all(|conflict| {
        conflict.path.len() == 2 && ["packages", "snapshots"].contains(&conflict.path[0].as_str())
    }) {
        if let Some(baseline) = baseline {
            prune_scoped(document, kind, baseline, config)?;
        } else {
            prune(document, kind, config)?;
        }
        conflicts.retain(|conflict| {
            document
                .get(&conflict.path[0])
                .and_then(|map| map.get(&conflict.path[1]))
                .is_some()
        });
    }
    Ok(())
}

pub(crate) fn prune(
    document: &mut Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    let reached = closure(document, kind, &keys(document, "importers"))?;
    retain(document, kind, reached, config)
}

/// Prune all unreachable `snapshots` and `packages` from `importers`, refreshing
/// optional flags on `Project` documents. Returns whether any record was removed.
pub(crate) fn prune_orphans(
    document: &mut Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<bool, LockfileError> {
    let reached = closure(document, kind, &keys(document, "importers"))?;
    let has_orphans = section(document, "snapshots")
        .is_some_and(|map| map.keys().any(|k| !reached.snapshots.contains(k)))
        || section(document, "packages")
            .is_some_and(|map| map.keys().any(|k| !reached.packages.contains(k)));
    if kind == DocumentKind::Project {
        refresh_optional_in(document, Some(&reached.snapshots))?;
    }
    retain(document, kind, reached, config)?;
    Ok(has_orphans)
}

/// A parent's optional flags remain valid while its roots and snapshot edges are intact.
pub(crate) fn refresh_merged_optional<'a>(
    document: &mut Value,
    parents: impl IntoIterator<Item = &'a Value>,
) -> Result<(), LockfileError> {
    if parents.into_iter().any(|parent| {
        parent.get("importers") == document.get("importers")
            && parent.get("snapshots") == document.get("snapshots")
    }) {
        return Ok(());
    }
    refresh_optional(document)
}

/// An instance is optional only when every path from the importers crosses an
/// optional edge. Recompute usage after adding edges to the assembled graph.
pub(crate) fn refresh_optional(document: &mut Value) -> Result<(), LockfileError> {
    refresh_optional_in(document, None)
}

fn refresh_optional_in(
    document: &mut Value,
    live: Option<&BTreeSet<String>>,
) -> Result<(), LockfileError> {
    let Some(snapshots) = section(document, "snapshots") else {
        return Ok(());
    };
    let mut traversal = Traversal {
        snapshots: Some(snapshots),
        ..Traversal::default()
    };
    let mut issues = Vec::new();
    for (id, importer) in section(document, "importers").into_iter().flatten() {
        for group in DEPENDENCIES
            .into_iter()
            .filter(|group| *group != "optionalDependencies")
        {
            for (name, dependency) in section(importer, group).into_iter().flatten() {
                let reference = dependency["version"]
                    .as_str()
                    .expect("validated importer reference");
                if !reference.starts_with("link:") {
                    traversal.push(
                        name,
                        reference,
                        DocumentKind::Project,
                        "importers",
                        id,
                        &mut issues,
                    );
                }
            }
        }
    }
    while let Some((key, record)) = traversal.pending.pop() {
        for (name, value) in section(record, "dependencies").into_iter().flatten() {
            let reference = value.as_str().expect("validated snapshot reference");
            if !reference.starts_with("link:") {
                traversal.push(
                    name,
                    reference,
                    DocumentKind::Project,
                    "snapshots",
                    key,
                    &mut issues,
                );
            }
        }
    }
    if !issues.is_empty() {
        return Err(LockfileError::InvalidGraph(issues));
    }
    let required: Vec<_> = snapshots
        .keys()
        .map(|key| traversal.visited.contains(key.as_str()))
        .collect();
    for ((key, record), required) in document["snapshots"]
        .as_object_mut()
        .expect("snapshots")
        .iter_mut()
        .zip(required)
    {
        if live.is_some_and(|keys| !keys.contains(key)) {
            continue;
        }
        if required {
            record.as_object_mut().expect("snapshot").remove("optional");
        } else {
            record["optional"] = Value::Bool(true);
        }
    }
    Ok(())
}

/// Retaining old orphans also retains the records they reference. This avoids
/// unrelated cleanup while still removing records orphaned by the selected edit.
pub(crate) fn prune_scoped(
    document: &mut Value,
    kind: DocumentKind,
    baseline: &Value,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    let before = closure(baseline, kind, &keys(baseline, "importers"))?;
    let orphans = |field, reached: &BTreeSet<String>| -> BTreeSet<String> {
        section(baseline, field)
            .into_iter()
            .flat_map(|m| m.keys())
            .filter(|key| !reached.contains(*key))
            .cloned()
            .collect()
    };
    let mut old_snapshots = orphans("snapshots", &before.snapshots);
    let old_packages = orphans("packages", &before.packages);
    drop(before);
    let mut reached = closure(document, kind, &keys(document, "importers"))?;
    refresh_optional_in(document, Some(&reached.snapshots))?;
    old_snapshots.retain(|key| !reached.snapshots.contains(key));
    if !old_snapshots.is_empty() {
        let retained =
            closure_with_snapshots(document, None, kind, &BTreeSet::new(), &old_snapshots)?;
        reached.snapshots.extend(retained.snapshots);
        reached.packages.extend(retained.packages);
    }
    let mut issues = Vec::new();
    for key in &old_packages {
        match document["packages"].get(key) {
            Some(package) => check_package_record(package, kind, key, &mut issues),
            None => issues.push(issue(
                kind,
                &["packages", key],
                format!("missing package {key}"),
            )),
        }
    }
    if !issues.is_empty() {
        return Err(LockfileError::InvalidGraph(issues));
    }
    reached.packages.extend(old_packages);
    retain(document, kind, reached, config)
}

fn retain(
    document: &mut Value,
    kind: DocumentKind,
    reached: DependencyClosure,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    for (name, keep) in [
        ("snapshots", reached.snapshots),
        ("packages", reached.packages),
    ] {
        if let Some(map) = document.get_mut(name).and_then(Value::as_object_mut) {
            map.retain(|key, _| keep.contains(key));
        }
    }
    let mut issues = Vec::new();
    if let Err(error) = crate::LockSettings::from_document(
        document,
        config.and_then(|cfg| cfg.pnpm_version.as_ref()),
    ) {
        issues.push(issue(kind, &["settings"], error.to_string()));
    }
    let overrides = schema::unconditional_overrides(document);
    let links = LinkedProjects::new(document.get("importers"));
    for (key, importer) in section(document, "importers").into_iter().flatten() {
        check_catalogs(document, &links, importer, kind, key, config, &mut issues);
        check_overrides(&overrides, importer, kind, key, &mut issues);
    }
    if !issues.is_empty() {
        return Err(LockfileError::InvalidGraph(issues));
    }
    Ok(())
}
