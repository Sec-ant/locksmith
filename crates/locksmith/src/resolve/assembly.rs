//! Follow reachable dependency edges and install each repaired snapshot with its source metadata.
use super::rewrite::repair_snapshot;
use super::{GraphSources, PeerChanges, RepairedSnapshot, peer_names, rebuild};
use crate::{
    LockfileError, Value, model::error::missing, model::graph, model::pin, model::schema, peer,
};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

// A newly rebound snapshot can converge to an already installed identity.
// If the exact, preferred record attests the same direct peer context, its
// ordinary child pins should win instead of inheriting the donor's graph.
// A flattened edge with different concrete providers, or a transitive scope,
// still needs the rebound witness rather than this direct shortcut.
fn same_direct_peer_context(
    preferred_package: &Value,
    donor_package: &Value,
    preferred: &Value,
    rebound: &Value,
) -> bool {
    preferred_package == donor_package
        && graph::transitive(preferred).next().is_none()
        && graph::transitive(rebound).next().is_none()
        && graph::section(preferred_package, "peerDependencies").is_some_and(|peers| {
            !peers.is_empty()
                && peers.keys().all(|name| {
                    ["dependencies", "optionalDependencies"]
                        .into_iter()
                        .all(|group| preferred[group].get(name) == rebound[group].get(name))
                })
        })
}

// In the original 12.19 encoding the package stores selected versions.
fn sync_directory_pins(specs: &mut Value, body: &Value) {
    for group in ["dependencies", "optionalDependencies"] {
        for (name, spec) in specs
            .get_mut(group)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            if let Some(pin) = body[group][name].as_str().map(pin::package_or_link)
                && spec != pin
            {
                *spec = pin.into();
            }
        }
    }
}

pub(super) fn sync_workspace_directories(
    output: &mut Value,
    context: &crate::MergeContext<'_>,
    rules: &crate::model::manifest::Overrides<'_>,
    lockfile_dir: Option<&std::path::Path>,
) -> Result<(), LockfileError> {
    if !schema::is_v13(output) {
        return Ok(());
    }
    if !context
        .configuration
        .runner_semantics()
        .v13_directory_pins_only()
    {
        // An injected package and its importer can declare different ranges
        // for the same child. Recompute retained directory inputs from the
        // final manifest under the same rules used in frozen validation.
        for package in output
            .get_mut("packages")
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|packages| packages.values_mut())
        {
            let Some(dir) = package["resolution"]["directory"]
                .as_str()
                .filter(|_| package.get("specifiers").is_some())
            else {
                continue;
            };
            let id = graph::linked_importer(".", dir);
            if let Some(manifest) = context.manifests.get(&id) {
                let declared = crate::model::manifest::directory_specifiers(
                    &id,
                    manifest,
                    package,
                    rules,
                    lockfile_dir,
                )?;
                for group in ["dependencies", "optionalDependencies"] {
                    for (name, spec) in package["specifiers"]
                        .get_mut(group)
                        .and_then(Value::as_object_mut)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(request) = declared[group].get(name)
                            && spec != request
                        {
                            spec.clone_from(request);
                        }
                    }
                }
            }
        }
    }
    let snapshots = graph::section(output, "snapshots")
        .into_iter()
        .flat_map(|map| map.keys());
    for edit in crate::model::workspace_links::misplaced_directory_links(
        output,
        context.configuration,
        snapshots,
    ) {
        edit.apply(output);
    }
    Ok(())
}

pub(super) fn assemble(
    output: &mut Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
    configured_sources: &BTreeMap<String, usize>,
    source_order: [usize; 4],
    preferences: &super::preference::Preferences,
    alternative: usize,
) -> Result<bool, LockfileError> {
    let docs = sources.documents();
    output["snapshots"] = json!({});
    output["packages"] = json!({});
    let mut pending = Vec::new();
    let mut catalog_sources = BTreeMap::<pin::PackageKey<String>, [bool; 4]>::new();
    for (_, record) in graph::section(output, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(record, group).into_iter().flatten() {
                let reference = pin::ImporterReference::from_record(dep).expect("selected version");
                let value = reference.as_str();
                if let Some(locator) = reference.snapshot() {
                    let key = peers.typed_snapshot_key(name, locator);
                    if let Some(spec) = dep["specifier"]
                        .as_str()
                        .filter(|s| s.starts_with("catalog:"))
                        && value.contains("://")
                    {
                        // A URL-keyed package can have a different version on each side.
                        // Every instance shares the package record written for this key.
                        let package = key.package();
                        let allowed = catalog_sources
                            .entry(package.to_owned())
                            .or_insert([true; 4]);
                        for (side, doc) in docs.iter().enumerate() {
                            allowed[side] &= doc["packages"].get(package.as_str()).is_some()
                                && sources.accepts_pin_from(name, spec, value, output, doc);
                        }
                    }
                    pending.push(key);
                }
            }
        }
    }
    let catalog_fits = |key: &str, side: usize| {
        catalog_sources.is_empty()
            || catalog_sources
                .get(pin::SnapshotKey::from_record(key).package().as_str())
                .is_none_or(|allowed| allowed[side])
    };
    let mut seen = BTreeSet::new();
    let mut extended = false;
    loop {
        let mut new_peers = PeerChanges::default();
        while let Some(instance) = pending.pop() {
            if !seen.insert(instance.clone())
                || output["snapshots"].get(instance.as_str()).is_some()
            {
                continue;
            }
            let key = instance.into_string();
            if !sources.authorized_patch(&key, output) {
                return Err(missing(
                    &["snapshots", &key],
                    "instance does not use the final patch",
                ));
            }
            let package = pin::SnapshotKey::from_record(&key).package();
            let package_key = package.as_str();
            let mut selected = None;
            let mut reconstructed = None;
            let mut order = source_order;
            if preferences.snapshot(&key) {
                order.sort_by_key(|side| *side != alternative);
            }
            for side in configured_sources
                .get(&key)
                .copied()
                .into_iter()
                .chain(order)
            {
                if !catalog_fits(&key, side) || !sources.inputs[side].compatibility.accepts(&key) {
                    continue;
                }
                if let Some(body) = docs[side].get("snapshots").and_then(|v| v.get(&key)) {
                    if sources.inputs[side].compatibility.unchanged(&key) {
                        selected = Some((side, Cow::Borrowed(body)));
                        break;
                    }
                    reconstructed.get_or_insert((side, Cow::Borrowed(body)));
                }
            }
            if let Some(side) = peers.origin_side(&key) {
                if !catalog_fits(&key, side) {
                    peers.discard_generated(&key);
                } else if !sources.inputs[side].compatibility.unchanged(&key) {
                    if selected.is_none() && !sources.inputs[side].compatibility.accepts(&key) {
                        return Err(missing(
                            &["snapshots", &key],
                            "peer instance uses a different resolution configuration",
                        ));
                    }
                    // Prefer an existing record produced under the final configuration.
                    if selected.is_some() {
                        peers.discard_generated(&key);
                    }
                }
            }
            let selected = selected.or(reconstructed);
            if let Some((side, body)) = &selected {
                let prefer_exact =
                    peers
                        .rebound_snapshot(&key)
                        .is_some_and(|(origin, generated)| {
                            let rank = |source| {
                                configured_sources
                                    .get(&key)
                                    .copied()
                                    .into_iter()
                                    .chain(order)
                                    .position(|candidate| candidate == source)
                                    .unwrap()
                            };
                            rank(*side) < rank(origin)
                                && [*side, origin].into_iter().all(|source| {
                                    sources.inputs[source].unchanged_rules
                                        && sources.inputs[source].compatibility.unchanged(&key)
                                })
                                && same_direct_peer_context(
                                    &docs[*side]["packages"][package_key],
                                    &docs[origin]["packages"][package_key],
                                    body,
                                    generated,
                                )
                        });
                if prefer_exact
                    || (peers.origin_side(&key) == Some(*side) && peers.origin_key(&key) != key)
                {
                    peers.discard_generated(&key);
                }
            }
            let (side, body) = if let Some((side, body)) = peers.rebound_snapshot(&key) {
                (side, Cow::Owned(body.clone()))
            } else {
                selected.ok_or_else(|| {
                    let path = ["snapshots", &key];
                    if sources.repair {
                        return super::published::missing_locked(
                            &path,
                            &key,
                            sources.configuration,
                            sources.registry,
                        )
                        .unwrap_or_else(|| {
                            missing(&path, "no compatible instance in the supplied graphs")
                        });
                    }
                    if key == package_key
                        && let Some((name, version)) = package_key.rsplit_once('@')
                    {
                        return super::published::need_version(
                            &path,
                            name,
                            version,
                            sources.configuration,
                            sources.registry,
                            "no compatible instance in the supplied graphs".into(),
                        );
                    }
                    missing(
                        &["snapshots", &key],
                        "no compatible instance in the supplied graphs",
                    )
                })?
            };
            let package = docs[side]["packages"]
                .get(package_key)
                .or_else(|| {
                    // Repair may retain the snapshot while restoring its missing package
                    // record from a publication processed under the same configuration.
                    if sources.repair
                        && sources.inputs[side].matches_configuration
                        && sources.inputs[side].unchanged_rules
                    {
                        docs[super::PUBLISHED]["packages"].get(package_key)
                    } else {
                        None
                    }
                })
                .ok_or_else(|| missing(&["packages", package_key], "missing package metadata"))?;
            let mut repaired = repair_snapshot(&key, side, &body, package, output, sources, peers)?;
            if side == super::PUBLISHED {
                let names = super::published::external_requirements(
                    sources,
                    docs[side],
                    &key,
                    peer_names(docs[side], &key),
                )?;
                if !names.is_empty() {
                    repaired
                        .peers
                        .required
                        .entry(key.clone())
                        .or_default()
                        .extend(names);
                }
                repaired.extended = true;
            }
            extended |= repaired.extended;
            let RepairedSnapshot {
                body,
                mut package,
                peers: additions,
                ..
            } = repaired;
            for (child, names) in additions.required {
                new_peers.required.entry(child).or_default().extend(names);
            }
            for (child, names) in additions.affected {
                new_peers.affected.entry(child).or_default().extend(names);
            }
            for (child, names) in additions.unresolved {
                new_peers.unresolved.entry(child).or_default().extend(names);
            }
            for (parent, names) in additions.supplied {
                new_peers.supplied.entry(parent).or_default().extend(names);
            }
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(&body, group).into_iter().flatten() {
                    let reference = pin::SnapshotReference::from_record(value);
                    let reference = reference.ok_or_else(|| {
                        missing(&["snapshots", &key, name], "expected dependency reference")
                    })?;
                    if let Some(locator) = reference.snapshot() {
                        pending.push(peers.typed_snapshot_key(name, locator));
                    }
                }
            }
            if schema::is_v13(output)
                && sources
                    .configuration
                    .runner_semantics()
                    .v13_directory_pins_only()
                && let Some(specs) = package.get_mut("specifiers")
            {
                sync_directory_pins(specs, &body);
            }
            output["snapshots"][&key] = body;
            // All peer instances of a release share one package record.
            let entry = &mut output["packages"][package_key];
            if !entry.is_null() && entry.get("resolution") != package.get("resolution") {
                let tarball = crate::model::registry::shared_registry_tarball(
                    package_key,
                    &entry["resolution"],
                    &package["resolution"],
                )
                .ok_or_else(|| {
                    missing(
                        &["packages", package_key, "resolution"],
                        "selected snapshots refer to different package artifacts",
                    )
                })?;
                package["resolution"]["tarball"] = tarball.clone();
            }
            *entry = package;
        }
        if new_peers.required.is_empty()
            && new_peers.affected.is_empty()
            && new_peers.supplied.is_empty()
        {
            break;
        }
        pending = rebuild::rebuild(output, peers, new_peers, sources.configuration, |key| {
            configured_sources
                .get(key)
                .copied()
                .filter(|side| catalog_fits(key, *side))
                .or_else(|| {
                    source_order.iter().copied().find(|side| {
                        catalog_fits(key, *side)
                            && sources.inputs[*side].compatibility.accepts(key)
                            && docs[*side]
                                .get("snapshots")
                                .and_then(|v| v.get(key))
                                .is_some()
                    })
                })
        })?
        .into_iter()
        .map(pin::SnapshotKey::from_record_owned)
        .collect();
        if pending.is_empty() {
            break;
        }
    }
    Ok(extended)
}

#[cfg(test)]
mod exact_context_contracts {
    use super::*;

    #[test]
    fn an_exact_snapshot_can_replace_only_an_equivalent_direct_peer_context() {
        let package = json!({
            "resolution":{"integrity":"artifact"},
            "peerDependencies":{"host":"*","optional":"*"},
            "peerDependenciesMeta":{"optional":{"optional":true}}
        });
        let preferred = json!({
            "dependencies":{"host":"1.0.0(peer@1.0.0)","leaf":"1.0.0"},
            "optionalDependencies":{"optional":"1.0.0"}
        });
        let mut donor = preferred.clone();
        donor["dependencies"]["leaf"] = "2.0.0".into();
        assert!(same_direct_peer_context(
            &package, &package, &preferred, &donor
        ));
        for (field, replacement) in [
            (
                "dependencies",
                json!({"host":"1.0.0(peer@2.0.0)","leaf":"2.0.0"}),
            ),
            ("optionalDependencies", json!({"optional":"2.0.0"})),
            (
                "optionalDependencies",
                json!({"optional":"1.0.0","host":"1.0.0(peer@1.0.0)"}),
            ),
            ("transitivePeerDependencies", json!(["inherited"])),
        ] {
            let mut changed = donor.clone();
            changed[field] = replacement;
            assert!(
                !same_direct_peer_context(&package, &package, &preferred, &changed),
                "{field}"
            );
            assert!(
                !same_direct_peer_context(&package, &package, &changed, &preferred),
                "{field}"
            );
        }
        let mut moved = donor.clone();
        moved["dependencies"]["optional"] = "1.0.0".into();
        moved
            .as_object_mut()
            .unwrap()
            .remove("optionalDependencies");
        assert!(!same_direct_peer_context(
            &package, &package, &preferred, &moved
        ));
        let mut changed_package = package.clone();
        changed_package["resolution"]["integrity"] = "other-artifact".into();
        assert!(!same_direct_peer_context(
            &package,
            &changed_package,
            &preferred,
            &donor
        ));
        for non_peer in [json!({}), json!({"peerDependencies":{}})] {
            assert!(!same_direct_peer_context(
                &non_peer, &non_peer, &preferred, &donor
            ));
        }
    }
}
