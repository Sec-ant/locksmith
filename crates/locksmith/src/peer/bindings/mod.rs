//! Recover a snapshot’s original peer bindings and construct replacements from scoped evidence.
use super::identity::{
    context_tokens, encode, link_peer_id, peer_text, suffix_tokens, token_matches, token_reference,
};
use super::{BindingCandidates, WorkspaceLinks, canonical_binding, canonical_providers};
use crate::{
    LinkedPeerEncoding, Value,
    model::checksum::{HashStyle, digest},
    model::graph,
    model::patch::hash_in_key,
    model::pin,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod search;

#[derive(Clone)]
pub(super) struct Bindings {
    pub(super) peers: std::rc::Rc<BTreeMap<String, String>>,
    pub(super) hash: Option<HashStyle>,
    pub(super) flat: bool,
    pub(super) linked_peer_encoding: LinkedPeerEncoding,
    // A deduplicated hash can prove a version shared by several nested peer
    // contexts without selecting one of those contexts as the provider.
    pub(super) versions_only: BTreeSet<String>,
}

pub(super) struct ConstructedBindings {
    pub(super) fixed: Bindings,
    pub(super) alternatives: BindingCandidates,
}

impl Bindings {
    pub(super) fn identity(
        &self,
        key: &str,
        target: &BTreeMap<String, String>,
        patch: Option<&str>,
        dedupe: bool,
        encoding: LinkedPeerEncoding,
    ) -> String {
        let package = pin::package_key(key);
        let tokens = if dedupe || self.hash.is_some() {
            None
        } else {
            context_tokens(key)
        };
        let Some(tokens) = tokens else {
            return encode(
                package,
                patch,
                target,
                self.hash,
                dedupe || self.flat,
                encoding,
            );
        };
        let partially_flat = self.flat && tokens.iter().any(|(_, value)| value.contains('('));
        if self.flat && !partially_flat {
            return encode(package, patch, target, None, true, encoding);
        }
        let mut shortened = std::borrow::Cow::Borrowed(target);
        for (name, value) in target {
            let Some(before) = self.peers.get(name) else {
                continue;
            };
            if !value.contains('(') || value == before && !partially_flat {
                continue;
            }
            let (actual, reference) = canonical_binding(name, before);
            if !tokens.contains(&(actual, pin::package_key(reference))) {
                continue;
            }
            // The token for a cyclic provider stops at its release even when
            // its concrete edge has acquired a nested peer context.
            let closes_cycle = || {
                let Some((package_name, version)) = package.rsplit_once('@') else {
                    return false;
                };
                context_tokens(value).is_some_and(|peers| {
                    peers.iter().any(|(peer, bound)| {
                        *peer == package_name && pin::package_key(bound) == version
                    })
                })
            };
            if partially_flat && reference.contains('(') || closes_cycle() {
                shortened
                    .to_mut()
                    .insert(name.clone(), pin::package_key(value).into());
            }
        }
        encode(package, patch, &shortened, None, false, encoding)
    }
}

impl ConstructedBindings {
    pub(super) fn resolve(&self, providers: &BTreeMap<String, String>) -> Option<Bindings> {
        let mut context = self.fixed.clone();
        if self.alternatives.is_empty() {
            return Some(context);
        }
        let providers = canonical_providers(providers);
        for (name, candidates) in &self.alternatives {
            let provider = providers.get(name)?;
            let selected = if let Some(exact) = candidates.get(provider) {
                exact
            } else {
                let mut matching = candidates.iter().filter(|candidate| {
                    self.fixed.flat
                        && !provider.starts_with("link:")
                        && !candidate.starts_with("link:")
                        && pin::package_key(provider) == pin::package_key(candidate)
                        && hash_in_key(provider) == hash_in_key(candidate)
                });
                match (matching.next(), matching.next()) {
                    (Some(first), None) => first,
                    (None, _) if self.fixed.flat => {
                        // A flattened opaque context may inherit a provider
                        // absent from its deduplicated descendants. The enclosing
                        // binding constructs a new identity; it does not verify
                        // the old hash or change those descendants' local pins.
                        provider
                    }
                    _ => return None,
                }
            };
            std::rc::Rc::make_mut(&mut context.peers).insert(name.clone(), selected.clone());
        }
        Some(context)
    }
}
pub(crate) fn optional_requirement(
    key: &str,
    name: &str,
    snapshots: &serde_json::Map<String, Value>,
    doc: &Value,
) -> Option<bool> {
    let packages = graph::section(doc, "packages")?;
    let mut pending = vec![key.to_owned()];
    let mut seen = BTreeSet::new();
    let mut found = false;
    while let Some(key) = pending.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(package) = packages.get(pin::package_key(&key)) else {
            return Some(false);
        };
        if graph::declares_peer(doc, package, name) {
            found = true;
            if package["peerDependenciesMeta"][name]["optional"] != true {
                return Some(false);
            }
            continue;
        }
        let Some(body) = snapshots.get(&key) else {
            return Some(false);
        };
        if ["dependencies", "optionalDependencies"]
            .into_iter()
            .any(|group| {
                graph::section(body, group)
                    .into_iter()
                    .flatten()
                    .any(|(edge, value)| {
                        value
                            .as_str()
                            .is_some_and(|value| canonical_binding(edge, value).0 == name)
                    })
            })
        {
            continue;
        }
        for (dependency, value) in ["dependencies", "optionalDependencies"]
            .into_iter()
            .flat_map(|group| {
                graph::section(body, group)
                    .into_iter()
                    .flatten()
                    .map(|(n, v)| (n.as_str(), v))
            })
        {
            let Some(value) = value.as_str() else {
                return Some(false);
            };
            if !value.starts_with("link:") && !graph::declares_peer(doc, package, dependency) {
                let child = graph::snapshot_key(dependency, value, Some(snapshots));
                let Some(record) = snapshots.get(&child) else {
                    return Some(false);
                };
                let Some(package) = packages.get(pin::package_key(&child)) else {
                    return Some(false);
                };
                if graph::declares_peer(doc, package, name)
                    || record
                        .get("transitivePeerDependencies")
                        .and_then(Value::as_array)
                        .is_some_and(|names| names.iter().any(|n| n == name))
                {
                    pending.push(child);
                }
            }
        }
    }
    found.then_some(true)
}

fn named_context(
    doc: &Value,
    key: &str,
    tokens: &[(&str, &str)],
    links: &WorkspaceLinks,
) -> Option<Bindings> {
    if tokens.is_empty() {
        return Some(Bindings {
            peers: Default::default(),
            hash: None,
            flat: false,
            linked_peer_encoding: LinkedPeerEncoding::Filename,
            versions_only: BTreeSet::new(),
        });
    }
    let snapshot = doc.get("snapshots")?.get(key)?;
    let package = doc.get("packages")?.get(pin::package_key(key))?;
    let names = graph::peer_names(doc, package, snapshot);
    let mut used = vec![false; tokens.len()];
    let mut peers = BTreeMap::new();
    let mut flat = false;
    for name in &names {
        let actual = ["dependencies", "optionalDependencies"]
            .into_iter()
            .find_map(|group| snapshot.get(group)?.get(*name)?.as_str());
        let Some(actual) = actual else {
            continue;
        };
        if let Some((index, (_, encoded))) = tokens
            .iter()
            .enumerate()
            .find(|(index, (n, v))| !used[*index] && token_matches(name, actual, n, v))
        {
            used[index] = true;
            flat |= !actual.starts_with("link:") && *encoded != canonical_binding(name, actual).1;
            peers.insert((*name).into(), actual.into());
        }
    }
    for ((name, value), used) in tokens.iter().zip(used) {
        if used {
            continue;
        }
        if !names.is_empty() && !names.contains(name) {
            return None;
        }
        if peers
            .insert((*name).into(), token_reference(links, name, value)?)
            .is_some()
        {
            return None;
        }
    }
    let linked_peer_encoding = [LinkedPeerEncoding::Filename, LinkedPeerEncoding::Path]
        .into_iter()
        .find(|encoding| {
            peers.iter().all(|(name, value)| {
                value.strip_prefix("link:").is_none_or(|path| {
                    let encoded = link_peer_id(path, *encoding);
                    tokens.iter().any(|(n, v)| *n == name && *v == encoded)
                })
            })
        })?;
    Some(Bindings {
        peers: peers.into(),
        hash: None,
        flat,
        linked_peer_encoding,
        versions_only: BTreeSet::new(),
    })
}

pub(super) fn matching_encoding<'a>(
    cycles: &graph::PeerCycles<'a>,
    doc: &'a Value,
    key: &str,
    peers: &BTreeMap<String, String>,
    flat: bool,
    style: Option<HashStyle>,
    expected: &str,
) -> Option<LinkedPeerEncoding> {
    if crate::model::schema::is_v13(doc) && style == Some(HashStyle::Sha256) {
        let mut suffix = String::new();
        super::identity::v13_peers(peers, |name, provider| {
            flat || cycles.flattens(doc, key, name, provider)
        })
        .append_to(&mut suffix, 0);
        return (suffix == format!("({expected})")).then_some(LinkedPeerEncoding::Path);
    }
    let has_links = peers.values().any(|value| value.starts_with("link:"));
    [LinkedPeerEncoding::Filename, LinkedPeerEncoding::Path]
        .into_iter()
        .take(if has_links { 2 } else { 1 })
        .find(|encoding| {
            let text = peer_text(peers, flat, *encoding);
            let actual = match style {
                Some(style) => digest(&text, style),
                None => text,
            };
            actual == expected
        })
}

// Resolve source edges once. A peer search tracks compact node indices, even
// when the same long snapshot identity occurs along many paths.
#[derive(Default)]
pub(super) struct BindingGraph<'a> {
    pub(super) selections: Option<&'a graph::PeerSelections>,
    pub(super) cycles: graph::PeerCycles<'a>,
    snapshots: Option<SnapshotGraph<'a>>,
    direct_importers: DirectImporters<'a>,
    fallback_owners: std::cell::OnceCell<graph::ReverseOwners<'a>>,
    pub(super) verified_direct_omissions: HashSet<&'a str>,
    parallelism: std::cell::OnceCell<usize>,
    inherited: HashMap<&'a str, BTreeMap<&'a str, BTreeSet<String>>>,
    observed: HashMap<&'a str, Option<Bindings>>,
}

#[derive(Default)]
struct DirectImporters<'a> {
    owners: std::cell::OnceCell<HashMap<usize, Vec<&'a str>>>,
    scopes: HashMap<(&'a str, bool), ImporterProviders>,
}

struct ImporterProviders {
    local: BTreeMap<String, String>,
    names: HashSet<String>,
    alias_targets: HashSet<String>,
    files: HashSet<String>,
}

impl<'a> BindingGraph<'a> {
    pub(super) fn owners_supply_fallback(
        &self,
        doc: &'a Value,
        key: &str,
        alias: &str,
        reference: &str,
        inherit_root: bool,
    ) -> bool {
        let owners = self
            .fallback_owners
            .get_or_init(|| graph::ReverseOwners::with_selections(doc, self.selections));
        let dependency = |importer: &str| -> Option<&Value> {
            crate::model::schema::DEPENDENCY_GROUPS
                .into_iter()
                .find_map(|group| doc["importers"][importer][group].get(alias))
        };
        let mut found = false;
        for id in owners.importers_of(key) {
            let provider = dependency(id).or_else(|| {
                (inherit_root && id != ".")
                    .then(|| dependency("."))
                    .flatten()
            });
            if provider.and_then(|dep| dep["version"].as_str()) != Some(reference) {
                return false;
            }
            found = true;
        }
        for parent in owners.parents_of(key) {
            if parent == key
                || graph::dependency(&doc["snapshots"][parent], alias)
                    .is_none_or(|(_, pin)| pin != reference)
            {
                return false;
            }
            found = true;
        }
        found
    }

    pub(super) fn direct_importers_separate_file_alias(
        &mut self,
        doc: &'a Value,
        key: &str,
        alias: &str,
        target: &str,
        bound: &str,
        inherit_root: bool,
    ) -> bool {
        self.direct_importers_match(doc, key, inherit_root, |_, scope| {
            scope.local.get(target).map(String::as_str) == Some(bound)
                && !scope.names.contains(alias)
                && !scope.alias_targets.contains(alias)
                && !scope.files.contains(target)
        })
    }

    pub(super) fn direct_importers_admit_registry_peer(
        &mut self,
        doc: &'a Value,
        key: &str,
        name: &str,
        reference: &str,
        automatic: bool,
        inherit_root: bool,
    ) -> bool {
        let (target, version) = canonical_binding(name, reference);
        self.direct_importers_match(doc, key, inherit_root, |record, scope| {
            if scope.alias_targets.contains(name) || scope.files.contains(name) {
                return false;
            }
            if automatic && target == name && !scope.names.contains(name) {
                return true;
            }
            let provider = &record["dependencies"][name];
            let specifier = provider["specifier"].as_str();
            let directly_pinned = if target == name {
                specifier == Some(version)
            } else {
                specifier.and_then(pin::alias) == Some((target, version))
            };
            directly_pinned
                && provider["version"].as_str() == Some(reference)
                && record["devDependencies"].get(name).is_none()
                && record["optionalDependencies"].get(name).is_none()
        })
    }

    fn direct_importers_match(
        &mut self,
        doc: &'a Value,
        key: &str,
        inherit_root: bool,
        witness: impl Fn(&Value, &ImporterProviders) -> bool,
    ) -> bool {
        let graph = self
            .snapshots
            .get_or_insert_with(|| SnapshotGraph::new(doc));
        let importers = &doc["importers"];
        let owners = self.direct_importers.owners.get_or_init(|| {
            let mut owners = HashMap::<usize, Vec<&str>>::new();
            let mut named = String::new();
            for (id, record) in graph::section(doc, "importers").into_iter().flatten() {
                let edges = crate::model::schema::DEPENDENCY_GROUPS
                    .into_iter()
                    .flat_map(|group| graph::section(record, group).into_iter().flatten())
                    .filter_map(|(name, record)| {
                        pin::ImporterReference::from_record(record).map(|pin| (name, pin.as_str()))
                    });
                for (name, edge) in edges {
                    pin::write_snapshot_key(&mut named, name, edge);
                    if let Some((_, node)) =
                        pin::find_snapshot(&named, edge, |k| graph.index.get(k))
                    {
                        let ids = owners.entry(*node).or_default();
                        if ids.last().copied() != Some(id.as_str()) {
                            ids.push(id);
                        }
                    }
                }
            }
            // A nested consumer can shadow any importer provider.
            for (node, _) in &graph.edges {
                owners.remove(node);
            }
            owners
        });
        let Some(ids) = graph.index.get(key).and_then(|node| owners.get(node)) else {
            return false;
        };
        ids.iter().all(|&id| {
            let scope = self
                .direct_importers
                .scopes
                .entry((id, inherit_root))
                .or_insert_with(|| {
                    let local = super::importer_providers(importers, id, false);
                    let inherited;
                    let all = if inherit_root && id != "." {
                        inherited = super::importer_providers(importers, id, true);
                        &inherited
                    } else {
                        &local
                    };
                    let names = all.keys().cloned().collect();
                    let alias_targets = all
                        .iter()
                        .filter_map(|(name, edge)| {
                            let (target, _) = canonical_binding(name, edge);
                            (target != name).then(|| target.to_owned())
                        })
                        .collect();
                    let files = all
                        .iter()
                        .filter_map(|(name, edge)| {
                            pin::file_pin(name, edge).map(|(name, _)| name.to_owned())
                        })
                        .collect();
                    ImporterProviders {
                        local,
                        names,
                        alias_targets,
                        files,
                    }
                });
            witness(&importers[id], scope)
        })
    }
}
struct SnapshotGraph<'a> {
    index: HashMap<&'a str, usize>,
    nodes: Vec<SnapshotNode<'a>>,
    edges: Vec<(usize, bool)>,
}

struct SnapshotNode<'a> {
    key: &'a str,
    record: &'a Value,
    metadata: &'a Value,
    edges: std::ops::Range<usize>,
}

impl<'a> SnapshotGraph<'a> {
    fn new(doc: &'a Value) -> Self {
        let records = graph::section(doc, "snapshots").expect("source snapshot");
        let index: HashMap<_, _> = records
            .keys()
            .enumerate()
            .map(|(id, key)| (key.as_str(), id))
            .collect();
        let mut nodes = Vec::with_capacity(records.len());
        let mut edges = Vec::new();
        for (key, record) in records {
            let metadata = &doc["packages"][pin::package_key(key)];
            let start = edges.len();
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(record, group).into_iter().flatten() {
                    let Some(reference) = value.as_str() else {
                        continue;
                    };
                    let named = format!("{name}@{reference}");
                    if let Some(&child) = index.get(named.as_str()).or_else(|| index.get(reference))
                    {
                        edges.push((child, graph::declares_peer(doc, metadata, name)));
                    }
                }
            }
            nodes.push(SnapshotNode {
                key,
                record,
                metadata,
                edges: start..edges.len(),
            });
        }
        Self {
            index,
            nodes,
            edges,
        }
    }
}

pub(super) fn bindings<'a>(
    doc: &'a Value,
    graph: &mut BindingGraph<'a>,
    key: &str,
    links: &WorkspaceLinks,
    providers: Option<&BTreeMap<String, String>>,
) -> Option<Bindings> {
    analyze_bindings(doc, graph, key, links, providers, None)
}

pub(super) fn analyze_bindings<'a>(
    doc: &'a Value,
    graph: &mut BindingGraph<'a>,
    key: &str,
    links: &WorkspaceLinks,
    providers: Option<&BTreeMap<String, String>>,
    reconstruction: Option<(bool, LinkedPeerEncoding, &mut BindingCandidates)>,
) -> Option<Bindings> {
    if let Some(wire) = graph.selections.and_then(|table| table.get(key)) {
        let snapshot = &doc["snapshots"][key];
        let mut peers = BTreeMap::new();
        for (name, binding) in wire {
            let version = match binding {
                graph::PeerBinding::Below(pin) => pin.as_str(),
                graph::PeerBinding::Direct => graph::dependency(snapshot, name)?.1,
            };
            peers.insert(name.clone(), version.to_owned());
        }
        return Some(Bindings {
            peers: peers.into(),
            hash: key
                .rsplit_once('(')
                .and_then(|(_, s)| HashStyle::recognize(s.strip_suffix(')')?)),
            flat: doc["settings"]["dedupePeers"] == true,
            linked_peer_encoding: LinkedPeerEncoding::Path,
            versions_only: BTreeSet::new(),
        });
    }
    if let Some(tokens) = context_tokens(key)
        && let Some(context) = named_context(doc, key, &tokens, links)
    {
        return Some(context);
    }
    let suffix = &key[pin::package_key(key).len()..];
    observed_bindings(doc, graph, key, suffix, links, providers, reconstruction)
}

pub(super) fn observed_bindings<'a>(
    doc: &'a Value,
    graph: &mut BindingGraph<'a>,
    key: &str,
    suffix: &str,
    links: &WorkspaceLinks,
    providers: Option<&BTreeMap<String, String>>,
    reconstruction: Option<(bool, LinkedPeerEncoding, &mut BindingCandidates)>,
) -> Option<Bindings> {
    // Provider scopes and reconstructed identities can yield different answers
    // for the same record. Only cache the original, context-free proof.
    if providers.is_some()
        || reconstruction.is_some()
        || suffix.is_empty()
        || suffix != &key[pin::package_key(key).len()..]
    {
        return recover_observed_bindings(
            doc,
            graph,
            key,
            suffix,
            links,
            providers,
            reconstruction,
        );
    }
    if let Some(cached) = graph.observed.get(key) {
        return cached.clone();
    }
    let (recorded, _) = graph::section(doc, "snapshots")?.get_key_value(key)?;
    let result = recover_observed_bindings(doc, graph, key, suffix, links, None, None);
    graph.observed.insert(recorded.as_str(), result.clone());
    result
}

fn recover_observed_bindings<'a>(
    doc: &'a Value,
    graph: &mut BindingGraph<'a>,
    key: &str,
    suffix: &str,
    links: &WorkspaceLinks,
    providers: Option<&BTreeMap<String, String>>,
    reconstruction: Option<(bool, LinkedPeerEncoding, &mut BindingCandidates)>,
) -> Option<Bindings> {
    let suffix = crate::model::patch::split_suffix(suffix).ok()?.peers;
    let tokens = suffix_tokens(suffix);
    let mut peers = BTreeMap::new();
    let (style, hash) = if let Some(tokens) = &tokens {
        let mut ids: Vec<_> = tokens.iter().map(|(n, v)| format!("{n}@{v}")).collect();
        ids.sort_unstable();
        (None, ids.join(")("))
    } else {
        let hash = suffix.strip_prefix('(')?.strip_suffix(')')?;
        let style = HashStyle::recognize(hash)?;
        (Some(style), hash.to_owned())
    };
    let (instance, snapshot) = graph::section(doc, "snapshots")?.get_key_value(key)?;
    let package = doc.get("packages")?.get(pin::package_key(key))?;
    let names = graph::peer_names(doc, package, snapshot);
    let binding = |record: &Value, name: &str| {
        record
            .get("dependencies")
            .and_then(|v| v.get(name))
            .or_else(|| record.get("optionalDependencies").and_then(|v| v.get(name)))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut bound = BTreeSet::new();
    for name in &names {
        if let Some(value) = binding(snapshot, name) {
            bound.insert(*name);
            peers.insert((*name).into(), value);
        }
    }
    for flat in [false, true] {
        if let Some(linked_peer_encoding) =
            matching_encoding(&graph.cycles, doc, key, &peers, flat, style, &hash)
        {
            return Some(Bindings {
                peers: peers.into(),
                hash: style,
                flat,
                linked_peer_encoding,
                versions_only: BTreeSet::new(),
            });
        }
    }
    // Follow inherited peer scopes, stopping at a child's explicit context or
    // local provider. Searching every descendant also collects unrelated local
    // versions and peers which are missing in this consumer's scope.
    let missing: BTreeSet<_> = names.into_iter().filter(|n| !bound.contains(n)).collect();
    let mut found: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let cached = if reconstruction.is_none() && providers.is_some() {
        graph.inherited.get(key).cloned()
    } else {
        None
    };
    if let Some(cached) = cached {
        found = cached;
    } else if !missing.is_empty() {
        let graph = graph
            .snapshots
            .get_or_insert_with(|| SnapshotGraph::new(doc));
        let root = *graph.index.get(key)?;
        let mut seen = vec![0; graph.nodes.len()];
        let mut pending = Vec::new();
        for (index, &name) in missing.iter().enumerate() {
            let generation = index + 1;
            pending.push(root);
            while let Some(id) = pending.pop() {
                if seen[id] == generation {
                    continue;
                }
                seen[id] = generation;
                let node = &graph.nodes[id];
                let child = node.key;
                let record = node.record;
                if id != root {
                    if reconstruction.is_none()
                        && let Some(context) = context_tokens(child)
                    {
                        if let Some(value) = binding(record, name) {
                            if context
                                .iter()
                                .any(|(n, v)| token_matches(name, &value, n, v))
                            {
                                found.entry(name).or_default().insert(value);
                            }
                            continue;
                        }
                        if let Some((_, value)) = context.iter().find(|(n, _)| *n == name) {
                            found
                                .entry(name)
                                .or_default()
                                .insert(token_reference(links, name, value)?);
                            continue;
                        }
                        // An alias is encoded under its actual package name. Follow
                        // its declaration to recover that mapping, while preserving
                        // this explicit context's boundary for absent optional peers.
                        let aliases = transitive_aliases(doc, child, name, &context);
                        if !aliases.is_empty() {
                            found.entry(name).or_default().extend(aliases);
                        }
                        continue;
                    }
                    if let Some(value) = binding(record, name) {
                        if graph::declares_peer(doc, node.metadata, name) {
                            found.entry(name).or_default().insert(value);
                        }
                        continue;
                    }
                    if !record["transitivePeerDependencies"]
                        .as_array()
                        .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(name)))
                    {
                        continue;
                    }
                }
                for &(child, supplied) in &graph.edges[node.edges.clone()] {
                    if reconstruction.is_none() || !supplied {
                        pending.push(child);
                    }
                }
            }
        }
    }
    if reconstruction.is_none() && providers.is_none() && !missing.is_empty() {
        let snapshots = graph.snapshots.as_ref().expect("traversed source graph");
        graph
            .inherited
            .insert(snapshots.nodes[snapshots.index[key]].key, found.clone());
    }
    if let Some(providers) = providers {
        // The context-free attempt already searched the graph's candidates.
        let mut extended = false;
        for name in missing {
            if let Some(value) = providers.get(name) {
                extended |= found.entry(name).or_default().insert(value.clone());
            }
        }
        if !extended {
            return None;
        }
    }
    if let Some(tokens) = tokens {
        // Explicit identities already identify the participating releases.
        // Optional peers reused only by descendants cannot add candidates to
        // this instance; aliases still need their declared-name mapping.
        found.retain(|name, values| {
            values.retain(|value| tokens.iter().any(|(n, v)| token_matches(name, value, n, v)));
            !values.is_empty()
        });
    }
    for values in found.values_mut() {
        // A flattened suffix and an edge can describe the same provider. Keep
        // the full edge when it is the sole context for that package version.
        let nested: BTreeSet<_> = values
            .iter()
            .filter(|v| pin::package_key(v) != *v)
            .map(|v| pin::package_key(v).to_owned())
            .collect();
        values.retain(|value| !nested.contains(value));
    }
    let direct = peers;
    if let Some((flat, linked_peer_encoding, alternatives)) = reconstruction {
        let mut peers = direct;
        peers.retain(|name, _| graph::declares_peer(doc, package, name));
        let mut versions_only = BTreeSet::new();
        for (name, values) in &found {
            let first = values.first()?;
            let value = if values.len() == 1 {
                first.clone()
            } else if flat
                && values.iter().all(|value| {
                    pin::package_key(value) == pin::package_key(first)
                        && hash_in_key(value) == hash_in_key(first)
                })
            {
                versions_only.insert((*name).into());
                pin::package_key(first).to_owned()
            } else {
                alternatives.insert((*name).into(), values.clone());
                continue;
            };
            peers.insert((*name).into(), value);
        }
        return Some(Bindings {
            peers: peers.into(),
            hash: style,
            flat,
            linked_peer_encoding,
            versions_only,
        });
    }
    if let Some(context) = search::recover(doc, key, &direct, &found, &hash, style, graph) {
        return Some(context);
    }
    // A direct snapshot edge whose name also occurs in peerDependencies can
    // be the package's own ordinary fallback. Native pnpm includes only the
    // externally bound names in the opaque identity. Treat those observed
    // references as candidates, not mandatory bindings; keep the patch
    // identity fixed and accept only an exact match of the recorded identity.
    if direct.is_empty() {
        return None;
    }
    let mut candidates: BTreeMap<&str, BTreeSet<String>> = found.into_iter().collect();
    for (name, value) in &direct {
        candidates.entry(name).or_default().insert(value.clone());
    }
    let recovered = search::recover(doc, key, &BTreeMap::new(), &candidates, &hash, style, graph)?;
    if !unambiguous_omissions(&recovered, &candidates) {
        return None;
    }
    graph.verified_direct_omissions.insert(instance);
    Some(recovered)
}

// The digest records a sorted multiset of provider identities. An omitted
// declaration can replace any identical provider. Among present declarations
// a second assignment exists exactly when alternative choices form a cycle.
fn unambiguous_omissions(
    recovered: &Bindings,
    candidates: &BTreeMap<&str, BTreeSet<String>>,
) -> bool {
    let flat = recovered.flat || recovered.peers.values().all(|v| pin::package_key(v) == v);
    let identity = |name: &str, value: &str| {
        super::identity::peer_id(name, value, flat, recovered.linked_peer_encoding)
    };
    let mut alternatives = petgraph::graph::DiGraph::<(), ()>::new();
    let mut selected = HashMap::new();
    for (name, value) in recovered.peers.iter() {
        selected
            .entry(identity(name, value))
            .or_insert_with(|| alternatives.add_node(()));
    }
    for (&name, values) in candidates {
        let assigned = recovered.peers.get(name);
        for value in values {
            if assigned == Some(value) {
                continue;
            }
            let Some(&other) = selected.get(&identity(name, value)) else {
                continue;
            };
            let Some(current) = assigned else {
                return false;
            };
            let node = selected[&identity(name, current)];
            if node != other {
                alternatives.add_edge(node, other, ());
            }
        }
    }
    !petgraph::algo::is_cyclic_directed(&alternatives)
}

fn transitive_aliases(
    doc: &Value,
    key: &str,
    name: &str,
    context: &[(&str, &str)],
) -> BTreeSet<String> {
    let mut pending = vec![key.to_owned()];
    let mut seen = HashSet::new();
    let mut result = BTreeSet::new();
    while let Some(key) = pending.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(record) = doc.get("snapshots").and_then(|v| v.get(&key)) else {
            continue;
        };
        if let Some(value) = ["dependencies", "optionalDependencies"]
            .into_iter()
            .find_map(|group| record.get(group)?.get(name)?.as_str())
        {
            let (actual, reference) = canonical_binding(name, value);
            if actual != name
                && graph::declares_peer(doc, &doc["packages"][pin::package_key(&key)], name)
                && context.iter().any(|(n, v)| {
                    *n == actual && (*v == reference || *v == pin::package_key(reference))
                })
            {
                result.insert(value.into());
            }
            continue;
        }
        if record["transitivePeerDependencies"]
            .as_array()
            .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(name)))
        {
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(record, group).into_iter().flatten() {
                    if let Some(value) = value.as_str() {
                        pending.push(graph::snapshot_key(
                            name,
                            value,
                            graph::section(doc, "snapshots"),
                        ));
                    }
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod opaque_binding_contracts {
    use super::*;
    use serde_json::json;

    #[test]
    fn graph_only_repair_recovers_a_qualified_peer_through_a_framed_link() {
        // Fixed links and convergence can have a normalized graph without
        // the original wire selectors. An unbound peer is not a cycle.
        let lock = crate::Lockfile::parse(&json!({
            "lockfileVersion":"13.0",
            "projects":{".":{"dependencies":{"wrapper":"1.0.0","host":"link:host)","p":"1.0.0","q":"1.0.0",
                    "hostAlias":{"specifier":"npm:provider@1.0.0","version":"provider@1.0.0"}}}},
            "packages":{
                "wrapper@1.0.0":{"integrity":"sha512-wrapper","dependencies":{"child":"1.0.0"},
                    "peerDependencies":{"hostAlias":{"below":true,"version":"provider@1.0.0"},
                        "host":{"specifier":"*","version":"link:host)"},"p":{"below":true,"version":"1.0.0"},
                        "q":{"specifier":"*","version":"1.0.0"}}},
                "child@1.0.0":{"integrity":"sha512-child","dependencies":{"leaf":"1.0.0"},
                    "peerDependencies":{"p":{"specifier":"*","version":"1.0.0"},"hostAlias":{"below":true,"version":"provider@1.0.0"}}},
                "leaf@1.0.0":{"integrity":"sha512-leaf","peerDependencies":{"hostAlias":{"optional":true,"version":"provider@1.0.0"}}},
                "provider@1.0.0":{"integrity":"sha512-provider"},
                "p@1.0.0":{"integrity":"sha512-p","peerDependencies":{"q":{"specifier":"*","version":"1.0.0"}}},
                "q@1.0.0":{"integrity":"sha512-q","unboundPeerDependencies":["p"]}
            }
        }).to_string()).unwrap();
        let doc = lock.project().unwrap();
        let deps = &doc["importers"]["."]["dependencies"];
        let key = format!("wrapper@{}", deps["wrapper"]["version"].as_str().unwrap());
        let mut peers = crate::peer::Merger::new([Some(doc), None, None]);
        let bindings = peers.binding_context(0, &key, &BTreeMap::new()).unwrap();
        assert_eq!(bindings["p"], "1.0.0(q@1.0.0)");
        assert_eq!(bindings["host"], "link:host)");
        assert_eq!(bindings["hostAlias"], "provider@1.0.0");
        assert_eq!(bindings["q"], "1.0.0");
    }

    #[test]
    fn opaque_identity_cannot_choose_between_two_alias_declarations() {
        let hash = digest("real@1.0.0", HashStyle::Sha256);
        let key = format!("host@1.0.0({hash})");
        let doc = json!({"packages":{"host@1.0.0":{"peerDependencies":{"alias-a":"*","alias-b":"*"}},"real@1.0.0":{}},
            "snapshots":{(&key):{"dependencies":{"alias-a":"real@1.0.0","alias-b":"real@1.0.0"}},"real@1.0.0":{}}});
        let mut peers = crate::peer::Merger::new([Some(&doc), None, None]);
        assert!(peers.binding_context(0, &key, &BTreeMap::new()).is_none());
    }

    #[test]
    fn ordinary_fallback_does_not_change_a_patched_peer_identity() {
        let hash = digest("a@1.0.0", HashStyle::Sha256);
        let patch = digest("ordinary local patch", HashStyle::Sha256);
        let key = format!("host@1.0.0(patch_hash={patch})({hash})");
        let doc = json!({"packages":{"host@1.0.0":{"peerDependencies":{"a":"*","leaf":"*"}},"a@1.0.0":{},"leaf@1.0.0":{}},
            "snapshots":{(&key):{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},"a@1.0.0":{},"leaf@1.0.0":{}}});
        let mut peers = crate::peer::Merger::new([Some(&doc), None, None]);
        let bindings = peers.binding_context(0, &key, &BTreeMap::new()).unwrap();
        assert_eq!(bindings, BTreeMap::from([("a".into(), "1.0.0".into())]));
    }
}
