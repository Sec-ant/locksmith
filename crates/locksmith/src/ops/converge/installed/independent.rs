//! Restore independently published ordinary replacements on a recovered Node-compatible graph.
//! Every reader of one native instance must move to one distinct historical instance.
use super::*;
use crate::Conflict;
use std::collections::{BTreeMap, HashMap};

struct Edge<'a> {
    group: &'static str,
    alias: &'a str,
    pin: &'a str,
    installed: &'a str,
    prior: &'a str,
}

type Owners<'a> = BTreeMap<&'a str, Vec<Edge<'a>>>;

pub(in crate::ops::converge) fn restore(
    checked: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    native: &Lockfile,
    mut result: Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    conflicts: &[Conflict],
) -> Result<Lockfile, LockfileError> {
    let Some(registry) = options
        .registry
        .filter(|r| !after.resolution.has_pnpmfile() || r.hook_processed)
    else {
        return Ok(result);
    };
    let installed = native.project().expect("recovered installation");
    if result.project() != Some(installed) {
        return Ok(result);
    }
    let baseline = checked.lockfile();
    let base = checked.project().document();
    let protected = conflicts.iter().map(|c| c.path[1].clone()).collect();
    let (closure, _) = graph::closure_refs_from_edges(
        installed,
        &serde_json::json!({}),
        None,
        &protected,
        Some(after),
    )?;
    let fixed: HashSet<_> = closure.into_iter().map(|k| k.into_str()).collect();
    let before = options.baseline_configuration.unwrap_or(after);
    let overrides = super::super::projection::override_names([base, installed]);
    let policy = config::ResolutionCompatibility::for_documents(before, after, base, installed);
    let rules = manifest::Overrides::new(installed, after);
    let projects = inputs.projects;
    let peers = peer_names([base, installed], inputs.manifests);
    let mut publication = HashMap::new();
    let mut progress = true;
    while progress {
        let current = result.project().expect("checked project");
        let blocked = incompatible_subgraphs(
            base,
            current,
            before,
            &policy,
            &overrides,
            options.no_orphans,
            |key| baseline.same_project_peers(&result, key),
        );
        let mut matched = HashSet::new();
        let mut ownership = graph::SourceOwnership::new(current);
        let mut owners = Owners::new();
        let live = graph::reachable_snapshots_from(
            current,
            graph::section(current, "importers").into_iter().flatten(),
        );
        for (key, old_owner) in graph::section(base, "snapshots").into_iter().flatten() {
            let Some(new_owner) = current["snapshots"].get(key) else {
                continue;
            };
            let release = pin::package_key(key);
            if old_owner == new_owner
                || !live.contains(key.as_str())
                || fixed.contains(key.as_str())
                || patch::hash_in_key(key).is_some()
                || !policy.unchanged(release)
                || !base["packages"][release]["resolution"]["integrity"].is_string()
                || !graph::same_package(&base["packages"][release], &current["packages"][release])
                || !baseline.same_project_peers(&result, key)
            {
                continue;
            }
            let mut changes = Vec::new();
            let consistent =
                graph::matching_snapshot_edges(old_owner, new_owner, |field, alias, old, new| {
                    let a = target(base, alias, old);
                    let b = target(current, alias, new);
                    if old == new {
                        return a == b;
                    }
                    let Some((a, b)) = a.zip(b) else { return false };
                    if a == b
                        || current["snapshots"].get(a).is_some()
                        || base["snapshots"].get(b).is_some()
                        || peers.contains(alias)
                        || overrides.contains(alias)
                        || pin::package_parts(a)
                            .is_none_or(|(n, v)| n != alias || !after.valid_version(v))
                        || pin::package_parts(b)
                            .is_none_or(|(n, v)| n != alias || !after.valid_version(v))
                        || blocked.contains(a)
                        || fixed.contains(b)
                        || [(baseline, a), (&result, b)].into_iter().any(|(l, k)| {
                            let doc = l.project().expect("project graph");
                            graph::direct_peer_names(
                                doc,
                                &doc["packages"][pin::package_key(k)],
                                &doc["snapshots"][k],
                            )
                            .next()
                            .is_some()
                                || graph::transitive(&doc["snapshots"][k]).next().is_some()
                                || l.project_peer_selection(k).is_some_and(|w| !w.is_empty())
                        })
                        || !graph::matching_snapshot_edges(
                            &base["snapshots"][a],
                            &current["snapshots"][b],
                            |_, child, left, right| {
                                target(base, child, left).is_some_and(|k| {
                                    target(current, child, right) == Some(k)
                                        && resolve::immutable_subtree(
                                            baseline,
                                            &result,
                                            k,
                                            &mut matched,
                                        )
                                })
                            },
                        )
                        || !resolve::accepts_platform((current, b), (base, a), |ranges| {
                            projects.admits(&mut ownership, key, ranges)
                        })
                    {
                        return false;
                    }
                    let group = if field == "dependencies" {
                        "dependencies"
                    } else {
                        "optionalDependencies"
                    };
                    changes.push(Edge {
                        group,
                        alias,
                        pin: old,
                        installed: b,
                        prior: a,
                    });
                    true
                });
            if consistent && !changes.is_empty() {
                owners.insert(key, changes);
            }
        }
        let counts = reader_counts(&result);
        retain_complete(&mut owners, &counts);
        if owners.is_empty() {
            break;
        }

        // Verify the entire newly reachable release and every changed parent. Unchanged
        // descendants already have the exact native artifact, record, and peer bindings.
        let mut invalid = HashSet::new();
        for (&owner, edges) in &owners {
            for key in std::iter::once(owner).chain(edges.iter().map(|e| e.prior)) {
                let ok = match publication.entry(key.to_owned()) {
                    std::collections::hash_map::Entry::Occupied(v) => *v.get(),
                    std::collections::hash_map::Entry::Vacant(v) => {
                        *v.insert(resolve::published::admits_source_record(
                            registry, base, installed, key, after, &rules,
                        )?)
                    }
                };
                if !ok {
                    invalid.insert(owner);
                    break;
                }
            }
        }
        owners.retain(|key, _| !invalid.contains(*key));
        retain_complete(&mut owners, &counts);
        if owners.is_empty() {
            return Ok(result);
        }
        let mut edits = Restorations::default();
        let mut expected = BTreeSet::new();
        for (owner, edges) in owners {
            for e in edges {
                expected.insert(e.prior);
                edits.missing.insert(e.prior.to_owned());
                edits.edges.push((
                    "snapshots",
                    owner.to_owned(),
                    e.group,
                    e.alias.to_owned(),
                    e.pin,
                ));
            }
        }
        let mut doc = current.clone();
        edits.apply(base, &mut doc);
        if options.no_orphans {
            graph::prune_orphans(&mut doc, DocumentKind::Project, Some(after))?;
        } else {
            graph::prune_scoped(&mut doc, DocumentKind::Project, current, Some(after))?;
        }
        let next = baseline.installed_project(doc, native);
        let mut restored = HashSet::new();
        let mut retained = HashSet::new();
        progress = expected
            .into_iter()
            .all(|key| resolve::immutable_subtree(baseline, &next, key, &mut restored))
            && protected
                .iter()
                .all(|key| resolve::immutable_subtree(native, &next, key, &mut retained))
            && resolve::required_peers::recovery::keeps_native_peers(
                [native, &next],
                after,
                projects,
            );
        result = if progress { next } else { result };
    }
    Ok(result)
}

fn target<'a>(doc: &'a Value, alias: &str, raw: &str) -> Option<&'a str> {
    schema::resolve_snapshot_record(
        alias,
        pin::SnapshotLocator::from_raw(raw)?,
        graph::section(doc, "snapshots"),
        &mut String::new(),
    )
    .map(|(k, _)| k.into_str())
}

fn reader_counts(lock: &Lockfile) -> HashMap<String, usize> {
    let doc = lock.project().expect("validated project");
    let mut counts = HashMap::new();
    let mut record = |name: &str, raw: &str| {
        if let Some(k) = target(doc, name, raw) {
            *counts.entry(k.to_owned()).or_default() += 1;
        }
    };
    for section in ["importers", "snapshots"] {
        for (k, body) in graph::section(doc, section).into_iter().flatten() {
            graph::for_each_reference(
                body,
                DocumentKind::Project,
                section,
                k,
                section == "importers",
                &mut Vec::new(),
                |_, name, raw, _| record(name, raw),
            );
            if section == "snapshots"
                && let Some(roles) = lock.project_peer_selection(k)
            {
                for (name, role) in roles {
                    if let graph::PeerBinding::Below(raw) = role {
                        record(name, raw);
                    }
                }
            }
        }
    }
    counts
}

fn retain_complete(owners: &mut Owners<'_>, all: &HashMap<String, usize>) {
    loop {
        let mut by_native = HashMap::<&str, HashSet<&str>>::new();
        let mut by_prior = HashMap::<&str, HashSet<&str>>::new();
        let mut readers = HashMap::<&str, usize>::new();
        for e in owners.values().flatten() {
            by_native.entry(e.installed).or_default().insert(e.prior);
            by_prior.entry(e.prior).or_default().insert(e.installed);
            *readers.entry(e.installed).or_default() += 1;
        }
        let count = owners.len();
        owners.retain(|_, edges| {
            edges.iter().all(|e| {
                by_native[e.installed].len() == 1
                    && by_prior[e.prior].len() == 1
                    && readers.get(e.installed) == all.get(e.installed)
            })
        });
        if owners.len() == count {
            return;
        }
    }
}
