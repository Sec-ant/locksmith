//! Follow reachable dependency edges and install each repaired snapshot with its source metadata.
use super::rewrite::repair_snapshot;
use super::{GraphSources, PeerChanges, RepairedSnapshot, peer_names, rebuild};
use crate::{
    LockfileError, Value, model::error::missing, model::graph, model::pin, model::schema, peer,
};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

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
    let mut catalog_sources = BTreeMap::<String, [bool; 4]>::new();
    for (_, record) in graph::section(output, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(record, group).into_iter().flatten() {
                let value = dep["version"].as_str().expect("selected version");
                if !value.starts_with("link:") {
                    let key = peers.snapshot_key(name, value);
                    if let Some(spec) = dep["specifier"]
                        .as_str()
                        .filter(|s| s.starts_with("catalog:"))
                        && value.contains("://")
                    {
                        // A URL-keyed package can have a different version on each side.
                        // Every instance shares the package record written for this key.
                        let package = pin::package_key(&key);
                        let allowed = catalog_sources
                            .entry(package.to_owned())
                            .or_insert([true; 4]);
                        for (side, doc) in docs.iter().enumerate() {
                            allowed[side] &= doc["packages"].get(package).is_some()
                                && crate::model::catalog::accepts_pin_from(
                                    name,
                                    spec,
                                    value,
                                    output,
                                    doc,
                                    Some(sources.configuration),
                                );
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
                .get(pin::package_key(key))
                .is_none_or(|allowed| allowed[side])
    };
    let mut seen = BTreeSet::new();
    let mut extended = false;
    loop {
        let mut new_peers = PeerChanges::default();
        while let Some(key) = pending.pop() {
            if !seen.insert(key.clone()) || output["snapshots"].get(&key).is_some() {
                continue;
            }
            if !sources.authorized_patch(&key, output) {
                return Err(missing(
                    &["snapshots", &key],
                    "instance does not use the final patch",
                ));
            }
            let package_key = pin::package_key(&key);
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
            if let Some((side, _)) = &selected
                && peers.origin_side(&key) == Some(*side)
                && peers.origin_key(&key) != key
            {
                peers.discard_generated(&key);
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
                    let value = value.as_str().ok_or_else(|| {
                        missing(&["snapshots", &key, name], "expected dependency reference")
                    })?;
                    if !value.starts_with("link:") {
                        pending.push(peers.snapshot_key(name, value));
                    }
                }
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
        })?;
        if pending.is_empty() {
            break;
        }
    }
    Ok(extended)
}
