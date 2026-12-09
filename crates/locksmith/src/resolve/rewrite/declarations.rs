//! Reconstruct declarations changed by overrides or package extensions.
use super::{DependencyChanges, SnapshotProviders, peer_names};
use crate::{
    LockfileError, Value,
    model::{catalog, error::missing, graph, manifest::OverrideTarget, pin},
    peer,
    resolve::{GraphSources, PeerRequirements, published},
};
use serde_json::json;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

/// A source with no applicable override retains the authored declaration;
/// otherwise a replacement is evaluable offline only if the final applicable
/// rules are nonempty and unconditional. This is shared by peer retirement
/// and declaration replacement, so both transitions make the same decision.
fn can_apply_without_original(
    before: &[&OverrideTarget<'_>],
    after: &[&OverrideTarget<'_>],
) -> bool {
    match before {
        [] => true,
        _ => OverrideTarget::all_unconditional(after),
    }
}

fn retires_unbound_peer(effective: Option<&str>, bound: bool, known: bool) -> bool {
    matches!((effective, bound, known), (None, false, true))
}

pub(super) fn repair_peer_declarations(
    key: &str,
    side: usize,
    package: &Value,
    body: &Value,
    sources: &GraphSources<'_>,
) -> Result<(Value, BTreeSet<String>), LockfileError> {
    let mut result = package.clone();
    let mut changed = BTreeSet::new();
    if sources.inputs[side].unchanged_rules {
        return Ok((result, changed));
    }
    let Some((parent_name, parent_version)) = key.rsplit_once('@') else {
        return Ok((result, changed));
    };
    let parent = json!({"name":parent_name,"version":parent_version});
    for (name, declaration) in graph::section(package, "peerDependencies")
        .into_iter()
        .flatten()
    {
        let before = sources.inputs[side]
            .rules
            .relevant(name, parent_name, parent_version);
        let after = sources
            .final_rules
            .relevant(name, parent_name, parent_version);
        if sources.inputs[side].rules.same_applicable_rules(
            &sources.final_rules,
            name,
            parent_name,
            parent_version,
        ) {
            continue;
        }
        let declaration = declaration.as_str().expect("peer declaration");
        let known_declaration = can_apply_without_original(&before, &after);
        // A removed peer that was never installed has no edge or binding to
        // replace. Keep the instance and retire the manifest declaration.
        let effective = sources.final_rules.apply(&parent, ".", name, declaration)?;
        if retires_unbound_peer(
            effective.as_deref(),
            graph::dependency(body, name).is_some(),
            known_declaration,
        ) {
            for field in ["peerDependencies", "peerDependenciesMeta"] {
                graph::remove_from_section(&mut result, field, name);
            }
            changed.insert(name.clone());
            continue;
        }
        let witnessed = sources.order.iter().find_map(|source| {
            let candidate = sources.inputs[*source].document.get("packages")?.get(key)?;
            (sources.inputs[*source].compatibility.accepts(key)
                && candidate.get("resolution") == package.get("resolution")
                && sources.inputs[*source].rules.same_applicable_rules(
                    &sources.final_rules,
                    name,
                    parent_name,
                    parent_version,
                ))
            .then(|| candidate.get("peerDependencies")?.get(name)?.as_str())
            .flatten()
        });
        let expected = if let Some(witnessed) = witnessed {
            Cow::Borrowed(witnessed)
        } else if known_declaration {
            effective.ok_or_else(|| {
                missing(
                    &["packages", key, "peerDependencies", name],
                    "removing a peer override requires the original dependency declarations",
                )
            })?
        } else {
            let original = published::original(
                sources,
                package,
                key,
                "peerDependencies",
                name,
                "original peer declaration is required to evaluate changed overrides",
            )?
            .ok_or_else(|| {
                missing(
                    &["packages", key, "peerDependencies", name],
                    "published release has no matching peer declaration",
                )
            })?;
            Cow::Owned(
                sources
                    .final_rules
                    .apply(&parent, ".", name, &original)?
                    .ok_or_else(|| {
                        missing(
                            &["packages", key, "peerDependencies", name],
                            "final override removes the peer declaration",
                        )
                    })?
                    .into_owned(),
            )
        };
        if expected != declaration {
            if expected.parse::<node_semver::Range>().is_err() {
                return Err(missing(
                    &["packages", key, "peerDependencies", name],
                    "non-range peer overrides require ordinary dependency metadata",
                ));
            }
            result["peerDependencies"][name] = Value::String(expected.into_owned());
            changed.insert(name.clone());
        }
    }
    Ok((result, changed))
}

/// Removing an ordinary optional edge can expose its suppressed peer
/// declaration. Restore the metadata from a compatible final witness or the
/// publication; a concrete provider must still come from the enclosing scope.
pub(super) fn restore_exposed_peers(
    key: &str,
    side: usize,
    package: &mut Value,
    body: &Value,
    changes: &mut DependencyChanges,
    sources: &GraphSources<'_>,
) -> Result<(), LockfileError> {
    if changes.removed.is_empty() {
        return Ok(());
    }
    let package_key = pin::package_key(key);
    let (parent, version) = package_key.rsplit_once('@').expect("package identity");
    let source = &sources.inputs[side];
    for name in sources.final_rules.unrecorded_runner_overrides(
        &source.rules,
        parent,
        version,
        &Value::Null,
    ) {
        if !changes.removed.contains(name)
            || body["optionalDependencies"].get(name).is_none()
            || package["peerDependencies"].get(name).is_some()
            || source.document["packages"][package_key]["peerDependencies"]
                .get(name)
                .is_some()
        {
            continue;
        }
        let witnessed = sources.order.iter().find_map(|&i| {
            let candidate = &sources.inputs[i];
            let metadata = candidate.document["packages"].get(package_key)?;
            (candidate.compatibility.unchanged(key)
                && metadata.get("resolution") == package.get("resolution")
                && candidate.rules.same_applicable_rules(
                    &sources.final_rules,
                    name,
                    parent,
                    version,
                ))
            .then(|| {
                metadata["peerDependencies"][name].as_str().map(|range| {
                    (
                        range.to_owned(),
                        metadata["peerDependenciesMeta"][name]["optional"] == true,
                    )
                })
            })
        });
        let peer = if let Some(witnessed) = witnessed {
            witnessed
        } else {
            published::exposed_peer(sources, package, key, name)?
        };
        if let Some((range, optional)) = peer {
            expose_peer(package, changes, name, range, optional);
        }
    }
    Ok(())
}

pub(super) fn expose_peer(
    package: &mut Value,
    changes: &mut DependencyChanges,
    name: &str,
    range: String,
    optional: bool,
) {
    package["peerDependencies"][name] = range.into();
    if optional {
        package["peerDependenciesMeta"][name] = json!({"optional":true});
    }
    changes.changed.insert(name.to_owned());
    changes.unresolved.insert(name.to_owned());
    changes.changed_peers.insert(name.to_owned());
}

/// Identify requirements that lost their original consumer. Rebuilding checks
/// the final graph for other consumers before removing an inherited binding.
pub(super) fn retirement_candidates(
    package: &Value,
    changes: &DependencyChanges,
    original: &Value,
    selected: &Value,
    source: &Value,
) -> BTreeSet<String> {
    let own = &package["peerDependencies"];
    let mut retired: BTreeSet<_> = changes
        .changed_peers
        .iter()
        .filter(|name| own.get(*name).is_none())
        .cloned()
        .collect();
    if original.get("transitivePeerDependencies").is_none() {
        return retired;
    }
    for name in changes.changed.iter().chain(&changes.removed) {
        let Some((_, previous)) = graph::dependency(original, name) else {
            continue;
        };
        if own.get(name).is_some()
            || previous.starts_with("link:")
            || graph::dependency(selected, name).is_some_and(|(_, pin)| pin == previous)
        {
            continue;
        }
        let child = graph::snapshot_key(name, previous, graph::section(source, "snapshots"));
        let inherited = peer_names(source, &child);
        retired.extend(
            graph::transitive(original)
                .filter(|peer| inherited.contains(*peer))
                .map(str::to_owned),
        );
    }
    retired
}

/// An absent optional edge is witnessed only by the same artifact in a
/// compatible installation under equivalent rules. An unrelated empty
/// snapshot is not evidence that the current dependency fails to resolve.
fn witnesses_optional_absence(
    package: &Value,
    candidate: Option<&Value>,
    snapshot: Option<&Value>,
    name: &str,
    compatible: bool,
    equivalent_rules: bool,
) -> bool {
    match (compatible, equivalent_rules, candidate, snapshot) {
        (true, true, Some(candidate), Some(body)) => {
            candidate.get("resolution") == package.get("resolution")
                && (graph::dependency(body, name).is_none()
                    // The effective optional declaration would suppress this
                    // peer, so a native final peer also witnesses its absence.
                    || candidate["peerDependencies"].get(name).is_some())
        }
        _ => false,
    }
}

#[derive(Default)]
pub(super) struct ExtendedDependencies {
    pub(super) changed: BTreeSet<String>,
    pub(super) required: PeerRequirements,
    pub(super) suppressed_peers: BTreeSet<String>,
    pub(super) removed_peers: BTreeSet<String>,
    pub(super) exposed_peers: BTreeMap<String, (String, bool)>,
}

pub(super) fn extend_dependencies(
    key: &str,
    side: usize,
    result: &mut Value,
    previous: &mut SnapshotProviders<'_>,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
) -> Result<ExtendedDependencies, LockfileError> {
    let mut changed = BTreeSet::new();
    let mut requirements = PeerRequirements::new();
    let mut suppressed_peers = BTreeSet::new();
    let mut removed_peers = BTreeSet::new();
    let mut exposed_peers = BTreeMap::new();
    let additions = sources.inputs[side].compatibility.additions(key);
    let package_key = pin::package_key(key);
    let (parent_name, parent_version) = package_key.rsplit_once('@').expect("package identity");
    let source = &sources.inputs[side];
    let package = &source.document["packages"][package_key];
    let omitted: Vec<_> = sources
        .final_rules
        .unrecorded_runner_overrides(&source.rules, parent_name, parent_version, &Value::Null)
        .into_iter()
        .filter(|name| {
            graph::dependency(result, name).is_none()
                || package["peerDependencies"].get(*name).is_some()
        })
        .collect();
    if additions.is_empty() && omitted.is_empty() {
        return Ok(ExtendedDependencies::default());
    }
    let parent = json!({"name":parent_name,"version":parent_version});
    let ignores_optional = sources.final_rules.optional_exclusion()?;
    let mut restored = Vec::new();
    for name in omitted {
        if ignores_optional(name) {
            continue;
        }
        let witnessed_absence = sources.order.iter().find_map(|&side| {
            let other = &sources.inputs[side];
            let candidate = other.document["packages"].get(package_key);
            witnesses_optional_absence(
                package,
                candidate,
                other.document["snapshots"].get(key),
                name,
                other.compatibility.unchanged(key),
                other.rules.same_applicable_rules(
                    &sources.final_rules,
                    name,
                    parent_name,
                    parent_version,
                ),
            )
            .then_some(candidate)
            .flatten()
        });
        if let Some(candidate) = witnessed_absence {
            if let Some(range) = candidate["peerDependencies"][name].as_str() {
                if package["peerDependencies"].get(name).is_none() {
                    exposed_peers.insert(
                        name.to_owned(),
                        (
                            range.to_owned(),
                            candidate["peerDependenciesMeta"][name]["optional"] == true,
                        ),
                    );
                }
            } else if package["peerDependencies"].get(name).is_some() {
                suppressed_peers.insert(name.to_owned());
                if graph::dependency(result, name).is_some() {
                    for group in ["dependencies", "optionalDependencies"] {
                        graph::remove_from_section(result, group, name);
                    }
                    removed_peers.insert(name.to_owned());
                }
            }
            continue;
        }
        let Some((original, bundled)) = published::original_optional_declaration(
            sources,
            package,
            key,
            name,
            "original optional dependency declaration is required after changing the override range grammar",
        )?
        else {
            continue;
        };
        let before = source.rules.apply(&parent, ".", name, &original)?;
        let after = sources.final_rules.apply(&parent, ".", name, &original)?;
        if before == after {
            continue;
        }
        if after.is_none() {
            if package["peerDependencies"].get(name).is_none()
                && let Some(peer) = published::exposed_peer(sources, package, key, name)?
            {
                exposed_peers.insert(name.to_owned(), peer);
            }
        } else {
            restored.push((name, original, bundled));
        }
    }
    let previous = previous.resolve(peers);
    for (group, name, specifier, restored_optional, bundled) in additions
        .iter()
        .map(
            |&crate::model::config::ExtensionAddition {
                 group,
                 name,
                 specifier,
             }| (group, name, specifier, false, false),
        )
        .chain(restored.iter().map(|(name, original, bundled)| {
            (
                "optionalDependencies",
                *name,
                original.as_str(),
                true,
                *bundled,
            )
        }))
    {
        if group == "optionalDependencies" && ignores_optional(name) {
            continue;
        }
        let Some(desired) = sources.final_rules.apply(&parent, ".", name, specifier)? else {
            continue;
        };
        // pnpm's effective ordinary optional declaration takes precedence
        // over a same-name peer declaration, even when no provider resolves.
        // The published release, not a pin coincidence, establishes that role.
        let declared_peer = package["peerDependencies"].get(name).is_some();
        if restored_optional && declared_peer {
            suppressed_peers.insert(name.to_owned());
        }
        if restored_optional
            && (bundled
                || super::unresolvable_optional_release(group, &desired, sources.configuration))
        {
            // A bundled or unresolvable optional takes precedence in package
            // metadata without introducing an ordinary snapshot edge. Retire
            // any old external peer edge and its identity as well.
            if declared_peer && graph::dependency(result, name).is_some() {
                for group in ["dependencies", "optionalDependencies"] {
                    graph::remove_from_section(result, group, name);
                }
                removed_peers.insert(name.to_owned());
            }
            continue;
        }
        if (!restored_optional && declared_peer)
            || (!restored_optional
                && sources.inputs[side]
                    .rules
                    .relevant(name, parent_name, parent_version)
                    .iter()
                    .any(|rule| rule.value.as_str() == Some("-")))
        {
            return Err(missing(
                &["snapshots", key, name],
                "adding an extension to a peer or previously removed dependency requires its original declaration",
            ));
        }
        if !(restored_optional && declared_peer)
            && (result.get(group).and_then(|m| m.get(name)).is_some()
                || (group == "dependencies"
                    && result
                        .get("optionalDependencies")
                        .and_then(|m| m.get(name))
                        .is_some()))
        {
            continue;
        }
        let (actual_name, _) = sources.configuration.registry_request(name, &desired);
        let mut selected = None;
        for existing_patch in [true, false] {
            for (candidate_side, candidate) in
                sources.candidates().get(actual_name).into_iter().flatten()
            {
                let candidate_ref = pin::reference(name, candidate);
                if !catalog::accepts_pin_from(
                    name,
                    &desired,
                    &candidate_ref,
                    metadata,
                    sources.inputs[*candidate_side].document,
                    Some(sources.configuration),
                ) || sources.authorized_patch(candidate, metadata) != existing_patch
                {
                    continue;
                }
                let Ok(hash) = sources.desired_patch(candidate, metadata) else {
                    continue;
                };
                let Some(bindings) = peers.source_context(*candidate_side, candidate, previous)
                else {
                    continue;
                };
                let Some(resolved) = peers
                    .recontextualize_source(*candidate_side, candidate, &bindings, previous)
                    .and_then(|key| peers.repatch(*candidate_side, &key, hash))
                else {
                    continue;
                };
                let required = bindings
                    .into_keys()
                    .filter(|name| name != "patch_hash")
                    .collect::<BTreeSet<_>>();
                selected = Some((pin::reference(name, &resolved), required));
                break;
            }
            if selected.is_some() {
                break;
            }
        }
        let (reference, required) = selected.ok_or_else(|| {
            if restored_optional {
                return published::need_version(
                    &["snapshots", key, name],
                    actual_name,
                    &desired,
                    sources.configuration,
                    sources.registry,
                    format!("no locked resolution satisfies optional dependency {desired}"),
                );
            }
            missing(
                &["snapshots", key, name],
                format!("no locked resolution satisfies extension {desired}"),
            )
        })?;
        if group == "optionalDependencies" {
            graph::remove_from_section(result, "dependencies", name);
        }
        if result.get(group).is_none() {
            result[group] = json!({});
        }
        result[group][name] = json!(reference);
        previous.insert(name.into(), reference);
        changed.insert(name.into());
        if !required.is_empty() {
            requirements.insert(name.into(), required);
        }
    }
    Ok(ExtendedDependencies {
        changed,
        required: requirements,
        suppressed_peers,
        removed_peers,
        exposed_peers,
    })
}

#[cfg(test)]
mod transition_contracts {
    use super::*;
    use crate::{WorkspaceConfig, model::manifest::Overrides};

    #[test]
    fn peer_reconstruction_respects_witness_and_bound_removal() {
        use crate::{
            OverrideTieBreak, model::config::ResolutionCompatibility, resolve::GraphSource,
        };
        let key = "consumer@1.0.0";
        let package =
            json!({"resolution":{"integrity":"original"},"peerDependencies":{"leaf":"^1"}});
        let config = WorkspaceConfig::default();
        // A source peer was overridden; the target needs its original range
        // to decide whether a new ranged rule applies. A target declaration
        // witnesses that the original range lies outside the ranged rule.
        // Unconditional deletion instead uses the known rule and accounts
        // for whether the source still has a bound dependency.
        for (old_rules, new_rules, witnessed, expected) in [
            (
                json!({"leaf":"^1"}),
                json!({"leaf@^1":"2.0.0"}),
                Some("^3"),
                Some("^3"),
            ),
            (
                json!({}),
                json!({"leaf":"2.0.0"}),
                Some("2.0.0"),
                Some("2.0.0"),
            ),
            (json!({}), json!({"leaf":"2.0.0"}), None, Some("2.0.0")),
            (json!({}), json!({"leaf":"-"}), None, None),
        ] {
            for bound in [false, true] {
                let before = json!({"overrides":old_rules,"packages":{key:package}});
                let body = if bound {
                    json!({"dependencies":{"leaf":"1.0.0"}})
                } else {
                    json!({})
                };
                let target = json!({
                    "overrides":new_rules,
                    "packages":{key:{
                        "resolution":{"integrity":"original"},
                        "peerDependencies":witnessed.map_or_else(|| json!({}), |range| json!({"leaf":range})),
                    }}
                });
                let documents = [&before, &target, &before, &before];
                let sources = GraphSources {
                    repair: false,
                    prefer_baseline: false,
                    registry: None,
                    inputs: std::array::from_fn(|side| GraphSource {
                        document: documents[side],
                        previous_importers: &Value::Null,
                        rules: Overrides::new(documents[side], &config),
                        compatibility: ResolutionCompatibility::new(
                            &config,
                            &config,
                            documents[side],
                        ),
                        same_overrides: side == 1,
                        matches_configuration: true,
                        unchanged_rules: side == 1,
                        tie_break: OverrideTieBreak::Last,
                    }),
                    final_rules: Overrides::new(&target, &config),
                    unqualified_rules: Overrides::new(&target, &config),
                    configuration: &config,
                    override_tie_break: OverrideTieBreak::Last,
                    order: [0, 1, 2, 3],
                    candidates: Default::default(),
                };
                let result = repair_peer_declarations(key, 0, &package, &body, &sources);
                match (expected, bound) {
                    (None, true) => assert!(result.unwrap_err().to_string().contains(
                        "removing a peer override requires the original dependency declarations"
                    )),
                    (expected, _) => {
                        let (repaired, changed) = result.unwrap();
                        assert_eq!(repaired["peerDependencies"]["leaf"].as_str(), expected);
                        assert!(changed.contains("leaf"));
                    }
                }
            }
        }
    }

    #[test]
    fn optional_absence_is_an_artifact_scope_and_rule_specific_witness() {
        let package = json!({"resolution":{"integrity":"original"}});
        let other = json!({"resolution":{"integrity":"other"}});
        let empty = json!({});
        let ordinary = json!({"dependencies":{"leaf":"1.0.0"}});
        let optional = json!({"optionalDependencies":{"leaf":"1.0.0"}});
        let optional_peer = json!({"resolution":{"integrity":"original"},"peerDependencies":{"leaf":"^1"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
        assert!(witnesses_optional_absence(
            &package,
            Some(&optional_peer),
            Some(&optional),
            "leaf",
            true,
            true
        ));
        for (candidate, same) in [(Some(&package), true), (Some(&other), false), (None, false)] {
            for (snapshot, omitted) in [
                (Some(&empty), true),
                (Some(&ordinary), false),
                (Some(&optional), false),
                (None, false),
            ] {
                for compatible in [false, true] {
                    for equivalent in [false, true] {
                        assert_eq!(
                            witnesses_optional_absence(
                                &package, candidate, snapshot, "leaf", compatible, equivalent
                            ),
                            same && omitted && compatible && equivalent
                        );
                    }
                }
            }
        }
    }

    fn stage_sources<'a>(
        docs: [&'a Value; 4],
        configurations: [&'a WorkspaceConfig; 4],
        final_doc: &'a Value,
        final_config: &'a WorkspaceConfig,
        registry: Option<&'a crate::RegistryMetadata>,
    ) -> GraphSources<'a> {
        use crate::{
            OverrideTieBreak, model::config::ResolutionCompatibility, resolve::GraphSource,
        };
        let final_rules = Overrides::new(final_doc, final_config);
        GraphSources {
            repair: false,
            prefer_baseline: false,
            registry,
            inputs: std::array::from_fn(|side| {
                let rules = Overrides::new(docs[side], configurations[side]);
                let same_overrides = rules.same_rules(&final_rules);
                GraphSource {
                    document: docs[side],
                    previous_importers: &Value::Null,
                    rules,
                    compatibility: ResolutionCompatibility::new(
                        configurations[side],
                        final_config,
                        docs[side],
                    ),
                    same_overrides,
                    matches_configuration: configurations[side] == final_config,
                    unchanged_rules: same_overrides,
                    tie_break: OverrideTieBreak::Last,
                }
            }),
            final_rules,
            unqualified_rules: Overrides::new(&Value::Null, final_config),
            configuration: final_config,
            override_tie_break: OverrideTieBreak::Last,
            order: [0, 1, 2, 3],
            candidates: Default::default(),
        }
    }

    #[test]
    fn native_optional_role_witness_reconciles_metadata_and_concrete_edges() {
        let rules = json!({"consumer>leaf@> =1.0.0":"-"});
        let config = |version: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &version.parse().unwrap(),
            )
            .unwrap()
        };
        let old = config("9.15.9");
        let modern = config("12.21.0");
        let key = "consumer@1.0.0";
        let package = json!({"resolution":{"integrity":"same"}});
        let peer_package = json!({"resolution":{"integrity":"same"},
            "peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
        // A compatible native final package witnesses the exposed declaration
        // even when assembly retained this snapshot from another source. Both
        // a previously omitted and a previously materialized optional use it.
        let legacy = json!({"overrides":rules,"packages":{key:peer_package},"snapshots":{key:{}}});
        for initial in [json!({}), json!({"optionalDependencies":{"leaf":"1.2.0"}})] {
            let source = json!({"overrides":rules,"packages":{key:package},
                "snapshots":{key:initial}});
            let docs = [&source, &legacy, &source, &source];
            let sources =
                stage_sources(docs, [&modern, &old, &modern, &modern], &legacy, &old, None);
            if initial.get("optionalDependencies").is_some() {
                let mut repaired = package.clone();
                let mut changes = DependencyChanges {
                    removed: BTreeSet::from(["leaf".into()]),
                    ..Default::default()
                };
                restore_exposed_peers(key, 0, &mut repaired, &initial, &mut changes, &sources)
                    .unwrap();
                assert_eq!(repaired, peer_package);
                assert_eq!(changes.unresolved, BTreeSet::from(["leaf".into()]));
                assert_eq!(changes.changed, BTreeSet::from(["leaf".into()]));
            } else {
                let mut previous = SnapshotProviders {
                    source: None,
                    providers: Default::default(),
                };
                let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
                let mut body = initial.clone();
                let extended = extend_dependencies(
                    key,
                    0,
                    &mut body,
                    &mut previous,
                    &legacy,
                    &sources,
                    &mut peers,
                )
                .unwrap();
                assert_eq!(
                    extended.exposed_peers,
                    BTreeMap::from([("leaf".into(), ("^0.5".into(), true))])
                );
                assert!(extended.suppressed_peers.is_empty());
                assert_eq!(body, initial);
            }
        }

        // If the peer was already exposed, the final witness proves that
        // changing the runner's rule grammar requires no declaration edit.
        let docs = [&legacy; 4];
        let sources = stage_sources(docs, [&old, &modern, &old, &old], &legacy, &modern, None);
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let mut body = json!({});
        let extended = extend_dependencies(
            key,
            0,
            &mut body,
            &mut previous,
            &legacy,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert!(extended.exposed_peers.is_empty());
        assert!(extended.suppressed_peers.is_empty());
        assert!(extended.changed.is_empty());
        assert_eq!(body, json!({}));

        // The consumer's suffix remains meaningful through an independently
        // inherited peer used by its child. The final witness proves that the
        // same-name direct peer edge was retired, not that all bindings vanish.
        let bound = "consumer@1.0.0(leaf@0.5.0)";
        let source_body = json!({"optionalDependencies":{"leaf":"0.5.0"},
            "dependencies":{"child":"1.0.0(leaf@0.5.0)"}});
        let expected = json!({"dependencies":{"child":"1.0.0(leaf@0.5.0)"}});
        let source = json!({"overrides":rules,"packages":{key:peer_package},
            "snapshots":{bound:source_body}});
        let witness =
            json!({"overrides":rules,"packages":{key:package},"snapshots":{bound:expected}});
        let docs = [&source, &witness, &source, &source];
        let sources = stage_sources(docs, [&old, &modern, &old, &old], &witness, &modern, None);
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let mut body = source_body.clone();
        let extended = extend_dependencies(
            bound,
            0,
            &mut body,
            &mut previous,
            &witness,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert_eq!(extended.suppressed_peers, BTreeSet::from(["leaf".into()]));
        assert_eq!(extended.removed_peers, BTreeSet::from(["leaf".into()]));
        assert_eq!(body, expected);
    }

    #[test]
    fn absent_optional_without_a_peer_stays_absent_when_selector_grammar_changes() {
        use crate::{RegistryMetadata, RegistryRequest};
        let rules = json!({"consumer>leaf@> =1.0.0":"-"});
        let config = |version: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &version.parse().unwrap(),
            )
            .unwrap()
        };
        let old = config("9.15.9");
        let modern = config("12.21.0");
        let key = "consumer@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let source = json!({"overrides":rules,"packages":{key:{"resolution":{"integrity":integrity}}},
            "snapshots":{key:{}}});
        for selector in ["0.5.0", "1.0.900719925474100"] {
            let mut registry = RegistryMetadata::default();
            registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},
                json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":selector},
                    "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}), "https://example.org/",false).unwrap();
            let docs = [&source; 4];
            let sources = stage_sources(docs, [&modern; 4], &source, &old, Some(&registry));
            let mut previous = SnapshotProviders {
                source: None,
                providers: Default::default(),
            };
            let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
            let mut body = json!({});
            let extended = extend_dependencies(
                key,
                0,
                &mut body,
                &mut previous,
                &source,
                &sources,
                &mut peers,
            )
            .unwrap();
            assert!(extended.exposed_peers.is_empty());
            assert!(extended.changed.is_empty());
            assert!(extended.suppressed_peers.is_empty());
            assert_eq!(body, json!({}));
        }
    }

    #[test]
    fn an_extension_dependency_does_not_duplicate_an_existing_optional_edge() {
        let key = "consumer@1.0.0";
        let before = WorkspaceConfig::default();
        let final_config = WorkspaceConfig::from_pnpm(
            &json!({"packageExtensions":{"consumer@1":{"dependencies":{"leaf":"1.0.0"}}}}),
        )
        .unwrap();
        let body = json!({"optionalDependencies":{"leaf":"1.2.0"}});
        let source = json!({"packages":{key:{"resolution":{"integrity":"same"}}},
            "snapshots":{key:body}});
        let docs = [&source; 4];
        let sources = stage_sources(docs, [&before; 4], &source, &final_config, None);
        assert_eq!(sources.inputs[0].compatibility.additions(key).len(), 1);
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let mut actual = body.clone();
        let extended = extend_dependencies(
            key,
            0,
            &mut actual,
            &mut previous,
            &source,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert_eq!(actual, body);
        assert!(extended.changed.is_empty());
    }

    #[test]
    fn retirement_requires_removal_absence_and_a_known_declaration() {
        for effective in [None, Some("1.0.0"), Some("^2")] {
            for bound in [false, true] {
                for known in [false, true] {
                    assert_eq!(
                        retires_unbound_peer(effective, bound, known),
                        effective.is_none() && !bound && known
                    );
                }
            }
        }
    }

    #[test]
    fn peer_declaration_evidence_is_required_only_for_unknown_originals() {
        // A complete cross-product of source/target rule shapes. The expected
        // decision is based on provenance of the recorded declaration and
        // whether final selection depends on the unknown authored range.
        let contexts = [
            (json!({}), true, false),
            (json!({"leaf":"-"}), false, true),
            (json!({"leaf@^1":"-"}), false, false),
            (json!({"leaf":"2.0.0","leaf@^1":"-"}), false, false),
            (
                json!({"consumer>leaf":"2.0.0","consumer@^1>leaf":"-"}),
                false,
                true,
            ),
            (json!({"other>leaf":"-"}), true, false),
        ];
        let config = WorkspaceConfig::default();
        for (left, authored, _) in &contexts {
            let old_doc = json!({"overrides":left});
            let old = Overrides::new(&old_doc, &config);
            let before = old.relevant("leaf", "consumer", "1.2.0");
            for (right, _, fixed) in &contexts {
                let new_doc = json!({"overrides":right});
                let new = Overrides::new(&new_doc, &config);
                let after = new.relevant("leaf", "consumer", "1.2.0");
                assert_eq!(OverrideTarget::all_unconditional(&after), *fixed, "{right}");
                assert_eq!(
                    can_apply_without_original(&before, &after),
                    *authored || *fixed,
                    "{left} -> {right}"
                );
            }
        }
    }
}
