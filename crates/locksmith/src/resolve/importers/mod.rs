//! Select workspace pins, then bind each importer to its final peer providers.
mod pin_selection;
use super::{AttemptError, GraphSources, MergeContext, peer_names, preference::ConflictingAliases};
use crate::{
    LockfileError, Value, model::graph, model::manifest, model::patch, model::pin, model::schema,
    model::workspace_links::WorkspaceLinks, peer,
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
}

struct Pin {
    side: usize,
    reference: String,
    key: String,
    // A pin borrowed from another context must check every visible provider.
    borrowed: bool,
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
    let overrides = manifest::Overrides::new(output, context.configuration);
    let mut missing_requests = super::MissingRequests::new(additional);
    for (id, package) in context.manifests.get_key_value(".").into_iter().chain(
        context
            .manifests
            .iter()
            .filter(|(id, _)| id.as_str() != "."),
    ) {
        let mut record = importer_metadata(id, package, sources)?;
        let declarations = manifest::declarations(package, &overrides, id)?;
        let mut roots = BTreeMap::new();
        for (name, (group, specifier)) in &declarations {
            let selected = selector.select(
                name,
                group,
                specifier,
                id,
                package,
                preferences.contains(id, name),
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
        let references = selector.stabilized_references(
            id,
            &roots,
            &importers,
            &previous_scopes,
            preferences,
            peers,
        )?;
        for (name, (group, specifier)) in declarations {
            if record.get(group).is_none() {
                record[group] = json!({});
            }
            let version = references
                .get(name)
                .unwrap_or_else(|| &roots[name].reference);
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
    })
}

struct PinSelector<'a, 'graph> {
    context: &'a MergeContext<'a>,
    output: &'a Value,
    sources: &'a GraphSources<'graph>,
    workspace_packages: WorkspaceLinks<'a>,
}

#[derive(Default)]
struct ConfiguredRoots<'graph> {
    roots: BTreeMap<(usize, String), Vec<(usize, &'graph str)>>,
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
) -> Result<Value, LockfileError> {
    let docs = sources.documents();
    let mut record = sources
        .order
        .iter()
        .find_map(|side| docs[*side].get("importers")?.get(id))
        .cloned()
        .unwrap_or_else(|| json!({}));
    for group in schema::DEPENDENCY_GROUPS {
        record
            .as_object_mut()
            .ok_or_else(|| missing(&["importers", id], "expected importer mapping"))?
            .remove(group);
    }
    for (field, source) in [
        ("dependenciesMeta", package.get("dependenciesMeta")),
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
        let has_witness = roots.values().any(|pin| {
            !pin.reference.starts_with("link:")
                && !self.sources.inputs[pin.side].unchanged_rules
                && !configured
                    .roots
                    .entry((pin.side, pin.key.clone()))
                    .or_insert_with(|| {
                        configured_peer_roots(&pin.key, pin.side, self.output, self.sources)
                    })
                    .is_empty()
        });
        if has_witness {
            let mut available = roots
                .iter()
                .map(|(name, pin)| (name.clone(), peer::root_provider(id, &pin.reference)))
                .collect::<BTreeMap<_, _>>();
            for (name, reference) in workspace_root_providers(id, importers, self.context) {
                available.entry(name).or_insert(reference);
            }
            let available = peer::canonical_providers(&available);
            for (name, pin) in roots {
                if pin.reference.starts_with("link:")
                    || self.sources.inputs[pin.side].unchanged_rules
                {
                    continue;
                }
                let witnesses = configured
                    .roots
                    .entry((pin.side, pin.key.clone()))
                    .or_insert_with(|| {
                        configured_peer_roots(&pin.key, pin.side, self.output, self.sources)
                    });
                if witnesses.is_empty() {
                    continue;
                }
                let Some(before) =
                    peers.binding_context(pin.side, &pin.key, &previous_scopes[pin.side])
                else {
                    continue;
                };
                for (source, candidate) in witnesses {
                    let Some(after) =
                        peers.binding_context(*source, candidate, &previous_scopes[*source])
                    else {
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
                    configured.sources.insert((*candidate).to_owned(), *source);
                    pin.side = *source;
                    pin.reference = reference(name, candidate);
                    pin.key = (*candidate).to_owned();
                    pin.borrowed = true;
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
            if pin.reference.starts_with("link:") {
                continue;
            }
            let hash = sources
                .desired_patch(&pin.key, output)
                .map_err(|_| missing(&["importers", id, name], "competing patch selectors"))?;
            if hash == patch::hash_in_key(&pin.key) {
                continue;
            }
            let key = peers.repatch(pin.side, &pin.key, hash).ok_or_else(|| {
                missing(
                    &["importers", id, name],
                    "patch identity requires the original peer bindings",
                )
            })?;
            patched.insert(name.as_str(), reference(name, &key));
        }
        Ok(patched)
    }

    fn stabilized_references<'roots>(
        &self,
        id: &str,
        roots: &'roots BTreeMap<String, Pin>,
        importers: &Map<String, Value>,
        previous_scopes: &[Providers; 4],
        preferences: &super::preference::Preferences,
        peers: &mut peer::Merger<'_>,
    ) -> Result<BTreeMap<&'roots str, String>, AttemptError> {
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
        let mut current = BTreeMap::<&str, String>::new();
        // Provider changes propagate at most one root dependency per pass in an
        // acyclic peer graph. Existing coherent cycles settle without changes.
        let mut remaining = roots.len();
        loop {
            let mut providers = Providers::new();
            for (name, reference) in workspace_root_providers(id, importers, self.context) {
                providers.insert(name, reference);
            }
            providers.extend(roots.iter().map(|(name, pin)| {
                let version = current
                    .get(name.as_str())
                    .or_else(|| patched.get(name.as_str()))
                    .unwrap_or(&pin.reference);
                (name.clone(), peer::root_provider(id, version))
            }));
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
                if pin.reference.starts_with("link:") {
                    continue;
                }
                let names = peer_names(docs[pin.side], &pin.key);
                let changes = if pin.borrowed {
                    provider_bindings.as_ref()
                } else {
                    &changed_providers[pin.side]
                };
                let needs_rebinding = if pin.borrowed {
                    match peers.source_context(pin.side, &pin.key, &previous_scopes[pin.side]) {
                        Some(bindings) => bindings.iter().any(|(peer, old)| {
                            peer != "patch_hash"
                                && provider_bindings.get(peer).is_some_and(|new| new != old)
                        }),
                        None => names.iter().any(|peer| changes.contains_key(peer)),
                    }
                } else {
                    names.iter().any(|peer| changes.contains_key(peer))
                };
                // A borrowed snapshot can already use the selected provider while
                // importer declarations still disagree on which instance to use.
                if !needs_rebinding && (!pin.borrowed || names.is_empty()) {
                    continue;
                }
                let existing = self
                    .importer_witness(
                        id,
                        name,
                        pin,
                        &names,
                        &previous_bindings,
                        &provider_bindings,
                    )
                    .map_err(AttemptError::ConflictingAliases);
                if !needs_rebinding && matches!(existing, Ok(None)) {
                    continue;
                }
                let rebound = existing.and_then(|existing| {
                    if let Some(binding) = existing {
                        return Ok(binding);
                    }
                    if preferences.contains(id, name)
                        && let Some(binding) =
                            self.alternative_witness(pin, &provider_bindings, peers)
                    {
                        return Ok(binding);
                    }
                    peers
                        .rebind_importer_changes(
                            pin.side,
                            &pin.key,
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
                    Ok(binding) => binding,
                    Err(error) => {
                        if unresolved.is_none()
                            || matches!(
                                (&unresolved, &error),
                                (
                                    Some(AttemptError::MayRetry(_)),
                                    AttemptError::ConflictingAliases(_)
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
                if &version != patched.get(name.as_str()).unwrap_or(&pin.reference) {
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
                return Ok(patched);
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
        pin: &Pin,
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
            (docs[pin.side], &pin.key),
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
        pin: &Pin,
        provider_bindings: &Providers,
        peers: &mut peer::Merger<'_>,
    ) -> Option<(usize, String)> {
        let docs = self.sources.documents();
        let locator = pin::package_key(&pin.key);
        let (actual, _) = locator.rsplit_once('@')?;
        self.sources
            .candidates()
            .get(actual)?
            .iter()
            .find_map(|&(side, key)| {
                (key != pin.key
                    && pin::package_key(key) == locator
                    && patch::hash_in_key(key) == patch::hash_in_key(&pin.key)
                    && graph::same_package(
                        &docs[side]["packages"][locator],
                        &docs[pin.side]["packages"][locator],
                    )
                    && peers.witnesses_scope(side, (pin.side, &pin.key), key, provider_bindings)
                    && super::preference::ordinary_edges_match(
                        docs[pin.side],
                        &pin.key,
                        docs[side],
                        key,
                        true,
                    ))
                .then(|| (side, key.to_owned()))
            })
    }
}

fn configured_peer_roots<'a>(
    key: &str,
    side: usize,
    metadata: &Value,
    sources: &GraphSources<'a>,
) -> Vec<(usize, &'a str)> {
    let package_key = pin::package_key(key);
    let Some((parent, version)) = package_key.rsplit_once('@') else {
        return Vec::new();
    };
    if version.parse::<node_semver::Version>().is_err() {
        return Vec::new();
    }
    let body = &sources.inputs[side].document["snapshots"][key];
    let package = &sources.inputs[side].document["packages"][package_key];
    let names = peer_names(sources.inputs[side].document, key);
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
                || pin::package_key(candidate) != package_key
                || sources.inputs[*source].document["packages"][package_key] != *package
                || !sources.authorized_patch(candidate, metadata)
                || peer_names(sources.inputs[*source].document, candidate) == names
            {
                return false;
            }
            let replacement = &sources.inputs[*source].document["snapshots"][*candidate];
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
