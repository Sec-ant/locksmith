use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
};

use serde_json::Map;

use super::projection::ProjectionError;
use crate::{Value, WorkspaceConfig, model::graph, model::pin, model::schema, peer, resolve};

mod installed;
mod nested;
mod shared_child;

type Providers = BTreeMap<String, String>;

fn configuration<'a>(
    supplied: Option<&'a WorkspaceConfig>,
    installed: &Value,
) -> Result<Cow<'a, WorkspaceConfig>, crate::LockfileError> {
    if let Some(config) = supplied {
        return Ok(Cow::Borrowed(config));
    }
    let mut config = WorkspaceConfig::default();
    config.resolution.lock = crate::LockSettings::from_document(installed, None)?;
    Ok(Cow::Owned(config))
}

struct FinalScope<'a> {
    config: Option<&'a WorkspaceConfig>,
    baseline_config: Option<&'a WorkspaceConfig>,
    declared: &'a Providers,
    bindings: Cow<'a, Providers>,
    native: &'a Providers,
}

impl<'a> FinalScope<'a> {
    fn new(
        [baseline_config, config]: [Option<&'a WorkspaceConfig>; 2],
        declared: &'a Providers,
        native: &'a Providers,
    ) -> Self {
        Self {
            config,
            baseline_config,
            declared,
            bindings: peer::canonical_providers(declared),
            native,
        }
    }

    /// Replacing just this root can complete the exact installed scope. In
    /// that scope nested providers can shadow the importer's own providers.
    fn installed_with(&self, name: &str, reference: &str) -> bool {
        self.declared.len() == self.native.len()
            && self.declared.iter().all(|(alias, pin)| {
                let selected = if alias == name { reference } else { pin };
                self.native.get(alias).map(String::as_str) == Some(selected)
            })
    }
}

struct Pin {
    group: &'static str,
    name: String,
    side: usize,
    reference: String,
}

#[derive(Default)]
pub(super) struct ReboundGraph {
    pub(super) snapshots: BTreeMap<String, Vec<(usize, Value)>>,
    pub(super) peer_roots: [BTreeSet<String>; 2],
    pub(super) packages: [BTreeSet<String>; 2],
}

impl ReboundGraph {
    // Many workspace importers can inherit the same root provider. Keep a
    // distinct body from the same source so assembly can check the collision.
    fn record(&mut self, key: String, side: usize, body: Value) {
        let records = self.snapshots.entry(key).or_default();
        if !records
            .iter()
            .any(|(source, record)| *source == side && *record == body)
        {
            records.push((side, body));
        }
    }
}

enum Replacement {
    Projected(BTreeMap<String, Value>),
    Installed,
}

struct Bound {
    peer_roots: Vec<String>,
    replacement: Option<Replacement>,
    reference: String,
    projected_provider: Option<String>,
}

impl Bound {
    fn installed(reference: &str) -> Self {
        Self {
            replacement: Some(Replacement::Installed),
            reference: reference.into(),
            projected_provider: None,
            peer_roots: Vec::new(),
        }
    }
}

/// Rebind an importer against the providers it will actually use. The locked
/// source of each root supplies its ordinary dependencies and untouched peers.
pub(super) fn bind(
    locks: [&crate::Lockfile; 2],
    importers: &mut super::manifest_changes::ImporterOverlay<'_>,
    retained: &mut Map<String, Value>,
    adopted: &mut Map<String, Value>,
    unchanged: &mut HashSet<String>,
    configs: [Option<&WorkspaceConfig>; 2],
) -> Result<ReboundGraph, ProjectionError> {
    let config = configs[1];
    let inherit = config.is_none_or(|c| c.resolution.workspace_root_peers);
    let mut rebound = ReboundGraph::default();
    let docs = locks.map(|lock| lock.project().expect("checked project"));
    let mut workspace_changed = BTreeSet::new();
    if let [Some(before), Some(after)] = configs {
        for (catalog, entries) in before.catalogs.iter().chain(after.catalogs.iter()) {
            for name in entries.keys() {
                if before.catalogs.get(catalog).and_then(|m| m.get(name))
                    != after.catalogs.get(catalog).and_then(|m| m.get(name))
                {
                    workspace_changed.insert(name.clone());
                }
            }
        }
        let overrides = |config: &WorkspaceConfig| -> BTreeMap<String, String> {
            config
                .overrides
                .iter()
                .flatten()
                .map(|(selector, value)| (selector.clone(), value.clone()))
                .collect()
        };
        let [old, new] = [overrides(before), overrides(after)];
        for selector in old.keys().chain(new.keys()) {
            if old.get(selector) != new.get(selector) {
                workspace_changed.insert(
                    crate::model::manifest::override_selector(selector)
                        .1
                        .to_owned(),
                );
            }
        }
    }
    let mut peers = peer::Merger::from_locks(
        crate::DocumentKind::Project,
        [Some(locks[0]), Some(locks[1]), None],
    );
    if let Some(config) = config {
        peers.configure_context(
            [0, 1, 2, 3],
            config.resolution.lock.dedupe_peers,
            config.linked_peer_encoding,
        );
    }
    // Resolve the root first so workspace members inherit its final providers.
    let mut root_unchanged = docs
        .map(|doc| !inherit || doc.get("importers").and_then(|m| m.get(".")) == importers.get("."));
    let root_was_unchanged = root_unchanged[0];
    let mut order = vec![String::from(".")];
    let mut root_projections = HashSet::new();
    let mut idx = 0usize;
    loop {
        if idx == 1 {
            // The root bindings are final now; only members affected by their
            // own edits or by a root change can need rebinding.
            root_unchanged = docs.map(|doc| {
                !inherit || doc.get("importers").and_then(|m| m.get(".")) == importers.get(".")
            });
            let mut ids: BTreeSet<String> = if root_unchanged[0] {
                retained.keys().chain(adopted.keys()).cloned().collect()
            } else {
                importers.keys()
            };
            ids.remove(".");
            order.extend(ids);
            if root_was_unchanged {
                // Preserve the selection order: edited members first, then
                // those whose inherited scope changed while binding the root.
                order[1..].sort_by_key(|id| unchanged.contains(id));
            }
        }
        let Some(id) = order.get(idx).cloned() else {
            break;
        };
        idx += 1;
        let is_unchanged = unchanged.contains(&id);
        let retained_edges = if is_unchanged {
            docs[0]["importers"].get(&id)
        } else {
            retained.get(&id)
        };
        let adopted_edges = adopted.get(&id);
        let skip = [retained_edges, adopted_edges]
            .into_iter()
            .enumerate()
            .all(|(i, edges)| {
                let empty = edges.and_then(Value::as_object).is_none_or(Map::is_empty);
                empty
                    || (root_unchanged[i]
                        && ((i == 0 && is_unchanged)
                            || docs[i].get("importers").and_then(|m| m.get(&id))
                                == importers.get(&id)))
            });
        if skip {
            continue;
        }
        let native = peer::importer_providers(&docs[1]["importers"], &id, inherit);
        let previous = [
            peer::importer_scope(&docs[0]["importers"], &id, inherit),
            peer::canonical_providers(&native).into_owned(),
        ];
        let mut roots = Vec::new();
        for (side, source) in [retained_edges, adopted_edges].into_iter().enumerate() {
            let Some(source) = source else { continue };
            for group in schema::DEPENDENCY_GROUPS {
                for (name, dep) in graph::section(source, group).into_iter().flatten() {
                    if let Some(reference) =
                        dep["version"].as_str().filter(|r| !r.starts_with("link:"))
                    {
                        roots.push(Pin {
                            group,
                            name: name.clone(),
                            side,
                            reference: reference.into(),
                        });
                    }
                }
            }
        }
        let (retained_roots, adopted_roots) =
            roots.split_at(roots.partition_point(|pin| pin.side == 0));
        for pass in 0..=roots.len() {
            let declared = peer::importer_providers_from(|p| importers.get(p), &id, inherit);
            let scope = FinalScope::new(configs, &declared, &native);
            let mut next = Vec::new();
            let mut settled = true;
            let mut unresolved = None;
            peers.begin_pass();
            for (side, group) in [retained_roots, adopted_roots].into_iter().enumerate() {
                if group.is_empty() {
                    continue;
                }
                // An adopted peer can itself provide a retained root's peer.
                // Bind it after the retained references have been updated; using
                // the old scope here repeatedly nests obsolete peer identities.
                let updated = (side == 1 && !settled)
                    .then(|| peer::importer_providers_from(|p| importers.get(p), &id, inherit));
                let updated = updated
                    .as_ref()
                    .map(|providers| FinalScope::new(configs, providers, &native));
                let current = updated.as_ref().unwrap_or(&scope);
                let before = &previous[side];
                let changed = before
                    .keys()
                    .chain(current.bindings.keys())
                    .filter(|name| before.get(*name) != current.bindings.get(*name))
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>();
                for pin in group {
                    let paired = side == 0
                        && super::importer_dependency(docs[1], &id, &pin.name)
                            .and_then(|(_, dep)| dep["version"].as_str())
                            .is_some_and(|candidate| {
                                candidate != pin.reference
                                    && crate::model::pin::package_key(candidate)
                                        == crate::model::pin::package_key(&pin.reference)
                            });
                    let mut pin_changed = changed.clone();
                    if paired {
                        pin_changed.extend(workspace_changed.iter().map(String::as_str));
                    }
                    let bound = match select(
                        &mut peers,
                        locks,
                        &id,
                        pin,
                        &previous,
                        current,
                        &pin_changed,
                    ) {
                        Ok(bound) => bound,
                        Err(error) => {
                            unresolved.get_or_insert(error);
                            continue;
                        }
                    };
                    let reference = bound.as_ref().map_or(&pin.reference, |b| &b.reference);
                    let current_version = importers
                        .get(&id)
                        .and_then(|rec| rec.get(pin.group))
                        .and_then(|g| g.get(&pin.name))
                        .and_then(|d| d.get("version"))
                        .and_then(Value::as_str);
                    if current_version != Some(reference.as_str()) {
                        let record = importers.get_mut(&id).expect("existing importer");
                        record[pin.group][&pin.name]["version"] = Value::from(reference.clone());
                        settled = false;
                    }
                    if let Some(bound) = bound {
                        next.push((pin, bound));
                    }
                }
            }
            peers.finish_pass(settled);
            if settled {
                if let Some(error) = unresolved {
                    return Err(error);
                }
                let projected: HashSet<_> = next
                    .iter()
                    .filter_map(|(_, b)| b.projected_provider.clone())
                    .collect();
                if id == "." {
                    root_projections.clone_from(&projected);
                }
                for (pin, bound) in next {
                    // A projected importer provider already owns its complete
                    // ordinary subtree. Other independently adopted paths are
                    // still followed by graph assembly and checked for conflicts.
                    rebound.peer_roots[1 - pin.side].extend(bound.peer_roots.into_iter().filter(
                        |key| {
                            !projected.contains(key)
                                && !(inherit
                                    && root_projections.contains(key)
                                    && pin::package_parts(pin::package_key(key)).is_some_and(
                                        |(name, _)| {
                                            scope.bindings.get(name)
                                                == Some(&pin::reference(name, key))
                                        },
                                    ))
                        },
                    ));
                    if let Some(replacement) = bound.replacement {
                        // The selected records now own this root's closure.
                        if pin.side == 0 {
                            if unchanged.remove(&id) {
                                let mut old_edges = Map::new();
                                let old_obj = docs[0]["importers"][&id]
                                    .as_object()
                                    .expect("unchanged importer exists");
                                for group in schema::DEPENDENCY_GROUPS {
                                    if let Some(deps) = old_obj.get(group)
                                        && deps.as_object().is_some_and(|m| !m.is_empty())
                                    {
                                        old_edges.insert(group.into(), deps.clone());
                                    }
                                }
                                retained.insert(id.clone(), Value::Object(old_edges));
                            }
                            retained[&id][pin.group]
                                .as_object_mut()
                                .unwrap()
                                .remove(&pin.name)
                                .unwrap();
                        } else {
                            adopted[&id][pin.group]
                                .as_object_mut()
                                .unwrap()
                                .remove(&pin.name)
                                .unwrap();
                        }
                        match replacement {
                            Replacement::Projected(records) => {
                                for (key, record) in records {
                                    rebound.packages[pin.side]
                                        .insert(pin::package_key(&key).to_owned());
                                    rebound.record(key, pin.side, record);
                                }
                            }
                            Replacement::Installed => {
                                adopted
                                    .entry(id.clone())
                                    .or_insert_with(|| Value::Object(Map::new()))[pin.group]
                                    [&pin.name] =
                                    docs[1]["importers"][&id][pin.group][&pin.name].clone();
                            }
                        }
                    }
                }
                break;
            }
            if pass == roots.len() {
                return Err(crate::model::error::missing(
                    &["importers", &id],
                    "peer bindings do not reach a stable context",
                )
                .into());
            }
        }
    }
    for (key, (side, body)) in peers.into_rebound_records() {
        rebound.record(key, side, body);
    }
    Ok(rebound)
}

fn select(
    peers: &mut peer::Merger<'_>,
    locks: [&crate::Lockfile; 2],
    id: &str,
    pin: &Pin,
    previous: &[Providers; 2],
    scope: &FinalScope<'_>,
    changed: &BTreeSet<&str>,
) -> Result<Option<Bound>, ProjectionError> {
    if changed.is_empty() {
        return Ok(None);
    }
    let docs = locks.map(|lock| lock.project().expect("checked project"));
    let side = pin.side;
    let other = 1 - side;
    let name = pin.name.as_str();
    let key = graph::snapshot_key(
        name,
        &pin.reference,
        graph::section(docs[side], "snapshots"),
    );
    let names = super::witness_closure::binding_names(docs[side], &key);
    let affected = names
        .iter()
        .find(|n| changed.contains(n.as_str()))
        .map(String::as_str);
    let direct = affected.is_some();
    let shares_release = super::importer_dependency(docs[other], id, name)
        .and_then(|(_, entry)| entry["version"].as_str())
        .is_some_and(|raw| {
            raw != pin.reference && pin::package_key(raw) == pin::package_key(&pin.reference)
        });
    let paired = !direct && !names.is_empty() && shares_release;
    if side == 0
        && (direct || shares_release)
        && let Some((reference, native)) =
            shared_child::upgraded_root(locks, id, pin, scope, peers, direct)?
        && (scope.declared == scope.native
            || installed::fits_scope(peers, docs[1], (name, reference, native), previous, scope))
    {
        return Ok(Some(Bound::installed(reference)));
    }
    if !direct && !paired {
        return Ok(None);
    }
    let unresolved = |reason: &str, peer: Option<&str>| {
        // Peer references and instance keys may contain private registry URLs.
        let mut message = reason.to_owned();
        if let Some(peer) = peer.filter(|s| s.len() <= 214 && crate::model::registry::valid_name(s))
        {
            message.push_str(&format!(" (peer {peer})"));
        }
        crate::model::error::missing(&["importers", id, pin.group, name], message)
    };
    let Some(mut original) = peers.original_context(side, &key, &previous[side]) else {
        return if direct {
            Err(unresolved(
                "the locked instance does not identify its original peer bindings",
                affected,
            )
            .into())
        } else {
            Ok(None)
        };
    };
    let can_witness = names
        .iter()
        .any(|n| changed.contains(n.as_str()) && scope.bindings.get(n) == previous[other].get(n));
    let mut alternate = if can_witness || paired {
        resolve::importer_witness(
            (docs[side], &key),
            [Some((other, docs[other]))],
            id,
            name,
            if direct {
                resolve::WitnessUse::ProjectBindings
            } else {
                resolve::WitnessUse::DirectBindings
            },
            |other, k| peers.original_context(other, k, &previous[other]),
        )
        .map_err(crate::LockfileError::from)?
    } else {
        None
    };
    let mut desired = (*original).clone();
    let mut needs_descendants = false;
    let mut peer_roots = Vec::new();
    let snapshots = graph::section(docs[other], "snapshots");
    for n in names.iter().filter(|n| changed.contains(n.as_str())) {
        if let Some((_, bindings)) = &mut alternate
            && scope.bindings.get(n) == previous[other].get(n)
        {
            // An ordinary provider deeper in the candidate can hide this peer
            // from its root. Only the retained children can prove that binding.
            if !bindings.contains_key(n)
                && graph::transitive(&docs[side]["snapshots"][&key]).any(|p| p == n)
            {
                needs_descendants = true;
                if let Some(value) = scope.bindings.get(n) {
                    std::rc::Rc::make_mut(bindings).insert(n.clone(), value.clone());
                }
            }
            if let Some(value) = bindings.get(n) {
                if original.get(n) != Some(value) && !value.starts_with("link:") {
                    let peer = graph::snapshot_key(n, value, snapshots);
                    if snapshots.is_some_and(|s| s.contains_key(&peer)) {
                        peer_roots.push(peer);
                    }
                }
                desired.insert(n.clone(), value.clone());
            } else {
                desired.remove(n);
            }
        } else if let Some(provider) = scope.bindings.get(n)
            && let Some(binding) = original.get(n)
        {
            if peer::file_alias_needs_witness(scope.declared, n, provider, binding) {
                return Err(unresolved(
                    "the file alias has no matching provider instance",
                    Some(n),
                )
                .into());
            }
            desired.insert(n.clone(), provider.clone());
        } else if scope.bindings.contains_key(n) || original.contains_key(n) {
            return Err(unresolved(
                "the selected scope adds or removes a peer without a matching locked instance",
                Some(n),
            )
            .into());
        }
    }
    let direct_rebind = desired != *original;
    let mut nested = alternate.as_ref().and_then(|(_, observed)| {
        nested::changes(
            peers,
            docs,
            side,
            previous,
            &scope.bindings,
            [&original, observed],
        )
    });
    if nested.is_some()
        && let Some((witness, observed)) = &alternate
    {
        let config = configuration(scope.config, docs[1])?;
        // A separately spelled nested instance cannot authorize rewriting
        // an existing flattened identity. Both records must use the same
        // peer identity format for this projection.
        let compatible = if schema::is_v13(docs[side]) {
            [(&key, &original, side), (witness, observed, other)]
                .into_iter()
                .all(|(k, b, i)| peers.context_identity(i, k, b, &previous[i]).as_ref() == Some(k))
        } else {
            peers.compatible_nested_identities(
                side,
                [&key, witness],
                [&original, observed],
                &config,
            )
        };
        if !compatible {
            nested = None;
        }
    }
    if !direct_rebind && nested.is_none() {
        return Ok(None);
    }
    // Rebind the selected consumer so its ordinary dependencies keep their
    // original graph. A locked peer can be reachable only through the witness.
    if nested.is_none() && !needs_descendants && original.keys().eq(desired.keys()) {
        let native = if alternate.is_none() && side == 0 {
            installed::different_release(docs, id, pin, &key, scope.config)
        } else {
            None
        };
        let joint = (native.is_some() || alternate.is_some())
            && peers.needs_joint_projection(side, &key, &original, &desired);
        if joint && let Some((raw, root)) = native {
            if !installed::fits_scope(peers, docs[1], (name, raw, root), previous, scope) {
                return Err(unresolved(
                    "the installed provider group conflicts with the selected importer scope",
                    affected,
                )
                .into());
            }
            return Ok(Some(Bound::installed(raw)));
        }
        if !joint && let Some(rebound) = peers.rebind(side, &key, &desired, &previous[side]) {
            return Ok(Some(Bound {
                replacement: None,
                reference: pin::reference(name, &rebound),
                peer_roots,
                projected_provider: None,
            }));
        }
    }
    // A new peer shape can change instance IDs at every depth. Select its
    // snapshot edges independently of the packages originally chosen by this root.
    if alternate
        .as_ref()
        .is_none_or(|(_, observed)| observed.keys().ne(desired.keys()))
    {
        if !direct_rebind {
            return Ok(None);
        }
        if side == 0
            && !needs_descendants
            && let Some((witness, observed)) = &alternate
            && let Some(raw) =
                installed::coupled_root(docs, id, pin, [&key, witness], [&desired, observed], scope)
            && (scope.installed_with(name, raw)
                || installed::fits_scope(peers, docs[1], (name, raw, witness), previous, scope))
        {
            return Ok(Some(Bound::installed(raw)));
        }
        let release = pin::package_key(&key);
        // Projecting the existing peers of a newly installed release can
        // assign different bodies to one descendant. Its native workspace
        // assignment remains available for checked recovery.
        if side == 1
            && scope.config.is_some()
            && original.keys().eq(desired.keys())
            && docs[0]["packages"].get(release).is_none()
            && docs[1]["packages"][release]["resolution"]["integrity"].is_string()
            && crate::model::patch::hash_in_key(&key).is_none()
            && crate::RegistryRequest::manifest(release).is_some()
        {
            return Err(ProjectionError::MixedPeers);
        }
        if let Some((_, observed)) = &alternate {
            let differing = desired
                .keys()
                .chain(observed.keys())
                .find(|n| desired.contains_key(*n) != observed.contains_key(*n))
                .map(String::as_str);
            return Err(unresolved(
                "the locked instances bind different peer sets and neither complete group fits",
                differing,
            )
            .into());
        }
        return Err(unresolved(
            "no compatible locked instance supplies the selected peer",
            affected,
        )
        .into());
    }
    let (witness, mut bindings) = alternate.expect("matching peer set");
    let config = configuration(scope.config, docs[1])?;
    let projected_provider = nested.is_some();
    if let Some(changes) = nested {
        for (name, (old, installed)) in changes {
            std::rc::Rc::make_mut(&mut original).insert(name.clone(), old);
            std::rc::Rc::make_mut(&mut bindings).insert(name.clone(), installed.clone());
            desired.insert(name, installed);
        }
    }
    let projection = super::witness_closure::Projection {
        importer: id,
        config: &config,
        docs,
        side,
        previous,
        original: &original,
        final_scope: &scope.bindings,
        observed: &bindings,
        desired: &desired,
    };
    let Some((rebound, records)) = projection.project(peers, &key, &witness, &mut peer_roots)
    else {
        if direct_rebind
            && side == 0
            && let Some(raw) = docs[1]["importers"][id][pin.group][name]["version"].as_str()
            && graph::snapshot_key(name, raw, graph::section(docs[1], "snapshots")) == witness
            && shared_child::proven(peers, docs, name, [&key, &witness], id, scope)
            && installed::fits_scope(peers, docs[1], (name, raw, &witness), previous, scope)
        {
            return Ok(Some(Bound::installed(raw)));
        }
        return if direct_rebind {
            Err(unresolved(
                "the dependency subtree cannot preserve the selected peer bindings",
                affected,
            )
            .into())
        } else {
            Ok(None)
        };
    };
    if !direct_rebind
        && rebound == key
        && records
            .iter()
            .all(|(k, body)| docs[side]["snapshots"].get(k) == Some(body))
    {
        return Ok(None);
    }
    Ok(Some(Bound {
        replacement: Some(Replacement::Projected(records)),
        reference: pin::reference(name, &rebound),
        peer_roots,
        projected_provider: projected_provider.then_some(rebound),
    }))
}
