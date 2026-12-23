//! Produce compact wire references, adding explicit peer selectors only
//! where resolving a bare version would pick a different instance.
use super::{
    Binding, GROUPS, Hints, Object, PEERS, RECORDS, Result, entries,
    graph::{Instances, Selection},
    invalid, packages, projects, put, take_map, version,
};
use crate::{
    Value,
    model::{
        graph::{PeerCycles, declares_peer},
        patch, pin, schema,
    },
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

// Merging or migrating a lockfile can produce a new instance with no wire
// hints. A hash or an npm alias hides the inherited provider from its key.
// Follow only children that need this name from their parent, stopping at
// the consuming peer. The final parse checks the complete reconstructed key.
fn inherited<'a>(doc: &'a Value, key: &'a str, name: &str) -> Option<&'a str> {
    let snapshots = schema::section(doc, "snapshots");
    let mut pending = vec![(key, &doc["snapshots"][key])];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some((current, snapshot)) = pending.pop() {
        if !seen.insert(current) {
            continue;
        }
        for (alias, child) in super::graph::children(snapshot) {
            let Some((target, record)) = child
                .as_str()
                .and_then(pin::SnapshotLocator::from_raw)
                .and_then(|reference| {
                    schema::resolve_snapshot_record(alias, reference, snapshots, &mut scratch)
                })
            else {
                continue;
            };
            let target = target.into_str();
            let metadata = &doc["packages"][pin::package_key(target)];
            if declares_peer(doc, metadata, name)
                && let Some(value) = super::DEPS
                    .into_iter()
                    .find_map(|g| record[g][name].as_str())
            {
                return Some(value);
            }
            if record["transitivePeerDependencies"]
                .as_array()
                .is_some_and(|names| names.iter().any(|n| n == name))
            {
                pending.push((target, record));
            }
        }
    }
    None
}

// A hashed suffix hides the number of bindings. Check whether the ones
// already known account for the entire digest, including aliased providers.
fn matches_digest<'a, 'doc>(
    cycles: &PeerCycles<'doc>,
    doc: &'doc Value,
    key: &str,
    bindings: impl Iterator<Item = (&'a String, &'a Value)>,
) -> bool {
    let snapshots = schema::section(doc, "snapshots");
    let flat = doc["settings"]["dedupePeers"] == true;
    let mut providers = pin::V13Peers::default();
    for (name, dep) in bindings {
        let raw = version(dep).expect("resolved peer");
        if let Some(path) = raw.strip_prefix("link:") {
            providers.link(name, path);
        } else {
            let mut id = schema::snapshot_key(name, raw, snapshots);
            if flat || cycles.flattens(doc, key, name, &id) {
                id.truncate(pin::package_key(&id).len());
            }
            providers.push(id);
        }
    }
    let mut suffix = String::new();
    providers.append_to(&mut suffix, 0);
    !suffix.is_empty() && key.ends_with(&suffix)
}

// With no source hints, an ordinary fallback dependency may also have
// a peer range. Accept a subset only if it reproduces the exact digest.
// Bound the search to the same 4096 combinations as peer reconstruction.
fn retain_hashed_bindings<'a>(
    cycles: &PeerCycles<'a>,
    doc: &'a Value,
    key: &str,
    bindings: &mut Object,
) {
    let count = bindings.len();
    // Above twelve candidates, only try the complete set and the omission
    // of a single ordinary fallback rather than enumerating all subsets.
    let wide = count > 12;
    let attempts = if wide {
        (count + 1).min(4096)
    } else {
        (1_usize << count) - 1
    };
    for omitted in 0..attempts {
        let selected = |index: usize| {
            if wide {
                omitted != index + 1
            } else {
                omitted & (1 << index) == 0
            }
        };
        if matches_digest(
            cycles,
            doc,
            key,
            bindings
                .iter()
                .enumerate()
                .filter_map(|(i, entry)| selected(i).then_some(entry)),
        ) {
            let mut index = 0;
            bindings.retain(|_, _| {
                let keep = selected(index);
                index += 1;
                keep
            });
            return;
        }
    }
}

// A readable group witnesses one binding. Its version can be shorter
// than the selected instance when pnpm flattens the provider.
fn consume_provider(groups: &mut Vec<(&str, &str)>, doc: &Value, name: &str, raw: &str) -> bool {
    let provider = raw.strip_prefix("link:").map_or_else(
        || schema::snapshot_key(name, raw, schema::section(doc, "snapshots")),
        |path| format!("{name}@{}", pin::link_path_peer_id(path)),
    );
    let (actual, version) = pin::package_parts(&provider).expect("named peer provider");
    if let Some(index) = groups
        .iter()
        .position(|&(n, v)| n == actual && (v == version || v == pin::package_key(version)))
    {
        groups.swap_remove(index);
        true
    } else {
        false
    }
}

fn split_snapshot<'a>(
    cycles: &PeerCycles<'a>,
    doc: &'a Value,
    key: &str,
    snapshot: Value,
    metadata: &Value,
    recorded: Option<&super::Peers>,
) -> Result<Value> {
    let mut tokens = pin::context_tokens(key);
    let mut bindings = Object::new();
    let mut unbound = BTreeSet::new();
    let mut data = super::object(snapshot, key)?;
    if let Some(names) = data.remove("transitivePeerDependencies") {
        for name in names
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            // Missing from a known binding table means unbound. Only infer
            // tokens for new identities that have no recorded selection.
            let reference = match recorded {
                Some(peers) => match peers.get(name) {
                    Some(Binding::Below(pin)) => Some(pin.as_str()),
                    _ => None,
                },
                None => tokens.as_mut().and_then(|groups| {
                    if let Some(child) = inherited(doc, key, name)
                        && consume_provider(groups, doc, name, child)
                    {
                        return Some(child);
                    }
                    let index = groups.iter().position(|&(n, _)| n == name)?;
                    Some(groups.swap_remove(index).1)
                }),
            };
            if let Some(pin) = reference {
                bindings.insert(name.to_owned(), json!({"version":pin,"below":true}));
            } else {
                unbound.insert(name.to_owned());
            }
        }
    }
    for group in super::DEPS {
        for (name, reference) in data
            .get(group)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if bindings.contains_key(name) {
                continue;
            }
            let peer = if let Some(peers) = recorded {
                peers.get(name) == Some(&Binding::Direct)
            } else if !declares_peer(doc, metadata, name) {
                false
            } else if let Some(groups) = &mut tokens {
                let raw = super::reference(reference, key, name)?;
                consume_provider(groups, doc, name, raw)
            } else {
                true
            };
            if peer {
                bindings.insert(name.clone(), json!({"version":reference}));
            }
        }
    }
    // A deduplicated child can have a provider absent from this parent.
    // Only reconstruct missing groups for a newly composed identity.
    if recorded.is_none() && tokens.is_none() && !matches_digest(cycles, doc, key, bindings.iter())
    {
        for name in &unbound {
            if let Some(pin) = inherited(doc, key, name) {
                bindings.insert(name.clone(), json!({"version":pin,"below":true}));
            }
        }
        retain_hashed_bindings(cycles, doc, key, &mut bindings);
        unbound.retain(|name| !bindings.contains_key(name));
    }
    for group in super::DEPS {
        if let Some(deps) = data.get_mut(group).and_then(Value::as_object_mut) {
            deps.retain(|name, _| bindings.get(name).is_none_or(|peer| peer["below"] == true));
            if deps.is_empty() {
                data.remove(group);
            }
        }
    }
    put(&mut data, PEERS, bindings);
    data.insert(
        "unboundPeerDependencies".into(),
        Value::from(Vec::from_iter(unbound)),
    );
    Ok(data.into())
}

/// Recover the same wire roles the writer uses for a newly composed snapshot.
/// Existing instances keep their explicit choices, including ambiguous aliases.
pub(crate) fn projected_selections<'a>(
    doc: &Value,
    keys: impl Iterator<Item = &'a String>,
) -> Result<super::Table> {
    let mut table = super::Table::new();
    let cycles = PeerCycles::default();
    for key in keys {
        let Some(snapshot) = doc["snapshots"].get(key) else {
            continue;
        };
        let wire = split_snapshot(
            &cycles,
            doc,
            key,
            snapshot.clone(),
            &doc["packages"][pin::package_key(key)],
            None,
        )?;
        let peers: super::Peers = entries(&wire, PEERS)
            .map(|(name, dep)| {
                let binding = if dep["below"] == true {
                    Binding::Below(version(dep).expect("resolved below binding").to_owned())
                } else {
                    Binding::Direct
                };
                (name.clone(), binding)
            })
            .collect();
        if !peers.is_empty() {
            table.insert(key.clone(), peers);
        }
    }
    Ok(table)
}

fn name_reference(dep: &mut Value, label: &Value) {
    if dep.is_string() {
        *dep = json!({"version":dep.take()});
    }
    dep["with"] = label.clone();
}

impl Instances {
    // Record the intended target before removing any suffix. All versions
    // are bare while inferring the implicit choices the reader would make.
    fn shorten(&mut self, index: &HashMap<&str, usize>) -> Result<Selection> {
        let mut children = vec![BTreeMap::new(); self.nodes.len()];
        let mut providers = vec![BTreeMap::new(); self.roots];
        for (i, (id, record)) in self.nodes.iter_mut().enumerate() {
            for group in GROUPS.into_iter().chain([PEERS]) {
                let Some(deps) = record.get_mut(group).and_then(Value::as_object_mut) else {
                    continue;
                };
                for (name, dep) in deps {
                    let raw = super::reference(dep, id, name)?;
                    if raw.starts_with("link:") {
                        continue;
                    }
                    if let Some(&j) = index
                        .get(format!("{name}@{raw}").as_str())
                        .or_else(|| index.get(raw))
                    {
                        let targets = if group == PEERS {
                            &mut providers
                        } else {
                            &mut children
                        };
                        targets[i].insert(name.clone(), j);
                    }
                    let bare = pin::package_key(raw);
                    if raw != bare {
                        if dep.is_string() {
                            *dep = bare.into();
                        } else {
                            dep["version"] = bare.into();
                        }
                    }
                }
            }
        }
        Ok(Selection {
            children,
            providers,
        })
    }

    // Only bindings that distinguish instances belong in "with". A missing
    // optional binding can therefore require an explicit empty map.
    fn discriminators(
        &self,
        wanted: &Selection,
        index: &HashMap<&str, usize>,
    ) -> Result<Vec<Option<Value>>> {
        let mut keys = vec![""; self.roots];
        for (&key, &i) in index {
            keys[i] = key;
        }
        #[derive(Default)]
        struct Variation {
            count: usize,
            first: Option<usize>,
            nested: bool,
        }
        // Count each (peer, version) once per instance. A lower count than
        // the package total means the binding is absent or differs elsewhere.
        let mut variations = HashMap::new();
        for range in self.packages.values().filter(|r| r.len() > 1) {
            for i in range.clone() {
                let tokens = pin::context_tokens(keys[i]);
                for (name, peer) in entries(&self.nodes[i].1, PEERS) {
                    let variation = variations
                        .entry((range.start, name, version(peer)))
                        .or_insert_with(Variation::default);
                    variation.count += 1;
                    // A flattened transitive group identifies its consumer by
                    // version alone. Retain the target to check selection, but
                    // don't name every implicit variant of a cyclic provider.
                    let flat_below = peer["below"] == true
                        && tokens.as_ref().is_some_and(|items| {
                            items
                                .iter()
                                .any(|&(n, v)| n == name && Some(v) == version(peer))
                        });
                    if !flat_below && let Some(&provider) = wanted.providers[i].get(name) {
                        variation.nested |= *variation.first.get_or_insert(provider) != provider;
                    }
                }
            }
        }
        let mut labels = vec![None; self.roots];
        let (order, component_of) = super::graph::components(&wanted.providers);
        let mut budgets = vec![(0, 0); self.roots];
        for i in order {
            let (package, record) = &self.nodes[i];
            let range = &self.packages[package];
            if range.len() == 1 {
                continue;
            }
            let mut label = BTreeMap::new();
            let (mut depth, mut size) = (1, 0);
            for (name, peer) in entries(record, PEERS) {
                let target = wanted.providers[i].get(name);
                let variation = &variations[&(range.start, name, version(peer))];
                if variation.count != range.len() || variation.nested {
                    size += 1;
                    let child = target
                        .copied()
                        .filter(|&j| variation.nested && component_of[i] != component_of[j]);
                    if let Some(j) = child {
                        depth = depth.max(budgets[j].0 + 1);
                        size += budgets[j].1;
                    }
                    // Match pnpm's NamingBudget before copying a selector. A
                    // shared subgraph can otherwise expand exponentially in YAML.
                    if depth > 32 || size > 4096 {
                        return Err(invalid(format!("peer selector too large for {package}")));
                    }
                    let value = &peer["version"];
                    let reference = match child.and_then(|j| labels[j].as_ref()) {
                        Some(with) => json!({"version":value,"with":with}),
                        None => value.clone(),
                    };
                    label.insert(name.clone(), reference);
                }
            }
            budgets[i] = (depth, size);
            labels[i] = Some(Value::Object(label.into_iter().collect()));
        }
        Ok(labels)
    }

    fn disambiguate(
        &mut self,
        doc: &Value,
        index: &HashMap<&str, usize>,
        wanted: &Selection,
    ) -> Result<()> {
        let labels = self.discriminators(wanted, index)?;
        // A nested selector is part of the binding being matched. A package
        // can also depend on the same alias directly (e.g. vite-plus); pnpm
        // marks both references explicit before the first selection.
        for (i, label) in labels.iter().enumerate() {
            for (name, peer) in label
                .as_ref()
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                if let Some(with) = peer.get("with") {
                    let record = &mut self.nodes[i].1;
                    record[PEERS][name]["with"] = with.clone();
                    for group in super::DEPS {
                        if let Some(dep) = record.get_mut(group).and_then(|map| map.get_mut(name))
                            && let Some(&child) = wanted.children[i].get(name)
                            && let Some(label) = &labels[child]
                        {
                            name_reference(dep, label);
                        }
                    }
                }
            }
        }
        let mut defer_below = true;
        loop {
            let actual = self.resolve()?;
            // A provider can select the right index but acquire the wrong
            // identity through one of its own peers. pnpm names those edges
            // too, including references from outside the affected subtree.
            let mut wrong = vec![false; self.roots];
            if actual.providers != wanted.providers {
                for (i, key) in self.keys(doc, &actual.providers)?.iter().enumerate() {
                    wrong[i] = index.get(key.as_str()) != Some(&i);
                }
            }
            let mut changed = false;
            let mut pending = false;
            for (i, (_, record)) in self.nodes.iter_mut().enumerate() {
                for group in GROUPS.into_iter().chain([PEERS]) {
                    let Some(deps) = record.get_mut(group).and_then(Value::as_object_mut) else {
                        continue;
                    };
                    let (expected, inferred) = if group == PEERS {
                        (&wanted.providers, &actual.providers)
                    } else {
                        (&wanted.children, &actual.children)
                    };
                    for (name, dep) in deps {
                        if let Some(&j) = expected[i].get(name)
                            && (inferred[i].get(name) != Some(&j)
                                || wrong[j]
                                || (group == PEERS && wrong[i]))
                            && dep.get("with").is_none()
                            && let Some(label) = &labels[j]
                        {
                            // Direct choices determine the scope of transitive
                            // peers. Settle those choices before adding selectors
                            // to a shared, flattened "below" binding.
                            if defer_below && group == PEERS && dep["below"] == true {
                                pending = true;
                                continue;
                            }
                            name_reference(dep, label);
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                if !pending {
                    return Ok(());
                }
                defer_below = false;
            }
        }
    }
}

fn instances<'a>(
    doc: &'a Value,
    bindings: Option<&super::Table>,
    patch_policy: patch::RangePolicy,
) -> Result<(Instances, HashMap<&'a str, usize>)> {
    let cycles = PeerCycles::default();
    let mut groups: BTreeMap<&str, Vec<(&str, Value)>> = BTreeMap::new();
    for (key, snapshot) in entries(doc, "snapshots") {
        let package = pin::package_key(key);
        let hints = bindings.and_then(|table| table.get(key));
        let data = split_snapshot(
            &cycles,
            doc,
            key,
            snapshot.clone(),
            &doc["packages"][package],
            hints,
        )?;
        groups.entry(package).or_default().push((key, data));
    }
    let mut graph = Instances {
        patch_policy,
        ..Default::default()
    };
    let mut index = HashMap::new();
    for (package, mut variants) in groups {
        variants.sort_unstable_by_key(|(k, _)| *k);
        let data = variants
            .into_iter()
            .map(|(key, v)| {
                index.insert(key, index.len());
                v
            })
            .collect();
        graph.add_package(package, package, data);
    }
    Ok((graph, index))
}

// A new name cycle or a changed setting can alter keys even in a subgraph
// adopted verbatim from a parent. Keep the exact chosen edges; never infer
// the targets again from bare versions.
pub(super) fn rekey(
    doc: &mut Value,
    bindings: Option<&super::Table>,
    patch_policy: patch::RangePolicy,
    duplicate: fn(&str) -> crate::LockfileError,
) -> Result<Option<super::Table>> {
    let (mut graph, index) = instances(doc, bindings, patch_policy)?;
    graph.add_projects(
        schema::section(doc, "importers")
            .cloned()
            .unwrap_or_default(),
    );
    let wanted = graph.shorten(&index)?;
    let keys = graph.keys(doc, &wanted.providers)?;
    if index.iter().any(|(&old, &i)| old != keys[i]) {
        return graph
            .materialize(
                doc.as_object_mut().expect("document mapping"),
                wanted,
                keys,
                duplicate,
            )
            .map(Some);
    }
    Ok(None)
}

pub(super) fn encode(
    doc: &Value,
    sources: &[&Hints],
    bindings: Option<&super::Table>,
    patch_policy: patch::RangePolicy,
) -> Result<Value> {
    // Snapshot values move into the instance table. Keep the source keys
    // borrowed for the duration of the pass, without cloning the section.
    let mut root = doc
        .as_object()
        .expect("document mapping")
        .iter()
        .filter(|(key, _)| key.as_str() != "snapshots")
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let mut metadata = take_map(&mut root, "packages")?;
    let (mut graph, index) = instances(doc, bindings, patch_policy)?;
    graph.add_projects(take_map(&mut root, "importers")?);
    let wanted = graph.shorten(&index)?;
    graph.disambiguate(doc, &index, &wanted)?;
    let inferred = graph.unbound(&wanted.children, &doc["packages"])?;
    let mut projects = Object::from_iter(graph.nodes.drain(graph.roots..));
    let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for ((package, mut data), names) in graph.nodes.into_iter().zip(inferred) {
        if data["unboundPeerDependencies"] == Value::from(names) {
            data.as_object_mut()
                .unwrap()
                .remove("unboundPeerDependencies");
        }
        grouped.entry(package).or_default().push(data);
    }
    let mut packages = Object::new();
    for (key, variants) in grouped {
        let pkg = take_map(&mut metadata, &key)?;
        let separate = sources.iter().any(|s| s.separate_specifiers.contains(&key));
        let record = packages::join(&key, pkg, variants, separate)?;
        packages.insert(key, record);
    }
    put(&mut root, "packages", packages);
    let separate_meta = sources.first().is_some_and(|s| s.separate_meta)
        && doc["settings"].get("dedupeInjectedDeps").is_none();
    projects::compact(&root, &mut projects, separate_meta)?;
    put(&mut root, "projects", projects);
    let mut settings = take_map(&mut root, "settings")?;
    for key in RECORDS {
        if let Some(mut record) = root.remove(key) {
            if key == "catalogs" {
                projects::compact_catalogs(&mut record, root.get("projects"), patch_policy);
            }
            settings.insert(key.into(), record);
        }
    }
    put(&mut root, "settings", settings);
    Ok(root.into())
}
