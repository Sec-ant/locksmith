//! Select workspace pins, then bind each importer to its final peer providers.
mod pin_selection;
use super::{AttemptError, GraphSources, MergeContext, peer_names, preference::ConflictingAliases};
use crate::{
    LockfileError, Value,
    model::{
        graph, manifest, patch, pin, schema,
        workspace_links::{RecordedImporter, WorkspaceLinks},
    },
    peer,
};
use crate::{model::error::missing, model::pin::reference};
use serde_json::{Map, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

pub(super) struct SelectedImporters {
    pub(super) records: Map<String, Value>,
    pub(super) configured_sources: BTreeMap<String, usize>,
    // Root instances whose enclosing provider scope changed, mapped to the
    // replaced provider values that rebuilding propagates through peer edges.
    pub(super) affected: super::ProviderChanges,
}

struct Pin {
    side: usize,
    resolution: PinResolution<String>,
    // A pin borrowed from another context must check every visible provider.
    borrowed: bool,
}

/// Selection owns the pin. Repair borrows the final reference and the exact
/// snapshot record it names after peer rebinding, patching and deduplication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinResolution<S> {
    Link(S),
    Snapshot {
        key: pin::SnapshotKey<S>,
        reference: S,
    },
}

impl<S> PinResolution<S> {
    pub(crate) fn reference(&self) -> &S {
        match self {
            Self::Link(reference) | Self::Snapshot { reference, .. } => reference,
        }
    }

    fn snapshot_key(&self) -> Option<&pin::SnapshotKey<S>> {
        match self {
            Self::Link(_) => None,
            Self::Snapshot { key, .. } => Some(key),
        }
    }
}

impl<'a> PinResolution<&'a str> {
    /// Rebinding a peer can change the instance, never the retained package.
    pub(crate) fn instance_of(
        self,
        package: pin::PackageKey<&str>,
    ) -> Option<(pin::SnapshotKey<&'a str>, &'a str)> {
        match self {
            Self::Snapshot { key, reference } if key.package() == package => Some((key, reference)),
            _ => None,
        }
    }
}

impl super::ResolvedProject {
    /// Borrow only the requested edge from the finished graph. The selected
    /// spelling belongs to this source, never to the damaged destination.
    pub(crate) fn pin(
        &self,
        id: &str,
        group: &str,
        name: &str,
    ) -> Result<PinResolution<&str>, LockfileError> {
        let doc = self.document();
        let pin = pin::ImporterReference::from_record(&doc["importers"][id][group][name])
            .ok_or_else(|| {
                missing(
                    &["importers", id, group, name],
                    "no resolved dependency for the final declaration",
                )
            })?;
        let reference = pin.as_str();
        let Some(locator) = pin.snapshot() else {
            return Ok(PinResolution::Link(reference));
        };
        let (key, _) = schema::resolve_snapshot_record(
            name,
            locator,
            graph::section(doc, "snapshots"),
            &mut String::new(),
        )
        .expect("resolver checked the final importer edge");
        Ok(PinResolution::Snapshot { key, reference })
    }
}

impl Pin {
    fn link(side: usize, reference: String) -> Self {
        Self {
            side,
            resolution: PinResolution::Link(reference),
            borrowed: false,
        }
    }

    fn snapshot(
        side: usize,
        key: pin::SnapshotKey<String>,
        reference: String,
        borrowed: bool,
    ) -> Self {
        Self {
            side,
            resolution: PinResolution::Snapshot { key, reference },
            borrowed,
        }
    }

    fn reference(&self) -> &str {
        self.resolution.reference()
    }

    fn snapshot_key(&self) -> Option<&pin::SnapshotKey<String>> {
        self.resolution.snapshot_key()
    }
}

pub(super) fn select(
    context: &MergeContext<'_>,
    output: &Value,
    sources: &GraphSources<'_>,
    peers: &mut peer::Merger<'_>,
    preferences: &super::preference::Preferences,
    additional: Option<&mut Vec<LockfileError>>,
) -> Result<SelectedImporters, AttemptError> {
    let mut importers = Map::new();
    let selector = PinSelector {
        context,
        output,
        sources,
        workspace_packages: WorkspaceLinks::new(context.manifests, context.configuration),
    };
    let mut configured = ConfiguredRoots::default();
    let mut affected: super::ProviderChanges = BTreeMap::new();
    let overrides = manifest::Overrides::new(output, context.configuration);
    let mut missing_requests = super::MissingRequests::new(additional);
    for (id, package) in context.manifests.get_key_value(".").into_iter().chain(
        context
            .manifests
            .iter()
            .filter(|(id, _)| id.as_str() != "."),
    ) {
        let mut declarations = manifest::declarations(package, &overrides, id)?;
        let recorded = sources
            .documents()
            .map(|doc| RecordedImporter::new(doc, id));
        let mut roots = BTreeMap::new();
        let mut omitted = Vec::new();
        for (name, (group, specifier)) in &declarations {
            let declaration = selector.workspace_packages.classify(id, name, specifier)?;
            let Some(evidence) =
                declaration.platform_evidence(group, &sources.documents(), context.registry)
            else {
                omitted.push(*name);
                continue;
            };
            let selected = selector.select(
                &declaration,
                group,
                evidence,
                &recorded,
                preferences.preferred_importer(id, name, context.target.other_index()),
            );
            match selected {
                Ok(pin) => {
                    roots.insert((*name).to_owned(), pin);
                }
                Err(error) => missing_requests.record(error)?,
            }
        }
        if missing_requests.first.is_some() {
            continue;
        }
        for name in omitted {
            declarations.remove(name);
        }
        let mut record = importer_metadata(id, package, sources, &overrides, &declarations)?;
        let previous_scopes: [BTreeMap<String, String>; 4] = std::array::from_fn(|side| {
            let global = context
                .configurations
                .get(side)
                .copied()
                .unwrap_or(context.configuration)
                .resolution
                .workspace_root_peers;
            peer::importer_providers(sources.inputs[side].previous_importers, id, global)
        });
        selector.adopt_configured_roots(
            id,
            &mut roots,
            &importers,
            &previous_scopes,
            &mut configured,
            peers,
        );
        let (references, root_changes) = selector.stabilized_references(
            id,
            &roots,
            &importers,
            &previous_scopes,
            preferences,
            peers,
        )?;
        for (key, changes) in root_changes {
            let entry = affected.entry(key).or_default();
            for (name, values) in changes {
                entry.entry(name).or_default().extend(values);
            }
        }
        for (name, (group, specifier)) in declarations {
            if record.get(group).is_none() {
                record[group] = json!({});
            }
            let version = references
                .get(name)
                .map(String::as_str)
                .unwrap_or_else(|| roots[name].reference());
            record[group][name] = json!({"specifier":specifier,"version":version});
        }
        importers.insert(id.clone(), record);
    }
    missing_requests.finish()?;
    let records = context
        .manifests
        .keys()
        .filter_map(|id| importers.remove(id).map(|record| (id.clone(), record)))
        .collect();
    Ok(SelectedImporters {
        records,
        configured_sources: configured.sources,
        affected,
    })
}

struct PinSelector<'a, 'graph> {
    context: &'a MergeContext<'a>,
    output: &'a Value,
    sources: &'a GraphSources<'graph>,
    workspace_packages: WorkspaceLinks<'a>,
}

type RootWitnesses<'graph> =
    BTreeMap<(usize, pin::SnapshotKey<String>), Vec<(usize, pin::SnapshotKey<&'graph str>)>>;

#[derive(Default)]
struct ConfiguredRoots<'graph> {
    roots: RootWitnesses<'graph>,
    sources: BTreeMap<String, usize>,
}

type Providers = BTreeMap<String, String>;

fn workspace_root_providers<'a>(
    id: &str,
    importers: &'a Map<String, Value>,
    context: &MergeContext<'_>,
) -> impl Iterator<Item = (String, String)> + use<'a> {
    let root = if id != "." && context.configuration.resolution.workspace_root_peers {
        importers.get(".")
    } else {
        None
    };
    schema::DEPENDENCY_GROUPS
        .into_iter()
        .flat_map(move |group| {
            root.and_then(|root| graph::section(root, group))
                .into_iter()
                .flatten()
        })
        .filter_map(|(name, dep)| {
            let reference = dep.get("version")?.as_str()?;
            Some((name.clone(), peer::root_provider(".", reference)))
        })
}

fn importer_metadata(
    id: &str,
    package: &Value,
    sources: &GraphSources<'_>,
    overrides: &manifest::Overrides<'_>,
    declarations: &manifest::Declarations<'_>,
) -> Result<Value, LockfileError> {
    let docs = sources.documents();
    let mut record = sources
        .order
        .iter()
        .find_map(|side| docs[*side].get("importers")?.get(id))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let meta = manifest::dependencies_meta(id, package, &record, declarations, overrides)?;
    for group in schema::DEPENDENCY_GROUPS {
        record
            .as_object_mut()
            .ok_or_else(|| missing(&["importers", id], "expected importer mapping"))?
            .remove(group);
    }
    for (field, source) in [
        ("dependenciesMeta", meta.as_deref()),
        (
            "linkDirectory",
            manifest::link_directory(package, sources.configuration),
        ),
        (
            "publishDirectory",
            package
                .get("publishConfig")
                .and_then(|v| v.get("directory")),
        ),
    ] {
        if let Some(value) = source {
            record[field] = value.clone();
        } else {
            record.as_object_mut().unwrap().remove(field);
        }
    }
    Ok(record)
}

impl<'graph> PinSelector<'_, 'graph> {
    fn adopt_configured_roots(
        &self,
        id: &str,
        roots: &mut BTreeMap<String, Pin>,
        importers: &Map<String, Value>,
        previous_scopes: &[Providers; 4],
        configured: &mut ConfiguredRoots<'graph>,
        peers: &mut peer::Merger<'_>,
    ) {
        // Record the candidate set once per typed root identity before
        // applying any edits to the selected pins.
        let mut has_witness = false;
        for pin in roots.values() {
            if let Some(key) = pin.snapshot_key()
                && !self.sources.inputs[pin.side].unchanged_rules
            {
                let witnesses = configured
                    .roots
                    .entry((pin.side, key.clone()))
                    .or_insert_with(|| {
                        configured_peer_roots(
                            pin::SnapshotKey::from_record(key.as_str()),
                            pin.side,
                            self.output,
                            self.sources,
                        )
                    });
                has_witness |= !witnesses.is_empty();
            }
        }
        if has_witness {
            let mut available = roots
                .iter()
                .map(|(name, pin)| (name.clone(), peer::root_provider(id, pin.reference())))
                .collect::<BTreeMap<_, _>>();
            for (name, reference) in workspace_root_providers(id, importers, self.context) {
                available.entry(name).or_insert(reference);
            }
            let available = peer::canonical_providers(&available);
            for (name, pin) in roots {
                let Some(key) = pin.snapshot_key() else {
                    continue;
                };
                let Some(witnesses) = configured
                    .roots
                    .get(&(pin.side, key.clone()))
                    .filter(|witnesses| !witnesses.is_empty())
                else {
                    continue;
                };
                let Some(before) =
                    peers.binding_context(pin.side, key.as_str(), &previous_scopes[pin.side])
                else {
                    continue;
                };
                for (source, candidate) in witnesses {
                    let Some(after) = peers.binding_context(
                        *source,
                        candidate.as_str(),
                        &previous_scopes[*source],
                    ) else {
                        continue;
                    };
                    // Preserve bindings outside the final workspace scope. Available
                    // providers, including newly required peers, are rebound below.
                    if before.iter().any(|(name, binding)| {
                        after
                            .get(name)
                            .is_none_or(|next| next != binding && !available.contains_key(name))
                    }) || after
                        .keys()
                        .any(|name| !before.contains_key(name) && !available.contains_key(name))
                    {
                        continue;
                    }
                    configured
                        .sources
                        .insert(candidate.as_str().to_owned(), *source);
                    *pin = Pin::snapshot(
                        *source,
                        candidate.to_owned(),
                        reference(name, candidate.as_str()),
                        true,
                    );
                    break;
                }
            }
        }
    }

    fn patched_references<'roots>(
        &self,
        id: &str,
        roots: &'roots BTreeMap<String, Pin>,
        peers: &mut peer::Merger<'_>,
    ) -> Result<BTreeMap<&'roots str, String>, LockfileError> {
        let Self {
            sources, output, ..
        } = self;
        let mut patched = BTreeMap::new();
        for (name, pin) in roots {
            let Some(key) = pin.snapshot_key() else {
                continue;
            };
            let hash = sources
                .desired_patch(key.as_str(), output)
                .map_err(|_| missing(&["importers", id, name], "competing patch selectors"))?;
            if hash == patch::hash_in_key(key.as_str()) {
                continue;
            }
            let key = peers.repatch(pin.side, key.as_str(), hash).ok_or_else(|| {
                missing(
                    &["importers", id, name],
                    "patch identity requires the original peer bindings",
                )
            })?;
            patched.insert(name.as_str(), reference(name, &key));
        }
        Ok(patched)
    }

    /// A newly visible peer can change both sides of a root peer cycle.
    /// Neither member individually matches the final scope until the other
    /// moves. Seed a coherent set of already installed root witnesses from
    /// one source before the ordinary fixed-point passes. Every proposed
    /// root must preserve its selected artifact and ordinary child releases.
    fn joint_root_witnesses<'roots>(
        &self,
        id: &str,
        roots: &'roots BTreeMap<String, Pin>,
        providers: &Providers,
        patched: &BTreeMap<&str, String>,
        previous: &[Cow<'_, Providers>; 4],
    ) -> BTreeMap<&'roots str, String> {
        let docs = self.sources.documents();
        let scope = peer::canonical_providers(providers);
        let changed_names = previous.each_ref().map(|old| !old.keys().eq(scope.keys()));
        let visibility_changed = |pin: &Pin, names: &BTreeSet<String>| {
            changed_names[pin.side]
                && names
                    .iter()
                    .any(|name| previous[pin.side].contains_key(name) != scope.contains_key(name))
        };
        // Ordinary provider-version changes already settle through the
        // single-root rebinder. Only a change in visible provider names
        // can require adopting a different installed peer shape.
        if !roots.values().any(|pin| {
            changed_names[pin.side]
                && pin.snapshot_key().is_some_and(|key| {
                    visibility_changed(pin, &peer_names(docs[pin.side], key.as_str()))
                })
        }) {
            return BTreeMap::new();
        }
        for side in self.sources.order {
            let mut candidates: BTreeMap<_, _> = roots
                .iter()
                .filter_map(|(name, pin)| {
                    let key = pin
                        .snapshot_key()
                        .filter(|_| !patched.contains_key(name.as_str()))?;
                    let candidate_ref = super::preference::dependency(docs[side], id, name)
                        .filter(|reference| *reference != pin.reference())?;
                    let locator = pin::SnapshotLocator::from_raw(candidate_ref)?;
                    let candidate = schema::typed_snapshot_key(
                        name,
                        locator,
                        graph::section(docs[side], "snapshots"),
                    );
                    // Use the same installed witness contract as the single-root
                    // selection, without admitting aliases or other source scopes.
                    let witness = super::importer_witness(
                        (docs[pin.side], key.as_str()),
                        [Some((side, docs[side]))],
                        id,
                        name,
                        super::WitnessUse::AdoptSnapshot,
                        |_, witnessed| {
                            (witnessed == candidate.as_str()
                                && self.sources.inputs[side].compatibility.accepts(witnessed))
                            .then_some(())
                        },
                    )
                    .ok()??;
                    let mut names = peer_names(docs[pin.side], key.as_str());
                    names.extend(peer_names(docs[side], &witness.0));
                    let changed = visibility_changed(pin, &names);
                    (!names.is_empty())
                        .then_some((name.as_str(), (candidate_ref.to_owned(), names, changed)))
                })
                .collect();
            // Both conditions are monotone: removing any proposal can break
            // the source's exact scope or disconnect it from the visibility
            // change. Recheck both until the same subset satisfies them.
            while !candidates.is_empty() {
                let len = candidates.len();
                let mut proposed = providers.clone();
                for (&name, (reference, _, _)) in &candidates {
                    proposed.insert(name.to_owned(), peer::root_provider(id, reference));
                }
                let proposed = peer::canonical_providers(&proposed);
                candidates.retain(|_, (_, names, _)| {
                    names
                        .iter()
                        .all(|name| previous[side].get(name) == proposed.get(name))
                });
                // Keep the peer-connected component(s) seeded by changed
                // visibility. Unrelated roots retain target preference.
                let mut affected: BTreeSet<_> = candidates
                    .iter()
                    .filter(|(_, (_, _, changed))| *changed)
                    .map(|(&name, _)| name)
                    .collect();
                let mut pending: Vec<_> = affected.iter().copied().collect();
                while let Some(name) = pending.pop() {
                    let names = &candidates[name].1;
                    for (&other, (_, other_names, _)) in &candidates {
                        if (names.contains(other) || other_names.contains(name))
                            && affected.insert(other)
                        {
                            pending.push(other);
                        }
                    }
                }
                candidates.retain(|name, _| affected.contains(name));
                if candidates.len() == len {
                    return candidates
                        .into_iter()
                        .map(|(name, (reference, _, _))| (name, reference))
                        .collect();
                }
            }
        }
        BTreeMap::new()
    }

    fn stabilized_references<'roots>(
        &self,
        id: &str,
        roots: &'roots BTreeMap<String, Pin>,
        importers: &Map<String, Value>,
        previous_scopes: &[Providers; 4],
        preferences: &super::preference::Preferences,
        peers: &mut peer::Merger<'_>,
    ) -> Result<(BTreeMap<&'roots str, String>, super::ProviderChanges), AttemptError> {
        let Self {
            sources, output, ..
        } = self;
        let docs = sources.documents();
        let mut used_sources = [false; 4];
        for pin in roots.values().filter(|pin| !pin.borrowed) {
            used_sources[pin.side] = true;
        }
        let previous_bindings = previous_scopes.each_ref().map(peer::canonical_providers);
        let mut patched = self.patched_references(id, roots, peers)?;
        // Each pass starts from the patched input pins. Only peer references that
        // differ from that starting point enter the next provider scope.
        let mut initial = Providers::new();
        for (name, reference) in workspace_root_providers(id, importers, self.context) {
            initial.insert(name, reference);
        }
        initial.extend(roots.iter().map(|(name, pin)| {
            let version = patched
                .get(name.as_str())
                .map(String::as_str)
                .unwrap_or_else(|| pin.reference());
            (name.clone(), peer::root_provider(id, version))
        }));
        let mut current =
            self.joint_root_witnesses(id, roots, &initial, &patched, &previous_bindings);
        let seeded: BTreeSet<_> = current.keys().copied().collect();
        let mut resolved_sides: BTreeMap<String, usize> = BTreeMap::new();
        // Provider changes propagate at most one root dependency per pass in an
        // acyclic peer graph. Existing coherent cycles settle without changes.
        let mut remaining = roots.len();
        loop {
            let mut providers = initial.clone();
            providers.extend(
                current.iter().map(|(&name, reference)| {
                    (name.to_owned(), peer::root_provider(id, reference))
                }),
            );
            let provider_bindings = peer::canonical_providers(&providers);
            // Roots selected from the same input see the same provider changes during this pass.
            let changed_providers: [BTreeMap<_, _>; 4] = std::array::from_fn(|side| {
                if !used_sources[side] {
                    return BTreeMap::new();
                }
                let previous = &previous_bindings[side];
                provider_bindings
                    .iter()
                    .filter(|(peer, value)| previous.get(*peer) != Some(*value))
                    .map(|(peer, value)| (peer.clone(), value.clone()))
                    .collect::<BTreeMap<_, _>>()
            });
            let mut next = BTreeMap::new();
            let mut unresolved = None;
            peers.begin_pass();
            for (name, pin) in roots {
                let Some(key) = pin.snapshot_key() else {
                    continue;
                };
                let names = peer_names(docs[pin.side], key.as_str());
                let changes = if pin.borrowed {
                    provider_bindings.as_ref()
                } else {
                    &changed_providers[pin.side]
                };
                let needs_rebinding = if pin.borrowed {
                    match peers.source_context(pin.side, key.as_str(), &previous_scopes[pin.side]) {
                        Some(bindings) => bindings.iter().any(|(peer, old)| {
                            provider_bindings.get(peer).is_some_and(|new| new != old)
                        }),
                        None => names.iter().any(|peer| changes.contains_key(peer)),
                    }
                } else {
                    names.iter().any(|peer| changes.contains_key(peer))
                };
                let needs_rebinding = needs_rebinding
                    || (seeded.contains(name.as_str()) && current.contains_key(name.as_str()));
                // A borrowed snapshot can already use the selected provider while
                // importer declarations still disagree on which instance to use.
                if !needs_rebinding && (!pin.borrowed || names.is_empty()) {
                    resolved_sides.entry((*name).to_owned()).or_insert(pin.side);
                    continue;
                }
                let existing = self
                    .importer_witness(
                        id,
                        name,
                        (pin.side, key),
                        &names,
                        &previous_bindings,
                        &provider_bindings,
                    )
                    .map_err(|conflict| AttemptError::ConflictingBindings(conflict.into()));
                if !needs_rebinding && matches!(existing, Ok(None)) {
                    continue;
                }
                let rebound = existing.and_then(|existing| {
                    if let Some(binding) = existing {
                        return Ok(binding);
                    }
                    if preferences
                        .preferred_importer(id, name, self.context.target.other_index())
                        .is_some()
                        && let Some(binding) =
                            self.alternative_witness(pin.side, key, &provider_bindings, peers)
                    {
                        return Ok(binding);
                    }
                    peers
                        .rebind_importer_changes(
                            pin.side,
                            key.as_str(),
                            changes,
                            &providers,
                            &previous_bindings[pin.side],
                        )
                        .map(|key| (pin.side, key))
                        .ok_or_else(|| {
                            missing(
                                &["importers", id, name],
                                "peer bindings cannot be rebuilt from the supplied graphs",
                            )
                            .into()
                        })
                });
                let (resolved_side, rebound) = match rebound {
                    Ok(binding) => {
                        resolved_sides.insert((*name).to_owned(), binding.0);
                        binding
                    }
                    Err(error) => {
                        if unresolved.is_none()
                            || matches!(
                                (&unresolved, &error),
                                (
                                    Some(AttemptError::MayRetry(_)),
                                    AttemptError::ConflictingBindings(_)
                                )
                            )
                        {
                            unresolved = Some(error);
                        }
                        // Another root may still change the scope on the next pass.
                        if let Some(previous) = current.get(name.as_str()) {
                            next.insert(name.as_str(), previous.clone());
                        }
                        continue;
                    }
                };
                let hash = sources
                    .desired_patch(&rebound, output)
                    .expect("selected patch");
                let rebound = peers
                    .repatch(resolved_side, &rebound, hash)
                    .ok_or_else(|| {
                        missing(
                            &["importers", id, name],
                            "patch identity requires the original peer bindings",
                        )
                    })?;
                let version = reference(name, &rebound);
                if version
                    != patched
                        .get(name.as_str())
                        .map(String::as_str)
                        .unwrap_or_else(|| pin.reference())
                {
                    next.insert(name.as_str(), version);
                }
            }
            let settled = next == current;
            peers.finish_pass(settled && unresolved.is_none());
            if settled {
                if let Some(error) = unresolved {
                    return Err(error);
                }
                patched.append(&mut next);
                let mut affected: super::ProviderChanges = BTreeMap::new();
                if sources.repair {
                    for (name, pin) in roots {
                        let Some(_) = pin.snapshot_key() else {
                            continue;
                        };
                        let resolved_side = resolved_sides
                            .get(name.as_str())
                            .copied()
                            .unwrap_or(pin.side);
                        let previous = &previous_bindings[resolved_side];
                        let changes: BTreeMap<String, BTreeSet<String>> = provider_bindings
                            .iter()
                            .filter_map(|(provider, new)| match previous.get(provider) {
                                Some(old) if old != new => {
                                    Some((provider.clone(), BTreeSet::from([old.clone()])))
                                }
                                None => Some((
                                    provider.clone(),
                                    BTreeSet::from([super::ABSENT_PROVIDER.to_owned()]),
                                )),
                                _ => None,
                            })
                            .collect();
                        if !changes.is_empty() {
                            let version = patched
                                .get(name.as_str())
                                .map(String::as_str)
                                .unwrap_or_else(|| pin.reference());
                            let key = peers.snapshot_key(name, version);
                            let entry = affected.entry(key).or_default();
                            for (provider, values) in changes {
                                entry.entry(provider).or_default().extend(values);
                            }
                        }
                    }
                }
                return Ok((patched, affected));
            }
            if remaining == 0 {
                let name = roots
                    .keys()
                    .rfind(|name| current.get(name.as_str()) != next.get(name.as_str()))
                    .expect("unsettled root");
                return Err(missing(
                    &["importers", id, name],
                    "peer identities do not reach a stable context",
                )
                .into());
            }
            remaining -= 1;
            current = next;
        }
    }

    fn importer_witness(
        &self,
        id: &str,
        name: &str,
        (side, key): (usize, &pin::SnapshotKey<String>),
        names: &BTreeSet<String>,
        previous_bindings: &[Cow<'_, Providers>; 4],
        provider_bindings: &Providers,
    ) -> Result<Option<(usize, String)>, ConflictingAliases> {
        let docs = self.sources.documents();
        // A locked importer can establish even an opaque binding when every
        // peer it used has the same provider in the selected scope.
        let same_provider = |side: usize, peer: &String| {
            previous_bindings[side].get(peer) == provider_bindings.get(peer)
        };
        let inputs = self.sources.order.map(|side| {
            names
                .iter()
                .all(|peer| same_provider(side, peer))
                .then_some((side, docs[side]))
        });
        let witness = super::importer_witness(
            (docs[side], key.as_str()),
            inputs,
            id,
            name,
            super::WitnessUse::AdoptSnapshot,
            |side, key| {
                (self.sources.inputs[side].compatibility.accepts(key)
                    && peer_names(docs[side], key)
                        .iter()
                        .all(|peer| same_provider(side, peer)))
                .then_some(side)
            },
        )?;
        Ok(witness.map(|(key, side)| (side, key)))
    }

    fn alternative_witness(
        &self,
        original_side: usize,
        original: &pin::SnapshotKey<String>,
        provider_bindings: &Providers,
        peers: &mut peer::Merger<'_>,
    ) -> Option<(usize, String)> {
        let docs = self.sources.documents();
        let locator = original.package();
        let (actual, _) = locator.as_str().rsplit_once('@')?;
        self.sources
            .candidates()
            .get(actual)?
            .iter()
            .find_map(|&(side, key)| {
                (key.as_str() != original.as_str()
                    && key.package() == locator
                    && patch::hash_in_key(key.as_str()) == patch::hash_in_key(original.as_str())
                    && graph::same_package(
                        &docs[side]["packages"][locator.as_str()],
                        &docs[original_side]["packages"][locator.as_str()],
                    )
                    && peers.witnesses_scope(
                        side,
                        (original_side, original.as_str()),
                        key.as_str(),
                        provider_bindings,
                    )
                    && super::preference::ordinary_edges_match(
                        docs[original_side],
                        original.as_str(),
                        docs[side],
                        key.as_str(),
                        true,
                    ))
                .then(|| (side, key.as_str().to_owned()))
            })
    }
}

fn configured_peer_roots<'a>(
    key: pin::SnapshotKey<&str>,
    side: usize,
    metadata: &Value,
    sources: &GraphSources<'a>,
) -> Vec<(usize, pin::SnapshotKey<&'a str>)> {
    let package_key = key.package();
    let Some((parent, version)) = package_key.as_str().rsplit_once('@') else {
        return Vec::new();
    };
    if version.parse::<node_semver::Version>().is_err() {
        return Vec::new();
    }
    let body = &sources.inputs[side].document["snapshots"][key.as_str()];
    let package = &sources.inputs[side].document["packages"][package_key.as_str()];
    let names = peer_names(sources.inputs[side].document, key.as_str());
    let mut dependencies = Vec::new();
    for group in ["dependencies", "optionalDependencies"] {
        for (name, reference) in graph::section(body, group).into_iter().flatten() {
            if package
                .get("peerDependencies")
                .and_then(|v| v.get(name))
                .is_some()
            {
                continue;
            }
            let before = sources.inputs[side].rules.relevant(name, parent, version);
            let after = sources.final_rules.relevant(name, parent, version);
            let changed = before != after
                || (after.len() > 1
                    && sources.inputs[side].tie_break != sources.override_tie_break);
            dependencies.push((group, name, reference, after, changed));
        }
    }
    if !dependencies.iter().any(|(_, _, _, _, changed)| *changed) {
        return Vec::new();
    }
    sources
        .candidates()
        .get(parent)
        .into_iter()
        .flatten()
        .copied()
        .filter(|(source, candidate)| {
            if *candidate == key
                || candidate.package() != package_key
                || sources.inputs[*source].document["packages"][package_key.as_str()] != *package
                || !sources.authorized_patch(candidate.as_str(), metadata)
                || peer_names(sources.inputs[*source].document, candidate.as_str()) == names
            {
                return false;
            }
            let replacement = &sources.inputs[*source].document["snapshots"][candidate.as_str()];
            for group in ["dependencies", "optionalDependencies"] {
                let before = graph::section(body, group);
                let after = graph::section(replacement, group);
                if before.map(Map::len) != after.map(Map::len)
                    || before
                        .into_iter()
                        .flatten()
                        .any(|(name, _)| after.is_none_or(|m| !m.contains_key(name)))
                {
                    return false;
                }
            }
            let other_fields = |field: &str| {
                !matches!(
                    field,
                    "dependencies" | "optionalDependencies" | "transitivePeerDependencies"
                )
            };
            if !body
                .as_object()
                .unwrap()
                .iter()
                .filter(|(field, _)| other_fields(field))
                .eq(replacement
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(field, _)| other_fields(field)))
            {
                return false;
            }
            let mut changed_resolution = false;
            for (group, name, reference, after, changed) in &dependencies {
                let Some(replacement) = replacement
                    .get(*group)
                    .and_then(|v| v.get(*name))
                    .and_then(Value::as_str)
                else {
                    return false;
                };
                if *changed
                    && ((after.len() > 1
                        && sources.inputs[*source].tie_break != sources.override_tie_break)
                        || sources.inputs[*source]
                            .rules
                            .relevant(name, parent, version)
                            != *after)
                {
                    return false;
                }
                if pin::package_key(replacement)
                    != pin::package_key(reference.as_str().expect("dependency reference"))
                {
                    if !changed {
                        return false;
                    }
                    changed_resolution = true;
                }
            }
            changed_resolution
        })
        .collect()
}

#[cfg(test)]
mod witness_contracts {
    use super::*;
    use crate::{
        MergeTarget, WorkspaceConfig, model::config::ResolutionCompatibility, resolve::GraphSource,
    };

    #[test]
    fn resolved_pins_keep_the_importer_spelling_and_the_final_instance() {
        let instance = "lib@1.0.0(host@2.0.0)";
        let doc = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {"dependencies":{
                "alias": {"specifier":"npm:lib@1","version":instance},
                "host": {"specifier":"2","version":"2.0.0"},
                "local": {"specifier":"workspace:*","version":"link:local"}
            }}, "local": {}},
            "packages": {
                "lib@1.0.0":{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"host":"2"}},
                "host@2.0.0":{"resolution":{"integrity":"sha512-host"}}
            },
            "snapshots": {instance:{"dependencies":{"host":"2.0.0"}},"host@2.0.0":{}}
        });
        let lock = crate::Lockfile::parse(&doc.to_string()).unwrap();
        lock.validate(Default::default()).unwrap();
        let project = crate::resolve::ResolvedProject(lock);
        let pin = |name| project.pin(".", "dependencies", name);
        for (name, reference, key) in [
            ("alias", instance, instance),
            ("host", "2.0.0", "host@2.0.0"),
        ] {
            assert_eq!(
                pin(name).unwrap(),
                PinResolution::Snapshot {
                    key: pin::SnapshotKey::from_record(key),
                    reference,
                }
            );
        }
        assert_eq!(pin("local").unwrap(), PinResolution::Link("link:local"));
        let lib = pin::PackageKey::from_record("lib@1.0.0");
        assert!(pin("alias").unwrap().instance_of(lib).is_some());
        assert!(pin("host").unwrap().instance_of(lib).is_none());
        assert!(pin("local").unwrap().instance_of(lib).is_none());
        assert!(pin("absent").is_err());
    }

    fn sources<'a>(docs: [&'a Value; 4], config: &'a WorkspaceConfig) -> GraphSources<'a> {
        GraphSources {
            repair: false,
            sibling_declarations: Default::default(),
            prefer_baseline: false,
            registry: None,
            inputs: docs.map(|document| GraphSource {
                document,
                previous_importers: &Value::Null,
                rules: manifest::Overrides::new(document, config),
                compatibility: ResolutionCompatibility::new(config, config, document),
                same_overrides: true,
                matches_configuration: true,
                unchanged_rules: true,
                tie_break: config.override_tie_break,
            }),
            final_rules: manifest::Overrides::new(&Value::Null, config),
            unqualified_rules: manifest::Overrides::new(&Value::Null, config),
            order: [0, 1, 2, 3],
            candidates: Default::default(),
            artifact_candidates: Default::default(),
            neutral_patches: Default::default(),
            final_publications: Default::default(),
            catalogs: Default::default(),
            configuration: config,
            override_tie_break: config.override_tie_break,
        }
    }

    #[test]
    fn alternative_witness_preserves_ordinary_release_while_rebinding_peer_context() {
        let config = WorkspaceConfig::default();
        let manifests = BTreeMap::new();
        let patches = BTreeMap::new();
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        let make = |host: &str, child: &str| {
            let key = format!("consumer@1.0.0(host@{host})");
            let host_key = format!("host@{host}");
            let child_key = format!("child@{child}");
            json!({
                "packages":{
                    "consumer@1.0.0":{"resolution":{"integrity":"consumer"},"peerDependencies":{"host":"*"}},
                    (host_key.as_str()):{"resolution":{"integrity":host}},
                    (child_key.as_str()):{"resolution":{"integrity":child}}
                },
                "snapshots":{
                    key:{"dependencies":{"host":host,"child":child}},
                    host_key:{},
                    child_key:{}
                }
            })
        };
        let original = make("1.0.0", "1.0.0");
        let tempting = make("2.0.0", "2.0.0");
        let valid = make("2.0.0", "1.0.0");
        let original_key = pin::SnapshotKey::from_record("consumer@1.0.0(host@1.0.0)").to_owned();
        let provider = BTreeMap::from([("host".to_owned(), "2.0.0".to_owned())]);
        // A peer-context match is necessary but insufficient. The first
        // donor has the desired host but would silently replace an ordinary
        // child. Select the later exact witness only when it preserves that
        // child's release; with no such donor no snapshot can be adopted.
        for (last, expected) in [
            (&valid, Some((2, "consumer@1.0.0(host@2.0.0)".to_owned()))),
            (&tempting, None),
        ] {
            let docs = [&original, &tempting, last, &Value::Null];
            let sources = sources(docs, &config);
            let selector = PinSelector {
                context: &context,
                output: &Value::Null,
                sources: &sources,
                workspace_packages: WorkspaceLinks::new(&manifests, &config),
            };
            let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), Some(docs[2])]);
            assert_eq!(
                selector.alternative_witness(0, &original_key, &provider, &mut peers),
                expected
            );
            assert!(
                selector
                    .alternative_witness(0, &original_key, &BTreeMap::new(), &mut peers)
                    .is_none()
            );
        }
    }
}
