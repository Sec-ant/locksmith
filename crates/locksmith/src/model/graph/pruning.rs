//! Retain reachable records and update optional flags after graph changes.
use std::collections::{BTreeSet, HashMap, HashSet};

use super::{
    DEPENDENCIES, Policy, Traversal, check_importer_rules, check_package_record, closure_all_refs,
    closure_with_snapshots, reachable_refs, section,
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
    policy: Policy<'_>,
    conflicts: &mut Vec<crate::Conflict>,
) -> Result<(), LockfileError> {
    if conflicts.iter().all(|conflict| {
        conflict.path.len() == 2 && ["packages", "snapshots"].contains(&conflict.path[0].as_str())
    }) {
        if let Some(baseline) = baseline {
            prune_scoped(document, kind, baseline, policy)?;
        } else {
            prune(document, kind, policy)?;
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
    policy: Policy<'_>,
) -> Result<(), LockfileError> {
    let (snaps, pkgs, _) = closure_all_refs(document, kind, policy.patches)?;
    let drop_snaps = collect_unreached(document, "snapshots", &snaps);
    let drop_pkgs = collect_unreached(document, "packages", &pkgs);
    drop_and_check(document, kind, drop_snaps, drop_pkgs, policy.workspace)
}

/// Prune all unreachable `snapshots` and `packages` from `importers`, refreshing
/// optional flags on `Project` documents. Returns whether any record was removed.
pub(crate) fn prune_orphans<'cfg>(
    document: &mut Value,
    kind: DocumentKind,
    policy: impl Into<Policy<'cfg>>,
) -> Result<bool, LockfileError> {
    let policy = policy.into();
    let (snaps, pkgs, saw_optional) = closure_all_refs(document, kind, policy.patches)?;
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
    drop_and_check(document, kind, drop_snaps, drop_pkgs, policy.workspace)?;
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

pub(crate) fn refresh_optional_in(
    document: &mut Value,
    live: Option<&HashSet<String>>,
) -> Result<(), LockfileError> {
    let Some(snapshots) = section(document, "snapshots") else {
        return Ok(());
    };
    let updates: Vec<_> = optional_updates(document, snapshots)?
        .filter(|(key, _)| live.is_none_or(|keys| keys.contains(*key)))
        .map(|(key, required)| (key.to_owned(), required))
        .collect();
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

/// Check a validated project without rewriting it. A missing flag on an
/// unreachable snapshot has no effect on installation. Only walk optional
/// paths if we need to distinguish such an orphan from an optional package.
pub(crate) fn optional_flags_match(document: &Value) -> Result<bool, LockfileError> {
    let Some(snapshots) = section(document, "snapshots") else {
        return Ok(true);
    };
    let mut live = None;
    for (key, required) in optional_updates(document, snapshots)? {
        if required {
            return Ok(false);
        }
        let reachable = live.get_or_insert_with(|| {
            let importers = section(document, "importers").into_iter().flatten();
            super::reachable_snapshots_from_impl(document, importers, true)
        });
        if reachable.contains(key) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// When no optional dependency edge exists in the reachable graph, every live
/// snapshot is required and must not carry an `optional` flag.
fn required_snapshots(document: &Value) -> Result<super::SnapshotSet<'_>, LockfileError> {
    let snapshots = section(document, "snapshots");
    let mut traversal = Traversal {
        snapshots,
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
    Ok(traversal.visited)
}

fn optional_updates<'a>(
    document: &Value,
    snapshots: &'a serde_json::Map<String, Value>,
) -> Result<impl Iterator<Item = (&'a str, bool)>, LockfileError> {
    let required = required_snapshots(document)?;
    Ok(snapshots.iter().filter_map(move |(key, record)| {
        let required = required.contains(key.as_str());
        let expected = (!required).then_some(&Value::Bool(true));
        (record.get("optional") != expected).then_some((key.as_str(), required))
    }))
}

/// Keep pnpm's recorded optionality for a snapshot whose body and edges are
/// unchanged. pnpm can retain an optional flag on a directly declared package
/// while reachability alone would mark it required.
fn restore_baseline_optional(
    document: &mut Value,
    baseline: &Value,
    live: Option<&HashSet<String>>,
) -> Result<(), LockfileError> {
    // Recompute reachability only if a retained snapshot would change flags.
    let mut changed = section(baseline, "snapshots")
        .into_iter()
        .flatten()
        .filter(|(key, prior)| {
            document["snapshots"].get(*key).is_some_and(|current| {
                prior.get("optional") != current.get("optional")
                    && super::same_snapshot(prior, current)
            })
        })
        .map(|(key, prior)| (key, prior.get("optional")))
        .peekable();
    if changed.peek().is_none() {
        return Ok(());
    }
    let base_required = required_snapshots(baseline)?;
    let doc_required = required_snapshots(document)?;
    // Required reachability alone cannot distinguish an orphan from a
    // snapshot newly reached through optional dependencies.
    let mut base_live = None;
    let updates: Vec<_> = changed
        .filter(|(key, _)| {
            let required = doc_required.contains(key.as_str());
            required == base_required.contains(key.as_str())
                && (required
                    || live.is_none_or(|keys| keys.contains(*key))
                        == base_live
                            .get_or_insert_with(|| {
                                super::reachable_snapshots_from(
                                    baseline,
                                    section(baseline, "importers").into_iter().flatten(),
                                )
                            })
                            .contains(key.as_str()))
        })
        .collect();
    for (key, flag) in updates {
        let record = document["snapshots"][key]
            .as_object_mut()
            .expect("validated snapshot");
        match flag {
            Some(value) => {
                record.insert("optional".into(), value.clone());
            }
            None => {
                record.remove("optional");
            }
        }
    }
    Ok(())
}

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
pub(crate) fn prune_scoped<'cfg>(
    document: &mut Value,
    kind: DocumentKind,
    baseline: &Value,
    policy: impl Into<Policy<'cfg>>,
) -> Result<(), LockfileError> {
    prune_scoped_to(
        document,
        kind,
        OrphanScope::Baseline(baseline),
        policy.into(),
    )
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
    policy: Policy<'_>,
) -> Result<(), LockfileError> {
    let baseline_doc = match &scope {
        OrphanScope::Baseline(baseline) => Some(*baseline),
        OrphanScope::Compatible { .. } => None,
    };
    let (reached_snaps, reached_pkgs, saw_optional) =
        closure_all_refs(document, kind, policy.patches)?;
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
                let (before_snaps, before_pkgs, _) =
                    closure_all_refs(baseline, kind, policy.patches)?;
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
    if let Some(baseline) = baseline_doc {
        restore_baseline_optional(document, baseline, live_snaps.as_ref())?;
    }
    if !old_snapshots.is_empty() {
        let retained = closure_with_snapshots(
            document,
            None,
            kind,
            &BTreeSet::new(),
            &old_snapshots,
            policy.patches,
        )?;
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
    drop_and_check(document, kind, drop_snaps, drop_pkgs, policy.workspace)
}

/// An installed-graph retry starts with a different source of records from a
/// normal scoped edit. Restore the original unrelated records and their
/// closure before applying the same scoped completion policy. The selected
/// installed records remain authoritative at shared identities.
pub(crate) fn restore_baseline_orphans(
    document: &mut std::borrow::Cow<'_, Value>,
    checked: super::CheckedGraph<'_, '_>,
    config: Option<&crate::WorkspaceConfig>,
    compatible: impl Fn(&str) -> bool,
) -> Result<(), LockfileError> {
    let kind = checked.kind();
    let baseline = checked.document();
    // An identical selected topology with identical package identities
    // already has the baseline orphan scope. Presence alone is insufficient:
    // a donor may have added unrelated orphans or made old live nodes unreachable.
    if baseline["importers"] == document["importers"]
        && baseline["snapshots"] == document["snapshots"]
        && super::section(baseline, "packages")
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
            .eq(super::section(document, "packages")
                .into_iter()
                .flatten()
                .map(|(k, _)| k))
    {
        return Ok(());
    }
    let (snaps, pkgs) = reachable_refs(baseline, true);
    let mut roots = collect_unreached_set(baseline, "snapshots", &snaps);
    let mut packages = collect_unreached_set(baseline, "packages", &pkgs);
    packages.retain(|key| document["packages"].get(key).is_some() || compatible(key));
    let candidate = document.as_ref();
    let (live, live_packages) = reachable_refs(candidate, true);
    // Reachable keys belong to the checked graph. Equal counts therefore
    // rule out donor-only orphans when there is nothing to restore.
    if roots.is_empty()
        && packages.is_empty()
        && live.len() == section(candidate, "snapshots").map_or(0, serde_json::Map::len)
        && live_packages.len() == section(candidate, "packages").map_or(0, serde_json::Map::len)
    {
        return Ok(());
    }
    let mut closure = RestorationClosure::walk(candidate, baseline, &roots);
    let patches = patch::index(candidate, config);
    let mut blocked = BTreeSet::new();
    let mut changed_shared = Vec::new();
    let snapshots = [baseline, candidate].map(|doc| section(doc, "snapshots"));
    let mut scratch = String::new();
    let restoring = roots
        .iter()
        .any(|key| candidate["snapshots"].get(key).is_none());

    for &key in &closure.snapshots {
        if let Some(record) = candidate["snapshots"].get(key) {
            if restoring
                && (!super::same_package(
                    &baseline["packages"][pin::package_key(key)],
                    &candidate["packages"][pin::package_key(key)],
                ) || !same_resolved_snapshot(
                    &baseline["snapshots"][key],
                    record,
                    snapshots,
                    &mut scratch,
                ))
            {
                changed_shared.push(key);
            }
            continue;
        }
        let actual = patch::hash_in_key(key);
        let package_source = if candidate["packages"].get(pin::package_key(key)).is_some() {
            candidate
        } else {
            baseline
        };
        if !compatible(key)
            || !super::same_package(
                &baseline["packages"][pin::package_key(key)],
                &package_source["packages"][pin::package_key(key)],
            )
            || (actual.is_some() || candidate.get("patchedDependencies").is_some())
                && patch::desired_hash_with_index(key, candidate, [package_source; 4], &patches)
                    != Ok(actual)
        {
            blocked.insert(key);
        }
    }
    // Candidate-owned subtrees keep their installed records. A baseline-only
    // ancestor cannot be copied onto a different installed subtree.
    let mut unwitnessed = BTreeSet::new();
    closure.block_ancestors(&mut unwitnessed, changed_shared);
    blocked.extend(
        unwitnessed
            .into_iter()
            .filter(|key| candidate["snapshots"].get(*key).is_none()),
    );
    // Importers and their reachable candidate graph are permanent.
    // Candidate reference fallback names are forbidden independently of
    // which optional orphan roots can ultimately be retained.
    let permanent = super::competing_named_targets(candidate, |key| live.contains(key));
    blocked.extend(
        permanent
            .iter()
            .filter_map(|name| closure.snapshots.get(name.as_str()).copied()),
    );
    let live_keys: HashSet<_> = live.iter().map(|key| key.as_str()).collect();
    let selected = closure.select_roots(candidate, baseline, &roots, &live_keys, blocked);
    if roots != selected {
        roots = selected;
        closure = RestorationClosure::walk(candidate, baseline, &roots);
    }
    let retained: HashSet<String> = closure
        .snapshots
        .iter()
        .copied()
        .chain(live.iter().map(|key| key.as_str()))
        .map(str::to_owned)
        .collect();
    let copied: Vec<String> = closure
        .snapshots
        .iter()
        .copied()
        .filter(|key| candidate["snapshots"].get(*key).is_none())
        .map(str::to_owned)
        .collect();
    let all_packages: BTreeSet<String> = packages
        .iter()
        .cloned()
        .chain(
            closure
                .snapshots
                .iter()
                .map(|key| pin::package_key(key).to_owned()),
        )
        .collect();

    // Preserve the borrowed path exactly when the computed scope agrees
    // with the selected graph, independent of whether restoration copied a record.
    let same_scope = copied.is_empty()
        && all_packages
            .iter()
            .all(|key| candidate["packages"].get(key).is_some())
        && super::section(candidate, "snapshots")
            .into_iter()
            .flatten()
            .all(|(key, _)| retained.contains(key))
        && super::section(candidate, "packages")
            .into_iter()
            .flatten()
            .all(|(key, _)| live_packages.contains(key.as_str()) || all_packages.contains(key));
    if same_scope {
        return Ok(());
    }
    let document = document.to_mut();
    if let Some(snapshots) = document.get_mut("snapshots").and_then(Value::as_object_mut) {
        snapshots.retain(|key, _| retained.contains(key));
    }
    for key in copied {
        document["snapshots"][&key] = baseline["snapshots"][&key].clone();
    }
    for key in all_packages {
        if document["packages"].get(&key).is_none() {
            document["packages"][&key] = baseline["packages"][&key].clone();
        }
    }
    prune_scoped_to(
        document,
        kind,
        OrphanScope::Compatible {
            snapshots: roots,
            packages,
        },
        config.into(),
    )
}

/// Check each shared snapshot edge in its own source before copying a baseline ancestor.
fn same_resolved_snapshot(
    baseline: &Value,
    installed: &Value,
    snapshots: [Option<&serde_json::Map<String, Value>>; 2],
    scratch: &mut String,
) -> bool {
    super::matching_snapshot_edges(baseline, installed, |_, name, left, right| {
        let [Some(a), Some(b)] = [left, right].map(pin::SnapshotLocator::from_raw) else {
            return left == right;
        };
        let [base, donor] = [(a, snapshots[0]), (b, snapshots[1])].map(|(locator, table)| {
            schema::resolve_snapshot_record(name, locator, table, scratch).map(|(target, _)| target)
        });
        base.is_some() && base == donor
    })
}

/// Selected-record closure for installed retries: candidate records are
/// authoritative at shared identities, while missing records come from the
/// checked baseline. Resolve each edge in its own source before combining.
#[derive(Default)]
struct RestorationClosure<'a> {
    snapshots: BTreeSet<&'a str>,
    parents: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> RestorationClosure<'a> {
    fn walk(candidate: &'a Value, baseline: &'a Value, roots: &BTreeSet<String>) -> Self {
        let selected = |key: &str| {
            [candidate, baseline].into_iter().find_map(|doc| {
                section(doc, "snapshots")?
                    .get_key_value(key)
                    .map(|(key, body)| (doc, key.as_str(), body))
            })
        };
        let mut closure = Self::default();
        let mut pending: Vec<_> = roots
            .iter()
            .map(|root| selected(root).expect("checked baseline root").1)
            .collect();
        let mut scratch = String::new();
        while let Some(key) = pending.pop() {
            if !closure.snapshots.insert(key) {
                continue;
            }
            let (source, key, body) = selected(key).expect("checked restoration source");
            super::for_each_checked_reference(body, "snapshots", false, |_, name, reference| {
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference)
                    && let Some((target, _)) = schema::resolve_snapshot_record(
                        name,
                        locator,
                        section(source, "snapshots"),
                        &mut scratch,
                    )
                {
                    let target = target.into_str();
                    closure.parents.entry(target).or_default().push(key);
                    pending.push(target);
                }
            });
        }
        closure
    }

    /// A source-local fallback reference conflicts only with a named
    /// identity that would be retained alongside that reference. Build the
    /// symmetric constraints once over the selected graph; never let a
    /// discarded tentative record impose a permanent veto.
    fn reference_conflicts(
        &self,
        candidate: &'a Value,
        baseline: &'a Value,
        live: &HashSet<&str>,
    ) -> HashMap<&'a str, Vec<&'a str>> {
        let mut conflicts: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut scratch = String::new();
        for &key in &self.snapshots {
            let source = if candidate["snapshots"].get(key).is_some() {
                candidate
            } else {
                baseline
            };
            super::for_each_checked_reference(
                &source["snapshots"][key],
                "snapshots",
                false,
                |_, name, reference| {
                    if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                        let raw = locator.as_str();
                        schema::write_snapshot_key(&mut scratch, name, raw);
                        if scratch != raw
                            && source["snapshots"].get(&scratch).is_none()
                            && source["snapshots"].get(raw).is_some()
                            && let Some(target) =
                                self.snapshots.get(scratch.as_str()).copied().or_else(|| {
                                    live.contains(scratch.as_str())
                                        .then(|| {
                                            section(candidate, "snapshots")?
                                                .get_key_value(&scratch)
                                                .map(|(key, _)| key.as_str())
                                        })
                                        .flatten()
                                })
                        {
                            conflicts.entry(key).or_default().push(target);
                            conflicts.entry(target).or_default().push(key);
                        }
                    }
                },
            );
        }
        conflicts
    }

    fn block_ancestors(&self, blocked: &mut BTreeSet<&'a str>, mut pending: Vec<&'a str>) {
        while let Some(key) = pending.pop() {
            if blocked.insert(key) {
                pending.extend(self.parents.get(key).into_iter().flatten().copied());
            }
        }
    }

    fn block_common_ancestors(
        &self,
        blocked: &mut BTreeSet<&'a str>,
        pair: [&'a str; 2],
        cache: &mut Vec<(&'a str, BTreeSet<&'a str>)>,
    ) {
        // The reverse graph does not change during root selection. Keep a
        // small recency-ordered cache, independent of how many conflicts
        // occur. Each entry is bounded by the size of that immutable graph.
        for endpoint in pair {
            let entry = if let Some(index) = cache.iter().position(|(key, _)| *key == endpoint) {
                cache.remove(index)
            } else {
                let mut ancestors = BTreeSet::new();
                self.block_ancestors(&mut ancestors, vec![endpoint]);
                (endpoint, ancestors)
            };
            if cache.len() == 4 {
                cache.remove(0);
            }
            cache.push(entry);
        }
        let left = &cache
            .iter()
            .find(|(key, _)| *key == pair[0])
            .expect("cached first endpoint")
            .1;
        let right = &cache
            .iter()
            .find(|(key, _)| *key == pair[1])
            .expect("cached second endpoint")
            .1;
        blocked.extend(left.intersection(right).copied());
    }

    /// All roots that reach this endpoint and any conflicting neighbor are
    /// invalid. One walk from the neighbors bounds repeated trials of a shared
    /// chain even when a different neighbor makes each root invalid.
    fn block_neighborhood_ancestors(
        &self,
        blocked: &mut BTreeSet<&'a str>,
        endpoint: &'a str,
        neighbors: &[&'a str],
    ) {
        let mut left = BTreeSet::new();
        let mut right = BTreeSet::new();
        self.block_ancestors(&mut left, vec![endpoint]);
        self.block_ancestors(&mut right, neighbors.to_vec());
        blocked.extend(left.intersection(&right).copied());
    }

    /// Deterministic maximal compatible set, not an optimizing search.
    /// Existing candidate roots take precedence, then baseline roots in
    /// lexical order. Each accepted root brings its complete selected closure.
    /// It can only veto another root if it actually survives. An incompatible
    /// root cannot become admissible as the accepted closure grows, so block
    /// its ancestors once rather than retrying every disputed reference.
    fn select_roots(
        &self,
        candidate: &'a Value,
        baseline: &'a Value,
        roots: &BTreeSet<String>,
        live: &HashSet<&'a str>,
        intrinsic: BTreeSet<&'a str>,
    ) -> BTreeSet<String> {
        let conflicts = self.reference_conflicts(candidate, baseline, live);
        self.select_with_conflicts(candidate, roots, live, intrinsic, conflicts)
    }

    fn select_with_conflicts(
        &self,
        candidate: &Value,
        roots: &BTreeSet<String>,
        live: &HashSet<&'a str>,
        intrinsic: BTreeSet<&'a str>,
        mut conflicts: HashMap<&'a str, Vec<&'a str>>,
    ) -> BTreeSet<String> {
        if intrinsic.is_empty() && conflicts.is_empty() {
            return roots.clone();
        }
        let mut blocked = BTreeSet::new();
        self.block_ancestors(&mut blocked, intrinsic.into_iter().collect());
        if conflicts.is_empty() {
            return roots
                .iter()
                .filter(|root| !blocked.contains(root.as_str()))
                .cloned()
                .collect();
        }
        for neighbors in conflicts.values_mut() {
            neighbors.sort_unstable();
        }
        // Build the forward relation only for a disputed restoration. The
        // ordinary no-conflict path retains just the existing reverse walk.
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (&child, parents) in &self.parents {
            for &parent in parents {
                children.entry(parent).or_default().push(child);
            }
        }
        let mut accepted = live.clone();
        self.block_ancestors(
            &mut blocked,
            accepted
                .iter()
                .flat_map(|key| conflicts.get(key).into_iter().flatten().copied())
                .collect(),
        );
        let mut kept = BTreeSet::new();
        let mut ancestors = Vec::new();
        for root in roots
            .iter()
            .filter(|key| candidate["snapshots"].get(*key).is_some())
            .chain(
                roots
                    .iter()
                    .filter(|key| candidate["snapshots"].get(*key).is_none()),
            )
        {
            let key = *self
                .snapshots
                .get(root.as_str())
                .expect("checked baseline root");
            if blocked.contains(key) {
                continue;
            }
            let mut staged = HashSet::new();
            let mut pending = vec![key];
            let mut valid = true;
            while let Some(node) = pending.pop() {
                if accepted.contains(node) || !staged.insert(node) {
                    continue;
                }
                // The unblocked root reaches no conflict with a previously
                // accepted node. Only this trial's staged nodes can conflict.
                let other = conflicts.get(node).and_then(|neighbors| {
                    if neighbors.len() <= staged.len() {
                        neighbors
                            .iter()
                            .copied()
                            .find(|other| staged.contains(other))
                    } else {
                        staged
                            .iter()
                            .copied()
                            .find(|other| neighbors.binary_search(other).is_ok())
                    }
                });
                if let Some(other) = other {
                    // A shared endpoint can invalidate several different
                    // roots. Learn all those constraints before the next trial.
                    let node_neighbors = &conflicts[node];
                    let other_neighbors = &conflicts[other];
                    let (endpoint, neighbors) = if node_neighbors.len() >= other_neighbors.len() {
                        (node, node_neighbors)
                    } else {
                        (other, other_neighbors)
                    };
                    if neighbors.len() > 1 {
                        self.block_neighborhood_ancestors(&mut blocked, endpoint, neighbors);
                    } else {
                        self.block_common_ancestors(&mut blocked, [node, other], &mut ancestors);
                    }
                    valid = false;
                    break;
                }
                pending.extend(children.get(node).into_iter().flatten().copied());
            }
            if valid {
                self.block_ancestors(
                    &mut blocked,
                    staged
                        .iter()
                        .flat_map(|node| conflicts.get(node).into_iter().flatten().copied())
                        .collect(),
                );
                accepted.extend(staged);
                kept.insert(root.clone());
            } else {
                self.block_ancestors(&mut blocked, vec![key]);
            }
        }
        kept
    }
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
        // An empty v13 graph has no packages field, and therefore no
        // snapshots in its normalized form. Keep the read-back identical.
        if schema::is_v13(document)
            && section(document, name).is_some_and(serde_json::Map::is_empty)
        {
            document.as_object_mut().unwrap().remove(name);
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
