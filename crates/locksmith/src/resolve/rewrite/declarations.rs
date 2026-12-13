//! Reconstruct declarations changed by overrides or package extensions.
use super::{DependencyChanges, SnapshotProviders, peer_names};
use crate::{
    LockfileError, Value,
    model::{
        error::missing,
        graph,
        manifest::{OverrideTarget, valid_peer_range},
        pin,
    },
    peer,
    resolve::{
        GraphSources, PeerRequirements,
        published::{self, ExposedDependency, KnownDependencyRole},
    },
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
    instance: &str,
    side: usize,
    package: &Value,
    body: &Value,
    reconciled: &BTreeSet<String>,
    sources: &GraphSources<'_>,
) -> Result<(Value, BTreeSet<String>), LockfileError> {
    let key = pin::package_key(instance);
    let mut result = package.clone();
    let mut changed = BTreeSet::new();
    if sources.inputs[side].unchanged_rules {
        return Ok((result, changed));
    }
    let Some((parent_name, parent_version)) = pin::manifest_identity(key, package) else {
        return Ok((result, changed));
    };
    let parent = json!({"name":parent_name,"version":parent_version});
    for (name, declaration) in graph::section(package, "peerDependencies")
        .into_iter()
        .flatten()
    {
        if reconciled.contains(name) {
            continue;
        }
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
        let effective =
            sources
                .final_rules
                .apply(&parent, ".", name, declaration, Some("peerDependencies"))?;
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
        let instance_hash = crate::model::patch::hash_in_key(instance);
        let declaration_in = |side: usize| {
            let input = &sources.inputs[side];
            let candidate = input.document.get("packages")?.get(key)?;
            (input.compatibility.accepts(key)
                && candidate.get("resolution") == package.get("resolution")
                && input.rules.same_applicable_rules(
                    &sources.final_rules,
                    name,
                    parent_name,
                    parent_version,
                ))
            .then(|| candidate.get("peerDependencies")?.get(name)?.as_str())
            .flatten()
        };
        let witnessed = sources
            .order
            .iter()
            .find_map(|&side| {
                (instance_hash.is_none()
                    || sources.inputs[side].document["snapshots"]
                        .get(instance)
                        .is_some())
                .then(|| declaration_in(side))
                .flatten()
            })
            .or_else(|| {
                // A checked, manifest-neutral patch and matching publication can
                // witness a release declaration across distinct consumer bindings.
                // Rebinding the actual edge still requires this instance's providers.
                let hash = instance_hash?;
                sources.neutral_patches.publication_key(instance)?;
                let (package_name, _) = pin::package_parts(key)?;
                let candidates = sources.candidates().get(package_name)?;
                let mut witnesses = sources.order.iter().filter_map(|&side| {
                    // In contextual repair the target view may be the damaged lock.
                    // Its sibling cannot be the independent source of a missing record.
                    if sources.repair && side == crate::resolve::Source::Ours as usize {
                        return None;
                    }
                    let declaration = declaration_in(side)?;
                    let input = sources.inputs[side].document;
                    (sources.authorized_patch(instance, input)
                        && candidates.iter().any(|&(source, donor)| {
                            source == side
                                && donor.package().as_str() == key
                                && crate::model::patch::hash_in_key(donor.as_str()) == Some(hash)
                        }))
                    .then_some(declaration)
                });
                let first = witnesses.next()?;
                if !witnesses.all(|other| other == first) {
                    return None;
                }
                match sources.sibling_declarations.get() {
                    crate::resolve::SiblingDeclarations::Enabled => Some(first),
                    _ => {
                        sources
                            .sibling_declarations
                            .set(crate::resolve::SiblingDeclarations::Available);
                        None
                    }
                }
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
                instance,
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
                    .apply(&parent, ".", name, &original, Some("peerDependencies"))?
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
            if !valid_peer_range(&expected, sources.configuration) {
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
#[allow(clippy::too_many_arguments)]
pub(super) fn restore_exposed_peers(
    key: &str,
    side: usize,
    package: &mut Value,
    body: &Value,
    result: &mut Value,
    previous: &mut SnapshotProviders<'_>,
    changes: &mut DependencyChanges,
    extended: &mut BTreeSet<String>,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
) -> Result<(), LockfileError> {
    if changes.removed.is_empty() {
        return Ok(());
    }
    let package_key = pin::package_key(key);
    let source = &sources.inputs[side];
    let (parent, version) =
        pin::manifest_identity(package_key, &source.document["packages"][package_key])
            .expect("package identity");
    for name in sources.final_rules.unrecorded_runner_overrides(
        &source.rules,
        parent,
        version,
        &Value::Null,
    ) {
        if !changes.removed.contains(name)
            || changes.omitted_optional.contains(name)
            || body["optionalDependencies"].get(name).is_none()
            || package["peerDependencies"].get(name).is_some()
            || source.document["packages"][package_key]["peerDependencies"]
                .get(name)
                .is_some()
        {
            continue;
        }
        let witnessed = final_dependency_role(sources, package, key, name, parent, version);
        let (peer, recorded) = if let Some(witnessed) = witnessed {
            (witnessed.role, witnessed.artifact)
        } else {
            (published::exposed_peer(sources, package, key, name)?, None)
        };
        match peer {
            KnownDependencyRole::Present(ExposedDependency::Peer(range, optional)) => {
                expose_peer(package, changes, name, range, optional);
            }
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group,
                specifier,
                peer_metadata,
            }) => {
                if let Some((range, optional)) = peer_metadata {
                    record_peer_metadata(package, name, range, optional);
                }
                let previous = previous.resolve(peers);
                let (reference, required) = resolve_reconstructed_dependency(
                    key, name, &specifier, previous, metadata, sources, peers, recorded,
                )?;
                insert_reconstructed_edge(result, previous, group, name, reference);
                changes.removed.remove(name);
                changes.changed.insert(name.to_owned());
                extended.insert(name.to_owned());
                if !required.is_empty() {
                    changes.added_peers.insert(name.to_owned(), required);
                }
            }
            KnownDependencyRole::Absent => {}
        }
    }
    Ok(())
}

/// A native witness may retain metadata for a locally supplied peer.
/// None means the installation cannot attest the role; Absent explicitly
/// attests that neither an external peer nor an ordinary dependency remains.
fn witnessed_exposed_declaration(
    package: &Value,
    body: &Value,
    key: &str,
    name: &str,
) -> Option<KnownDependencyRole> {
    let peer_metadata = package["peerDependencies"][name].as_str().map(|range| {
        (
            range.to_owned(),
            package["peerDependenciesMeta"][name]["optional"] == true,
        )
    });
    let ordinary = graph::dependency(body, name);
    if let Some((range, optional)) = &peer_metadata {
        let external = if let Some((_, reference)) = ordinary {
            // Peer keys encode the canonical provider name (including alias
            // targets). An unrelated suffix does not make a local fallback
            // external. An opaque key gives no safe evidence of this role.
            let bindings = peer::explicit_bindings(key)?;
            let actual = peer::canonical_binding(name, reference).0;
            bindings.contains_key(name) || bindings.contains_key(actual)
        } else {
            true
        };
        if external {
            return Some(KnownDependencyRole::Present(ExposedDependency::Peer(
                range.clone(),
                *optional,
            )));
        }
    }
    Some(
        ordinary
            .map(|(group, reference)| ExposedDependency::Ordinary {
                group,
                specifier: witnessed_specifier(reference),
                peer_metadata,
            })
            .into(),
    )
}

fn artifact_specifier(specifier: &str) -> bool {
    specifier.starts_with("file:") || crate::model::catalog::is_tarball_url(specifier)
}

fn witnessed_specifier(reference: &str) -> String {
    let reference = pin::package_or_link(reference);
    if reference.starts_with("link:") || artifact_specifier(reference) {
        return reference.to_owned();
    }
    match pin::package_parts(reference) {
        Some((_, locator)) if artifact_specifier(locator) => locator.to_owned(),
        Some(_) => format!("npm:{reference}"),
        None => reference.to_owned(),
    }
}

#[derive(Clone, Copy)]
enum RecordedPin<'a> {
    Preferred(usize, &'a str),
    ArtifactWitness(usize, &'a str),
}

struct WitnessedRole<'a> {
    role: KnownDependencyRole,
    artifact: Option<RecordedPin<'a>>,
}

fn insert_reconstructed_edge(
    result: &mut Value,
    previous: &mut BTreeMap<String, String>,
    group: &str,
    name: &str,
    reference: String,
) {
    let other = if group == "dependencies" {
        "optionalDependencies"
    } else {
        "dependencies"
    };
    graph::remove_from_section(result, other, name);
    result[group][name] = json!(reference);
    previous.insert(name.into(), reference);
}

pub(super) fn expose_peer(
    package: &mut Value,
    changes: &mut DependencyChanges,
    name: &str,
    range: String,
    optional: bool,
) {
    record_peer_metadata(package, name, range, optional);
    changes.exposed_peers.insert(name.to_owned());
    changes.changed.insert(name.to_owned());
    changes.unresolved.insert(name.to_owned());
    changes.changed_peers.insert(name.to_owned());
}

pub(super) fn record_peer_metadata(package: &mut Value, name: &str, range: String, optional: bool) {
    package["peerDependencies"][name] = range.into();
    if optional {
        package["peerDependenciesMeta"][name] = json!({"optional":true});
    }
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

/// A final dependency role is evidenced by a snapshot of the same artifact
/// in a compatible installation under equivalent rules.
fn witnesses_dependency_role(
    package: &Value,
    candidate: Option<&Value>,
    snapshot: Option<&Value>,
    compatible: bool,
    equivalent_rules: bool,
) -> bool {
    match (compatible, equivalent_rules, candidate, snapshot) {
        (true, true, Some(candidate), Some(_)) => {
            candidate.get("resolution") == package.get("resolution")
        }
        _ => false,
    }
}

/// Metadata alone cannot identify whether a same-name peer is externally
/// bound or supplied by an ordinary edge. Only a snapshot of the same
/// artifact under the final role policy may settle that distinction.
fn final_dependency_role<'a>(
    sources: &GraphSources<'a>,
    package: &Value,
    key: &str,
    name: &str,
    parent: &str,
    version: &str,
) -> Option<WitnessedRole<'a>> {
    let package_key = pin::package_key(key);
    sources.order.iter().find_map(|&side| {
        // Publication records are provisional: a plain instance may already
        // contain a candidate provider for an external peer. An absent suffix
        // on such a record cannot establish that the edge is an ordinary
        // local fallback. Use the publication's declaration projection instead.
        if side == super::super::PUBLISHED {
            return None;
        }
        let other = &sources.inputs[side];
        let candidate = other.document["packages"].get(package_key);
        let snapshot = other.document["snapshots"].get(key);
        if !witnesses_dependency_role(
            package,
            candidate,
            snapshot,
            other.compatibility.unchanged(key),
            other
                .rules
                .same_applicable_rules(&sources.final_rules, name, parent, version),
        ) {
            return None;
        }
        let snapshot = snapshot.expect("witnessed snapshot");
        let mut role = witnessed_exposed_declaration(
            candidate.expect("witnessed package"),
            snapshot,
            key,
            name,
        )?;
        let artifact = match &mut role {
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group, specifier, ..
            }) if artifact_specifier(specifier) => {
                let reference = snapshot[*group][name]
                    .as_str()
                    .expect("witnessed ordinary reference");
                // A URL's query can end with a literal parenthesized group.
                // pnpm strips it from the package key but keeps it in the download URL.
                if reference.ends_with(')') && crate::model::catalog::is_tarball_url(specifier) {
                    let source = other.document;
                    let record =
                        graph::snapshot_key(name, reference, graph::section(source, "snapshots"));
                    if let Some(url) =
                        source["packages"][pin::package_key(&record)]["resolution"]["tarball"]
                            .as_str()
                        && crate::model::catalog::tarball_snapshot_key(name, url, reference)
                            .is_some()
                    {
                        *specifier = url.to_owned();
                    }
                }
                Some(RecordedPin::ArtifactWitness(side, reference))
            }
            _ => None,
        };
        Some(WitnessedRole { role, artifact })
    })
}

fn resolve_locked_declaration(
    name: &str,
    desired: &str,
    previous: &BTreeMap<String, String>,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
    preferred: Option<RecordedPin<'_>>,
) -> Option<(String, BTreeSet<String>)> {
    let artifact = artifact_specifier(desired);
    let actual_name = if artifact {
        None
    } else {
        Some(sources.registry_target(name, desired)?.0)
    };
    let mut resolve_candidate = |candidate_side: usize,
                                 candidate: pin::SnapshotKey<&str>,
                                 existing_patch: bool| {
        let candidate_ref = pin::reference(name, candidate.as_str());
        let source = sources.inputs[candidate_side].document;
        let fits = (!artifact
            || graph::snapshot_key(name, &candidate_ref, graph::section(source, "snapshots"))
                == candidate.as_str())
            && sources.snapshot_accepts_pin_from(name, desired, &candidate_ref, metadata, source);
        if !fits || sources.authorized_patch(candidate.as_str(), metadata) != existing_patch {
            return None;
        }
        let hash = sources.desired_patch(candidate.as_str(), metadata).ok()?;
        if let Some(reusable) = super::literal_url_reusable(
            name,
            desired,
            candidate.as_str(),
            source,
            existing_patch && hash.is_none(),
        ) {
            return reusable.then_some((candidate_ref, BTreeSet::new()));
        }
        let bindings = peers.source_context(candidate_side, candidate.as_str(), previous)?;
        let resolved = peers
            .recontextualize_source(candidate_side, candidate.as_str(), &bindings, previous)
            .and_then(|key| peers.repatch(candidate_side, &key, hash))?;
        let mut required = bindings.into_keys().collect::<BTreeSet<_>>();
        // Unbound optional peers (including generated @types peers) are
        // inherited requirements too, even though no provider names them.
        let package = &source["packages"][candidate.package().as_str()];
        let snapshot = &source["snapshots"][candidate.as_str()];
        for (peer, meta) in graph::section(package, "peerDependenciesMeta")
            .into_iter()
            .flatten()
        {
            if meta["optional"] == true
                && package["peerDependencies"].get(peer).is_some()
                && graph::dependency(snapshot, peer).is_none()
            {
                required.insert(peer.clone());
            }
        }
        Some((pin::reference(name, &resolved), required))
    };
    // Recover the exact recorded instance from its own source, rather than
    // letting a broad alias selector choose the first compatible release.
    // This is only a preference: the final selector, patch, compatibility and
    // provider scope checks are the same as for all other candidates.
    if let Some(
        RecordedPin::Preferred(side, reference) | RecordedPin::ArtifactWitness(side, reference),
    ) = preferred
        && let Some(locator) = pin::SnapshotLocator::from_raw(reference)
    {
        let source = &sources.inputs[side];
        let key = crate::model::schema::typed_snapshot_key(
            name,
            locator,
            graph::section(source.document, "snapshots"),
        );
        if source.document["snapshots"].get(key.as_str()).is_some()
            && source.compatibility.accepts(key.as_str())
            && actual_name.is_none_or(|name| {
                pin::package_parts(key.package().as_str()).is_some_and(|(actual, _)| actual == name)
            })
            && let Some(resolved) =
                resolve_candidate(side, pin::SnapshotKey::from_record(key.as_str()), true)
        {
            return Some(resolved);
        }
    }
    // A final witness identifies this exact artifact and consumer instance.
    // A different package under the same local path or URL cannot replace it.
    if matches!(preferred, Some(RecordedPin::ArtifactWitness(..))) {
        return None;
    }
    let artifact_candidates = sources.artifact_candidates(desired);
    for existing_patch in [true, false] {
        for &(candidate_side, candidate) in actual_name
            .into_iter()
            .flat_map(|name| sources.candidates().get(name).into_iter().flatten())
            .chain(artifact_candidates)
        {
            if let Some(resolved) = resolve_candidate(candidate_side, candidate, existing_patch) {
                return Some(resolved);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn resolve_reconstructed_dependency(
    key: &str,
    name: &str,
    desired: &str,
    previous: &BTreeMap<String, String>,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
    preferred: Option<RecordedPin<'_>>,
) -> Result<(String, BTreeSet<String>), LockfileError> {
    if desired.starts_with("link:") {
        return Ok((desired.to_owned(), BTreeSet::new()));
    }
    let exact = published::selected_tag(
        sources.registry,
        sources.configuration,
        &["snapshots", key, name],
        name,
        desired,
    )?;
    let desired = exact.as_deref().unwrap_or(desired);
    resolve_locked_declaration(name, desired, previous, metadata, sources, peers, preferred)
        .ok_or_else(|| {
            published::need_publication(
                &["snapshots", key, name],
                sources.registry_request(name, desired),
                sources.configuration,
                sources.registry,
                format!("no locked resolution satisfies reconstructed dependency {desired}"),
            )
        })
}

#[derive(Default)]
pub(super) struct ExtendedDependencies {
    pub(super) changed: BTreeSet<String>,
    pub(super) required: PeerRequirements,
    pub(super) suppressed_peers: BTreeSet<String>,
    pub(super) removed_peers: BTreeSet<String>,
    pub(super) exposed_peers: BTreeMap<String, (String, bool)>,
    pub(super) reconciled_peers: BTreeSet<String>,
    pub(super) refreshed_peer_metadata: BTreeMap<String, (String, bool)>,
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
    let mut reconciled_peers = BTreeSet::new();
    let mut refreshed_peer_metadata = BTreeMap::new();
    let additions = sources.inputs[side].compatibility.additions(key);
    let package_key = pin::package_key(key);
    let source = &sources.inputs[side];
    let package = &source.document["packages"][package_key];
    let (parent_name, parent_version) =
        pin::manifest_identity(package_key, package).expect("package identity");
    let precedence_changed =
        crate::model::manifest::promotes_over_optional(source.rules.configuration())
            != crate::model::manifest::promotes_over_optional(sources.configuration);
    let mut omitted: BTreeSet<_> = sources
        .final_rules
        .unrecorded_runner_overrides(&source.rules, parent_name, parent_version, &Value::Null)
        .into_iter()
        .filter(|name| {
            graph::dependency(result, name).is_none()
                || package["peerDependencies"].get(*name).is_some()
                || (precedence_changed && result["optionalDependencies"].get(*name).is_some())
                || (result["dependencies"].get(*name).is_some()
                    && source
                        .rules
                        .relevant(name, parent_name, parent_version)
                        .iter()
                        .any(|rule| {
                            rule.value.as_str().is_some_and(|value| {
                                value != "-"
                                    && !crate::model::manifest::valid_peer_range(
                                        value,
                                        source.rules.configuration(),
                                    )
                            })
                        }))
        })
        .chain(sources.final_rules.changed_group_overrides(
            &source.rules,
            parent_name,
            parent_version,
            None,
        ))
        .collect();
    // A locked optional wildcard peer might have been authored solely in
    // peerDependenciesMeta. Non-removal overrides leave that declaration
    // intact, and older runners ignored removal overrides on it as well.
    // Recover the authoritative role rather than treating "*" as authored.
    omitted.extend(
        graph::section(package, "peerDependencies")
            .into_iter()
            .flatten()
            .filter_map(|(name, range)| {
                (range == "*"
                    && package["peerDependenciesMeta"][name]["optional"] == true
                    && !source.rules.same_applicable_rules(
                        &sources.final_rules,
                        name,
                        parent_name,
                        parent_version,
                    ))
                .then_some(name.as_str())
            }),
    );
    if additions.is_empty() && omitted.is_empty() {
        return Ok(ExtendedDependencies::default());
    }
    let parent = json!({"name":parent_name,"version":parent_version});
    let ignores_optional = sources.final_rules.optional_exclusion()?;
    let mut reconstructed = BTreeMap::new();
    let mut verified_additions = BTreeSet::new();
    let mut addition_names = BTreeSet::new();
    for addition in additions {
        // Native pnpm selects one declaration for a duplicate name and
        // stores it as optional. A matching final snapshot or publication
        // supplies that combined role, including an ignored omission.
        if !addition_names.insert(addition.name)
            && sources.configuration.runner_semantics().native_resolver()
        {
            omitted.insert(addition.name);
        }
    }
    let mut publication_roles = None;
    let source_ignores_optional = source.rules.optional_exclusion()?;
    for name in omitted {
        let after = sources
            .final_rules
            .relevant(name, parent_name, parent_version);
        // An absent locked role is evidence about authored peers only if the
        // source rules could not have removed or promoted a peer. Optional
        // exclusion and release grammar constrain ordinary optional edges;
        // neither determines whether a previously removed peer is restored.
        let source_preserved_peers = source
            .rules
            .relevant(name, parent_name, parent_version)
            .iter()
            .all(|rule| {
                rule.value.as_str().is_some_and(|value| {
                    crate::model::manifest::valid_peer_range(value, source.rules.configuration())
                })
            });
        let no_recorded_role = graph::dependency(result, name).is_none()
            && package["peerDependencies"].get(name).is_none();
        if no_recorded_role && source_preserved_peers && !addition_names.contains(name) {
            let excluded_optional = ignores_optional(name)
                && source_ignores_optional(name)
                && after.iter().all(|rule| {
                    rule.value.as_str().is_some_and(|value| {
                        value == "-"
                            || crate::model::manifest::valid_peer_range(
                                value,
                                sources.configuration,
                            )
                    })
                });
            // Newly enabled exclusions can expose a peer previously masked
            // by a bundled or unresolvable same-name optional declaration.
            let unresolvable_optional = !(ignores_optional(name) && !source_ignores_optional(name))
                && OverrideTarget::all_unconditional(&after)
                && after.iter().all(|rule| {
                    rule.value.as_str().is_some_and(|value| {
                        crate::model::manifest::unresolvable_optional_specifier(
                            value,
                            sources.configuration,
                        )
                    })
                });
            if excluded_optional || unresolvable_optional {
                continue;
            }
        }
        // A final unconditional removal applies to every authored dependency
        // of this alias, including an implicit metadata-only peer on runners
        // that implement #16681. No publication is necessary for that role.
        if crate::model::manifest::removes_metadata_only_peers(sources.configuration)
            && OverrideTarget::all_unconditional(&after)
            && after.iter().all(|rule| rule.value.as_str() == Some("-"))
        {
            if package["peerDependencies"][name] == "*"
                && package["peerDependenciesMeta"][name]["optional"] == true
            {
                reconciled_peers.insert(name.to_owned());
                suppressed_peers.insert(name.to_owned());
                if graph::dependency(result, name).is_some() {
                    for group in ["dependencies", "optionalDependencies"] {
                        graph::remove_from_section(result, group, name);
                    }
                    removed_peers.insert(name.to_owned());
                }
                continue;
            }
            if graph::dependency(result, name).is_none()
                && package["peerDependencies"].get(name).is_none()
            {
                continue;
            }
        }
        // Unconditional removal applies to every authored declaration for
        // this alias. The normal peer/edge retirement path can handle it
        // without acquiring a publication.
        if graph::dependency(result, name).is_none()
            && let Some(declaration) = package["peerDependencies"][name].as_str()
            && OverrideTarget::all_unconditional(&after)
            && (declaration != "*"
                || package["peerDependenciesMeta"][name]["optional"] != true
                || crate::model::manifest::removes_metadata_only_peers(sources.configuration))
            && sources
                .final_rules
                .apply(&parent, ".", name, declaration, Some("peerDependencies"))?
                .is_none()
        {
            continue;
        }
        let witnessed =
            final_dependency_role(sources, package, key, name, parent_name, parent_version);
        let (role, retain_recorded, artifact) = if let Some(witnessed) = witnessed {
            if addition_names.contains(name) {
                verified_additions.insert(name);
            }
            (witnessed.role, false, witnessed.artifact)
        } else {
            let projections = match &publication_roles {
                Some(projections) => projections,
                None => publication_roles.insert(published::PublishedRoleTransitions::load(
                    sources, side, package, key, name,
                )?),
            };
            let recorded_group = graph::dependency(result, name).map(|(group, _)| group);
            if addition_names.contains(name) {
                verified_additions.insert(name);
            }
            // A runner or exclusion-policy transition can make an omitted
            // optional newly installable; it needs explicit reconstruction.
            if source.rules.configuration().pnpm_version == sources.configuration.pnpm_version
                && source_ignores_optional(name) == ignores_optional(name)
                && projections.retains_optional_omission(name, recorded_group)
            {
                continue;
            }
            let Some(role) = projections.transition(name, recorded_group) else {
                continue;
            };
            (
                role,
                projections.prefers_recorded_pin(name, recorded_group),
                None,
            )
        };
        let had_peer = package["peerDependencies"].get(name).is_some();
        if had_peer {
            reconciled_peers.insert(name.to_owned());
        }
        match role {
            KnownDependencyRole::Present(ExposedDependency::Peer(range, optional)) => {
                let source_role = witnessed_exposed_declaration(package, result, key, name);
                let source_is_ordinary = matches!(
                    &source_role,
                    Some(KnownDependencyRole::Present(
                        ExposedDependency::Ordinary { .. }
                    ))
                );
                let metadata_changed = package["peerDependencies"][name].as_str() != Some(&range)
                    || (package["peerDependenciesMeta"][name]["optional"] == true) != optional;
                if !had_peer || source_is_ordinary || metadata_changed {
                    if had_peer {
                        suppressed_peers.insert(name.to_owned());
                    }
                    // A recorded external binding already has a provider.
                    // Refresh its metadata and let ordinary edge repair check
                    // the final range, patch and configuration. Only a newly
                    // exposed (or unbound) peer needs scope resolution now.
                    if matches!(
                        source_role,
                        Some(KnownDependencyRole::Present(ExposedDependency::Peer(..)))
                    ) && graph::dependency(result, name).is_some()
                    {
                        refreshed_peer_metadata.insert(name.to_owned(), (range, optional));
                    } else {
                        exposed_peers.insert(name.to_owned(), (range, optional));
                    }
                    // An old ordinary promoted edge is not an external binding.
                    if (source_is_ordinary || !had_peer)
                        && graph::dependency(result, name).is_some()
                    {
                        for group in ["dependencies", "optionalDependencies"] {
                            graph::remove_from_section(result, group, name);
                        }
                        removed_peers.insert(name.to_owned());
                    }
                }
            }
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group,
                specifier,
                peer_metadata,
            }) => {
                reconstructed.insert(name, (group, specifier, retain_recorded, artifact));
                if let Some(peer) = peer_metadata {
                    refreshed_peer_metadata.insert(name.to_owned(), peer);
                }
                if had_peer {
                    suppressed_peers.insert(name.to_owned());
                }
            }
            KnownDependencyRole::Absent => {
                if had_peer {
                    suppressed_peers.insert(name.to_owned());
                }
                if graph::dependency(result, name).is_some() {
                    for group in ["dependencies", "optionalDependencies"] {
                        graph::remove_from_section(result, group, name);
                    }
                    removed_peers.insert(name.to_owned());
                }
            }
        }
    }
    let previous = previous.resolve(peers);
    for &crate::model::config::ExtensionAddition {
        group,
        name,
        specifier,
    } in additions
    {
        if verified_additions.contains(name)
            || group == "optionalDependencies" && ignores_optional(name)
        {
            continue;
        }
        // A bound peer is stored in a snapshot's ordinary edges; that edge
        // alone cannot establish that the ordinary declaration shadows an
        // extension. Require the publication before treating it as such.
        let recorded_peer = package["peerDependencies"].get(name).is_some();
        if !recorded_peer
            && (result.get(group).and_then(|m| m.get(name)).is_some()
                || (group == "dependencies"
                    && result
                        .get("optionalDependencies")
                        .and_then(|m| m.get(name))
                        .is_some()))
        {
            continue;
        }
        let Some(desired) =
            sources
                .final_rules
                .apply(&parent, ".", name, specifier, Some(group))?
        else {
            continue;
        };
        if recorded_peer
            || sources.inputs[side]
                .rules
                .relevant(name, parent_name, parent_version)
                .iter()
                .any(|rule| rule.value.as_str() == Some("-"))
        {
            return Err(missing(
                &["snapshots", key, name],
                "adding an extension to a peer or previously removed dependency requires its original declaration",
            ));
        }
        let (reference, required) = resolve_reconstructed_dependency(
            key, name, &desired, previous, metadata, sources, peers, None,
        )?;
        insert_reconstructed_edge(result, previous, group, name, reference);
        changed.insert(name.to_owned());
        if !required.is_empty() {
            requirements.insert(name.to_owned(), required);
        }
    }
    for (name, (group, desired, retain_recorded, artifact)) in reconstructed {
        let preferred = artifact.or_else(|| {
            retain_recorded
                .then(|| {
                    result[group][name]
                        .as_str()
                        .map(|pin| RecordedPin::Preferred(side, pin))
                })
                .flatten()
        });
        let (reference, required) = resolve_reconstructed_dependency(
            key, name, &desired, previous, metadata, sources, peers, preferred,
        )?;
        insert_reconstructed_edge(result, previous, group, name, reference);
        changed.insert(name.to_owned());
        if !required.is_empty() {
            requirements.insert(name.to_owned(), required);
        }
    }
    Ok(ExtendedDependencies {
        changed,
        required: requirements,
        suppressed_peers,
        removed_peers,
        exposed_peers,
        reconciled_peers,
        refreshed_peer_metadata,
    })
}

#[cfg(test)]
mod transition_contracts {
    use super::*;
    use crate::{WorkspaceConfig, model::manifest::Overrides};

    #[test]
    fn verified_optional_shadowing_survives_the_extension_additions_phase() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let runner = "12.29.0".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
        let settings = json!({"overrides":{"host>leaf:optional":"-"},"packageExtensions":{"host":{"dependencies":{"leaf":"^2"}}}});
        let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let base = json!({"packages":{key:{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
            "snapshots":{key:{"optionalDependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
        let final_doc = json!({"overrides":settings["overrides"]});
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let mut witnessed = base.clone();
        witnessed["overrides"] = final_doc["overrides"].clone();
        witnessed["snapshots"][key] = json!({});
        for use_witness in [false, true] {
            let candidate = if use_witness { &witnessed } else { &base };
            let candidate_config = if use_witness { &after } else { &before };
            let sources = stage_sources(
                [&base, candidate, candidate, &base],
                [&before, candidate_config, candidate_config, &before],
                &final_doc,
                &after,
                (!use_witness).then_some(&registry),
            );
            let mut result = base["snapshots"][key].clone();
            let mut previous = SnapshotProviders {
                source: None,
                providers: Default::default(),
            };
            let mut peers = peer::Merger::new([Some(&base), Some(candidate), Some(candidate)]);
            extend_dependencies(
                key,
                0,
                &mut result,
                &mut previous,
                &final_doc,
                &sources,
                &mut peers,
            )
            .unwrap();
            assert!(graph::dependency(&result, "leaf").is_none());
        }
    }

    #[test]
    fn changing_optional_selector_does_not_install_an_unmaterialized_edge() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let runner = "12.29.0".parse().unwrap();
        let before_doc = json!({"overrides":{"host>leaf:optional":"^1"},"packages":{key:{"resolution":{"integrity":integrity}}},"snapshots":{key:{}}});
        let final_doc = json!({"overrides":{"host>leaf:optional":"^2"}});
        let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&final_doc, &runner).unwrap();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        let sources = stage_sources(
            [&before_doc; 4],
            [&before; 4],
            &final_doc,
            &after,
            Some(&registry),
        );
        let mut result = before_doc["snapshots"][key].clone();
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(&before_doc); 3]);
        extend_dependencies(
            key,
            0,
            &mut result,
            &mut previous,
            &final_doc,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert!(graph::dependency(&result, "leaf").is_none());
    }

    #[test]
    fn widened_optional_selector_prefers_compatible_recorded_release() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let runner = "12.29.0".parse().unwrap();
        let before_doc = json!({"overrides":{"host>leaf:optional":"^1.1"},"packages":{key:{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@1.2.0":{"resolution":{"integrity":integrity}}},"snapshots":{key:{"optionalDependencies":{"leaf":"1.2.0"}},"leaf@1.0.0":{},"leaf@1.2.0":{}}});
        let final_doc = json!({"overrides":{"host>leaf:optional":"^1"}});
        let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&final_doc, &runner).unwrap();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        let sources = stage_sources(
            [&before_doc; 4],
            [&before; 4],
            &final_doc,
            &after,
            Some(&registry),
        );
        let mut result = before_doc["snapshots"][key].clone();
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(&before_doc); 3]);
        extend_dependencies(
            key,
            0,
            &mut result,
            &mut previous,
            &final_doc,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert_eq!(
            graph::dependency(&result, "leaf"),
            Some(("optionalDependencies", "1.2.0"))
        );
    }

    #[test]
    fn optional_selector_can_reuse_existing_local_artifact() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let runner = "12.29.0".parse().unwrap();
        for (file, resolution) in [
            (
                "vendor/leaf",
                json!({"type":"directory","directory":"vendor/leaf"}),
            ),
            (
                "vendor/leaf.tgz",
                json!({"tarball":"file:vendor/leaf.tgz","integrity":integrity}),
            ),
        ] {
            let local = format!("local-leaf@file:{file}");
            let before_doc = json!({"overrides":{"host>leaf:optional":"^1"},"packages":{key:{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{"integrity":integrity}},(&local):{"resolution":resolution,"version":"2.0.0"}},"snapshots":{key:{"optionalDependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},(&local):{}}});
            let final_doc = json!({"overrides":{"host>leaf:optional":format!("file:{file}")}});
            let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
            let after = WorkspaceConfig::from_pnpm_version(&final_doc, &runner).unwrap();
            let mut registry = RegistryMetadata::default();
            registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
            let sources = stage_sources(
                [&before_doc; 4],
                [&before; 4],
                &final_doc,
                &after,
                Some(&registry),
            );
            let mut result = before_doc["snapshots"][key].clone();
            let mut previous = SnapshotProviders {
                source: None,
                providers: Default::default(),
            };
            let mut peers = peer::Merger::new([Some(&before_doc); 3]);
            extend_dependencies(
                key,
                0,
                &mut result,
                &mut previous,
                &final_doc,
                &sources,
                &mut peers,
            )
            .unwrap();
            assert_eq!(
                graph::dependency(&result, "leaf"),
                Some(("optionalDependencies", local.as_str()))
            );
        }
    }

    #[test]
    fn same_runner_peer_override_reconstruction_uses_npm_range_grammar() {
        let key = "consumer@1.0.0";
        let package = json!({"resolution":{"integrity":"original"},
            "peerDependencies":{"leaf":"^0.5"},
            "peerDependenciesMeta":{"leaf":{"optional":true}}});
        let source = json!({"packages":{key:package},"snapshots":{key:{}}});
        let version = "11.28.12".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
        let release = "1.0.900719925474100";
        let final_doc = json!({"overrides":{"consumer>leaf":release}});
        let after = WorkspaceConfig::from_pnpm_version(&final_doc, &version).unwrap();
        let sources = stage_sources([&source; 4], [&before; 4], &final_doc, &after, None);
        let (repaired, changed) = repair_peer_declarations(
            key,
            0,
            &package,
            &source["snapshots"][key],
            &BTreeSet::new(),
            &sources,
        )
        .unwrap();
        let mut expected = package.clone();
        expected["peerDependencies"]["leaf"] = json!(release);
        assert_eq!(repaired, expected);
        assert_eq!(changed, BTreeSet::from(["leaf".into()]));
    }

    #[test]
    fn migration_witness_requires_exact_final_snapshot_and_package_records() {
        let key = "consumer@1.0.0";
        let package = json!({"resolution":{"integrity":"test"}});
        let body = json!({"dependencies":{"leaf":"1.0.0"}});
        let source = json!({"packages":{key:package,"leaf@1.0.0":{}},
            "snapshots":{key:body,"leaf@1.0.0":{}}});
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"11.28.12".parse().unwrap()).unwrap();
        let after =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"12.21.0".parse().unwrap()).unwrap();
        for (changed, expected) in [
            ("none", true),
            ("body", false),
            ("package", false),
            ("child", false),
            ("hook", false),
        ] {
            let mut installed = source.clone();
            match changed {
                "body" => installed["snapshots"][key]["dependencies"]["leaf"] = json!("2.0.0"),
                "package" => installed["packages"][key]["peerDependencies"] = json!({"leaf":"*"}),
                "hook" => installed["pnpmfileChecksum"] = json!("unexpected"),
                "child" => {
                    installed["snapshots"]
                        .as_object_mut()
                        .unwrap()
                        .remove("leaf@1.0.0");
                }
                _ => {}
            }
            let docs = [&source, &source, &installed, &source];
            let mut sources = stage_sources(
                docs,
                [&before, &before, &after, &before],
                &installed,
                &after,
                None,
            );
            let peers = peer::Merger::new([Some(&source), Some(&source), Some(&installed)]);
            for migration in [false, true] {
                sources.prefer_baseline = migration;
                assert_eq!(
                    super::super::materialized_migration_witness(
                        key, 0, &body, &package, &sources, &peers
                    ),
                    expected && migration,
                    "{changed}"
                );
            }
        }
    }

    #[test]
    fn recovered_original_peer_range_keeps_its_authored_role() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let old = json!({"overrides":{"consumer>leaf":"^1"}});
        let final_doc = json!({"overrides":{"consumer>leaf:peer":"^3"}});
        let version = "12.25.1".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&old, &version).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&final_doc, &version).unwrap();
        let package =
            json!({"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^1"}});
        let mut source = old;
        source["packages"][key] = package.clone();
        source["snapshots"][key] = json!({});
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "consumer".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"consumer","version":"1.0.0","peerDependencies":{"leaf":"^2"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/consumer.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let sources = stage_sources(
            [&source; 4],
            [&before; 4],
            &final_doc,
            &after,
            Some(&registry),
        );
        let (repaired, changed) = repair_peer_declarations(
            key,
            0,
            &package,
            &source["snapshots"][key],
            &BTreeSet::new(),
            &sources,
        )
        .unwrap();
        assert_eq!(repaired["peerDependencies"]["leaf"], "^3");
        assert_eq!(changed, BTreeSet::from(["leaf".to_owned()]));
        let patched = "consumer@1.0.0(patch_hash=recorded)";
        assert!(matches!(
            repair_peer_declarations(
                patched,
                0,
                &package,
                &source["snapshots"][key],
                &BTreeSet::new(),
                &sources,
            ),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }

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
                    sibling_declarations: Default::default(),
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
                    artifact_candidates: Default::default(),
                    neutral_patches: Default::default(),
                    final_publications: Default::default(),
                    catalogs: Default::default(),
                };
                let result =
                    repair_peer_declarations(key, 0, &package, &body, &BTreeSet::new(), &sources);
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
        assert!(witnesses_dependency_role(
            &package,
            Some(&optional_peer),
            Some(&optional),
            true,
            true
        ));
        for (candidate, same) in [(Some(&package), true), (Some(&other), false), (None, false)] {
            for (snapshot, omitted) in [
                (Some(&empty), true),
                (Some(&ordinary), true),
                (Some(&optional), true),
                (None, false),
            ] {
                for compatible in [false, true] {
                    for equivalent in [false, true] {
                        assert_eq!(
                            witnesses_dependency_role(
                                &package, candidate, snapshot, compatible, equivalent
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
            sibling_declarations: Default::default(),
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
            artifact_candidates: Default::default(),
            neutral_patches: Default::default(),
            final_publications: Default::default(),
            catalogs: Default::default(),
        }
    }

    #[test]
    fn override_removal_requires_instance_publication_evidence() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let base = json!({"overrides":{"consumer>leaf":"-"}});
        let final_doc = json!({"overrides":{}});
        let before =
            WorkspaceConfig::from_pnpm_version(&base, &"12.25.1".parse().unwrap()).unwrap();
        let after =
            WorkspaceConfig::from_pnpm_version(&final_doc, &"12.25.1".parse().unwrap()).unwrap();
        let package = json!({"resolution":{"integrity":integrity}});
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},
            json!({"name":"consumer","version":"1.0.0","dependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/consumer.tgz"}}),"https://example.org/",false).unwrap();
        let sources = stage_sources(
            [&base; 4],
            [&before; 4],
            &final_doc,
            &after,
            Some(&registry),
        );
        let plain = published::PublishedRoleTransitions::load(
            &sources,
            0,
            &package,
            "consumer@1.0.0",
            "leaf",
        )
        .unwrap();
        assert!(
            matches!(plain.transition("leaf",None),Some(KnownDependencyRole::Present(ExposedDependency::Ordinary{specifier,..})) if specifier=="^1")
        );
        assert!(
            matches!(published::PublishedRoleTransitions::load(&sources,0,&package,"consumer@1.0.0(patch_hash=abc)","leaf"),
            Err(LockfileError::ResolutionRequired { request:None,path,.. }) if path==["snapshots","consumer@1.0.0(patch_hash=abc)","leaf"])
        );
    }

    #[test]
    fn witness_uses_provider_identity_not_presence_of_any_peer_suffix() {
        let package = json!({"peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
        let body = json!({"dependencies":{"leaf":"replacement@0.5.0"}});
        for key in [
            "consumer@1.0.0",
            "consumer@1.0.0(other@1.0.0)",
            "consumer@1.0.0(patch_hash=abc)",
        ] {
            assert!(
                matches!(witnessed_exposed_declaration(&package,&body,key,"leaf"),
                Some(KnownDependencyRole::Present(ExposedDependency::Ordinary{specifier,peer_metadata:Some((range,true)),..}))
                if specifier=="npm:replacement@0.5.0" && range=="^0.5")
            );
        }
        for key in [
            "consumer@1.0.0(leaf@0.5.0)",
            "consumer@1.0.0(replacement@0.5.0)",
        ] {
            assert!(
                matches!(witnessed_exposed_declaration(&package,&body,key,"leaf"),
                Some(KnownDependencyRole::Present(ExposedDependency::Peer(range,true))) if range=="^0.5")
            );
        }
        assert!(
            witnessed_exposed_declaration(
                &package,
                &body,
                "consumer@1.0.0(ffffffffffffffffffffffffffffffff)",
                "leaf"
            )
            .is_none()
        );
        for (reference, expected) in [("0.5.0", "0.5.0"), ("link:./local", "link:./local")] {
            let body = json!({"dependencies":{"leaf":reference}});
            assert!(
                matches!(witnessed_exposed_declaration(&json!({}),&body,"consumer@1.0.0","leaf"),
                Some(KnownDependencyRole::Present(ExposedDependency::Ordinary{specifier,peer_metadata:None,..})) if specifier==expected)
            );
        }
        assert!(matches!(
            witnessed_exposed_declaration(&json!({}), &json!({}), "consumer@1.0.0", "leaf"),
            Some(KnownDependencyRole::Absent)
        ));
    }

    #[test]
    fn promoted_witnesses_supply_their_child_peers_and_retire_old_roles() {
        let key = "consumer@1.0.0";
        let child = "replacement@0.5.0(host@1.0.0)";
        let final_rules =
            json!({"consumer>leaf@1.2.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
        let source_rules = json!({"consumer>leaf@> =1.0.0":"-"});
        let config = |rules: &Value, runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let old = config(&source_rules, "11.28.12");
        let modern = config(&source_rules, "12.21.0");
        for retained_metadata in [false, true] {
            let target_runner = if retained_metadata {
                "11.28.12"
            } else {
                "11.28.6"
            };
            let target_config = config(&final_rules, target_runner);
            let mut final_package = json!({"resolution":{"integrity":"same"}});
            if retained_metadata {
                final_package["peerDependencies"] = json!({"leaf":"^0.5"});
            }
            let witness = json!({
                "overrides":final_rules,
                "packages": {
                    key:final_package,
                    "replacement@0.5.0":{"peerDependencies":{"host":"^1"}},
                    "host@1.0.0":{},
                },
                "snapshots":{
                    key:{"dependencies":{"leaf":"replacement@0.5.0(host@1.0.0)"}},
                    child:{"dependencies":{"host":"1.0.0"}},
                    "host@1.0.0":{},
                }
            });
            // A package-only record cannot witness the locally supplied
            // ordinary edge. The following full installation can.
            let package_only = json!({
                "overrides":final_rules,
                "packages":{key:{"resolution":{"integrity":"same"},"peerDependencies":{"leaf":"^0.5"}}},
                "snapshots":{}
            });
            for (materialized, source_has_peer) in [(true, false), (false, false), (false, true)] {
                // The reverse transition targets a recent native runner,
                // which retains the authored local fallback metadata.
                if source_has_peer && !retained_metadata {
                    continue;
                }
                let mut package = json!({"resolution":{"integrity":"same"}});
                if source_has_peer {
                    package["peerDependencies"] = json!({"leaf":"^0.5"});
                }
                let initial = if materialized {
                    json!({"optionalDependencies":{"leaf":"1.2.0"}})
                } else {
                    json!({})
                };
                let source = json!({
                    "overrides":source_rules,
                    "packages":{key:package},
                    "snapshots":{key:initial},
                });
                let docs = [&source, &package_only, &witness, &source];
                // For the source with exposed peer metadata, use a legacy
                // source and native target so the old rule context changes.
                let native_target = config(&final_rules, "12.21.0");
                let (before, after) = if source_has_peer {
                    (&old, &native_target)
                } else {
                    (&modern, &target_config)
                };
                let sources =
                    stage_sources(docs, [before, after, after, before], &witness, after, None);
                let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
                let mut previous = SnapshotProviders {
                    source: None,
                    providers: Default::default(),
                };
                let mut result = json!({});
                let expected_required =
                    BTreeMap::from([("leaf".into(), BTreeSet::from(["host".into()]))]);
                if materialized {
                    let mut repaired = package.clone();
                    let mut extended = BTreeSet::new();
                    let mut changes = DependencyChanges {
                        removed: BTreeSet::from(["leaf".into()]),
                        ..Default::default()
                    };
                    restore_exposed_peers(
                        key,
                        0,
                        &mut repaired,
                        &initial,
                        &mut result,
                        &mut previous,
                        &mut changes,
                        &mut extended,
                        &witness,
                        &sources,
                        &mut peers,
                    )
                    .unwrap();
                    assert_eq!(repaired, final_package);
                    assert_eq!(changes.changed, BTreeSet::from(["leaf".into()]));
                    assert!(changes.removed.is_empty());
                    assert_eq!(changes.added_peers, expected_required);
                    assert!(changes.unresolved.is_empty());
                } else {
                    let extended = extend_dependencies(
                        key,
                        0,
                        &mut result,
                        &mut previous,
                        &witness,
                        &sources,
                        &mut peers,
                    )
                    .unwrap();
                    assert_eq!(extended.changed, BTreeSet::from(["leaf".into()]));
                    assert_eq!(extended.required, expected_required);
                    assert_eq!(extended.suppressed_peers.contains("leaf"), source_has_peer);
                    assert_eq!(
                        extended.refreshed_peer_metadata.contains_key("leaf"),
                        retained_metadata
                    );
                    assert!(extended.exposed_peers.is_empty());
                }
                assert_eq!(result, witness["snapshots"][key]);
                assert_eq!(previous.providers["leaf"], "replacement@0.5.0(host@1.0.0)");
            }
        }
    }

    #[test]
    fn promoted_publication_without_retained_peer_metadata_remains_an_ordinary_edge() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let rules =
            json!({"consumer>leaf@> =1.0.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
        let configuration = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let modern = configuration("12.21.0");
        // Earlier runner predates recording local fallback metadata.
        let legacy = configuration("11.28.6");
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let source = json!({"overrides":rules,"packages":{
            key:{"resolution":{"integrity":integrity}},"replacement@0.5.0":{}
        },"snapshots":{key:{},"replacement@0.5.0":{}}});
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},
            json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0"},"peerDependencies":{"leaf":"^0.5"},
              "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        let docs = [&source; 4];
        let sources = stage_sources(docs, [&modern; 4], &source, &legacy, Some(&registry));
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let mut result = json!({});
        let extended = extend_dependencies(
            key,
            0,
            &mut result,
            &mut previous,
            &source,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert!(extended.refreshed_peer_metadata.is_empty());
        assert!(extended.exposed_peers.is_empty());
        assert_eq!(result["dependencies"]["leaf"], "replacement@0.5.0");
    }

    #[test]
    fn promoted_dependencies_use_known_links_or_request_the_missing_release() {
        use crate::RegistryRequest;
        let config = WorkspaceConfig::default();
        let empty = json!({"packages":{},"snapshots":{}});
        let sources = stage_sources([&empty; 4], [&config; 4], &empty, &config, None);
        let mut peers = peer::Merger::new([Some(&empty), Some(&empty), Some(&empty)]);
        let previous = BTreeMap::new();
        assert_eq!(
            resolve_reconstructed_dependency(
                "consumer@1.0.0",
                "leaf",
                "link:local",
                &previous,
                &empty,
                &sources,
                &mut peers,
                None,
            )
            .unwrap(),
            ("link:local".into(), BTreeSet::new())
        );
        let error = resolve_reconstructed_dependency(
            "consumer@1.0.0",
            "leaf",
            "npm:replacement@0.5.0",
            &previous,
            &empty,
            &sources,
            &mut peers,
            None,
        )
        .unwrap_err();
        assert!(
            matches!(error,LockfileError::ResolutionRequired{request:Some(request),..}
            if matches!(request.as_ref(),RegistryRequest::Version{name,..} if name=="replacement"))
        );
    }

    #[test]
    fn locked_declaration_search_skips_invalid_patch_or_peer_evidence() {
        let config = WorkspaceConfig::default();
        let plain = "replacement@0.5.0";
        let opaque = "replacement@0.5.0(ffffffffffffffffffffffffffffffff)";
        let first = json!({"packages":{
            plain:{}, "leaf@1.0.0":{}
        },"snapshots":{plain:{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}});
        let malformed = json!({"packages":{plain:{"peerDependencies":{"host":"^1"}}},
            "snapshots":{opaque:{}}});
        let alternative = json!({"packages":{plain:{},"leaf@2.0.0":{}},
            "snapshots":{plain:{"dependencies":{"leaf":"2.0.0"}},"leaf@2.0.0":{}}});
        let docs = [&malformed, &first, &alternative, &alternative];
        let sources = stage_sources(docs, [&config; 4], &alternative, &config, None);
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let previous = BTreeMap::new();
        // Seed one selected branch's concrete body. A conflicting generated
        // identity must never overwrite that body when scanning alternatives.
        assert_eq!(
            peers.rebind(2, plain, &previous, &previous).as_deref(),
            Some(plain)
        );
        let selected = resolve_locked_declaration(
            "leaf",
            "npm:replacement@0.5.0",
            &previous,
            &alternative,
            &sources,
            &mut peers,
            Some(RecordedPin::Preferred(0, opaque)),
        )
        .unwrap();
        assert_eq!(selected.0, plain);
        assert_eq!(
            peers.rebound_snapshot(plain).unwrap().1,
            &alternative["snapshots"][plain]
        );

        // Two incomparable patch ranges match the release. Such candidates
        // are rejected rather than arbitrarily selecting either patch.
        let patches = json!({"patchedDependencies":{
            "replacement@>=0.1.0 <0.6.0":"hash-one",
            "replacement@>=0.4.0 <1.0.0":"hash-two"
        }});
        assert!(
            resolve_locked_declaration(
                "leaf",
                "npm:replacement@0.5.0",
                &previous,
                &patches,
                &sources,
                &mut peers,
                Some(RecordedPin::Preferred(1, plain)),
            )
            .is_none()
        );
    }

    #[test]
    fn removing_optional_or_promoted_edges_uses_the_final_role_witness() {
        let key = "consumer@1.0.0";
        let package = json!({"resolution":{"integrity":"same"}});
        let config = |rules: &Value, runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        // A source optional may be explicitly removed without exposing any
        // peer. A compatible final witness proves the already-removed edge
        // should remain absent, so no publication is needed.
        let rules = json!({"consumer>leaf@> =1.0.0":"-"});
        let modern = config(&rules, "12.21.0");
        let legacy = config(&rules, "11.28.12");
        let initial = json!({"optionalDependencies":{"leaf":"1.2.0"}});
        let source = json!({"overrides":rules,"packages":{key:package},"snapshots":{key:initial}});
        let target = json!({"overrides":rules,"packages":{key:package},"snapshots":{key:{}}});
        let docs = [&source, &target, &source, &source];
        let sources = stage_sources(
            docs,
            [&modern, &legacy, &modern, &modern],
            &target,
            &legacy,
            None,
        );
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let mut previous = SnapshotProviders {
            source: None,
            providers: Default::default(),
        };
        let mut result = json!({});
        let mut repaired = package.clone();
        let mut extended = BTreeSet::new();
        let mut changes = DependencyChanges {
            removed: BTreeSet::from(["leaf".into()]),
            ..Default::default()
        };
        restore_exposed_peers(
            key,
            0,
            &mut repaired,
            &initial,
            &mut result,
            &mut previous,
            &mut changes,
            &mut extended,
            &target,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert_eq!(repaired, package);
        assert_eq!(result, json!({}));
        assert_eq!(changes.removed, BTreeSet::from(["leaf".into()]));
        assert!(
            changes.changed.is_empty() && changes.changed_peers.is_empty() && extended.is_empty()
        );

        // The old runner promoted a peer into an ordinary dependency,
        // without retaining peer metadata. The final runner keeps its
        // authored peer range. Its new binding must be scoped afresh.
        let old_rules =
            json!({"consumer>leaf@> =1.0.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
        let new_rules = json!({"consumer>leaf@1.2.0":"-"});
        for runner in ["11.28.6", "11.28.12"] {
            let before = config(&old_rules, runner);
            let mut package = package.clone();
            if runner == "11.28.12" {
                package["peerDependencies"] = json!({"leaf":"^0.5"});
                package["peerDependenciesMeta"] = json!({"leaf":{"optional":true}});
            }
            let after = config(&new_rules, "12.21.0");
            let initial = json!({"dependencies":{"leaf":"replacement@0.5.0"}});
            let source = json!({"overrides":old_rules,"packages":{key:package,"replacement@0.5.0":{}},"snapshots":{key:initial,"replacement@0.5.0":{}}});
            let mut target_package = package.clone();
            target_package["peerDependencies"] = json!({"leaf":"^0.5"});
            target_package["peerDependenciesMeta"] = json!({"leaf":{"optional":true}});
            let target =
                json!({"overrides":new_rules,"packages":{key:target_package},"snapshots":{key:{}}});
            let docs = [&source, &target, &source, &source];
            let sources = stage_sources(
                docs,
                [&before, &after, &before, &before],
                &target,
                &after,
                None,
            );
            let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
            let mut previous = SnapshotProviders {
                source: None,
                providers: Default::default(),
            };
            let mut result = initial.clone();
            let extended = extend_dependencies(
                key,
                0,
                &mut result,
                &mut previous,
                &target,
                &sources,
                &mut peers,
            )
            .unwrap();
            assert_eq!(result, json!({}));
            assert_eq!(
                extended.exposed_peers,
                BTreeMap::from([("leaf".into(), ("^0.5".into(), true))])
            );
            assert_eq!(extended.removed_peers, BTreeSet::from(["leaf".into()]));
        }
    }

    #[test]
    fn opaque_full_snapshot_key_is_preserved_without_parent_identity() {
        // Snapshot lookup also supports direct artifact references. An
        // opaque full key has no package name/version on which to evaluate
        // parent-qualified overrides; preserve its already recorded body.
        let key = "https://example.org/archive.tgz";
        let package = json!({"resolution":{"tarball":key}});
        let body = json!({"dependencies":{"leaf":"1.0.0"}});
        let old = json!({"packages":{key:package,"leaf@1.0.0":{}},"snapshots":{key:body,"leaf@1.0.0":{}}});
        let new = json!({"overrides":{"consumer>leaf":"2.0.0"}});
        let old_cfg = WorkspaceConfig::default();
        let new_cfg = WorkspaceConfig::from_pnpm(&new).unwrap();
        let docs = [&old; 4];
        let sources = stage_sources(docs, [&old_cfg; 4], &new, &new_cfg, None);
        let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
        let repaired =
            super::super::repair_snapshot(key, 0, &body, &package, &new, &sources, &mut peers)
                .unwrap();
        assert_eq!(repaired.body, body);
        assert_eq!(repaired.package, package);
        assert!(!repaired.extended);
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
                let mut body = json!({});
                let mut previous = SnapshotProviders {
                    source: None,
                    providers: Default::default(),
                };
                let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
                let mut extended = BTreeSet::new();
                restore_exposed_peers(
                    key,
                    0,
                    &mut repaired,
                    &initial,
                    &mut body,
                    &mut previous,
                    &mut changes,
                    &mut extended,
                    &legacy,
                    &sources,
                    &mut peers,
                )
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
    fn runner_role_policy_matches_publication_for_omitted_and_materialized_optionals() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let huge = "1.0.900719925474100";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let releases = ["1.2.0", huge];
        let cases = [
            (
                json!({"consumer>leaf":huge}),
                false,
                false,
                ["11.28.12", "12.21.0"],
                [Some(huge), None],
            ),
            (
                json!({"consumer>leaf@^0.5":huge}),
                true,
                false,
                ["12.15.0", "12.18.0"],
                [None, Some("1.2.0")],
            ),
            (
                json!({"consumer>leaf@^0.5":"npm:replacement@0.5.0"}),
                true,
                false,
                ["12.15.0", "12.18.0"],
                [Some("replacement@0.5.0"), Some("1.2.0")],
            ),
            (
                json!({"consumer>leaf":huge}),
                false,
                true,
                ["11.28.12", "12.21.0"],
                [None, None],
            ),
            (
                json!({"consumer>leaf":"1.2.0"}),
                false,
                false,
                ["11.28.12", "12.21.0"],
                [Some("1.2.0"), Some("1.2.0")],
            ),
        ];
        for (rules, peer_declared, bundled, runners, expected) in cases {
            let mut raw = json!({"name":"consumer","version":"1.0.0",
                "optionalDependencies":{"leaf":"1.2.0"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
            if peer_declared {
                raw["peerDependencies"] = json!({"leaf":"^0.5"});
            }
            if bundled {
                raw["bundledDependencies"] = json!(["leaf"]);
            }
            let mut registry = RegistryMetadata::default();
            registry
                .insert(
                    &RegistryRequest::Manifest {
                        name: "consumer".into(),
                        version: "1.0.0".into(),
                    },
                    raw,
                    "https://example.org/",
                    false,
                )
                .unwrap();
            let config = |runner: &str| {
                WorkspaceConfig::from_pnpm_version(
                    &json!({"overrides":rules}),
                    &runner.parse().unwrap(),
                )
                .unwrap()
            };
            let configs = runners.map(config);
            let package = json!({"resolution":{"integrity":integrity}});
            for (from, to) in [(0, 1), (1, 0)] {
                let initial = expected[from].map_or(
                    json!({}),
                    |pin| json!({"optionalDependencies":{"leaf":pin}}),
                );
                let mut source = json!({"overrides":rules, "packages":{key:package,"replacement@0.5.0":{}},
                    "snapshots":{key:initial,"replacement@0.5.0":{}}});
                for release in releases {
                    source["packages"][format!("leaf@{release}")] = json!({});
                    source["snapshots"][format!("leaf@{release}")] = json!({});
                }
                let sources = stage_sources(
                    [&source; 4],
                    [&configs[from]; 4],
                    &source,
                    &configs[to],
                    Some(&registry),
                );
                let mut peers = peer::Merger::new([Some(&source); 3]);
                let repaired = super::super::repair_snapshot(
                    key, 0, &initial, &package, &source, &sources, &mut peers,
                )
                .unwrap();
                let actual = repaired.body["optionalDependencies"]["leaf"].as_str();
                assert_eq!(
                    actual, expected[to],
                    "{rules} {} -> {}",
                    runners[from], runners[to]
                );
                assert!(repaired.package["peerDependencies"].get("leaf").is_none());
            }
        }
    }

    #[test]
    fn unconditional_removal_of_unbound_peer_never_requires_publication() {
        let key = "consumer@1.0.0";
        let package = json!({"peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"11.28.12".parse().unwrap()).unwrap();
        let final_doc = json!({"overrides":{"leaf":"-"}});
        let after =
            WorkspaceConfig::from_pnpm_version(&final_doc, &"12.21.0".parse().unwrap()).unwrap();
        let source = json!({"packages":{key:package},"snapshots":{key:{}}});
        let sources = stage_sources([&source; 4], [&before; 4], &final_doc, &after, None);
        let mut peers = peer::Merger::new([Some(&source); 3]);
        let repaired = super::super::repair_snapshot(
            key,
            0,
            &json!({}),
            &package,
            &final_doc,
            &sources,
            &mut peers,
        )
        .unwrap();
        assert_eq!(repaired.package, json!({}));
        assert_eq!(repaired.body, json!({}));
    }

    #[test]
    fn unconditional_wildcard_peer_retirement_distinguishes_authored_and_implicit_peers() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"9.15.9".parse().unwrap()).unwrap();
        // A wildcard range with no optional metadata is an authored peer.
        // Two matching unconditional target rules can compete, with removal
        // selected under the final runner even though not every rule removes.
        for optional in [false, true] {
            let mut package =
                json!({"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"*"}});
            if optional {
                package["peerDependenciesMeta"] = json!({"leaf":{"optional":true}});
            }
            let source = json!({"packages":{key:package},"snapshots":{key:{}}});
            for (runner, final_doc) in [
                (
                    "10.34.9",
                    json!({"overrides":{"consumer@^1>leaf":"^2","consumer@1.x>leaf":"-"}}),
                ),
                (
                    "12.21.0",
                    json!({"overrides":{"consumer@^1>leaf":"-","consumer@1.x>leaf":"^2"}}),
                ),
            ] {
                let after =
                    WorkspaceConfig::from_pnpm_version(&final_doc, &runner.parse().unwrap())
                        .unwrap();
                let rules = Overrides::new(&final_doc, &after);
                assert_eq!(
                    rules
                        .select(
                            &json!({"name":"consumer","version":"1.0.0"}),
                            "leaf",
                            "*",
                            None
                        )
                        .unwrap(),
                    Some("-")
                );
                let run = |registry: Option<&RegistryMetadata>| {
                    let sources =
                        stage_sources([&source; 4], [&before; 4], &final_doc, &after, registry);
                    let mut peers = peer::Merger::new([Some(&source); 3]);
                    super::super::repair_snapshot(
                        key,
                        0,
                        &json!({}),
                        &package,
                        &final_doc,
                        &sources,
                        &mut peers,
                    )
                };
                if optional && runner == "10.34.9" {
                    // A metadata-only optional wildcard peer has a different
                    // meaning on this older runner; the lock alone cannot say
                    // which declaration was authored.
                    assert!(
                        matches!(run(None),Err(LockfileError::ResolutionRequired {request:Some(request),..})
                        if matches!(request.as_ref(),RegistryRequest::Manifest{name,..} if name=="consumer"))
                    );
                    for authored in [false, true] {
                        let mut raw = json!({"name":"consumer","version":"1.0.0",
                            "peerDependenciesMeta":{"leaf":{"optional":true}},
                            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
                        if authored {
                            raw["peerDependencies"] = json!({"leaf":"*"});
                        }
                        let mut registry = RegistryMetadata::default();
                        registry
                            .insert(
                                &RegistryRequest::Manifest {
                                    name: "consumer".into(),
                                    version: "1.0.0".into(),
                                },
                                raw,
                                "https://example.org/",
                                false,
                            )
                            .unwrap();
                        let repaired = run(Some(&registry)).unwrap();
                        assert_eq!(repaired.body, json!({}));
                        assert_eq!(
                            repaired.package["peerDependencies"]["leaf"].as_str(),
                            (!authored).then_some("*")
                        );
                    }
                } else {
                    let repaired = run(None).unwrap();
                    assert_eq!(repaired.body, json!({}));
                    assert_eq!(
                        repaired.package,
                        json!({"resolution":{"integrity":integrity}})
                    );
                }
            }
        }
    }

    #[test]
    fn enabling_fresh_optional_exclusion_can_unmask_a_bundled_peer() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let initial = json!({"ignoredOptionalDependencies":["leaf"]});
        let final_doc = json!({"ignoredOptionalDependencies":["leaf"],
            "overrides":{"consumer>leaf":"1.0.900719925474100"}});
        let before =
            WorkspaceConfig::from_pnpm_version(&initial, &"12.4.0".parse().unwrap()).unwrap();
        let after =
            WorkspaceConfig::from_pnpm_version(&final_doc, &"12.21.0".parse().unwrap()).unwrap();
        let package = json!({"resolution":{"integrity":integrity},"bundledDependencies":["leaf"]});
        let mut source = initial;
        source["packages"][key] = package.clone();
        source["snapshots"][key] = json!({});
        let mut expected = package.clone();
        expected["peerDependencies"] = json!({"leaf":"^0.5"});
        expected["peerDependenciesMeta"] = json!({"leaf":{"optional":true}});
        let mut witness = final_doc.clone();
        witness["packages"][key] = expected.clone();
        witness["snapshots"][key] = json!({});
        let request = RegistryRequest::Manifest {
            name: "consumer".into(),
            version: "1.0.0".into(),
        };
        let mut registry = RegistryMetadata::default();
        registry.insert(&request, json!({"name":"consumer","version":"1.0.0",
            "optionalDependencies":{"leaf":"^1"},"bundledDependencies":["leaf"],
            "peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}), "https://example.org/", false).unwrap();
        for (third, third_config, publication) in [
            (&source, &before, None),
            (&witness, &after, None),
            (&source, &before, Some(&registry)),
        ] {
            let docs = [&source, &source, third, &source];
            let sources = stage_sources(
                docs,
                [&before, &before, third_config, &before],
                &final_doc,
                &after,
                publication,
            );
            let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
            let body = json!({});
            let repaired = super::super::repair_snapshot(
                key, 0, &body, &package, &final_doc, &sources, &mut peers,
            );
            if third_config == &before && publication.is_none() {
                assert!(
                    matches!(repaired,Err(LockfileError::ResolutionRequired{request:Some(actual),..}) if *actual==request)
                );
            } else {
                let repaired = repaired.unwrap();
                assert_eq!(repaired.package, expected);
                assert_eq!(repaired.body, body);
            }
        }
    }

    #[test]
    fn published_peer_range_refresh_retains_compatible_external_binding() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0(leaf@1.2.0)";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"12.15.0".parse().unwrap()).unwrap();
        let final_doc = json!({"overrides":{"consumer>leaf":"^1.1"}});
        let after =
            WorkspaceConfig::from_pnpm_version(&final_doc, &"12.18.0".parse().unwrap()).unwrap();
        let package =
            json!({"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^1"}});
        let body = json!({"dependencies":{"leaf":"1.2.0"}});
        let source = json!({"packages":{"consumer@1.0.0":package,"leaf@1.2.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{key:body,"leaf@1.2.0":{}}});
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},json!({"name":"consumer","version":"1.0.0",
            "peerDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        let sources = stage_sources(
            [&source; 4],
            [&before; 4],
            &final_doc,
            &after,
            Some(&registry),
        );
        let mut peers = peer::Merger::new([Some(&source), Some(&source), Some(&source)]);
        let repaired = super::super::repair_snapshot(
            key, 0, &body, &package, &final_doc, &sources, &mut peers,
        )
        .unwrap();
        let mut expected = package;
        expected["peerDependencies"]["leaf"] = json!("^1.1");
        assert_eq!(repaired.package, expected);
        assert_eq!(repaired.body, body);
        assert!(repaired.peers.unresolved.is_empty());
        assert!(repaired.peers.required.is_empty());
    }

    #[test]
    fn optional_omission_does_not_prove_absence_of_a_previously_removed_peer() {
        use crate::{RegistryMetadata, RegistryRequest};
        let key = "consumer@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let before = json!({"overrides":{"consumer>leaf":"-"}});
        for (ignored, authored_optional, expected_peer) in [
            (true, true, true),
            (false, false, true),
            (false, true, false),
        ] {
            let mut before = before.clone();
            let mut after = if ignored {
                json!({})
            } else {
                json!({"overrides":{"consumer>leaf":"1.0.900719925474100"}})
            };
            if ignored {
                before["ignoredOptionalDependencies"] = json!(["leaf"]);
                after["ignoredOptionalDependencies"] = json!(["leaf"]);
            }
            let old =
                WorkspaceConfig::from_pnpm_version(&before, &"11.28.12".parse().unwrap()).unwrap();
            let modern =
                WorkspaceConfig::from_pnpm_version(&after, &"12.21.0".parse().unwrap()).unwrap();
            let package = json!({"resolution":{"integrity":integrity}});
            let mut source = before;
            source["packages"][key] = package.clone();
            source["snapshots"][key] = json!({});
            let mut witness = after.clone();
            witness["packages"][key] = package.clone();
            witness["snapshots"][key] = json!({});
            if expected_peer {
                witness["packages"][key]["peerDependencies"] = json!({"leaf":"^0.5"});
                witness["packages"][key]["peerDependenciesMeta"] =
                    json!({"leaf":{"optional":true}});
            }
            let mut publication = json!({"name":"consumer","version":"1.0.0",
                "peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}},
                "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
            if authored_optional {
                publication["optionalDependencies"] = json!({"leaf":"^1"});
            }
            let request = RegistryRequest::Manifest {
                name: "consumer".into(),
                version: "1.0.0".into(),
            };
            let mut registry = RegistryMetadata::default();
            registry
                .insert(&request, publication, "https://example.org/", false)
                .unwrap();
            for (third, third_config, registry) in [
                (&source, &old, None),
                (&witness, &modern, None),
                (&source, &old, Some(&registry)),
            ] {
                let docs = [&source, &source, third, &source];
                let sources = stage_sources(
                    docs,
                    [&old, &old, third_config, &old],
                    &after,
                    &modern,
                    registry,
                );
                let mut previous = SnapshotProviders {
                    source: None,
                    providers: Default::default(),
                };
                let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
                let mut body = json!({});
                let result = extend_dependencies(
                    key,
                    0,
                    &mut body,
                    &mut previous,
                    &after,
                    &sources,
                    &mut peers,
                );
                if registry.is_none() && third_config == &old {
                    assert!(
                        matches!(result, Err(LockfileError::ResolutionRequired{request:Some(actual),..}) if *actual==request)
                    );
                } else {
                    let extended = result.unwrap();
                    assert_eq!(
                        extended.exposed_peers.get("leaf"),
                        expected_peer.then_some(&("^0.5".into(), true))
                    );
                    assert_eq!(body, json!({}));
                    assert!(extended.changed.is_empty());
                }
            }
        }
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
    fn bound_peer_edges_do_not_prove_an_extension_is_shadowed() {
        let key = "consumer@1.0.0";
        let before = WorkspaceConfig::default();
        let final_config = WorkspaceConfig::from_pnpm(
            &json!({"packageExtensions":{"consumer@1":{"dependencies":{"leaf":"1.0.0"}}}}),
        )
        .unwrap();
        for group in ["dependencies", "optionalDependencies"] {
            let body = json!({(group):{"leaf":"1.2.0"}});
            let source = json!({"packages":{key:{"resolution":{"integrity":"same"},"peerDependencies":{"leaf":"^1"}}},
                "snapshots":{key:body}});
            let docs = [&source; 4];
            let sources = stage_sources(docs, [&before; 4], &source, &final_config, None);
            let mut previous = SnapshotProviders {
                source: None,
                providers: Default::default(),
            };
            let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
            let mut actual = body.clone();
            let result = extend_dependencies(
                key,
                0,
                &mut actual,
                &mut previous,
                &source,
                &sources,
                &mut peers,
            );
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                "{group}"
            );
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
