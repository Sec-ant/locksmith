use serde_json::{Map, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::{
    Conflict, ConflictKind, DocumentKind, Lockfile, LockfileError, Value, model::catalog,
    model::graph, model::patch, model::pin,
};

/// Assemble a graph from independently selected importer edges. The large
/// input graphs stay borrowed until their selected records are copied once.
pub(super) fn from_edges(
    (base, donor): (Lockfile, &Lockfile),
    original: &Value,
    importers: Value,
    [retained, adopted]: [&Value; 2],
    options: crate::ConvergeOptions<'_>,
    affected: [&BTreeSet<String>; 2],
    rebound: super::root_providers::ReboundGraph,
) -> Result<Lockfile, LockfileError> {
    let baseline = base.project().expect("converge checked project document");
    let current = donor.project().expect("converge checked project document");
    let [mut baseline_peers, candidate_peers] = rebound.peer_roots;
    let [retained_packages, adopted_packages] = rebound.packages;
    let mut selected = graph::closure_from_edges(current, adopted, &candidate_peers)?;
    selected.packages.extend(adopted_packages);
    let (mut edits, restored) =
        retain_children(baseline, current, &selected.snapshots, options, affected)?;
    baseline_peers.extend(restored);
    let mut protected = graph::closure_from_edges(baseline, retained, &baseline_peers)?;
    protected.packages.extend(retained_packages);
    let snapshots = [baseline, current].map(|doc| graph::section(doc, "snapshots"));
    let mut conflicts = Vec::new();
    for key in selected.snapshots.intersection(&protected.snapshots) {
        let previous = &baseline["snapshots"][key];
        // Optionality describes the paths to this instance. Compare the
        // dependency records first and derive the flag from the final graph.
        let installed = &current["snapshots"][key];
        if previous.get("optional") != installed.get("optional") {
            let record = edits
                .entry(key.clone())
                .or_insert_with(|| installed.clone());
            copy_optional(record, previous);
        }
        let chosen = edits.get(key).unwrap_or(installed);
        if same_record((previous, 0), (chosen, 1), snapshots) {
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
    for key in selected.packages.intersection(&protected.packages) {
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
        for (source, mut body) in records {
            let (chosen, side) = if protected.snapshots.contains(&key) {
                (&baseline["snapshots"][&key], 0)
            } else if selected.snapshots.contains(&key) {
                (edits.get(&key).unwrap_or(&current["snapshots"][&key]), 1)
            } else if let Some((side, prior)) = generated.get(&key) {
                (prior, *side)
            } else {
                generated.insert(key.clone(), (source, body));
                continue;
            };
            copy_optional(&mut body, chosen);
            if !same_record((chosen, side), (&body, source), snapshots) {
                conflicts.push(shared_conflict("snapshots", &key, chosen, &body));
            }
        }
    }
    let mut result = base.into_converged(donor);
    // Projection already owns this graph. Only a borrowed input needs a copy.
    let output = result
        .document_mut(DocumentKind::Project)
        .expect("project checked");
    output["importers"] = importers;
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

// Keep dependency groups, names and all metadata exact. pnpm can spell an
// edge relative to its name or as a complete snapshot ID.
fn same_record(
    (left, left_side): (&Value, usize),
    (right, right_side): (&Value, usize),
    snapshots: [Option<&Map<String, Value>>; 2],
) -> bool {
    let target = |side: usize, name: &str, reference: &str| {
        let key = graph::snapshot_key(name, reference, snapshots[side]);
        if snapshots[side].is_some_and(|map| map.contains_key(&key)) {
            key
        } else {
            // A rebound provider or restored child may come from the other input.
            graph::snapshot_key(name, reference, snapshots[1 - side])
        }
    };
    let same_reference = |name: &str, a: &str, b: &str| {
        if a.starts_with("link:") || b.starts_with("link:") {
            return a == b;
        }
        if a == b
            && (left_side == right_side
                || !snapshots.iter().flatten().any(|map| map.contains_key(a)))
        {
            return true;
        }
        target(left_side, name, a) == target(right_side, name, b)
    };
    let (Some(left), Some(right)) = (left.as_object(), right.as_object()) else {
        return false;
    };
    left.len() == right.len()
        && left.iter().all(|(field, value)| {
            let Some(other) = right.get(field) else {
                return false;
            };
            if !matches!(field.as_str(), "dependencies" | "optionalDependencies") {
                return value == other;
            }
            let (Some(a), Some(b)) = (value.as_object(), other.as_object()) else {
                return false;
            };
            a.len() == b.len()
                && a.iter().all(|(name, reference)| {
                    reference
                        .as_str()
                        .zip(b.get(name).and_then(Value::as_str))
                        .is_some_and(|(a, b)| same_reference(name, a, b))
                })
        })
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
        let Some((parent_name, version)) = parent.rsplit_once('@') else {
            continue;
        };
        let pkg = &candidate["packages"][parent];
        let witnessed = !old.is_null() && graph::same_package(pkg, &base["packages"][parent]);
        if !pkg["resolution"]["integrity"].is_string()
            || (!witnessed && patch::hash_in_key(key).is_some())
        {
            continue;
        }
        let parent_manifest = json!({"name":parent_name,"version":version});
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
                    if options
                        .registry
                        .is_some_and(|data| data.unavailable_manifests.contains(parent))
                    {
                        continue;
                    }
                    let Some(choices) = index.get(actual) else {
                        continue;
                    };
                    let Some(decl) = crate::resolve::published::declaration(
                        options.registry,
                        config,
                        pkg,
                        parent,
                        group,
                        name,
                        "original declaration is needed to retain an existing transitive pin",
                    )?
                    else {
                        continue;
                    };
                    let Some(range) = overrides.apply(&parent_manifest, ".", name, &decl)? else {
                        continue;
                    };
                    let valid = |k: &str| {
                        reusable(k)
                            && catalog::accepts_pin(
                                name,
                                &range,
                                pin::reference(name, k).as_str(),
                                base,
                                options.configuration,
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
