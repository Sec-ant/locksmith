//! Apply final overrides, extensions and patches to a selected snapshot.
mod declarations;
use super::{
    GraphSources, PeerChanges, PeerRequirements, RepairedSnapshot, peer_names,
    unresolvable_optional_release,
};
use crate::{
    LockfileError, Value, model::error::missing, model::graph, model::pin,
    model::workspace_links::same_link_target, peer,
};
use declarations::{extend_dependencies, repair_peer_declarations};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, cell::OnceCell};

/// pnpm strips literal trailing URL groups from packages keys. When an
/// identity would lose part of the URL during rebinding, only the exact
/// peer-free, unpatched instance can be retained. Other URLs use normal
/// peer and patch resolution.
fn literal_url_reusable(
    name: &str,
    desired: &str,
    key: &str,
    source: &Value,
    unpatched: bool,
) -> Option<bool> {
    if !key.ends_with(')') || !crate::model::catalog::is_tarball_url(desired) {
        return None;
    }
    let base = crate::model::catalog::tarball_snapshot_key(name, desired, key)?;
    (pin::package_key(&base) != base).then(|| {
        key == base
            && unpatched
            && peer_names(source, key).is_empty()
            && graph::snapshot_key(
                name,
                &pin::reference(name, key),
                graph::section(source, "snapshots"),
            ) == key
    })
}

struct SnapshotProviders<'a> {
    source: Option<(usize, &'a str)>,
    providers: BTreeMap<String, String>,
}

impl SnapshotProviders<'_> {
    fn resolve(&mut self, peers: &mut peer::Merger<'_>) -> &mut BTreeMap<String, String> {
        // Recovering an opaque peer identity can require a hash search. Edges
        // that retain their locked references never need the enclosing scope.
        if let Some((side, key)) = self.source.take()
            && let Some(inherited) = peers.binding_context(side, key, &BTreeMap::new())
        {
            for (name, value) in inherited {
                self.providers.entry(name).or_insert(value);
            }
        }
        &mut self.providers
    }
}

pub(super) fn repair_snapshot(
    key: &str,
    side: usize,
    body: &Value,
    package: &Value,
    metadata: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
) -> Result<RepairedSnapshot, LockfileError> {
    let unchanged = |package| RepairedSnapshot {
        body: body.clone(),
        package,
        peers: PeerChanges::default(),
        exposed_peers: BTreeSet::new(),
        extended: false,
    };
    if snapshot_materialized(side, body, sources, peers)
        || materialized_migration_witness(key, side, body, package, sources, peers)
    {
        return Ok(unchanged(package.clone()));
    }
    let mut previous = snapshot_providers(key, side, body)?;
    let Some((parent_name, parent_version)) =
        pin::manifest_identity(pin::package_key(key), package)
    else {
        return Ok(unchanged(package.clone()));
    };
    let mut result = body.clone();
    let declarations::ExtendedDependencies {
        changed: mut extended,
        required: added_peers,
        suppressed_peers,
        removed_peers,
        exposed_peers,
        reconciled_peers,
        refreshed_peer_metadata,
    } = extend_dependencies(
        key,
        side,
        &mut result,
        &mut previous,
        metadata,
        sources,
        peers,
    )?;
    let (mut package, mut changed_peers) =
        repair_peer_declarations(key, side, package, body, &reconciled_peers, sources)?;
    for name in suppressed_peers {
        for group in ["peerDependencies", "peerDependenciesMeta"] {
            graph::remove_from_section(&mut package, group, &name);
        }
        changed_peers.insert(name);
    }
    let mut changes = DependencyChanges {
        changed: extended.clone(),
        added_peers,
        changed_peers,
        removed: removed_peers,
        ..DependencyChanges::default()
    };
    for (name, (range, optional)) in exposed_peers {
        declarations::expose_peer(&mut package, &mut changes, &name, range, optional);
    }
    for (name, (range, optional)) in refreshed_peer_metadata {
        declarations::record_peer_metadata(&mut package, &name, range, optional);
    }
    let repair = SnapshotRepair {
        key,
        side,
        package: &package,
        metadata,
        sources,
        parent_name,
        parent_version,
        parent: json!({"name": parent_name, "version": parent_version}),
    };
    let ignores_optional = sources.final_rules.optional_exclusion()?;
    for group in SNAPSHOT_DEPENDENCIES {
        for (name, value) in graph::section(body, group).into_iter().flatten() {
            if extended.contains(name) || changes.removed.contains(name) {
                continue;
            }
            let reference = value.as_str().expect("checked reference");
            repair.update_edge(
                SnapshotEdge {
                    group,
                    name,
                    reference,
                },
                &mut result,
                &mut previous,
                &mut changes,
                &ignores_optional,
                peers,
            )?;
        }
    }
    declarations::restore_exposed_peers(
        key,
        side,
        &mut package,
        body,
        &mut result,
        &mut previous,
        &mut changes,
        &mut extended,
        metadata,
        sources,
        peers,
    )?;
    let repair = SnapshotRepair {
        key,
        side,
        package: &package,
        metadata,
        sources,
        parent_name,
        parent_version,
        parent: json!({"name": parent_name, "version": parent_version}),
    };
    let retired = declarations::retirement_candidates(
        &package,
        &changes,
        body,
        &result,
        sources.inputs[side].document,
    );
    let mut exposed_peers = std::mem::take(&mut changes.exposed_peers);
    exposed_peers.retain(|name| graph::dependency(&result, name).is_none());
    let changes =
        repair.finish_peer_changes(&result, &mut previous, changes, &extended, retired, peers)?;
    Ok(RepairedSnapshot {
        body: result,
        package,
        peers: changes,
        exposed_peers,
        extended: !extended.is_empty(),
    })
}

const SNAPSHOT_DEPENDENCIES: [&str; 2] = ["dependencies", "optionalDependencies"];

// During migration, the preferred baseline can contain the exact snapshot
// and package already installed under the final configuration. Reuse that
// independent witness without reinterpreting an unchanged pair of records.
fn materialized_migration_witness(
    key: &str,
    side: usize,
    body: &Value,
    package: &Value,
    sources: &GraphSources<'_>,
    peers: &peer::Merger<'_>,
) -> bool {
    sources.prefer_baseline
        && sources.order.into_iter().any(|candidate| {
            let input = &sources.inputs[candidate];
            candidate != side
                && input.matches_configuration
                && input.unchanged_rules
                && input.compatibility.unchanged(key)
                && input.document["snapshots"].get(key) == Some(body)
                && input.document["packages"].get(pin::package_key(key)) == Some(package)
                && snapshot_materialized(candidate, body, sources, peers)
        })
}

fn snapshot_materialized(
    side: usize,
    body: &Value,
    sources: &GraphSources<'_>,
    peers: &peer::Merger<'_>,
) -> bool {
    let source_snapshots =
        graph::section(sources.inputs[side].document, "snapshots").expect("source snapshots");
    sources.inputs[side].unchanged_rules
        && sources.inputs[side].matches_configuration
        && SNAPSHOT_DEPENDENCIES.into_iter().all(|group| {
            graph::section(body, group)
                .into_iter()
                .flatten()
                .all(|(name, value)| {
                    let Some(reference) = value.as_str() else {
                        return false;
                    };
                    if reference.starts_with("link:") {
                        return true;
                    }
                    let key = graph::snapshot_key(name, reference, Some(source_snapshots));
                    source_snapshots.contains_key(&key) || peers.has_generated(&key)
                })
        })
}

fn snapshot_providers<'a>(
    key: &'a str,
    side: usize,
    body: &Value,
) -> Result<SnapshotProviders<'a>, LockfileError> {
    let mut previous = SnapshotProviders {
        source: Some((side, key)),
        providers: BTreeMap::new(),
    };
    for group in SNAPSHOT_DEPENDENCIES {
        for (name, value) in graph::section(body, group).into_iter().flatten() {
            let reference = value
                .as_str()
                .ok_or_else(|| missing(&["snapshots", key, name], "expected reference"))?;
            previous.providers.insert(name.clone(), reference.into());
        }
    }
    Ok(previous)
}

struct SnapshotRepair<'a, 'graph> {
    key: &'a str,
    side: usize,
    package: &'a Value,
    metadata: &'a Value,
    sources: &'a GraphSources<'graph>,
    parent_name: &'a str,
    parent_version: &'a str,
    parent: Value,
}

#[derive(Clone, Copy)]
struct SnapshotEdge<'a> {
    group: &'a str,
    name: &'a str,
    reference: &'a str,
}

#[derive(Default)]
struct DependencyChanges {
    exposed_peers: BTreeSet<String>,
    changed: BTreeSet<String>,
    changed_peers: BTreeSet<String>,
    removed: BTreeSet<String>,
    omitted_optional: BTreeSet<String>,
    unresolved: BTreeSet<String>,
    added_peers: PeerRequirements,
    changed_contexts: PeerRequirements,
}

#[derive(Clone, Copy)]
enum ReplacementMode<'a> {
    Override(&'a str),
    PatchOnly,
    SameRelease,
}

struct ReplacementCandidate<'a> {
    side: usize,
    key: pin::SnapshotKey<&'a str>,
    hash: Option<&'a str>,
    bindings: BTreeMap<String, String>,
    affected: BTreeSet<String>,
    required: BTreeSet<String>,
}

impl ReplacementCandidate<'_> {
    fn rebind(
        self,
        name: &str,
        previous: &BTreeMap<String, String>,
        changes: &mut DependencyChanges,
        peers: &mut peer::Merger<'_>,
    ) -> Option<String> {
        let key =
            peers.recontextualize_source(self.side, self.key.as_str(), &self.bindings, previous)?;
        let patched = peers.repatch(self.side, &key, self.hash)?;
        if !self.affected.is_empty() {
            changes.changed_contexts.insert(name.into(), self.affected);
        }
        if !self.required.is_empty() {
            changes.added_peers.insert(name.into(), self.required);
        }
        Some(pin::reference(name, &patched))
    }
}

impl SnapshotRepair<'_, '_> {
    // A registry range on a peer is checked against the installed provider.
    // A matching local archive can therefore retain its concrete source.
    fn file_peer_matches(&self, name: &str, reference: &str, instance: &str, range: &str) -> bool {
        if pin::file_pin(name, reference).is_none() {
            return false;
        }
        let doc = self.sources.inputs[self.side].document;
        let release = pin::package_key(instance);
        let provider =
            graph::PeerProvider::from_snapshot(name, release, &doc["packages"][release], |_| None);
        let parsed = provider.parsed();
        let config = self.sources.configuration;
        let (target, wanted) = config.registry_request(name, range);
        let mode = crate::PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
        provider.name == target
            && provider.version(parsed.as_ref()).is_some_and(|version| {
                crate::peer::range::PeerRange::new(wanted, mode).accepts_provider(
                    wanted,
                    version,
                    parsed.as_ref(),
                    provider.local_tarball,
                ) == Some(true)
            })
    }

    fn expected<'a>(
        &'a self,
        edge: SnapshotEdge<'a>,
        own_peer: bool,
        peer_changed: bool,
        ignores_optional: &impl Fn(&str) -> bool,
    ) -> Result<Option<Cow<'a, str>>, LockfileError> {
        let Self {
            key,
            side,
            package,
            metadata,
            sources,
            parent_name,
            parent_version,
            ..
        } = *self;
        let SnapshotEdge {
            group,
            name,
            reference,
        } = edge;
        let after = sources
            .final_rules
            .relevant(name, parent_name, parent_version);
        let needs_group = after.iter().any(|rule| rule.requires_authored_group());
        let expected = if peer_changed {
            Some(Cow::Borrowed(
                package["peerDependencies"][name]
                    .as_str()
                    .expect("peer declaration"),
            ))
        } else if own_peer || needs_group {
            Some(Cow::Borrowed(pin::package_or_link(reference)))
        } else {
            sources.unqualified_rules.apply(
                &self.parent,
                ".",
                name,
                pin::package_or_link(reference),
                None,
            )?
        };
        if own_peer {
            return Ok(expected);
        }
        // A fixed replacement of a local path is independent of both its old
        // spelling and a donor snapshot's recorded edge.
        if (reference.starts_with("link:")
            || expected
                .as_deref()
                .is_some_and(|target| target.starts_with("link:")))
            && crate::model::manifest::OverrideTarget::all_unconditional(&after)
        {
            return sources
                .final_rules
                .apply(&self.parent, ".", name, reference, Some(group));
        }
        let before = sources.inputs[side]
            .rules
            .relevant(name, parent_name, parent_version);
        // Changing one local path to another requires evidence for the
        // specific destination. Competing conditional replacements need
        // the published declaration to decide which one actually applied.
        let admits_witness = |locked: &str| {
            if !locked.starts_with("link:") {
                return true;
            }
            let mut applicable = after
                .iter()
                .filter(|rule| !rule.excludes_group(group))
                .peekable();
            applicable.peek().is_some()
                && applicable.all(|rule| {
                    rule.value
                        .as_str()
                        .is_some_and(|target| same_link_target(target, locked))
                })
        };
        if sources.inputs[side].rules.same_applicable_rules(
            &sources.final_rules,
            name,
            parent_name,
            parent_version,
        ) && (admits_witness(reference)
            || !after.iter().any(|rule| {
                !rule.excludes_group(group)
                    && rule
                        .value
                        .as_str()
                        .is_some_and(|spec| spec.starts_with("link:"))
            }))
        {
            return Ok(expected);
        }
        // The same package release in another peer context can
        // witness this dependency under the final overrides.
        // This reuses a proven resolution without inferring its
        // original declaration from its locked version.
        let mut witnesses = sources
            .candidates()
            .get(parent_name)
            .into_iter()
            .flatten()
            .filter(|(source, candidate)| {
                parent_version.parse::<node_semver::Version>().is_ok()
                    && candidate.package().as_str() == pin::package_key(key)
                    && sources.inputs[*source]
                        .document
                        .get("packages")
                        .and_then(|v| v.get(candidate.package().into_str()))
                        .and_then(|v| v.get("resolution"))
                        == package.get("resolution")
                    && sources.authorized_patch(candidate.as_str(), metadata)
                    && sources.inputs[*source].rules.same_applicable_rules(
                        &sources.final_rules,
                        name,
                        parent_name,
                        parent_version,
                    )
            });
        let locked_reference = witnesses.clone().find_map(|(source, candidate)| {
            sources.inputs[*source]
                .document
                .get("snapshots")?
                .get(candidate.as_str())?
                .get(group)?
                .get(name)?
                .as_str()
                .filter(|reference| admits_witness(reference))
        });
        if let Some(reference) = locked_reference {
            let Some(locator) = pin::SnapshotLocator::from_raw(reference) else {
                return Ok(Some(Cow::Borrowed(reference)));
            };
            let version = pin::package_key(locator.as_str());
            return Ok(Some(if version.rsplit_once('@').is_some() {
                Cow::Owned(format!("npm:{version}"))
            } else {
                Cow::Borrowed(version)
            }));
        }
        if let Some(declaration) = witnesses.find_map(|(source, candidate)| {
            let addition = sources.inputs[*source]
                .compatibility
                .additions(candidate.as_str())
                .iter()
                .find(|addition| addition.group == group && addition.name == name)?;
            let body = &sources.inputs[*source].document["snapshots"][candidate.as_str()];
            if sources.inputs[*source].document["packages"][candidate.package().into_str()]
                .get("peerDependencies")
                .is_some_and(|peers| peers.get(name).is_some())
                || (group == "dependencies"
                    && body
                        .get("optionalDependencies")
                        .is_some_and(|deps| deps.get(name).is_some()))
                || (group == "optionalDependencies" && ignores_optional(name))
            {
                return None;
            }
            Some(addition.specifier)
        }) {
            // The final extension supplies a declaration when an
            // unmodified source proves the package did not declare
            // this dependency itself. Existing locked edges win.
            return sources
                .final_rules
                .apply(&self.parent, ".", name, declaration, Some(group));
        }
        let reason = if before
            .iter()
            .chain(&after)
            .any(|rule| rule.is_conditional())
        {
            "original dependency declaration is required to evaluate a changed qualified override"
        } else if !before.is_empty() && after.is_empty() {
            "original dependency declaration is required after removing an override"
        } else {
            // Every relevant target selector is unconditional here. Use
            // the complete final rule context, including parent-qualified
            // rules, rather than the provisional unqualified replacement.
            return sources.final_rules.apply(
                &self.parent,
                ".",
                name,
                pin::package_or_link(reference),
                None,
            );
        };
        use super::published::{ExposedDependency, KnownDependencyRole};
        match super::published::effective_role(sources, package, key, name, reason)? {
            KnownDependencyRole::Absent => Ok(None),
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group: recorded,
                specifier,
                ..
            }) if recorded == group => {
                let selected = super::published::selected_tag(
                    sources.registry,
                    sources.configuration,
                    &["snapshots", key, name],
                    name,
                    &specifier,
                )?;
                Ok(Some(Cow::Owned(selected.unwrap_or(specifier))))
            }
            // Runner transitions retire the old optional edge before the
            // existing restoration stage exposes its newly effective peer.
            KnownDependencyRole::Present(_)
                if group == "optionalDependencies"
                    && sources
                        .final_rules
                        .unrecorded_runner_overrides(
                            &sources.inputs[side].rules,
                            parent_name,
                            parent_version,
                            &Value::Null,
                        )
                        .contains(&name) =>
            {
                Ok(None)
            }
            _ => Err(missing(
                &["snapshots", key, name],
                "effective dependency role differs from the selected snapshot group",
            )),
        }
    }

    fn ordinary_link_proven(
        &self,
        edge: SnapshotEdge<'_>,
        target: &str,
    ) -> Result<bool, LockfileError> {
        let SnapshotEdge {
            group,
            name,
            reference,
        } = edge;
        if reference.starts_with("link:")
            || self
                .sources
                .final_rules
                .fixed_link_target(self.parent_name, self.parent_version, name)?
                .as_deref()
                .is_some_and(|fixed| same_link_target(fixed, target))
        {
            return Ok(true);
        }
        use super::published::{ExposedDependency, KnownDependencyRole};
        let role = super::published::effective_role(
            self.sources,
            self.package,
            self.key,
            name,
            "the published dependency role is required to install a projected workspace link",
        )?;
        Ok(matches!(
            role,
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group: recorded,
                specifier,
                peer_metadata: None,
            }) if recorded == group && same_link_target(&specifier, target)
        ))
    }

    fn update_edge(
        &self,
        edge: SnapshotEdge<'_>,
        result: &mut Value,
        previous: &mut SnapshotProviders<'_>,
        changes: &mut DependencyChanges,
        ignores_optional: &impl Fn(&str) -> bool,
        peers: &mut peer::Merger<'_>,
    ) -> Result<(), LockfileError> {
        let Self {
            key,
            package,
            metadata,
            sources,
            ..
        } = *self;
        let SnapshotEdge {
            group,
            name,
            reference,
        } = edge;
        let own_peer = package
            .get("peerDependencies")
            .and_then(|v| v.get(name))
            .is_some();
        let mut expected = self.expected(
            edge,
            own_peer,
            changes.changed_peers.contains(name),
            ignores_optional,
        )?;
        // Omission depends on the final effective selector, whether it came
        // from a fixed override, a publication, or a locked final witness.
        if !own_peer
            && expected.as_deref().is_some_and(|desired| {
                unresolvable_optional_release(group, desired, sources.configuration)
            })
        {
            expected = None;
            changes.omitted_optional.insert(name.to_owned());
        }
        if !own_peer
            && let Some(target) = expected
                .as_deref()
                .filter(|target| target.starts_with("link:"))
            && self.ordinary_link_proven(edge, target)?
        {
            if !same_link_target(reference, target) {
                result[group][name] = Value::String(target.to_owned());
                changes.changed.insert(name.into());
            }
            return Ok(());
        }
        let old_key = peers.snapshot_key(name, reference);
        let mut needs_override = expected.as_ref().is_none_or(|range| {
            range.as_ref() != pin::package_or_link(reference)
                && !(own_peer && self.file_peer_matches(name, reference, &old_key, range))
                && !sources.snapshot_accepts_pin_from(
                    name,
                    range,
                    reference,
                    metadata,
                    sources.inputs[self.side].document,
                )
        });
        let needs_patch =
            !reference.starts_with("link:") && !sources.authorized_patch(&old_key, metadata);
        let needs_configuration = !reference.starts_with("link:")
            && peers.origin_side(&old_key).map_or_else(
                || {
                    !sources.order.iter().any(|source| {
                        sources.inputs[*source].compatibility.unchanged(&old_key)
                            && sources.inputs[*source]
                                .document
                                .get("snapshots")
                                .and_then(|records| records.get(&old_key))
                                .is_some()
                    })
                },
                |source| !sources.inputs[source].compatibility.unchanged(&old_key),
            );
        if own_peer
            && needs_configuration
            && !pin::package_parts(pin::package_key(&old_key)).is_some_and(|(name, _)| {
                sources
                    .candidates()
                    .get(name)
                    .into_iter()
                    .flatten()
                    .any(|(_, candidate)| {
                        candidate.package().as_str() == pin::package_key(&old_key)
                            && sources.authorized_patch(candidate.as_str(), metadata)
                    })
            })
            && let Some(declaration) = package["peerDependencies"][name].as_str()
            && !sources.snapshot_accepts_pin_from(
                name,
                declaration,
                reference,
                metadata,
                sources.inputs[self.side].document,
            )
        {
            expected = Some(Cow::Borrowed(declaration));
            needs_override = true;
            changes.changed_peers.insert(name.into());
        }
        if !needs_override && !needs_patch && !needs_configuration {
            return Ok(());
        }
        let Some(expected) = expected else {
            graph::remove_from_section(result, group, name);
            changes.removed.insert(name.into());
            return Ok(());
        };
        let (old_name, old_version) = pin::package_parts(pin::package_key(&old_key))
            .ok_or_else(|| missing(&["snapshots", key, name], "missing package identity"))?;
        let desired = if needs_override {
            expected.as_ref()
        } else {
            old_version
        };
        let dependency = if needs_override { name } else { old_name };
        let (actual_name, _) = sources.configuration.registry_request(dependency, desired);
        let mode = if needs_override {
            ReplacementMode::Override(desired)
        } else if needs_patch && !needs_configuration {
            ReplacementMode::PatchOnly
        } else {
            ReplacementMode::SameRelease
        };
        let selected = self.select_replacement(
            name,
            &old_key,
            actual_name,
            mode,
            previous.resolve(peers),
            changes,
            peers,
        );
        if selected.is_none()
            && changes.changed_peers.contains(name)
            && !needs_patch
            && !needs_configuration
        {
            // An explicit enclosing provider may intentionally violate a
            // peer range. Resolve it in the workspace scope before requiring
            // a newly auto-installed provider from the locked candidates.
            changes.unresolved.insert(name.into());
            changes.changed.insert(name.into());
            return Ok(());
        }
        let selected = selected.ok_or_else(|| {
            if sources.repair
                && !needs_override
                && let Some(error) = super::published::missing_locked(
                    &["snapshots", key, name],
                    &old_key,
                    sources.configuration,
                    sources.registry,
                )
            {
                return error;
            }
            super::published::need_version(
                &["snapshots", key, name],
                actual_name,
                desired,
                sources.configuration,
                sources.registry,
                format!("no compatible locked instance satisfies override/patch {desired}"),
            )
        })?;
        result[group][name] = Value::String(selected);
        changes.changed.insert(name.into());
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn select_replacement(
        &self,
        name: &str,
        old_key: &str,
        actual_name: &str,
        mode: ReplacementMode<'_>,
        previous: &BTreeMap<String, String>,
        changes: &mut DependencyChanges,
        peers: &mut peer::Merger<'_>,
    ) -> Option<String> {
        let Self {
            side,
            metadata,
            sources,
            ..
        } = *self;
        let mut providers = previous.clone();
        if let Some(bindings) = peers.binding_context(side, old_key, previous) {
            for (name, binding) in bindings {
                providers.entry(name).or_insert(binding);
            }
        }
        let canonical = peer::canonical_providers(&providers);
        let repatch = |peers: &mut peer::Merger<'_>, before_search| {
            if !matches!(mode, ReplacementMode::PatchOnly) {
                return None;
            }
            let hash = sources.desired_patch(old_key, metadata).ok()?;
            if before_search && !sources.prefer_baseline && hash.is_some() {
                return None;
            }
            let source = peers.origin_side(old_key).unwrap_or(side);
            peers
                .repatch(source, old_key, hash)
                .map(|key| pin::reference(name, &key))
        };
        // Patch-only changes can preserve the locked artifact and edges.
        if let Some(selected) = repatch(peers, true) {
            return Some(selected);
        }
        // Prefer a proven final-patch graph before deriving a new one.
        for reconstructed in [false, true] {
            for existing_patch in [true, false] {
                if !existing_patch && let Some(selected) = repatch(peers, false) {
                    return Some(selected);
                }
                let mut deferred = Vec::new();
                let candidates = match mode {
                    ReplacementMode::Override(desired)
                        if desired.starts_with("file:")
                            || crate::model::catalog::is_tarball_url(desired) =>
                    {
                        sources.artifact_candidates(desired)
                    }
                    _ => sources
                        .candidates()
                        .get(actual_name)
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                };
                for &(side, key) in candidates {
                    let matches = match mode {
                        ReplacementMode::Override(desired) => sources.snapshot_accepts_pin_from(
                            name,
                            desired,
                            &pin::reference(name, key.as_str()),
                            metadata,
                            sources.inputs[side].document,
                        ),
                        ReplacementMode::SameRelease | ReplacementMode::PatchOnly => {
                            key.package().as_str() == pin::package_key(old_key)
                        }
                    };
                    if sources.inputs[side].compatibility.unchanged(key.as_str()) == reconstructed
                        || !matches
                    {
                        continue;
                    }
                    let Ok(hash) = sources.desired_patch(key.as_str(), metadata) else {
                        continue;
                    };
                    if (hash == crate::model::patch::hash_in_key(key.as_str())) != existing_patch {
                        continue;
                    }
                    if let ReplacementMode::Override(desired) = mode
                        && let Some(reusable) = literal_url_reusable(
                            name,
                            desired,
                            key.as_str(),
                            sources.inputs[side].document,
                            existing_patch && hash.is_none(),
                        )
                    {
                        if reusable {
                            return Some(pin::reference(name, key.as_str()));
                        }
                        continue;
                    }
                    let Some(bindings) = peers.source_context(side, key.as_str(), previous) else {
                        continue;
                    };
                    let affected = bindings
                        .iter()
                        .filter(|(name, value)| canonical.get(*name) != Some(*value))
                        .map(|(name, _)| name.clone())
                        .collect();
                    let required = bindings
                        .keys()
                        .filter(|name| !canonical.contains_key(*name))
                        .cloned()
                        .collect();
                    let candidate = ReplacementCandidate {
                        side,
                        key,
                        hash,
                        bindings,
                        affected,
                        required,
                    };
                    if candidate.required.is_empty() {
                        if let Some(reference) = candidate.rebind(name, previous, changes, peers) {
                            return Some(reference);
                        }
                    } else {
                        deferred.push(candidate);
                    }
                }
                for candidate in deferred {
                    if let Some(reference) = candidate.rebind(name, previous, changes, peers) {
                        return Some(reference);
                    }
                }
            }
        }
        None
    }

    fn finish_peer_changes(
        &self,
        result: &Value,
        previous: &mut SnapshotProviders<'_>,
        changes: DependencyChanges,
        extended: &BTreeSet<String>,
        retired: BTreeSet<String>,
        peers: &mut peer::Merger<'_>,
    ) -> Result<PeerChanges, LockfileError> {
        let Self {
            key,
            package,
            parent_name,
            ..
        } = *self;
        let DependencyChanges {
            changed,
            removed,
            unresolved,
            added_peers,
            changed_contexts,
            ..
        } = changes;
        if changed.is_empty() && removed.is_empty() {
            let mut peers = PeerChanges::default();
            if !retired.is_empty() {
                peers.supplied.insert(key.into(), retired);
            }
            return Ok(peers);
        }
        let previous = previous.resolve(peers);
        let mut requirements = PeerRequirements::new();
        let (mut affected, retained) =
            self.affected_children(result, previous, &changed, &removed, peers)?;
        requirements.entry(key.into()).or_default().extend(retained);
        requirements.entry(key.into()).or_default().extend(
            changed
                .iter()
                .filter(|name| {
                    !extended.contains(*name)
                        && package
                            .get("peerDependencies")
                            .is_some_and(|peers| peers.get(*name).is_some())
                })
                .cloned(),
        );
        requirements.retain(|_, names| !names.is_empty());
        for (name, names) in added_peers {
            let reference = SNAPSHOT_DEPENDENCIES
                .into_iter()
                .find_map(|group| result.get(group)?.get(&name)?.as_str())
                .expect("selected dependency");
            requirements
                .entry(peers.snapshot_key(&name, reference))
                .or_default()
                .extend(names);
        }
        for (name, names) in changed_contexts {
            let reference = SNAPSHOT_DEPENDENCIES
                .into_iter()
                .find_map(|group| result.get(group)?.get(&name)?.as_str())
                .expect("selected dependency");
            affected
                .entry(peers.snapshot_key(&name, reference))
                .or_default()
                .extend(names);
        }
        let unresolved = if unresolved.is_empty() {
            PeerRequirements::new()
        } else {
            BTreeMap::from([(key.into(), unresolved)])
        };
        Ok(PeerChanges {
            required: requirements,
            affected,
            previous: BTreeMap::new(),
            unresolved,
            supplied: if extended.is_empty() && retired.is_empty() {
                PeerRequirements::new()
            } else {
                let mut names = extended
                    .iter()
                    .map(|name| peer::canonical_binding(name, &previous[name]).0.to_owned())
                    .collect::<BTreeSet<_>>();
                names.extend(retired);
                names.insert(parent_name.into());
                BTreeMap::from([(key.into(), names)])
            },
        })
    }

    fn affected_children(
        &self,
        result: &Value,
        previous: &BTreeMap<String, String>,
        changed: &BTreeSet<String>,
        removed: &BTreeSet<String>,
        peers: &mut peer::Merger<'_>,
    ) -> Result<(PeerRequirements, BTreeSet<String>), LockfileError> {
        let Self { key, sources, .. } = *self;
        let mut affected = PeerRequirements::new();
        let mut retained = BTreeSet::new();
        let enclosing = OnceCell::new();
        for group in SNAPSHOT_DEPENDENCIES {
            let entries = graph::section(result, group).into_iter().flatten();
            for (name, value) in entries {
                let reference = value.as_str().expect("selected reference");
                if reference.starts_with("link:") {
                    continue;
                }
                let child = peers.snapshot_key(name, reference);
                let child_side = peers
                    .origin_side(&child)
                    .or_else(|| {
                        sources.order.iter().copied().find(|side| {
                            sources.inputs[*side]
                                .document
                                .get("snapshots")
                                .and_then(|v| v.get(&child))
                                .is_some()
                        })
                    })
                    .ok_or_else(|| missing(&["snapshots", &child], "missing instance"))?;
                let mut names = peer_names(sources.inputs[child_side].document, &child);
                let bindings = peers.binding_context(child_side, &child, previous);
                if let Some(bindings) = &bindings {
                    names.extend(bindings.keys().cloned());
                }
                for removed in names.intersection(removed) {
                    // Removing a direct peer edge does not remove an enclosing
                    // provider that the parent's verified identity already
                    // records. A child using that same concrete binding may
                    // retain it as a transitive requirement of the parent.
                    let enclosing =
                        enclosing.get_or_init(|| peers.binding_context(self.side, key, previous));
                    let compatible = enclosing.as_ref().is_some_and(|scope| {
                        bindings
                            .as_ref()
                            .and_then(|child| child.get(removed))
                            .is_some_and(|reference| {
                                peer::bound_reference(removed, reference, |name| {
                                    scope.get(name).map(String::as_str)
                                })
                                .is_some_and(|enclosing| {
                                    peer::canonical_binding(removed, &enclosing)
                                        == peer::canonical_binding(removed, reference)
                                })
                            })
                    });
                    if !compatible {
                        return Err(missing(
                            &["snapshots", key, name],
                            "removing a local peer provider requires its enclosing provider context",
                        ));
                    }
                    retained.insert(removed.clone());
                }
                if names.is_disjoint(changed) {
                    continue;
                }
                affected
                    .entry(child)
                    .or_default()
                    .extend(names.intersection(changed).cloned());
            }
        }
        Ok((affected, retained))
    }
}

#[cfg(test)]
mod optional_resolution_contracts {
    use super::unresolvable_optional_release;
    use crate::WorkspaceConfig;
    use serde_json::json;

    #[test]
    fn javascript_optional_alias_checks_the_inner_range_and_preserves_other_selectors() {
        for (runner, omitted) in [("10.28.2", true), ("10.29.1", false)] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            for group in ["dependencies", "optionalDependencies"] {
                for (specifier, legacy_omission) in [
                    ("npm:replacement@^1.2+build", true),
                    ("npm:replacement@latest", false),
                    ("npm:replacement@^1.2", false),
                    ("npm:replacement@https://example.org/replacement.tgz", false),
                    ("npm:replacement", false),
                    ("^1.2+build", false),
                ] {
                    assert_eq!(
                        unresolvable_optional_release(group, specifier, &config),
                        group == "optionalDependencies" && omitted && legacy_omission,
                        "{runner} {group} {specifier}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_optional_omission_requires_all_three_semantic_facts() {
        let default = WorkspaceConfig::default();
        for (runner, config) in [
            ("unknown", default),
            (
                "9.15.9",
                WorkspaceConfig::from_pnpm_version(&json!({}), &"9.15.9".parse().unwrap()).unwrap(),
            ),
            (
                "12.21.0",
                WorkspaceConfig::from_pnpm_version(&json!({}), &"12.21.0".parse().unwrap())
                    .unwrap(),
            ),
        ] {
            for group in ["dependencies", "optionalDependencies"] {
                for (specifier, legacy_only) in [
                    ("1.2.0", false),
                    ("^1.2.0", false),
                    ("latest", false),
                    ("1.0.900719925474100", true),
                    ("npm:other@1.0.900719925474100", true),
                ] {
                    let expected =
                        runner.starts_with("12.") && group == "optionalDependencies" && legacy_only;
                    assert_eq!(
                        unresolvable_optional_release(group, specifier, &config),
                        expected,
                        "{runner} {group} {specifier}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod pin_only_override_contracts {
    use super::super::GraphSource;
    use super::*;
    use crate::{
        OverrideTieBreak, WorkspaceConfig,
        model::{config::ResolutionCompatibility, manifest::Overrides},
    };

    #[test]
    fn selected_snapshot_group_cannot_override_the_verified_publication_role() {
        use crate::{RegistryMetadata, RegistryRequest};
        let version = "12.29.0".parse().unwrap();
        let key = "host@1.0.0";
        let metadata = json!({"overrides":{"host>leaf:optional":"2.0.0"}});
        let config = WorkspaceConfig::from_pnpm_version(&metadata, &version).unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let package = json!({"resolution":{"integrity":integrity}});
        let local = "local-leaf@file:vendor/leaf";
        let old = json!({"packages":{key:package,
            "leaf@1.0.0":{"resolution":{}},
            (local):{"version":"2.0.0","resolution":{"type":"directory","directory":"vendor/leaf"}}},
            "snapshots":{key:{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},(local):{}}});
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
        let sources = GraphSources {
            repair: false,
            sibling_declarations: Default::default(),
            prefer_baseline: false,
            registry: Some(&registry),
            inputs: std::array::from_fn(|_| GraphSource {
                document: &old,
                previous_importers: &Value::Null,
                rules: Overrides::new(&old, &config),
                compatibility: ResolutionCompatibility::new(&config, &config, &old),
                same_overrides: false,
                matches_configuration: false,
                unchanged_rules: false,
                tie_break: OverrideTieBreak::Last,
            }),
            final_rules: Overrides::new(&metadata, &config),
            unqualified_rules: Overrides::new(&metadata, &config),
            configuration: &config,
            override_tie_break: OverrideTieBreak::Last,
            order: [0, 1, 2, 3],
            candidates: Default::default(),
            artifact_candidates: Default::default(),
            neutral_patches: Default::default(),
            final_publications: Default::default(),
            catalogs: Default::default(),
        };
        let repair = SnapshotRepair {
            key,
            side: 0,
            package: &package,
            metadata: &metadata,
            sources: &sources,
            parent_name: "host",
            parent_version: "1.0.0",
            parent: json!({"name":"host","version":"1.0.0"}),
        };
        let result = repair.expected(
            SnapshotEdge {
                group: "dependencies",
                name: "leaf",
                reference: "1.0.0",
            },
            false,
            false,
            &|_| false,
        );
        assert!(matches!(
            result,
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
        let result = repair.expected(
            SnapshotEdge {
                group: "optionalDependencies",
                name: "leaf",
                reference: "1.0.0",
            },
            false,
            false,
            &|_| false,
        );
        assert_eq!(result.unwrap().as_deref(), Some("2.0.0"));
        // A direct file override searches the artifact index, not the
        // registry alias name. A different local path cannot be reused.
        let mut peers = peer::Merger::new([Some(&old); 3]);
        for (selector, expected) in [
            ("file:./vendor/leaf", Some(local)),
            ("file:vendor/other", None),
        ] {
            let selected = repair.select_replacement(
                "leaf",
                "leaf@1.0.0",
                "leaf",
                ReplacementMode::Override(selector),
                &BTreeMap::new(),
                &mut DependencyChanges::default(),
                &mut peers,
            );
            assert_eq!(selected.as_deref(), expected);
        }
    }

    #[test]
    fn a_generic_override_cannot_replace_a_pin_witnessed_by_a_group_rule() {
        let version = "12.21.0".parse().unwrap();
        let config = WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
        let target = json!({"overrides":{"leaf":"2.0.0","host>leaf:optional":"1.0.0"}});
        let provisional = json!({"overrides":{"leaf":"2.0.0"}});
        let previous = json!({"overrides":{"leaf":"2.0.0","host>leaf:optional":"3.0.0"}});
        let metadata = json!({});
        let package = json!({});
        for (old, unchanged) in [(&target, true), (&previous, false)] {
            let sources = GraphSources {
                repair: true,
                sibling_declarations: Default::default(),
                prefer_baseline: false,
                registry: None,
                inputs: std::array::from_fn(|_| GraphSource {
                    document: old,
                    previous_importers: &Value::Null,
                    rules: Overrides::new(old, &config),
                    compatibility: ResolutionCompatibility::new(&config, &config, old),
                    same_overrides: unchanged,
                    matches_configuration: true,
                    unchanged_rules: unchanged,
                    tie_break: OverrideTieBreak::Last,
                }),
                final_rules: Overrides::new(&target, &config),
                unqualified_rules: Overrides::new(&provisional, &config),
                configuration: &config,
                override_tie_break: OverrideTieBreak::Last,
                order: [0, 1, 2, 3],
                candidates: Default::default(),
                artifact_candidates: Default::default(),
                neutral_patches: Default::default(),
                final_publications: Default::default(),
                catalogs: Default::default(),
            };
            let repair = SnapshotRepair {
                key: "host@1.0.0",
                side: 0,
                package: &package,
                metadata: &metadata,
                sources: &sources,
                parent_name: "host",
                parent_version: "1.0.0",
                parent: json!({"name":"host","version":"1.0.0"}),
            };
            for group in ["dependencies", "optionalDependencies"] {
                let edge = SnapshotEdge {
                    group,
                    name: "leaf",
                    reference: "1.0.0",
                };
                let result = repair.expected(edge, false, false, &|_| false);
                if unchanged {
                    assert_eq!(result.unwrap().as_deref(), Some("1.0.0"));
                } else {
                    assert!(matches!(
                        result,
                        Err(LockfileError::ResolutionRequired { .. })
                    ));
                }
            }
        }
    }
}
