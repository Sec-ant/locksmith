mod file_peers;
mod generated;
mod shared_children;

use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{
    Conflict, ConflictKind, DocumentKind, Lockfile, LockfileError, Value, model::graph, model::pin,
};

/// Assemble a graph from independently selected importer edges. The large
/// input graphs stay borrowed until their selected records are copied once.
#[allow(clippy::too_many_arguments)]
pub(super) fn from_edges(
    (base, donor): (Lockfile, &Lockfile),
    [original_lock, recorded_candidate]: [&Lockfile; 2],
    (importer_edits, removed_importers): (serde_json::Map<String, Value>, HashSet<String>),
    [retained, adopted]: [&Value; 2],
    unchanged: &HashSet<String>,
    options: crate::ConvergeOptions<'_>,
    inputs: super::ChangeSet<'_>,
    affected: [&BTreeSet<String>; 2],
    optional: Option<&crate::resolve::ordinary::optional_scope::OptionalParents>,
    rebound: super::root_providers::ReboundGraph,
    (native_evidence, reselect): (Option<&mut Option<super::NativeEvidence>>, &mut bool),
) -> Result<Lockfile, LockfileError> {
    let projects = &inputs.workspace_projects();
    let baseline = base.project().expect("converge checked project document");
    let original = original_lock.project().expect("original project document");
    let current = donor.project().expect("converge checked project document");
    let recorded = recorded_candidate.project().expect("installed project");
    let [mut baseline_peers, candidate_peers] = rebound.peer_roots;
    let [retained_packages, adopted_packages] = rebound.packages;
    let mut selected = graph::closure_from_edges(current, adopted, None, &candidate_peers)?;
    let default_config = crate::WorkspaceConfig::default();
    let crate::resolve::ordinary::ChildEdits {
        snapshots: mut edits,
        peer_rejections,
    } = crate::resolve::ordinary::retain_children(
        [&base, donor],
        (
            &selected.snapshots,
            crate::resolve::ordinary::AdoptedRoots {
                edges: candidate_peers.is_empty().then_some(adopted),
                final_importers: &importer_edits,
                optional,
            },
        ),
        options.configuration.unwrap_or(&default_config),
        options.registry,
        options.patches,
        affected,
        projects,
    )?;
    if !edits.is_empty() {
        let restored = follow_retained_children(
            [baseline, current],
            adopted,
            &candidate_peers,
            &mut edits,
            &mut selected,
        );
        baseline_peers.extend(restored);
    }
    selected.packages.extend(adopted_packages);
    let (protected_snapshots, protected_packages) = graph::closure_refs_from_edges(
        baseline,
        retained,
        graph::section(baseline, "importers").map(|m| (m, unchanged)),
        &baseline_peers,
    )?;
    let snapshots = [baseline, current].map(|doc| graph::section(doc, "snapshots"));
    let mut conflicts = Vec::new();
    let mut ordinary_conflicts = 0;
    let mut retained_bodies = Vec::new();
    let mut peer_choices = Vec::new();
    let mut retained_choices = Vec::new();
    let mut corrected_keys = BTreeMap::new();
    let mut corrected_conflicts = Vec::new();
    let mut root_cycles = Vec::new();
    let mut unbound_choices = Vec::new();
    let importer_pins = std::cell::OnceCell::new();
    let retained_pins = std::cell::OnceCell::new();
    let retained_root = |key: &str| {
        retained_pins
            .get_or_init(|| {
                let mut roots = graph::Traversal::from_importers(
                    baseline,
                    retained.as_object().expect("retained importer edges"),
                    true,
                );
                std::iter::from_fn(|| roots.pop().map(|(k, _)| k)).collect::<HashSet<_>>()
            })
            .contains(key)
    };
    let config = options.configuration.unwrap_or(&default_config);
    let checks =
        |from, to| crate::resolve::required_peers::PeerChecks::new(from, to, config, projects);
    let mut prefer_base = checks(current, baseline);
    let mut prefer_installed = checks(baseline, current);
    let mut alternatives = shared_children::Alternatives::default();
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
            if previous != installed {
                retained_bodies.push(key.clone());
            }
            continue;
        }
        let release = pin::package_key(key);
        // Both paths selected the same immutable parent instance. Its earlier
        // child releases remain candidates when the manifest edits cannot
        // reach a provider in either subgraph.
        if previous != chosen
            && !affected.iter().any(|keys| keys.contains(key))
            && baseline["packages"][release]["resolution"]["integrity"].is_string()
            && baseline["packages"][release] == current["packages"][release]
            && crate::peer::same_releases(previous, chosen)
        {
            // Equal child releases can load different peers. Keep an installed
            // assignment that fixes a mismatch and still fits the retained paths.
            if !prefer_base.preserves_children(key, chosen, previous) {
                if prefer_installed.preserves_children(key, previous, chosen) {
                    continue;
                }
                alternatives.record(key, previous, chosen, [original_lock, donor]);
            }
            edits.insert(key.clone(), previous.clone());
            continue;
        }
        if let Some(assignment) = crate::resolve::ordinary::shared::installed_assignment(
            [&base, donor],
            key,
            chosen,
            |provider| {
                candidate_peers.contains(provider)
                    || importer_pins
                        .get_or_init(|| {
                            let mut roots =
                                graph::Traversal::from_importers(current, &importer_edits, true);
                            std::iter::from_fn(|| roots.pop().map(|(k, _)| k))
                                .collect::<HashSet<_>>()
                        })
                        .contains(provider)
            },
            |name, child| {
                crate::resolve::ordinary::shared::direct_witness(
                    [baseline, current],
                    key,
                    (name, child),
                    &importer_edits,
                    &removed_importers,
                    [
                        options
                            .baseline_configuration
                            .unwrap_or(options.configuration.unwrap_or(&default_config)),
                        options.configuration.unwrap_or(&default_config),
                    ],
                )
            },
            options.configuration.unwrap_or(&default_config),
            affected,
        ) {
            // A retained source's importer may already have rebound to the
            // installed provider. Check the actual assembled roots after pruning.
            if !assignment.corrected.is_empty() {
                corrected_keys.extend(
                    assignment
                        .corrected
                        .into_iter()
                        .map(|(old, new)| (old.to_owned(), new.to_owned())),
                );
                corrected_conflicts.push(shared_conflict("snapshots", key, previous, chosen));
            }
            let retired = assignment.retired;
            if !retired.is_empty() {
                peer_choices.push((
                    retired
                        .into_values()
                        .map(|(old, _)| old.to_owned())
                        .collect::<Vec<_>>(),
                    assignment.node_ranges,
                    shared_conflict("snapshots", key, previous, chosen),
                ));
            }
            continue;
        }
        if let Some(final_config) = options.configuration
            && let Some(scope) = crate::resolve::ordinary::shared::unbound_assignment(
                [&base, donor],
                key,
                previous,
                chosen,
                [
                    options.baseline_configuration.unwrap_or(final_config),
                    final_config,
                ],
            )
        {
            unbound_choices.push((scope, shared_conflict("snapshots", key, previous, chosen)));
            continue;
        }
        let conflict = shared_conflict("snapshots", key, previous, chosen);
        if let Some(config) = options.configuration
            && let Some(cycle) = crate::resolve::ordinary::shared::RootCycle::recorded(
                [original_lock, donor],
                key,
                previous,
                chosen,
                [options.baseline_configuration.unwrap_or(config), config],
                projects,
            )
        {
            root_cycles.push((cycle, conflict));
        } else if chosen == installed
            && options
                .baseline_configuration
                .is_none_or(|old| old == config)
            && retained_root(key)
            && let Some(assignment) = crate::resolve::ordinary::shared::installed_assignment(
                [donor, &base],
                key,
                previous,
                retained_root,
                |_, _| false,
                config,
                [affected[1], affected[0]],
            )
            && !assignment.retired.is_empty()
        {
            // The same coupled assignment can belong to a retained importer.
            // Verify every final path to its concrete providers after pruning.
            retained_choices.push((
                assignment
                    .retired
                    .into_iter()
                    .map(|(alias, (displaced, selected))| {
                        (alias.to_owned(), displaced.to_owned(), selected.to_owned())
                    })
                    .collect::<Vec<_>>(),
                assignment.node_ranges,
                conflict,
            ));
            edits.insert(key.clone(), previous.clone());
        } else {
            ordinary_conflicts += 1;
            conflicts.push(conflict);
        }
    }
    // These collisions come directly from independently retained and adopted
    // paths. Configuration, generated records and unrelated later conflicts
    // cannot authorize recovering a group from the checked installation.
    let proved = (!conflicts.is_empty() && native_evidence.is_some())
        .then_some(options.configuration)
        .flatten()
        .and_then(|config| {
            if super::installed_scope([&base, donor], &conflicts, options, false) {
                return Some(super::NativeEvidence::InstalledScope);
            }
            let importer_paths = std::cell::OnceCell::new();
            let adopted_path = |key: &str| {
                candidate_peers.is_empty()
                    || importer_paths
                        .get_or_init(|| {
                            adopted_snapshots(current, adopted, Vec::new(), &edits, |_, _| {})
                        })
                        .contains(key)
            };
            if crate::resolve::required_peers::recovery::loses_required_peer(
                [&base, donor],
                &conflicts,
                config,
                projects,
                adopted_path,
            ) {
                return Some(super::NativeEvidence::RequiredPeer);
            }
            // A projection can adopt an installed peer as an importer pin even
            // when the importer's dependency declaration was retained. Count
            // it only if the actual final root selected the native instance.
            let mut roots = std::borrow::Cow::Borrowed(adopted);
            let mut scratch = String::new();
            for (id, final_record) in &importer_edits {
                for group in crate::model::schema::DEPENDENCY_GROUPS {
                    for (alias, entry) in graph::section(final_record, group).into_iter().flatten()
                    {
                        if entry != &current["importers"][id][group][alias]
                            || entry == &baseline["importers"][id][group][alias]
                        {
                            continue;
                        }
                        let Some(locator) = entry["version"]
                            .as_str()
                            .and_then(pin::SnapshotLocator::from_raw)
                        else {
                            continue;
                        };
                        if crate::model::schema::resolve_snapshot_record(
                            alias,
                            locator,
                            snapshots[1],
                            &mut scratch,
                        )
                        .is_some_and(|(key, _)| candidate_peers.contains(key.as_str()))
                            && crate::resolve::supplied_peer_change(
                                [&base, donor],
                                id,
                                group,
                                alias,
                                [options.baseline_configuration.unwrap_or(config), config],
                            )
                        {
                            roots.to_mut()[id][group][alias] = entry.clone();
                        }
                    }
                }
            }
            // Only the two recorded snapshot bodies have been compared at this point.
            let collisions = conflicts.iter().map(|c| {
                (
                    c.path[1].as_str(),
                    c.ours.as_ref().expect("retained snapshot"),
                    c.theirs.as_ref().expect("selected snapshot"),
                )
            });
            crate::resolve::preserves_node_support(
                [&base, donor],
                collisions,
                [retained, roots.as_ref()],
                unchanged,
                projects,
                [options.baseline_configuration.unwrap_or(config), config],
                |key, group, alias, raw| {
                    edits
                        .get(key)
                        .is_none_or(|body| body[group].get(alias) == Some(raw))
                        && rebound.snapshots.get(key).is_none_or(|records| {
                            records
                                .iter()
                                .all(|(_, body)| body[group].get(alias) == Some(raw))
                        })
                },
            )
            .then_some(super::NativeEvidence::NodeSupport)
        });
    let witnessed_conflicts = proved.map(|kind| (conflicts.len(), kind));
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
    let mut rebound_conflicts = Vec::new();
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
            rebound_conflicts.push(shared_conflict("snapshots", &key, chosen, &body));
        }
    }
    let from_donor = generated
        .iter()
        .filter_map(|(key, (origin, _))| (*origin == 1).then_some(key));
    let deferred_base = (!*reselect && !peer_rejections.is_empty()).then(|| base.clone());
    let mut result = base.into_converged(donor, selected.snapshots.iter().chain(from_donor));
    let missing_selections = result.peer_selections(DocumentKind::Project).map(|table| {
        generated
            .keys()
            .filter(|key| key.contains('(') && !table.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>()
    });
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
    let mut restored_parents = BTreeSet::new();
    for (key, (side, body)) in generated {
        if side == 1
            && recorded["snapshots"].get(&key).is_none()
            && original["snapshots"]
                .get(&key)
                .is_some_and(|prior| !graph::same_snapshot(prior, &body))
        {
            restored_parents.insert(key.clone());
        }
        output["snapshots"][key] = body;
    }
    alternatives.apply(&mut result, [original_lock, donor], config, projects);
    if ordinary_conflicts == conflicts.len()
        && rebound_conflicts.is_empty()
        && witnessed_conflicts.is_none()
        && options
            .baseline_configuration
            .is_none_or(|before| before == config)
    {
        if let Some(component) = crate::resolve::ordinary::shared::installed_component(
            [original_lock, recorded_candidate],
            &result,
            &conflicts,
            &retained_bodies,
            affected,
            config,
        )? {
            result = component;
            conflicts.clear();
        } else if ordinary_conflicts != 0 {
            if crate::resolve::ordinary::shared::adopt_shared_roots(
                [original_lock, donor, &result],
                adopted,
                &conflicts,
                config,
                projects,
            ) {
                conflicts.clear();
            } else if let Some(previous) = crate::resolve::ordinary::retained_owner::restore(
                [original_lock, donor],
                &result,
                &conflicts,
                retained,
                config,
                projects,
            ) {
                result = previous;
                conflicts.clear();
            }
        }
    }
    if !rebound_conflicts.is_empty()
        && options
            .baseline_configuration
            .is_none_or(|before| before == config)
    {
        generated::retain_unwitnessed(&mut rebound_conflicts, [original_lock, donor], &result);
    }
    conflicts.extend(rebound_conflicts);
    let output = result
        .document_mut(DocumentKind::Project)
        .expect("assembled project");
    if !corrected_keys.is_empty()
        && !crate::resolve::ordinary::shared::keep_recorded_keys(
            output,
            current,
            &corrected_keys,
            &corrected_conflicts,
        )
    {
        conflicts.extend(corrected_conflicts);
    }
    restore_missing_children(output, current, original);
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
    let mut node_checks = Vec::new();
    for (retired, ranges, conflict) in peer_choices {
        if retired
            .iter()
            .any(|key| output["snapshots"].get(key).is_some())
        {
            conflicts.push(conflict);
        } else if !ranges.is_empty() {
            node_checks.push((ranges, conflict));
        }
    }
    for (cycle, conflict) in root_cycles {
        if !cycle.matches(&result, donor) {
            conflicts.push(conflict);
        }
    }
    for (displaced, ranges, conflict) in retained_choices {
        if !crate::resolve::ordinary::shared::retained_scope(
            [original_lock, &result],
            &conflict.path[1],
            &displaced,
        ) {
            conflicts.push(conflict);
        } else if !ranges.is_empty() {
            node_checks.push((ranges, conflict));
        }
    }
    if !unbound_choices.is_empty()
        && (!conflicts.is_empty()
            || !crate::resolve::ordinary::unbound::apply(&mut result, donor, &unbound_choices)
            || !crate::resolve::ordinary::shared::apply_installed_versions(
                &mut result,
                donor,
                original,
                &unbound_choices,
                options.configuration.unwrap_or(&default_config),
            )?)
    {
        conflicts.extend(unbound_choices.into_iter().map(|(_, conflict)| conflict));
    }
    // Independently retained edges can give the assembled parent additional
    // owners. Check their declared Node support on the final graph.
    if !node_checks.is_empty() {
        let mut owners = graph::SourceOwnership::with_selections(
            result.project().expect("assembled project"),
            result.peer_selections(DocumentKind::Project),
        );
        for (ranges, conflict) in node_checks {
            let required = ranges.iter().map(String::as_str).collect();
            if !projects.admits(&mut owners, &conflict.path[1], &required) {
                conflicts.push(conflict);
            }
        }
    }
    if !conflicts.is_empty() {
        if let Some(evidence) = native_evidence {
            *evidence = witnessed_conflicts
                .filter(|(n, _)| *n == conflicts.len())
                .map(|(_, kind)| kind)
                .or_else(|| {
                    let config = options.configuration?;
                    file_peers::shared_by_adopter(
                        [original_lock, donor],
                        &result,
                        adopted,
                        &conflicts,
                        config.resolution.workspace_root_peers,
                    )
                    .then_some(super::NativeEvidence::LocalProvider)
                });
        }
        return Err(LockfileError::Conflicts(conflicts));
    }
    if let Some(keys) = missing_selections
        && !keys.is_empty()
    {
        result.record_projected_peers(&keys)?;
    }
    generated::fold_ordinary_children(
        &restored_parents,
        original_lock,
        &mut result,
        config,
        options,
        projects,
        inputs.hook,
    )?;
    crate::resolve::ordinary::direct_readers::preserve(
        [original_lock, donor],
        &mut result,
        options.reader_sources(config),
    )?;
    if let Some(base) = deferred_base {
        *reselect = crate::resolve::ordinary::restored_required_peer(
            &peer_rejections,
            &base,
            &result,
            config,
            projects,
        );
    }
    Ok(result)
}

/// A replaced edge is now owned by the baseline. Its former descendants
/// still come from the donor when a second adopted path also reaches them.
fn follow_retained_children(
    [base, donor]: [&Value; 2],
    adopted: &Value,
    peer_roots: &BTreeSet<String>,
    edits: &mut BTreeMap<String, Value>,
    selected: &mut graph::DependencyClosure,
) -> BTreeSet<String> {
    let mut restored = BTreeSet::new();
    let reachable = adopted_snapshots(
        donor,
        adopted,
        peer_roots.iter().map(String::as_str).collect(),
        edits,
        |name, reference| {
            restored.insert(graph::snapshot_key(
                name,
                reference,
                graph::section(base, "snapshots"),
            ));
        },
    );
    let packages: HashSet<_> = reachable.iter().map(|key| pin::package_key(key)).collect();
    selected
        .snapshots
        .retain(|key| reachable.contains(key.as_str()));
    selected
        .packages
        .retain(|key| packages.contains(key.as_str()));
    edits.retain(|key, _| reachable.contains(key.as_str()));
    restored
}

fn adopted_snapshots<'a>(
    donor: &'a Value,
    adopted: &Value,
    mut pending: Vec<&'a str>,
    edits: &BTreeMap<String, Value>,
    mut restored: impl FnMut(&str, &str),
) -> HashSet<&'a str> {
    let mut roots = graph::Traversal::from_importers(
        donor,
        adopted.as_object().expect("selected importer edges"),
        true,
    );
    while let Some((key, _)) = roots.pop() {
        pending.push(key);
    }
    let snapshots = graph::section(donor, "snapshots");
    let mut reachable = HashSet::new();
    let mut scratch = String::new();
    while let Some(key) = pending.pop() {
        if !reachable.insert(key) {
            continue;
        }
        let body = &donor["snapshots"][key];
        for (group, name, value) in graph::dep_edges(body) {
            if let Some(record) = edits.get(key)
                && &record[group][name] != value
            {
                let reference = record[group][name].as_str().expect("retained reference");
                restored(name, reference);
            } else if let Some(reference) = value.as_str().and_then(pin::SnapshotLocator::from_raw)
                && let Some((next, _)) = crate::model::schema::resolve_snapshot_record(
                    name,
                    reference,
                    snapshots,
                    &mut scratch,
                )
            {
                pending.push(next.into_str());
            }
        }
    }
    reachable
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

/// Restore an ordinary snapshot referenced by a selected parent when the
/// installed candidate has that exact child but the baseline did not. The
/// record is only copied if the candidate package is immutable and the
/// snapshot does not introduce peer instances outside the selected graph.
fn restore_missing_children(output: &mut Value, current: &Value, baseline: &Value) {
    let mut pending = Vec::new();
    {
        let keys: Vec<String> = graph::section(output, "snapshots")
            .into_iter()
            .flatten()
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            for (_group, name, value) in graph::dep_edges(&output["snapshots"][&key]) {
                if let Some(raw) = value.as_str() {
                    let target =
                        graph::snapshot_key(name, raw, graph::section(output, "snapshots"));
                    if output["snapshots"].get(&target).is_none()
                        && current["snapshots"].get(&target).is_some()
                    {
                        pending.push(target);
                    }
                }
            }
        }
        for importer in graph::section(output, "importers")
            .into_iter()
            .flatten()
            .map(|(_, v)| v)
        {
            for group in crate::model::schema::DEPENDENCY_GROUPS {
                for (name, entry) in graph::section(importer, group).into_iter().flatten() {
                    if let Some(raw) = entry["version"].as_str() {
                        let target =
                            graph::snapshot_key(name, raw, graph::section(output, "snapshots"));
                        if output["snapshots"].get(&target).is_none()
                            && current["snapshots"].get(&target).is_some()
                        {
                            pending.push(target);
                        }
                    }
                }
            }
        }
    }
    while let Some(key) = pending.pop() {
        if output["snapshots"].get(&key).is_some() || baseline["snapshots"].get(&key).is_some() {
            continue;
        }
        let Some(body) = current["snapshots"].get(&key) else {
            continue;
        };
        if key.contains('(') {
            continue;
        }
        let release = pin::package_key(&key);
        let Some(package) = current["packages"].get(release) else {
            continue;
        };
        if !package["resolution"]["integrity"].is_string()
            || package.get("peerDependencies").is_some()
        {
            continue;
        }
        if let Some(existing) = output["packages"].get(release) {
            if !graph::same_package(existing, package) {
                continue;
            }
        } else if let Some(prior) = baseline["packages"].get(release)
            && !graph::same_package(prior, package)
        {
            continue;
        }
        output["snapshots"][&key] = body.clone();
        if output["packages"].get(release).is_none() {
            output["packages"][release] = package.clone();
        }
        for (_group, name, value) in graph::dep_edges(body) {
            if let Some(raw) = value.as_str() {
                let target = graph::snapshot_key(name, raw, graph::section(output, "snapshots"));
                if output["snapshots"].get(&target).is_none()
                    && current["snapshots"].get(&target).is_some()
                {
                    pending.push(target);
                }
            }
        }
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

pub(super) fn ordinary(doc: &Value, key: &str) -> bool {
    !key.contains('(')
        && doc["snapshots"].get(key).is_some()
        && doc["packages"][key]["resolution"]["integrity"].is_string()
        && doc["packages"][key].get("peerDependencies").is_none()
        && doc["snapshots"][key]
            .get("transitivePeerDependencies")
            .is_none()
}
