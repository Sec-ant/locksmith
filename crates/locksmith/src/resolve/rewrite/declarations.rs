//! Reconstruct declarations changed by overrides or package extensions.
use super::{DependencyChanges, SnapshotProviders, peer_names};
use crate::{
    LockfileError, Value,
    model::{catalog, error::missing, graph, manifest::OverrideTarget, pin},
    peer,
    resolve::{GraphSources, PeerRequirements, published},
};
use serde_json::json;
use std::{borrow::Cow, collections::BTreeSet};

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
                && graph::dependency(body, name).is_none()
        }
        _ => false,
    }
}

pub(super) fn extend_dependencies(
    key: &str,
    side: usize,
    result: &mut Value,
    previous: &mut SnapshotProviders<'_>,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
) -> Result<(BTreeSet<String>, PeerRequirements), LockfileError> {
    let mut changed = BTreeSet::new();
    let mut requirements = PeerRequirements::new();
    let additions = sources.inputs[side].compatibility.additions(key);
    let package_key = pin::package_key(key);
    let (parent_name, parent_version) = package_key.rsplit_once('@').expect("package identity");
    let source = &sources.inputs[side];
    let omitted = sources.final_rules.unrecorded_runner_overrides(
        &source.rules,
        parent_name,
        parent_version,
        result,
    );
    if additions.is_empty() && omitted.is_empty() {
        return Ok((changed, requirements));
    }
    let parent = json!({"name":parent_name,"version":parent_version});
    let package = &source.document["packages"][package_key];
    let ignores_optional = sources.final_rules.optional_exclusion()?;
    let mut restored = Vec::new();
    for name in omitted {
        if ignores_optional(name) {
            continue;
        }
        let witnessed_absence = sources.order.iter().any(|&side| {
            let other = &sources.inputs[side];
            witnesses_optional_absence(
                package,
                other.document["packages"].get(package_key),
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
        });
        if witnessed_absence {
            continue;
        }
        if let Some(original) = published::original(
            sources,
            package,
            key,
            "optionalDependencies",
            name,
            "original optional dependency declaration is required after changing the override range grammar",
        )? && source.rules.apply(&parent, ".", name, &original)?
            != sources.final_rules.apply(&parent, ".", name, &original)?
        {
            restored.push((name, original));
        }
    }
    let previous = previous.resolve(peers);
    for (group, name, specifier, restored_optional) in additions
        .iter()
        .map(
            |&crate::model::config::ExtensionAddition {
                 group,
                 name,
                 specifier,
             }| (group, name, specifier, false),
        )
        .chain(
            restored
                .iter()
                .map(|(name, original)| ("optionalDependencies", *name, original.as_str(), true)),
        )
    {
        if group == "optionalDependencies" && ignores_optional(name) {
            continue;
        }
        let Some(desired) = sources.final_rules.apply(&parent, ".", name, specifier)? else {
            continue;
        };
        if restored_optional
            && super::unresolvable_optional_release(group, &desired, sources.configuration)
        {
            continue;
        }
        if package
            .get("peerDependencies")
            .and_then(|m| m.get(name))
            .is_some()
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
        if result.get(group).and_then(|m| m.get(name)).is_some()
            || (group == "dependencies"
                && result
                    .get("optionalDependencies")
                    .and_then(|m| m.get(name))
                    .is_some())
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
    Ok((changed, requirements))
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
