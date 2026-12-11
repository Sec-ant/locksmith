//! Retain reachable records and update optional flags after graph changes.
use std::collections::{BTreeSet, HashSet};

use super::{
    DEPENDENCIES, Traversal, affected_by, check_importer_rules, check_package_record,
    closure_all_refs, closure_with_snapshots, for_each_reference, reachable_refs, section,
};
use crate::{
    DocumentKind, LockfileError, Value,
    model::{error::issue, patch, pin, schema},
};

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
    let (snaps, pkgs, _) = closure_all_refs(document, kind)?;
    let drop_snaps = collect_unreached(document, "snapshots", &snaps);
    let drop_pkgs = collect_unreached(document, "packages", &pkgs);
    drop_and_check(document, kind, drop_snaps, drop_pkgs, config)
}

/// Prune all unreachable `snapshots` and `packages` from `importers`, refreshing
/// optional flags on `Project` documents. Returns whether any record was removed.
pub(crate) fn prune_orphans(
    document: &mut Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<bool, LockfileError> {
    let (snaps, pkgs, saw_optional) = closure_all_refs(document, kind)?;
    let drop_snaps = collect_unreached(document, "snapshots", &snaps);
    let drop_pkgs = collect_unreached(document, "packages", &pkgs);
    let has_orphans = !drop_snaps.is_empty() || !drop_pkgs.is_empty();
    let live_snaps: Option<HashSet<String>> =
        (kind == DocumentKind::Project && !drop_snaps.is_empty()).then(|| {
            snaps
                .into_iter()
                .map(|key| key.into_str().to_owned())
                .collect()
        });
    if kind == DocumentKind::Project {
        if saw_optional {
            refresh_optional_in(document, live_snaps.as_ref())?;
        } else {
            clear_optional_flags(document, live_snaps.as_ref());
        }
    }
    drop_and_check(document, kind, drop_snaps, drop_pkgs, config)?;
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
    live: Option<&HashSet<String>>,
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
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.push(
                        name,
                        locator,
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
        let key = key.into_str();
        for (name, value) in section(record, "dependencies").into_iter().flatten() {
            let reference = value.as_str().expect("validated snapshot reference");
            if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                traversal.push(
                    name,
                    locator,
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
    // Collect only keys whose `optional` flag actually needs to change.
    let mut updates: Vec<(String, bool)> = Vec::new();
    for (key, record) in snapshots {
        if live.is_some_and(|keys| !keys.contains(key)) {
            continue;
        }
        let required = traversal.visited.contains(key.as_str());
        let has_optional = record.get("optional").is_some();
        if required && has_optional {
            updates.push((key.clone(), true));
        } else if !required && record.get("optional") != Some(&Value::Bool(true)) {
            updates.push((key.clone(), false));
        }
    }
    if !updates.is_empty() {
        let map = document["snapshots"].as_object_mut().expect("snapshots");
        for (key, required) in updates {
            let record = map
                .get_mut(&key)
                .expect("snapshot")
                .as_object_mut()
                .expect("snapshot");
            if required {
                record.remove("optional");
            } else {
                record.insert("optional".into(), Value::Bool(true));
            }
        }
    }
    Ok(())
}

/// When no optional dependency edge exists in the reachable graph, every live
/// snapshot is required and must not carry an `optional` flag.
fn clear_optional_flags(document: &mut Value, live: Option<&HashSet<String>>) {
    let Some(snapshots) = section(document, "snapshots") else {
        return;
    };
    let updates: Vec<String> = snapshots
        .iter()
        .filter(|(key, record)| {
            live.is_none_or(|keys| keys.contains(*key)) && record.get("optional").is_some()
        })
        .map(|(key, _)| key.clone())
        .collect();
    if !updates.is_empty() {
        let map = document["snapshots"].as_object_mut().expect("snapshots");
        for key in updates {
            map.get_mut(&key)
                .expect("snapshot")
                .as_object_mut()
                .expect("snapshot")
                .remove("optional");
        }
    }
}

/// Retaining old orphans also retains the records they reference. This avoids
/// unrelated cleanup while still removing records orphaned by the selected edit.
pub(crate) fn prune_scoped(
    document: &mut Value,
    kind: DocumentKind,
    baseline: &Value,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    prune_scoped_to(document, kind, OrphanScope::Baseline(baseline), config)
}

enum OrphanScope<'a> {
    Baseline(&'a Value),
    Compatible {
        snapshots: BTreeSet<String>,
        packages: BTreeSet<String>,
    },
}

fn prune_scoped_to(
    document: &mut Value,
    kind: DocumentKind,
    scope: OrphanScope<'_>,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    let (reached_snaps, reached_pkgs, saw_optional) = closure_all_refs(document, kind)?;
    let mut drop_snaps = collect_unreached(document, "snapshots", &reached_snaps);
    let mut drop_pkgs = collect_unreached(document, "packages", &reached_pkgs);
    // If nothing in `document` is unreachable and every baseline snapshot/package is
    // already reachable (hence present and validated) in `document`, no baseline
    // orphan can affect pruning or validation.
    let live_snaps: Option<HashSet<String>> = (!drop_snaps.is_empty()).then(|| {
        reached_snaps
            .iter()
            .map(|key| key.into_str().to_owned())
            .collect()
    });
    let (mut old_snapshots, old_packages) = match scope {
        OrphanScope::Compatible {
            snapshots,
            packages,
        } => (snapshots, packages),
        OrphanScope::Baseline(baseline) => {
            let skip_baseline = drop_snaps.is_empty()
                && drop_pkgs.is_empty()
                && section(baseline, "snapshots")
                    .into_iter()
                    .flatten()
                    .all(|(k, _)| reached_snaps.contains(k.as_str()))
                && section(baseline, "packages")
                    .into_iter()
                    .flatten()
                    .all(|(k, _)| reached_pkgs.contains(k.as_str()));
            if skip_baseline {
                (BTreeSet::new(), BTreeSet::new())
            } else {
                let (before_snaps, before_pkgs, _) = closure_all_refs(baseline, kind)?;
                (
                    collect_unreached_set(baseline, "snapshots", &before_snaps),
                    collect_unreached_set(baseline, "packages", &before_pkgs),
                )
            }
        }
    };
    old_snapshots.retain(|key| !reached_snaps.contains(key.as_str()));
    drop((reached_snaps, reached_pkgs));

    if saw_optional {
        refresh_optional_in(document, live_snaps.as_ref())?;
    } else {
        clear_optional_flags(document, live_snaps.as_ref());
    }
    if !old_snapshots.is_empty() {
        let retained =
            closure_with_snapshots(document, None, kind, &BTreeSet::new(), &old_snapshots)?;
        drop_snaps.retain(|k| !retained.snapshots.contains(k));
        drop_pkgs.retain(|k| !retained.packages.contains(k));
    }
    if !old_packages.is_empty() {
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
        drop_pkgs.retain(|k| !old_packages.contains(k));
    }
    drop_and_check(document, kind, drop_snaps, drop_pkgs, config)
}

/// An installed-graph retry starts with a different source of records from a
/// normal scoped edit. Restore the original unrelated records and their
/// closure before applying the same scoped completion policy. The selected
/// installed records remain authoritative at shared identities.
pub(crate) fn restore_baseline_orphans(
    document: &mut std::borrow::Cow<'_, Value>,
    checked: super::CheckedGraph<'_, '_>,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    let kind = checked.kind();
    let baseline = checked.document();
    // If every original record is already present there is nothing to
    // restore. Otherwise reuse the checked graph's reference invariants;
    // discovering old orphans does not require validating every package again.
    if ["snapshots", "packages"].into_iter().all(|section| {
        super::section(baseline, section)
            .into_iter()
            .flatten()
            .all(|(key, _)| document[section].get(key).is_some())
    }) {
        return Ok(());
    }
    let (snaps, pkgs) = reachable_refs(baseline, true);
    let mut roots = collect_unreached_set(baseline, "snapshots", &snaps);
    let packages = collect_unreached_set(baseline, "packages", &pkgs);
    if roots.is_empty() && packages.is_empty() {
        return Ok(());
    }
    let mut closure = closure_with_snapshots(baseline, None, kind, &BTreeSet::new(), &roots)?;
    // Adding a missing named spelling must not change the resolution of
    // an existing reference. Reject every original orphan root whose
    // closure would introduce such a spelling, including transitive roots.
    let mut shadowed = BTreeSet::new();
    let mut scratch = String::new();
    let mut issues = Vec::new();
    for source in ["importers", "snapshots"] {
        for (key, body) in section(document, source).into_iter().flatten() {
            for_each_reference(
                body,
                kind,
                source,
                key,
                source == "importers",
                &mut issues,
                |_, name, reference, _| {
                    if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                        let reference = locator.as_str();
                        schema::write_snapshot_key(&mut scratch, name, reference);
                        if scratch != reference
                            && document["snapshots"].get(&scratch).is_none()
                            && document["snapshots"].get(reference).is_some()
                            && closure.snapshots.contains(&scratch)
                        {
                            shadowed.insert(scratch.clone());
                        }
                    }
                },
            );
            issues.clear();
        }
    }
    // A copied record must also retain the same reference identities and
    // applicable patch as in the checked source. Existing output records
    // already have their own verified identities and take precedence.
    let patches = patch::index(document);
    for key in &closure.snapshots {
        if document["snapshots"].get(key).is_some() {
            continue;
        }
        let actual = patch::hash_in_key(key);
        if (actual.is_some() || document.get("patchedDependencies").is_some())
            && patch::desired_hash_with_index(
                key,
                document,
                [document, baseline, baseline, baseline],
                Some(&patches),
            ) != Ok(actual)
        {
            shadowed.insert(key.clone());
            continue;
        }
        for_each_reference(
            &baseline["snapshots"][key],
            kind,
            "snapshots",
            key,
            false,
            &mut issues,
            |_, name, reference, _| {
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    let raw = locator.as_str();
                    schema::write_snapshot_key(&mut scratch, name, raw);
                    // If the source resolved the raw spelling, a named
                    // spelling selected in the combined graph would rebind it.
                    if scratch != raw
                        && baseline["snapshots"].get(&scratch).is_none()
                        && document["snapshots"].get(&scratch).is_some()
                    {
                        shadowed.insert(key.clone());
                    }
                }
            },
        );
        issues.clear();
    }
    if !shadowed.is_empty() {
        let blocked = affected_by(baseline, |key| shadowed.contains(key));
        roots.retain(|root| !blocked.contains(root));
        closure = closure_with_snapshots(baseline, None, kind, &BTreeSet::new(), &roots)?;
    }
    let document = document.to_mut();
    let all_packages = packages.union(&closure.packages).cloned().collect();
    for (section, records) in [("snapshots", closure.snapshots), ("packages", all_packages)] {
        for key in records {
            if document[section].get(&key).is_none() {
                document[section][&key] = baseline[section][&key].clone();
            }
        }
    }
    prune_scoped_to(
        document,
        kind,
        OrphanScope::Compatible {
            snapshots: roots,
            packages,
        },
        config,
    )
}

fn collect_unreached<K: Eq + std::hash::Hash + std::borrow::Borrow<str>>(
    document: &Value,
    field: &str,
    keep: &HashSet<K>,
) -> Vec<String> {
    let Some(map) = section(document, field) else {
        return Vec::new();
    };
    if map.len() == keep.len() && map.keys().all(|k| keep.contains(k.as_str())) {
        return Vec::new();
    }
    map.keys()
        .filter(|k| !keep.contains(k.as_str()))
        .cloned()
        .collect()
}

fn collect_unreached_set<K: Eq + std::hash::Hash + std::borrow::Borrow<str>>(
    document: &Value,
    field: &str,
    keep: &HashSet<K>,
) -> BTreeSet<String> {
    let Some(map) = section(document, field) else {
        return BTreeSet::new();
    };
    if map.len() == keep.len() && map.keys().all(|k| keep.contains(k.as_str())) {
        return BTreeSet::new();
    }
    map.keys()
        .filter(|k| !keep.contains(k.as_str()))
        .cloned()
        .collect()
}

fn drop_and_check(
    document: &mut Value,
    kind: DocumentKind,
    drop_snaps: Vec<String>,
    drop_pkgs: Vec<String>,
    config: Option<&crate::WorkspaceConfig>,
) -> Result<(), LockfileError> {
    for (name, dropped) in [("snapshots", drop_snaps), ("packages", drop_pkgs)] {
        if !dropped.is_empty()
            && let Some(map) = document.get_mut(name).and_then(Value::as_object_mut)
        {
            let dropped: HashSet<_> = dropped.into_iter().collect();
            map.retain(|key, _| !dropped.contains(key));
        }
    }
    let mut issues = Vec::new();
    check_importer_rules(document, kind, config, &mut issues);
    if !issues.is_empty() {
        return Err(LockfileError::InvalidGraph(issues));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
