//! Reconstruct declarations changed by overrides or package extensions.
use super::{DependencyChanges, SnapshotProviders, peer_names};
use crate::{
    LockfileError, Value,
    model::{catalog, error::missing, graph, manifest, pin},
    peer,
    resolve::{GraphSources, PeerRequirements, published},
};
use serde_json::json;
use std::{borrow::Cow, collections::BTreeSet};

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
        if before == after
            && (after.len() <= 1 || sources.inputs[side].tie_break == sources.override_tie_break)
        {
            continue;
        }
        let declaration = declaration.as_str().expect("peer declaration");
        // A removed peer that was never installed has no edge or binding to
        // replace. Keep the instance and retire the manifest declaration.
        if sources
            .final_rules
            .apply(&parent, ".", name, declaration)?
            .is_none()
            && graph::dependency(body, name).is_none()
            && (before.is_empty()
                || after
                    .iter()
                    .all(|(rule, _)| manifest::override_selector(rule).2.is_none()))
        {
            for field in ["peerDependencies", "peerDependenciesMeta"] {
                if let Some(entries) = result.get_mut(field).and_then(Value::as_object_mut) {
                    entries.remove(name);
                    if entries.is_empty() {
                        result.as_object_mut().unwrap().remove(field);
                    }
                }
            }
            changed.insert(name.clone());
            continue;
        }
        let witnessed = sources.order.iter().find_map(|source| {
            let candidate = sources.inputs[*source].document.get("packages")?.get(key)?;
            (sources.inputs[*source].compatibility.accepts(key)
                && candidate.get("resolution") == package.get("resolution")
                && sources.inputs[*source]
                    .rules
                    .relevant(name, parent_name, parent_version)
                    == after
                && (after.len() <= 1
                    || sources.inputs[*source].tie_break == sources.override_tie_break))
                .then(|| candidate.get("peerDependencies")?.get(name)?.as_str())
                .flatten()
        });
        let expected = if let Some(witnessed) = witnessed {
            Cow::Borrowed(witnessed)
        } else if before.is_empty()
            || (!after.is_empty()
                && after
                    .iter()
                    .all(|(rule, _)| manifest::override_selector(rule).2.is_none()))
        {
            sources
                .final_rules
                .apply(&parent, ".", name, declaration)?
                .ok_or_else(|| {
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
    if additions.is_empty() {
        return Ok((changed, requirements));
    }
    let previous = previous.resolve(peers);
    let package_key = pin::package_key(key);
    let (parent_name, parent_version) = package_key.rsplit_once('@').expect("package identity");
    let parent = json!({"name":parent_name,"version":parent_version});
    let package = &sources.inputs[side].document["packages"][package_key];
    let ignores_optional = sources.final_rules.optional_exclusion()?;
    for addition in additions {
        let crate::model::config::ExtensionAddition {
            group,
            name,
            specifier,
        } = *addition;
        if group == "optionalDependencies" && ignores_optional(name) {
            continue;
        }
        let Some(desired) = sources.final_rules.apply(&parent, ".", name, specifier)? else {
            continue;
        };
        if package
            .get("peerDependencies")
            .and_then(|m| m.get(name))
            .is_some()
            || sources.inputs[side]
                .rules
                .relevant(name, parent_name, parent_version)
                .iter()
                .any(|(_, replacement)| replacement.as_str() == Some("-"))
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
            missing(
                &["snapshots", key, name],
                format!("no locked resolution satisfies extension {desired}"),
            )
        })?;
        if group == "optionalDependencies"
            && let Some(dependencies) = result
                .get_mut("dependencies")
                .and_then(Value::as_object_mut)
        {
            dependencies.remove(name);
            if dependencies.is_empty() {
                result
                    .as_object_mut()
                    .expect("snapshot")
                    .remove("dependencies");
            }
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
