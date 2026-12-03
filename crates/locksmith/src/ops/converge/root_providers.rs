use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use serde_json::Map;

use crate::{
    LockfileError, Value, WorkspaceConfig, model::graph, model::pin, model::schema, peer, resolve,
};

type Providers = BTreeMap<String, String>;

struct FinalScope<'a> {
    config: Option<&'a WorkspaceConfig>,
    declared: &'a Providers,
    bindings: Cow<'a, Providers>,
}

fn providers(importers: &Value, id: &str, inherit: bool) -> Providers {
    let scope = peer::importer_providers(importers, id, inherit);
    match peer::canonical_providers(&scope) {
        Cow::Borrowed(_) => scope,
        Cow::Owned(canonical) => canonical,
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

struct Bound {
    peer_roots: Vec<String>,
    witness: Option<BTreeMap<String, Value>>,
    reference: String,
}

/// Rebind an importer against the providers it will actually use. The locked
/// source of each root supplies its ordinary dependencies and untouched peers.
pub(super) fn bind(
    docs: [&Value; 2],
    importers: &mut Value,
    retained: &mut Map<String, Value>,
    adopted: &mut Map<String, Value>,
    config: Option<&WorkspaceConfig>,
) -> Result<ReboundGraph, LockfileError> {
    let inherit = config.is_none_or(|c| c.resolution.workspace_root_peers);
    let mut rebound = ReboundGraph::default();
    let mut peers = peer::Merger::new([Some(docs[0]), Some(docs[1]), None]);
    if let Some(config) = config {
        peers.configure_context(
            [0, 1, 2, 3],
            config.resolution.lock.dedupe_peers,
            config.linked_peer_encoding,
        );
    }
    // Resolve the root first so workspace members inherit its final providers.
    let mut ids: BTreeSet<_> = importers
        .as_object()
        .expect("importer map")
        .keys()
        .cloned()
        .collect();
    for id in ids.take(".").into_iter().chain(ids) {
        if docs
            .iter()
            .zip([&*retained, &*adopted])
            .all(|(doc, edges)| {
                edges[&id].as_object().expect("selected edges").is_empty()
                    || (doc["importers"][&id] == importers[&id]
                        && (!inherit || doc["importers"]["."] == importers["."]))
            })
        {
            continue;
        }
        let previous = docs.map(|d| providers(&d["importers"], &id, inherit));
        let mut roots = Vec::new();
        for (side, source) in [&*retained, &*adopted].into_iter().enumerate() {
            for group in schema::DEPENDENCY_GROUPS {
                for (name, dep) in graph::section(&source[&id], group).into_iter().flatten() {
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
        for pass in 0..=roots.len() {
            let declared = peer::importer_providers(importers, &id, inherit);
            let scope = FinalScope {
                config,
                bindings: peer::canonical_providers(&declared),
                declared: &declared,
            };
            let changed = previous.each_ref().map(|before| {
                before
                    .keys()
                    .chain(scope.bindings.keys())
                    .filter(|n| before.get(*n) != scope.bindings.get(*n))
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
            });
            let mut next = Vec::new();
            let mut settled = true;
            let mut unresolved = None;
            peers.begin_pass();
            for pin in &roots {
                let bound = match select(
                    &mut peers,
                    docs,
                    &id,
                    pin,
                    &previous,
                    &scope,
                    &changed[pin.side],
                ) {
                    Ok(bound) => bound,
                    Err(error) => {
                        unresolved.get_or_insert(error);
                        continue;
                    }
                };
                let reference = bound.as_ref().map_or(&pin.reference, |b| &b.reference);
                let entry = &mut importers[&id][pin.group][&pin.name]["version"];
                if entry.as_str() != Some(reference) {
                    *entry = Value::from(reference.clone());
                    settled = false;
                }
                if let Some(bound) = bound {
                    next.push((pin, bound));
                }
            }
            peers.finish_pass(settled);
            if settled {
                if let Some(error) = unresolved {
                    return Err(error);
                }
                for (pin, bound) in next {
                    rebound.peer_roots[1 - pin.side].extend(bound.peer_roots);
                    if let Some(records) = bound.witness {
                        // This root no longer takes a whole closure from either input.
                        let source = if pin.side == 0 {
                            &mut *retained
                        } else {
                            &mut *adopted
                        };
                        source[&id][pin.group]
                            .as_object_mut()
                            .unwrap()
                            .remove(&pin.name)
                            .unwrap();
                        for (key, record) in records {
                            rebound.packages[pin.side].insert(pin::package_key(&key).to_owned());
                            rebound.record(key, pin.side, record);
                        }
                    }
                }
                break;
            }
            if pass == roots.len() {
                return Err(crate::model::error::missing(
                    &["importers", &id],
                    "peer bindings do not reach a stable context",
                ));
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
    docs: [&Value; 2],
    id: &str,
    pin: &Pin,
    previous: &[Providers; 2],
    scope: &FinalScope<'_>,
    changed: &BTreeSet<&str>,
) -> Result<Option<Bound>, LockfileError> {
    if changed.is_empty() {
        return Ok(None);
    }
    let side = pin.side;
    let other = 1 - side;
    let name = pin.name.as_str();
    let key = graph::snapshot_key(
        name,
        &pin.reference,
        graph::section(docs[side], "snapshots"),
    );
    let names = super::witness_closure::binding_names(docs[side], &key);
    if !names.iter().any(|n| changed.contains(n.as_str())) {
        return Ok(None);
    }
    let unresolved = || {
        crate::model::error::missing(
            &["importers", id, pin.group, name],
            "cannot determine peer bindings for the selected providers",
        )
    };
    let original = peers
        .original_context(side, &key, &previous[side])
        .ok_or_else(unresolved)?;
    let can_witness = names
        .iter()
        .any(|n| changed.contains(n.as_str()) && scope.bindings.get(n) == previous[other].get(n));
    let mut alternate = if can_witness {
        resolve::importer_witness(
            (docs[side], &key),
            [Some((other, docs[other]))],
            id,
            name,
            resolve::WitnessUse::ProjectBindings,
            |other, k| peers.original_context(other, k, &previous[other]),
        )?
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
                return Err(unresolved());
            }
            desired.insert(n.clone(), provider.clone());
        } else if scope.bindings.contains_key(n) || original.contains_key(n) {
            return Err(unresolved());
        }
    }
    if desired == *original {
        return Ok(None);
    }
    // Rebind the selected consumer so its ordinary dependencies keep their
    // original graph. A locked peer can be reachable only through the witness.
    if !needs_descendants
        && original.keys().eq(desired.keys())
        && let Some(rebound) = peers.rebind(side, &key, &desired, &previous[side])
    {
        return Ok(Some(Bound {
            witness: None,
            reference: pin::reference(name, &rebound),
            peer_roots,
        }));
    }
    // A new peer shape can change instance IDs at every depth. Select its
    // snapshot edges independently of the packages originally chosen by this root.
    let (witness, bindings) = alternate
        .filter(|(_, bindings)| bindings.keys().eq(desired.keys()))
        .ok_or_else(unresolved)?;
    let config = match scope.config {
        Some(config) => Cow::Borrowed(config),
        None => {
            let mut config = WorkspaceConfig::default();
            config.resolution.lock = crate::LockSettings::from_document(docs[1], None)?;
            Cow::Owned(config)
        }
    };
    let projection = super::witness_closure::Projection {
        importer: id,
        config: &config,
        docs,
        side,
        previous,
        original: &original,
        observed: &bindings,
        desired: &desired,
    };
    let (rebound, records) = projection
        .project(peers, &key, &witness, &mut peer_roots)
        .ok_or_else(unresolved)?;
    Ok(Some(Bound {
        witness: Some(records),
        reference: pin::reference(name, &rebound),
        peer_roots,
    }))
}
