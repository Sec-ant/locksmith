//! Rebuild snapshots affected by changes to their peer bindings.
mod binding_scope;
mod environment;
mod importer_scopes;
mod requirements;
use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use environment::{Context, Environment, Environments, Symbol};
use requirements::{
    EDGES, Propagation, ProviderBinding, ProviderEvidence, Requirement, Requirements, Scope,
    propagate, references, select_provider,
};

use serde_json::Map;

use super::{PeerChanges, PeerRequirements};
use crate::{
    LockfileError, PeerVersionMatching, Value, WorkspaceConfig, model::error::missing,
    model::graph, model::patch::hash_in_key, model::pin::package_key, peer,
};

struct PeerRoles<'a> {
    packages: &'a Map<String, Value>,
    selected: HashMap<&'a str, graph::SelectedPeers<'a>>,
    exposed: &'a PeerRequirements,
    nested_alias_peers: Option<OnceCell<HashSet<&'a str>>>,
    dedupe_peers: bool,
}

impl PeerRoles<'_> {
    // pnpm before 11.8 collects a nested dependency under its real name
    // only when its alias is itself a peer name somewhere in the install.
    fn nested_provider(&self, alias: &str, reference: &str) -> bool {
        peer::canonical_binding(alias, reference).0 == alias
            || self.nested_alias_peers.as_ref().is_none_or(|names| {
                names
                    .get_or_init(|| {
                        self.packages
                            .values()
                            .flat_map(|package| {
                                ["peerDependencies", "peerDependenciesMeta"]
                                    .into_iter()
                                    .filter_map(|field| graph::section(package, field))
                                    .flat_map(|entries| entries.keys().map(String::as_str))
                            })
                            .collect()
                    })
                    .contains(alias)
            })
    }

    // A transitive token records the provider seen by the children. A
    // qualifying ordinary alias supplies that provider inside this package.
    fn bind_transitive_aliases(
        &self,
        input: &InputSnapshot<'_>,
        body: &Value,
        bindings: &mut Scope,
    ) {
        if !input.transitive_aliases.is_empty() {
            let local = self.providers(body);
            for &name in &input.transitive_aliases {
                if let (Some(bound), Some(provider)) = (bindings.get_mut(name), local.get(name)) {
                    bound.clone_from(provider);
                }
            }
        }
    }

    // Names supplied by this snapshot's own ordinary dependencies shadow the
    // enclosing provider scope for its descendants. Aliases follow the same
    // runner policy as the effective provider scope.
    fn local_provider_names(&self, key: &str, body: &Value) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for (_, name, value) in requirements::references(body) {
            if self.direct(key, name) || !self.nested_provider(name, value) {
                continue;
            }
            names.insert(name.to_owned());
            names.insert(peer::canonical_binding(name, value).0.to_owned());
        }
        names
    }

    fn direct(&self, key: &str, name: &str) -> bool {
        // A new edge has no selection yet. Its role follows the final
        // declaration, as it does in formats without per-instance bindings.
        if self
            .exposed
            .get(key)
            .is_some_and(|names| names.contains(name))
        {
            return true;
        }
        self.selected
            .get(key)
            .and_then(|peers| peers.direct(name))
            .unwrap_or_else(|| {
                self.packages[package_key(key)]["peerDependencies"]
                    .get(name)
                    .is_some()
            })
    }
}

pub(super) fn rebuild(
    document: &mut Value,
    peers: &mut peer::Merger<'_>,
    changes: PeerChanges,
    config: &WorkspaceConfig,
    exposed: &PeerRequirements,
    peer_sources: &super::assembly::PeerSources,
    source: impl Fn(&str) -> Option<usize>,
) -> Result<Vec<String>, LockfileError> {
    let mut snapshots = std::mem::take(
        document["snapshots"]
            .as_object_mut()
            .expect("assembled snapshots"),
    );
    let mut importers = std::mem::take(
        document["importers"]
            .as_object_mut()
            .expect("assembled importers"),
    );
    let packages = document["packages"]
        .as_object()
        .expect("assembled packages");
    let selected = if crate::model::schema::is_v13(document) {
        snapshots
            .keys()
            .filter_map(|key| {
                peers
                    .origin_side(key)
                    .or_else(|| source(key))
                    .and_then(|side| peers.selected_peers(side, peers.origin_key(key)))
                    .map(|bindings| (key.as_str(), bindings))
            })
            .collect()
    } else {
        HashMap::new()
    };
    let roles = PeerRoles {
        packages,
        selected,
        exposed,
        nested_alias_peers: (config.runner_semantics().peer_alias_by_real_name() == Some(false))
            .then(OnceCell::new),
        dedupe_peers: config.resolution.lock.dedupe_peers,
    };
    let original_roots: BTreeMap<_, _> = importers
        .iter()
        .map(|(id, record)| (id.clone(), importer_scopes::root_pins(record)))
        .collect();
    let global = importer_scopes::installed_snapshots(
        original_roots.values().flatten().cloned(),
        &snapshots,
        &roles,
    );
    let Propagation {
        required,
        affected,
        retired,
    } = propagate(changes, &snapshots, document, peers, &source, &roles)?;
    let mut instances: HashMap<&str, Vec<&str>> = HashMap::new();
    for key in snapshots.keys() {
        instances.entry(package_key(key)).or_default().push(key);
    }
    let dependencies = peers.provider_dependencies();
    let mut provider_names: BTreeSet<_> = dependencies.values().flatten().copied().collect();
    provider_names.extend(affected.values().flatten().map(String::as_str));
    let mut environments = Environments::new(provider_names);
    let dependencies: HashMap<_, Vec<_>> = dependencies
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(name, names)| {
            (
                environments.symbol(name),
                names.into_iter().map(|n| environments.symbol(n)).collect(),
            )
        })
        .collect();
    let mut inputs = HashMap::with_capacity(affected.len());
    for (key, names) in &affected {
        let mut observed: Vec<_> = names.iter().map(|name| environments.symbol(name)).collect();
        observed.sort_unstable();
        let Some(original) = snapshots.get(key) else {
            continue;
        };
        let edges: Vec<_> = references(original)
            .map(|(group, name, reference)| {
                let child = graph::snapshot_key(name, reference, Some(&snapshots));
                let child = match snapshots.get_key_value(&child) {
                    Some((key, _)) => Cow::Borrowed(key.as_str()),
                    None => Cow::Owned(child),
                };
                let unchanged =
                    matches!(child, Cow::Borrowed(_)) && !affected.contains_key(child.as_ref());
                InputEdge {
                    group,
                    name,
                    reference,
                    child,
                    unchanged,
                    peer: roles.direct(key, name),
                    can_be_full_key: peers.has_release(package_key(reference)),
                }
            })
            .collect();
        let transitive_aliases = edges
            .iter()
            .filter_map(|edge| {
                let (name, _) = peer::canonical_binding(edge.name, edge.reference);
                (!edge.peer
                    && edge.name != name
                    && graph::transitive(original).any(|peer| peer == name)
                    && roles.nested_provider(edge.name, edge.reference))
                .then_some(name)
            })
            .collect();
        inputs.insert(
            key.as_str(),
            InputSnapshot {
                names,
                original,
                observed,
                edges,
                transitive_aliases,
            },
        );
    }
    let mut resolver = Resolver {
        snapshots: &snapshots,
        instances,
        roles: &roles,
        peer_sources,
        required: &required,
        affected: &affected,
        retired: &retired,
        peers,
        source,
        policy: &config.resolution,
        peer_matching: match PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref()) {
            // Selecting a new competing provider is a stronger claim than
            // inspecting a recorded one. Retain conservative semver when
            // no specific runner was selected.
            PeerVersionMatching::Unspecified => PeerVersionMatching::Semver,
            selected => selected,
        },
        global: &global,
        project: BTreeSet::new(),
        scope_id: 0,
        environments,
        inputs: &inputs,
        provider_dependencies: dependencies,
        written: HashMap::new(),
        deferred_contexts: BTreeMap::new(),
        pending: BTreeSet::new(),
        traversal: Traversal::default(),
        selected_providers: HashMap::new(),
    };
    resolver.resolve_importers(
        &mut importers,
        &original_roots,
        config.resolution.workspace_root_peers,
    )?;
    for (key, context) in resolver.deferred_contexts {
        let bindings = context
            .bindings
            .into_iter()
            .map(|(name, value)| {
                (
                    resolver.environments.text(name).to_owned(),
                    resolver.environments.text(value).to_owned(),
                )
            })
            .collect();
        resolver.peers.record_context(
            context.side,
            resolver.environments.text(context.original),
            resolver.environments.text(key),
            bindings,
        );
    }
    let written = resolver.written;
    let mut pending = resolver.pending;
    let mut replacements: Vec<_> = written
        .into_iter()
        .filter_map(|(key, instance)| {
            if let Cow::Borrowed(body) = instance.body
                && snapshots
                    .get(&key)
                    .is_some_and(|existing| std::ptr::eq(existing, body))
            {
                return None;
            }
            Some((key, instance.body.into_owned()))
        })
        .collect();
    replacements.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    snapshots.extend(replacements);
    pending.retain(|key| !snapshots.contains_key(key));
    document["snapshots"] = Value::Object(snapshots);
    document["importers"] = Value::Object(importers);
    Ok(pending.into_iter().collect())
}

struct InputSnapshot<'a> {
    names: &'a BTreeSet<String>,
    original: &'a Value,
    observed: Vec<Symbol>,
    edges: Vec<InputEdge<'a>>,
    transitive_aliases: BTreeSet<&'a str>,
}
struct InputEdge<'a> {
    group: &'a str,
    name: &'a str,
    reference: &'a str,
    child: Cow<'a, str>,
    unchanged: bool,
    peer: bool,
    can_be_full_key: bool,
}

type AddedPeerEdge<'a> = (&'static str, &'a str, String, bool);

#[derive(Clone, Copy)]
struct SnapshotEdges<'pass, 'input> {
    input: &'pass InputSnapshot<'input>,
    added_edges: &'pass [AddedPeerEdge<'input>],
    unbound: &'pass BTreeSet<String>,
}

struct DeferredContext {
    side: usize,
    original: Symbol,
    bindings: Vec<(Symbol, Symbol)>,
}

struct ResolvedInstance<'a> {
    side: usize,
    original: Symbol,
    // Prefer fewer changed peer names, then fewer changed provider versions.
    changes: Option<(usize, usize)>,
    body: Cow<'a, Value>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SnapshotContext {
    snapshot: Symbol,
    scope_id: usize,
    provider_context: Context,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct InstanceKey {
    snapshot: Symbol,
    scope_id: usize,
    identity: Symbol,
}

#[derive(Default)]
struct Traversal {
    input_cache: HashMap<SnapshotContext, Symbol>,
    cache: HashMap<SnapshotContext, Symbol>,
    active: HashSet<InstanceKey>,
    completed: HashMap<InstanceKey, Symbol>,
    back_edges: HashSet<InstanceKey>,
}

impl Traversal {
    fn remember(&mut self, state: SnapshotContext, input: SnapshotContext, resolved: Symbol) {
        self.cache.insert(state, resolved);
        self.input_cache.insert(input, resolved);
    }
}

struct Resolver<'a, 'm, 'd, F> {
    snapshots: &'a Map<String, Value>,
    instances: HashMap<&'a str, Vec<&'a str>>,
    roles: &'a PeerRoles<'a>,
    peer_sources: &'a super::assembly::PeerSources,
    required: &'a Requirements,
    affected: &'a PeerRequirements,
    retired: &'a PeerRequirements,
    peers: &'m mut peer::Merger<'d>,
    source: F,
    policy: &'a crate::ResolutionSettings,
    peer_matching: PeerVersionMatching,
    global: &'a BTreeSet<String>,
    project: BTreeSet<String>,
    scope_id: usize,
    environments: Environments,
    inputs: &'a HashMap<&'a str, InputSnapshot<'a>>,
    provider_dependencies: HashMap<Symbol, Vec<Symbol>>,
    deferred_contexts: BTreeMap<Symbol, DeferredContext>,
    written: HashMap<String, ResolvedInstance<'a>>,
    pending: BTreeSet<String>,
    traversal: Traversal,
    selected_providers: HashMap<(Symbol, Symbol), Option<ProviderBinding>>,
}

impl<'a, F: Fn(&str) -> Option<usize>> Resolver<'a, '_, '_, F> {
    fn finish_snapshot(&self, key: &str, input: &InputSnapshot<'_>, body: &mut Cow<'a, Value>) {
        let mut transitive: BTreeSet<&str> = input
            .original
            .get("transitivePeerDependencies")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        transitive.extend(
            self.required
                .get(key)
                .into_iter()
                .flatten()
                .filter(|(name, _)| !self.roles.direct(key, name))
                .map(|(name, _)| name.as_str()),
        );
        if let Some(retired) = self.retired.get(key) {
            transitive.retain(|name| !retired.contains(*name));
        }
        for group in EDGES {
            if graph::section(body, group).is_some_and(Map::is_empty) {
                body.to_mut()
                    .as_object_mut()
                    .expect("snapshot mapping")
                    .remove(group);
            }
        }
        if !transitive.is_empty() {
            if !body["transitivePeerDependencies"]
                .as_array()
                .is_some_and(|prev| {
                    prev.iter()
                        .filter_map(Value::as_str)
                        .eq(transitive.iter().copied())
                })
            {
                body.to_mut()["transitivePeerDependencies"] = Value::Array(
                    transitive
                        .into_iter()
                        .map(|n| Value::String(n.into()))
                        .collect(),
                );
            }
        } else if body.get("transitivePeerDependencies").is_some() {
            body.to_mut()
                .as_object_mut()
                .expect("snapshot mapping")
                .remove("transitivePeerDependencies");
        }
    }

    fn publish_instance(
        &mut self,
        side: usize,
        original_key: &str,
        original_bindings: Option<&Scope>,
        desired: String,
        bindings: Scope,
        mut body: Cow<'a, Value>,
    ) -> Result<Symbol, LockfileError> {
        let original_identity = self.environments.symbol(original_key);
        let identity = self.environments.symbol(&desired);
        if let Some(ResolvedInstance { body: existing, .. }) = self.written.get_mut(&desired)
            && (existing.get("optional").and_then(Value::as_bool) != Some(true)
                || body.get("optional").and_then(Value::as_bool) != Some(true))
        {
            // An instance is optional only when every consumer is optional.
            for record in [existing, &mut body] {
                if record.get("optional").is_some() {
                    record
                        .to_mut()
                        .as_object_mut()
                        .expect("snapshot mapping")
                        .remove("optional");
                }
            }
        }
        let name_changes = original_bindings.map(|before| {
            let added = bindings
                .keys()
                .filter(|name| !before.contains_key(*name))
                .count();
            let value_changes = bindings
                .iter()
                .filter(|(name, value)| {
                    before.get(*name).is_some_and(|old| {
                        if self.policy.lock.dedupe_peers {
                            package_key(old) != package_key(value)
                                || hash_in_key(old) != hash_in_key(value)
                        } else {
                            old != *value
                        }
                    })
                })
                .count();
            (before.len() + 2 * added - bindings.len(), value_changes)
        });
        let replace = self
            .written
            .get(&desired)
            .map_or(
                Some(true),
                |ResolvedInstance {
                     side: old_side,
                     original,
                     changes: old_name_changes,
                     body: existing,
                 }| {
                    // Preserve an already locked instance when another context
                    // converges on its identity. Both bodies have been repaired
                    // under the final configuration; source preference still wins
                    // when they originate on different branches.
                    let old_exact = *original == identity;
                    let new_exact = original_identity == identity;
                    if *old_side == side && old_exact != new_exact {
                        return Some(new_exact);
                    }
                    if *old_side == side
                        && let (Some(old_changes), Some(changes)) = (old_name_changes, name_changes)
                        && *old_changes != changes
                    {
                        return Some(changes < *old_changes);
                    }
                    self.peers.prefer_record(*old_side, existing, side, &body)
                },
            )
            .ok_or_else(|| {
                missing(
                    &["snapshots", &desired],
                    "new peer contexts produce different dependency records",
                )
            })?;
        if replace {
            self.written.insert(
                desired.clone(),
                ResolvedInstance {
                    side,
                    original: original_identity,
                    changes: name_changes,
                    body,
                },
            );
            // Keep input provenance stable while other roots still read it.
            if self.snapshots.contains_key(&desired) {
                let bindings = bindings
                    .iter()
                    .map(|(name, value)| {
                        (
                            self.environments.symbol(name),
                            self.environments.symbol(value),
                        )
                    })
                    .collect();
                self.deferred_contexts.insert(
                    identity,
                    DeferredContext {
                        side,
                        original: original_identity,
                        bindings,
                    },
                );
            } else {
                self.peers
                    .record_context(side, original_key, &desired, bindings);
            }
        }
        Ok(identity)
    }

    fn node(&mut self, key: &str, scope: &Environment) -> Result<Option<Symbol>, LockfileError> {
        // Rebinding can expose a locked provider outside the initially selected
        // graph. Send that reference through the same assembly worklist so its
        // configuration, overrides, metadata and dependency closure are checked.
        let Some(input) = self.inputs.get(key) else {
            if !self.snapshots.contains_key(key) && !self.written.contains_key(key) {
                self.pending.insert(key.into());
            }
            return Ok(None);
        };
        let protected;
        let scope = if self.peer_sources.requires(key) {
            // A verified file/registry binding selects a complete source record.
            // Keep its repaired direct peer when rebuilding the surrounding scope.
            let providers: Vec<_> = input
                .edges
                .iter()
                .filter(|edge| {
                    let local = |raw: &str| {
                        raw.starts_with("link:")
                            || crate::model::pin::file_pin(edge.name, raw).is_some()
                    };
                    edge.peer
                        && self.peer_sources.requires_binding(key, edge.name)
                        && (local(edge.reference)
                            || self.environments.get(scope, edge.name).is_some_and(local))
                })
                .map(|edge| (edge.name, edge.reference))
                .collect();
            protected = self.environments.overlay(scope, providers);
            &protected
        } else {
            scope
        };
        let names = input.names;
        let symbol = self.environments.symbol(key);
        let input_state = SnapshotContext {
            snapshot: symbol,
            scope_id: self.scope_id,
            provider_context: self.input_context(key, scope),
        };
        if let Some(resolved) = self.traversal.input_cache.get(&input_state) {
            return Ok(Some(*resolved));
        }
        let mut state = SnapshotContext {
            snapshot: symbol,
            scope_id: self.scope_id,
            provider_context: self.environments.project(scope, &self.inputs[key].observed),
        };
        let side = self
            .peers
            .origin_side(key)
            .or_else(|| (self.source)(key))
            .ok_or_else(|| missing(&["snapshots", key], "missing peer instance origin"))?;
        let original = input.original;
        let previous = OnceCell::new();
        let known = self.peers.binding_context_with(side, key, || {
            Cow::Borrowed(previous.get_or_init(|| {
                let mut previous = self.environments.owned(scope);
                previous.extend(self.roles.providers(original));
                previous
            }))
        });
        let previous = previous.into_inner().unwrap_or_default();
        let mut bindings = match known {
            Some(bindings) => bindings,
            None if self.unchanged_context(key, scope) => {
                // Existing opaque identities remain valid when no affected
                // dependency edge or peer requirement changes in their closure.
                self.traversal.remember(state, input_state, state.snapshot);
                return Ok(None);
            }
            None => self
                .peers
                .resolution_context(side, key, &previous)
                .ok_or_else(|| {
                    missing(
                        &["snapshots", key],
                        "peer bindings are ambiguous in the supplied dependency graph",
                    )
                })?,
        };
        let original_key = self.peers.origin_key(key).to_owned();
        let original_bindings = self.peers.original_context(side, &original_key, &previous);
        let unbound = self.bind_providers(key, scope, input, &mut bindings)?;
        self.roles
            .bind_transitive_aliases(input, original, &mut bindings);
        // Resolve missing providers before memoization: their concrete context
        // can depend on enclosing peers absent from this node's old identity.
        state.provider_context = self.environments.overlay_context(
            state.provider_context,
            bindings
                .iter()
                .filter(|(name, _)| names.contains(*name))
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        let indirect = self.indirect_context(key, scope, &bindings);
        state.provider_context = self.environments.combine(state.provider_context, indirect);
        if let Some(resolved) = self.traversal.cache.get(&state) {
            self.traversal.input_cache.insert(input_state, *resolved);
            return Ok(Some(*resolved));
        }
        let encode = |peers: &mut peer::Merger<'_>, bindings: &Scope| {
            peers
                .context_identity(side, key, bindings, &previous)
                .ok_or_else(|| {
                    missing(
                        &["snapshots", key],
                        "peer identity encoding cannot be verified",
                    )
                })
        };
        let initial = encode(self.peers, &bindings)?;
        let instance = InstanceKey {
            snapshot: state.snapshot,
            scope_id: self.scope_id,
            identity: self.environments.symbol(&initial),
        };
        // Once a deduplicated instance is complete, enclosing contexts that
        // produce the same identity reuse its selected dependency record.
        if self.policy.lock.dedupe_peers
            && let Some(&resolved) = self.traversal.completed.get(&instance)
        {
            self.traversal.remember(state, input_state, resolved);
            return Ok(Some(resolved));
        }
        if !self.traversal.active.insert(instance) {
            self.traversal.back_edges.insert(instance);
            // The owning frame verifies that the identity stays unchanged.
            self.traversal
                .remember(state, input_state, instance.identity);
            return Ok(Some(instance.identity));
        }
        let (mut body, added_edges) = self.prepare_edges(key, input, &bindings, &unbound)?;
        let edges = SnapshotEdges {
            input,
            added_edges: &added_edges,
            unbound: &unbound,
        };
        let (desired, settled) = self.settle_edges(
            scope,
            edges,
            &mut body,
            &mut bindings,
            initial.clone(),
            encode,
        )?;
        self.traversal.active.remove(&instance);
        if !settled || (self.traversal.back_edges.remove(&instance) && desired != initial) {
            return Err(missing(
                &["snapshots", key],
                "new peer identities do not reach a stable cycle",
            ));
        }
        self.finish_snapshot(key, input, &mut body);
        let resolved = self.publish_instance(
            side,
            &original_key,
            original_bindings.as_deref(),
            desired,
            bindings,
            body,
        )?;
        self.traversal.remember(state, input_state, resolved);
        if self.policy.lock.dedupe_peers {
            self.traversal.completed.insert(instance, resolved);
        }
        Ok(Some(resolved))
    }

    fn prepare_edges(
        &mut self,
        key: &str,
        input: &InputSnapshot<'a>,
        bindings: &Scope,
        unbound: &BTreeSet<String>,
    ) -> Result<(Cow<'a, Value>, Vec<AddedPeerEdge<'a>>), LockfileError> {
        let edges = &input.edges;
        let mut body = Cow::Borrowed(input.original);
        for edge in edges {
            let (group, name, value, is_peer) = (edge.group, edge.name, edge.reference, edge.peer);
            if is_peer && unbound.contains(name) {
                body.to_mut()[group]
                    .as_object_mut()
                    .expect("dependency mapping")
                    .remove(name);
                continue;
            }
            if is_peer
                && let Some(bound) = self.bound_reference(name, value, bindings)?
                && bound != value
            {
                body.to_mut()[group][name] = Value::String(bound);
            }
        }
        let mut added_edges = Vec::new();
        for (name, requirement) in self.required.get(key).into_iter().flatten() {
            // A donor can have an unbound optional peer which the new scope
            // supplies. Only direct peer declarations need a dependency edge.
            if self.roles.direct(key, name)
                && let Some(binding) = bindings.get(name)
                && EDGES.iter().all(|group| body[*group].get(name).is_none())
            {
                let group = if requirement.optional {
                    "optionalDependencies"
                } else {
                    "dependencies"
                };
                body.to_mut()[group][name] = binding.clone().into();
                added_edges.push((
                    group,
                    name.as_str(),
                    binding.clone(),
                    self.peers.has_release(package_key(binding)),
                ));
            }
        }
        Ok((body, added_edges))
    }

    fn edge_scope(&mut self, scope: &Environment, body: &Value, bindings: &Scope) -> Environment {
        let inherited = bindings.iter().map(|(n, v)| (n.as_str(), v.as_str()));
        if references(body).any(|(_, n, v)| peer::canonical_binding(n, v).0 != n) {
            let local = self.roles.providers(body);
            self.environments.overlay(
                scope,
                inherited.chain(local.iter().map(|(n, v)| (n.as_str(), v.as_str()))),
            )
        } else {
            self.environments.overlay(
                scope,
                inherited.chain(references(body).map(|(_, n, v)| (n, v))),
            )
        }
    }

    fn settle_edges(
        &mut self,
        scope: &Environment,
        edges: SnapshotEdges<'_, 'a>,
        body: &mut Cow<'a, Value>,
        bindings: &mut Scope,
        initial: String,
        encode: impl Fn(&mut peer::Merger<'_>, &Scope) -> Result<String, LockfileError>,
    ) -> Result<(String, bool), LockfileError> {
        let SnapshotEdges {
            input,
            added_edges,
            unbound,
        } = edges;
        let mut desired = initial;
        let mut settled = false;
        for _ in 0..=(input.edges.len() + added_edges.len()) {
            let local = self.edge_scope(scope, body, bindings);
            let mut changed = false;
            for (group, name, initial_ref, is_peer, edge_child, unchanged, can_be_full_key) in input
                .edges
                .iter()
                .map(|edge| {
                    (
                        edge.group,
                        edge.name,
                        edge.reference,
                        edge.peer,
                        Some(edge.child.as_ref()),
                        edge.unchanged,
                        edge.can_be_full_key,
                    )
                })
                .chain(
                    added_edges
                        .iter()
                        .map(|(group, name, initial_ref, can_be_full_key)| {
                            (
                                *group,
                                *name,
                                initial_ref.as_str(),
                                true,
                                None,
                                false,
                                *can_be_full_key,
                            )
                        }),
                )
            {
                if is_peer && unbound.contains(name) {
                    continue;
                }
                let bound = if is_peer {
                    self.bound_reference(name, initial_ref, bindings)?
                } else {
                    None
                };
                let mut chosen = bound.as_deref().unwrap_or(initial_ref);
                let from_scope = if is_peer && input.names.contains(name) {
                    self.bound_from_scope(name, chosen, scope)?
                } else {
                    None
                };
                if let Some(provider) = from_scope.as_deref()
                    && package_key(provider) == package_key(chosen)
                {
                    chosen = provider;
                }
                let child;
                let next = if chosen.starts_with("link:") {
                    chosen
                } else {
                    let unchanged_input = chosen == initial_ref;
                    child = if (!unchanged_input || can_be_full_key)
                        && (self.written.contains_key(chosen)
                            || self.peers.origin_side(chosen).is_some()
                            || self.roles.packages.contains_key(package_key(chosen))
                            || self.peers.has_release(package_key(chosen)))
                    {
                        Cow::Borrowed(chosen)
                    } else if let Some(edge_child) = edge_child.filter(|_| unchanged_input) {
                        Cow::Borrowed(edge_child)
                    } else {
                        Cow::Owned(graph::snapshot_key(name, chosen, Some(self.snapshots)))
                    };
                    let unchanged = unchanged_input
                        && unchanged
                        && edge_child.is_some_and(|c| c == child.as_ref());
                    let rebound = if unchanged {
                        None
                    } else {
                        self.node(&child, &local)?
                    };
                    let key = rebound.map_or(child.as_ref(), |id| self.environments.text(id));
                    key.strip_prefix(name)
                        .and_then(|s| s.strip_prefix('@'))
                        .unwrap_or(key)
                };
                if is_peer
                    && let Some(binding) = bindings.get_mut(name)
                    && *binding != next
                {
                    next.clone_into(binding);
                }
                if body[group][name].as_str() != Some(next) {
                    changed = true;
                    body.to_mut()[group][name] = Value::String(next.into());
                }
            }
            let edge_names: BTreeSet<&str> = input
                .edges
                .iter()
                .map(|edge| edge.name)
                .chain(added_edges.iter().map(|edge| edge.1))
                .collect();
            let mut refreshed = Vec::new();
            for (name, value) in bindings.iter() {
                if edge_names.contains(name.as_str()) || value.starts_with("link:") {
                    continue;
                }
                let child = graph::snapshot_key(name, value, Some(self.snapshots));
                if !self.affected.contains_key(&child) && !self.written.contains_key(&child) {
                    continue;
                }
                if let Some(resolved) = self.node(&child, &local)? {
                    let key = self.environments.text(resolved);
                    let next = key
                        .strip_prefix(name)
                        .and_then(|suffix| suffix.strip_prefix('@'))
                        .unwrap_or(key);
                    refreshed.extend((next != value).then(|| (name.clone(), next.to_owned())));
                }
            }
            for (name, next) in refreshed {
                bindings.insert(name, next);
                changed = true;
            }
            if changed {
                self.roles.bind_transitive_aliases(input, body, bindings);
            }
            let next = encode(self.peers, bindings)?;
            changed |= desired != next;
            desired = next;
            if !changed {
                settled = true;
                break;
            }
        }
        Ok((desired, settled))
    }
}
