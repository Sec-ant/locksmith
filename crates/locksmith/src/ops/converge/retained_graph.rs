use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::{
    Conflict, ConflictKind, DocumentKind, Lockfile, LockfileError, Value, model::catalog,
    model::graph, model::patch, model::pin,
};

/// Assemble a graph from independently selected importer edges. The large
/// input graphs stay borrowed until their selected records are copied once.
#[allow(clippy::too_many_arguments)]
pub(super) fn from_edges(
    (base, donor): (Lockfile, &Lockfile),
    original: &Value,
    (importer_edits, removed_importers): (serde_json::Map<String, Value>, HashSet<String>),
    [retained, adopted]: [&Value; 2],
    unchanged: &HashSet<String>,
    options: crate::ConvergeOptions<'_>,
    affected: [&BTreeSet<String>; 2],
    rebound: super::root_providers::ReboundGraph,
) -> Result<Lockfile, LockfileError> {
    let baseline = base.project().expect("converge checked project document");
    let current = donor.project().expect("converge checked project document");
    let [mut baseline_peers, candidate_peers] = rebound.peer_roots;
    let [retained_packages, adopted_packages] = rebound.packages;
    let mut selected = graph::closure_from_edges(current, adopted, None, &candidate_peers)?;
    selected.packages.extend(adopted_packages);
    let (mut edits, restored) =
        retain_children(baseline, current, &selected.snapshots, options, affected)?;
    baseline_peers.extend(restored);
    let (protected_snapshots, protected_packages) = graph::closure_refs_from_edges(
        baseline,
        retained,
        graph::section(baseline, "importers").map(|m| (m, unchanged)),
        &baseline_peers,
    )?;
    let snapshots = [baseline, current].map(|doc| graph::section(doc, "snapshots"));
    let mut conflicts = Vec::new();
    for key in selected
        .snapshots
        .iter()
        .filter(|key| protected_snapshots.contains(key.as_str()))
    {
        let previous = &baseline["snapshots"][key];
        // Optionality describes the paths to this instance. Compare the
        // dependency records first and derive the flag from the final graph.
        let installed = &current["snapshots"][key];
        if !base.same_project_peers(donor, key) {
            conflicts.push(shared_conflict("snapshots", key, previous, installed));
            continue;
        }
        if previous.get("optional") != installed.get("optional") {
            let record = edits
                .entry(key.clone())
                .or_insert_with(|| installed.clone());
            copy_optional(record, previous);
        }
        let chosen = edits.get(key).unwrap_or(installed);
        if super::snapshot_equivalence::same_record((previous, 0), (chosen, 1), snapshots) {
            continue;
        }
        let release = pin::package_key(key);
        // Both paths selected the same immutable parent instance. Its earlier
        // child peer bindings remain usable when all releases are the same and
        // the manifest edits cannot reach a provider in either subgraph.
        if previous != chosen
            && !affected.iter().any(|keys| keys.contains(key))
            && baseline["packages"][release]["resolution"]["integrity"].is_string()
            && baseline["packages"][release] == current["packages"][release]
            && crate::peer::same_releases(previous, chosen)
        {
            edits.insert(key.clone(), previous.clone());
            continue;
        }
        conflicts.push(shared_conflict("snapshots", key, previous, chosen));
    }
    for key in selected.packages.iter().filter(|key| {
        protected_packages.contains(key.as_str()) || retained_packages.contains(key.as_str())
    }) {
        if graph::same_package(&baseline["packages"][key], &current["packages"][key]) {
            continue;
        }
        conflicts.push(shared_conflict(
            "packages",
            key,
            &baseline["packages"][key],
            &current["packages"][key],
        ));
    }
    // Check collisions while both source indexes are available. A generated
    // edge can point into its original graph or at a newly selected provider.
    let mut generated = BTreeMap::new();
    for (key, records) in rebound.snapshots {
        for (source, body) in records {
            let (chosen, side) = if protected_snapshots.contains(key.as_str()) {
                (&baseline["snapshots"][&key], 0)
            } else if selected.snapshots.contains(&key) {
                (edits.get(&key).unwrap_or(&current["snapshots"][&key]), 1)
            } else if let Some((side, prior)) = generated.get(&key) {
                (prior, *side)
            } else {
                generated.insert(key.clone(), (source, body));
                continue;
            };
            if super::snapshot_equivalence::same_record((chosen, side), (&body, source), snapshots)
            {
                continue;
            }
            if protected_snapshots.contains(key.as_str())
                && let Some(bindings) = super::snapshot_equivalence::installed_peer_edges(
                    [baseline, current],
                    &key,
                    (&body, source),
                )
            {
                // Several consumers may rebind different peers of this key.
                // Each changed edge has one installed target, regardless of visit order.
                let record = edits
                    .entry(key.clone())
                    .or_insert_with(|| baseline["snapshots"][&key].clone());
                for (group, name, reference) in bindings {
                    record[group][name] = reference.into();
                }
                continue;
            }
            conflicts.push(shared_conflict("snapshots", &key, chosen, &body));
        }
    }
    let from_donor = generated
        .iter()
        .filter_map(|(key, (origin, _))| (*origin == 1).then_some(key));
    let mut result = base.into_converged(donor, selected.snapshots.iter().chain(from_donor));
    // Projection already owns this graph. Only a borrowed input needs a copy.
    let output = result
        .document_mut(DocumentKind::Project)
        .expect("project checked");
    let importers = output
        .as_object_mut()
        .expect("project document is a mapping")
        .entry("importers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("importers is a mapping");
    for id in removed_importers {
        importers.remove(&id);
    }
    for (id, value) in importer_edits {
        importers.insert(id, value);
    }
    for key in &selected.snapshots {
        replace_entry(output, current, "snapshots", key);
    }
    for key in &selected.packages {
        if !graph::same_package(&output["packages"][key], &current["packages"][key]) {
            replace_entry(output, current, "packages", key);
        }
    }
    for (key, body) in edits {
        output["snapshots"][key] = body;
    }
    for (key, (_, body)) in generated {
        output["snapshots"][key] = body;
    }
    graph::complete(
        output,
        DocumentKind::Project,
        (!options.no_orphans).then_some(original),
        options.configuration,
        &mut conflicts,
    )?;
    if options.no_orphans {
        graph::prune_orphans(output, DocumentKind::Project, options.configuration)?;
    }
    if !conflicts.is_empty() {
        return Err(LockfileError::Conflicts(conflicts));
    }
    Ok(result)
}

fn copy_optional(record: &mut Value, source: &Value) {
    if let Some(value) = source.get("optional") {
        record["optional"] = value.clone();
    } else {
        record.as_object_mut().expect("snapshot").remove("optional");
    }
}

fn shared_conflict(section: &str, key: &str, old: &Value, new: &Value) -> Conflict {
    Conflict {
        document: DocumentKind::Project,
        path: vec![section.into(), key.into()],
        kind: ConflictKind::SharedDependency,
        base: Some(old.clone()),
        ours: Some(old.clone()),
        theirs: Some(new.clone()),
    }
}

fn replace_entry(output: &mut Value, donor: &Value, section: &str, key: &str) {
    let new = donor.get(section).and_then(|map| map.get(key));
    let root = output
        .as_object_mut()
        .expect("parsed document is a mapping");
    if let Some(value) = new {
        root.entry(section)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("parsed section is a mapping")
            .insert(key.into(), value.clone());
    } else if let Some(map) = root.get_mut(section).and_then(Value::as_object_mut) {
        map.remove(key);
    }
}

// A malformed sibling group can hide a competing role. Keep the checked
// installed edge instead of using an incomplete declaration to replace it.
fn malformed_sibling_group(manifest: &Value, group: &str) -> bool {
    ["dependencies", "optionalDependencies", "peerDependencies"]
        .into_iter()
        .any(|field| field != group && manifest.get(field).is_some_and(|map| !map.is_object()))
}

/// Prefer a previously locked child on an adopted edge. A baseline instance of
/// the same parent witnesses the old edge. For a new parent release its original
/// declaration is needed before replacing pnpm's pin.
fn retain_children(
    base: &Value,
    candidate: &Value,
    selected: &BTreeSet<String>,
    options: crate::ConvergeOptions<'_>,
    affected: [&BTreeSet<String>; 2],
) -> Result<(BTreeMap<String, Value>, BTreeSet<String>), LockfileError> {
    let mut edits = BTreeMap::new();
    let mut restored = BTreeSet::new();
    let default_config = crate::WorkspaceConfig::default();
    let config = options.configuration.unwrap_or(&default_config);
    let overrides = crate::model::manifest::Overrides::new(base, config);
    let mut versions = None;
    let mut publications = crate::resolve::published::PublicationProjectionCache::default();
    let lookup = options.registry.is_some()
        && ((!config.resolution.has_pnpmfile() && base.get("pnpmfileChecksum").is_none())
            || options.registry.is_some_and(|data| data.hook_processed))
        && (base.get("packageExtensionsChecksum").is_none()
            || config.resolution.package_extensions.is_some());
    for key in selected {
        let parent = pin::package_key(key);
        let current = &candidate["snapshots"][key];
        let old = &base["snapshots"][key];
        if old == current || (!old.is_object() && !lookup) || affected[1].contains(key) {
            continue;
        }
        let Some((_, _)) = parent.rsplit_once('@') else {
            continue;
        };
        let pkg = &candidate["packages"][parent];
        let witnessed = !old.is_null() && graph::same_package(pkg, &base["packages"][parent]);
        if !pkg["resolution"]["integrity"].is_string()
            || (!witnessed && patch::hash_in_key(key).is_some())
        {
            continue;
        }
        for group in ["dependencies", "optionalDependencies"] {
            for (name, value) in graph::section(current, group).into_iter().flatten() {
                let Some(pin) = value.as_str() else { continue };
                if old[group].get(name) == Some(value)
                    || pkg["peerDependencies"].get(name).is_some()
                {
                    continue;
                }
                let child = graph::snapshot_key(name, pin, graph::section(candidate, "snapshots"));
                let Some((actual, v)) = pin::package_key(&child).rsplit_once('@') else {
                    continue;
                };
                if v.parse::<node_semver::Version>().is_err() || affected[1].contains(&child) {
                    continue;
                }
                let previous = old[group][name]
                    .as_str()
                    .map(|r| graph::snapshot_key(name, r, graph::section(base, "snapshots")));
                let reusable = |k: &str| {
                    ordinary(base, k)
                        && !affected[0].contains(k)
                        && k.rsplit_once('@').is_some_and(|(n, _)| n == actual)
                };
                let pick = if witnessed {
                    previous
                        .as_deref()
                        .filter(|&k| {
                            !affected[0].contains(k)
                                && same_child_context(base, k, candidate, &child, actual)
                        })
                        .map(str::to_owned)
                } else if lookup
                    && ordinary(candidate, &child)
                    && base["snapshots"].get(&child).is_none()
                {
                    let index = versions.get_or_insert_with(|| {
                        let mut map = HashMap::<_, Vec<_>>::new();
                        for k in graph::section(base, "snapshots")
                            .into_iter()
                            .flat_map(|m| m.keys())
                        {
                            if let Some((name, v)) = k.rsplit_once('@')
                                && !k.contains('(')
                                && let Ok(v) = v.parse::<node_semver::Version>()
                            {
                                map.entry(name).or_default().push((v, k.as_str()));
                            }
                        }
                        map
                    });
                    if options.registry.is_some_and(|data| {
                        data.manifest_unavailable(parent)
                            || data.releases.get(parent).is_some_and(|release| {
                                malformed_sibling_group(&release.manifest, group)
                            })
                    }) {
                        continue;
                    }
                    let Some(choices) = index.get(actual) else {
                        continue;
                    };
                    use crate::resolve::published::{ExposedDependency, KnownDependencyRole};
                    let KnownDependencyRole::Present(ExposedDependency::Ordinary {
                        group: recorded,
                        specifier: range,
                        ..
                    }) = publications
                        .dependency(
                            (options.registry, config, &overrides),
                            pkg,
                            key,
                            name,
                            "original declaration is needed to retain an existing transitive pin",
                        )?
                        .role
                    else {
                        continue;
                    };
                    if recorded != group {
                        continue;
                    }
                    let valid = |k: &str| {
                        reusable(k)
                            && catalog::accepts_pin(
                                name,
                                &range,
                                pin::reference(name, k).as_str(),
                                base,
                                config,
                            )
                    };
                    previous
                        .as_deref()
                        .filter(|k| valid(k))
                        .or_else(|| {
                            choices
                                .iter()
                                .filter(|(_, k)| valid(k))
                                .max_by(|(l, _), (r, _)| l.cmp(r))
                                .map(|(_, k)| *k)
                        })
                        .map(str::to_owned)
                } else {
                    None
                };
                if let Some(pick) = pick.filter(|k| k != &child) {
                    edits.entry(key.clone()).or_insert_with(|| current.clone())[group][name] =
                        Value::from(pin::reference(name, &pick));
                    restored.insert(pick);
                }
            }
        }
    }
    Ok((edits, restored))
}

fn same_child_context(base: &Value, old: &str, installed: &Value, new: &str, name: &str) -> bool {
    let previous = pin::package_key(old);
    let current = pin::package_key(new);
    let Some((old_name, version)) = previous.rsplit_once('@') else {
        return false;
    };
    old_name == name
        && version.parse::<node_semver::Version>().is_ok()
        && old[previous.len()..] == new[current.len()..]
        && base["packages"][previous]["resolution"]["integrity"].is_string()
        && installed["packages"][current]["resolution"]["integrity"].is_string()
}

pub(super) fn ordinary(doc: &Value, key: &str) -> bool {
    !key.contains('(')
        && doc["snapshots"].get(key).is_some()
        && doc["packages"][key]["resolution"]["integrity"].is_string()
        && doc["packages"][key].get("peerDependencies").is_none()
        && doc["snapshots"][key]
            .get("transitivePeerDependencies")
            .is_none()
}
