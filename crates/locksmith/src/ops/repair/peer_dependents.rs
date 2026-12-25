//! Propagate importer provider changes through peer consumers and adopt the
//! witnessed peer instances selected by the contextual resolver.
use super::Evidence;
use crate::{
    DocumentKind, LockfileError, Value, model::error::missing, model::graph, model::pin,
    model::schema, peer, resolve::peer_names,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

pub(super) struct PeerReconcile {
    importers: Vec<(String, &'static str, String, String)>,
    snapshots: Vec<(String, Value)>,
    selections: graph::PeerSelections,
}

impl PeerReconcile {
    pub(super) fn apply(self, doc: &mut Value, restored: &mut graph::PeerSelections) {
        for (id, group, name, version) in self.importers {
            doc["importers"][&id][group][&name]["version"] = Value::String(version);
        }
        for (key, body) in self.snapshots {
            doc["snapshots"][&key] = body;
        }
        restored.extend(self.selections);
    }
}

/// Plan peer-binding updates after importer provider changes. Returns `None`
/// when no witnessed peer change is required.
pub(super) fn plan(
    doc: &Value,
    evidence: &Evidence<'_>,
    restored: &graph::PeerSelections,
) -> Result<Option<PeerReconcile>, LockfileError> {
    let before = evidence.lock.project().expect("parsed project");
    let root_peers = evidence
        .context
        .configuration
        .resolution
        .workspace_root_peers;
    let inherited_scope_unchanged =
        !root_peers || doc["importers"]["."] == before["importers"]["."];
    let mut changes = Vec::new();
    for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
        if inherited_scope_unchanged && importer == &before["importers"][id] {
            continue;
        }
        let current = peer::importer_providers(&doc["importers"], id, root_peers);
        let old = peer::importer_providers(&before["importers"], id, root_peers);
        let changed: BTreeSet<String> = current
            .keys()
            .filter(|name| current.get(*name) != old.get(*name))
            .cloned()
            .collect();
        if !changed.is_empty() {
            changes.push((id.clone(), current, changed));
        }
    }
    if changes.is_empty() {
        return Ok(None);
    }
    let snapshots = graph::section(doc, "snapshots");
    let mut roots: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, _, changed) in &changes {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(&doc["importers"][id], group)
                .into_iter()
                .flatten()
            {
                if let Some(reference) = dep["version"]
                    .as_str()
                    .filter(|version| !version.starts_with("link:"))
                {
                    let key = graph::snapshot_key(name, reference, snapshots);
                    roots
                        .entry(key)
                        .or_default()
                        .extend(changed.iter().cloned());
                }
            }
        }
    }
    let affected = affected_instances(
        doc,
        &roots,
        evidence
            .context
            .configuration
            .runner_semantics()
            .peer_alias_by_real_name(),
    );
    if affected.is_empty() {
        return Ok(None);
    }
    let snapshots = snapshots.expect("project snapshots");

    let mut resolved = None;
    let donor_lock = evidence.resolved_lock(doc, &mut resolved)?;
    let donor = donor_lock.project().expect("resolved project");
    let donor_snapshots = graph::section(donor, "snapshots").expect("resolved snapshots");
    let mut importer_edits = Vec::new();
    for (id, current, _) in &changes {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(&doc["importers"][id], group)
                .into_iter()
                .flatten()
            {
                if let Some(reference) = dep["version"]
                    .as_str()
                    .filter(|version| !version.starts_with("link:"))
                {
                    let key = graph::snapshot_key(name, reference, Some(snapshots));
                    if let Some(names) = affected.get(&key) {
                        let candidate = donor["importers"][id][group][name]["version"]
                            .as_str()
                            .expect("resolved importer dependency");
                        let other = peer::importer_providers(&donor["importers"], id, root_peers);
                        let mut checked = names.clone();
                        checked.extend(peer_names(doc, &key));
                        // patchcov: coverage ignore reason="the contextual resolver selects the same final providers for the retained release"
                        if pin::package_key(candidate) != pin::package_key(reference)
                            || checked
                                .iter()
                                .any(|name| other.get(name) != current.get(name))
                        {
                            return Err(missing(
                                &["importers", id, group, name],
                                "no witnessed instance for the retained peer providers",
                            ));
                        }
                        // patchcov: coverage end
                        if candidate != reference {
                            importer_edits.push((
                                id.clone(),
                                group,
                                name.clone(),
                                candidate.to_owned(),
                            ));
                        }
                    }
                }
            }
        }
    }

    // Under `dedupePeers`, flattened identities intentionally collapse nested
    // peer contexts into one snapshot record. The resolver selects a single
    // body per identity (as pnpm does), so adopt its witnessed body globally.
    let donor_selections = donor_lock.peer_selections(DocumentKind::Project);
    let lock_selections = evidence.lock.peer_selections(DocumentKind::Project);
    let current_selection = |key: &str| {
        restored
            .get(key)
            .or_else(|| lock_selections.and_then(|table| table.get(key)))
    };
    let mut updates: BTreeMap<String, Value> = BTreeMap::new();
    let mut selections = graph::PeerSelections::new();
    for key in affected.keys() {
        if let Some(witnessed) = donor_snapshots.get(key)
            && &snapshots[key] != witnessed
        {
            updates.insert(key.clone(), witnessed.clone());
        }
        let donor_sel = donor_selections.and_then(|table| table.get(key));
        if donor_sel != current_selection(key)
            && let Some(peers) = donor_sel
        {
            selections.insert(key.clone(), peers.clone());
        }
    }
    if importer_edits.is_empty() && updates.is_empty() && selections.is_empty() {
        return Ok(None);
    }

    // Follow references introduced by updated importer pins, bodies, and
    // selections. New peer instances are copied from the resolver's witness
    // graph together with any changed v13 peer selections.
    let mut seeds: Vec<String> = updates.keys().chain(selections.keys()).cloned().collect();
    for (_, _, name, version) in &importer_edits {
        seeds.push(graph::snapshot_key(name, version, Some(donor_snapshots)));
    }
    let mut visited = HashSet::new();
    let mut pending: VecDeque<String> = seeds.into_iter().collect();
    while let Some(key) = pending.pop_front() {
        if !visited.insert(key.clone()) {
            continue;
        }
        let record = if let Some(body) = updates.get(&key) {
            body.clone()
        } else {
            // patchcov: coverage ignore reason="the contextual resolver validates every referenced snapshot before returning the donor graph"
            let witnessed = donor_snapshots
                .get(&key)
                .ok_or_else(|| missing(&["snapshots", &key], "missing donor snapshot"))?;
            // patchcov: coverage end
            if snapshots.get(&key) != Some(witnessed) {
                updates.insert(key.clone(), witnessed.clone());
            }
            witnessed.clone()
        };
        let donor_sel = donor_selections.and_then(|table| table.get(&key));
        if donor_sel != current_selection(&key)
            && let Some(peers) = donor_sel
        {
            selections.insert(key.clone(), peers.clone());
        }
        for (name, reference) in graph::dep_edges(&record).filter_map(|(_, name, value)| {
            value
                .as_str()
                .filter(|reference| !reference.starts_with("link:"))
                .map(|reference| (name, reference))
        }) {
            pending.push_back(graph::snapshot_key(name, reference, Some(donor_snapshots)));
        }
    }
    Ok(Some(PeerReconcile {
        importers: importer_edits,
        snapshots: updates.into_iter().collect(),
        selections,
    }))
}

// Mark snapshot instances that bind a changed provider name directly or can
// observe it through a descendant peer edge. A nearer ordinary provider stops
// propagation below itself.
fn affected_instances(
    doc: &Value,
    roots: &BTreeMap<String, BTreeSet<String>>,
    alias_by_real_name: Option<bool>,
) -> BTreeMap<String, BTreeSet<String>> {
    let interest: Vec<String> = roots
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let Some(snapshots) = graph::section(doc, "snapshots") else {
        return BTreeMap::new();
    };
    let index: HashMap<&str, usize> = interest
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    let keys: Vec<&str> = snapshots.keys().map(String::as_str).collect();
    let peer_names: HashSet<&str> = if alias_by_real_name == Some(false) {
        graph::section(doc, "packages")
            .into_iter()
            .flatten()
            .flat_map(|(_, package)| {
                ["peerDependencies", "peerDependenciesMeta"]
                    .into_iter()
                    .filter_map(|field| graph::section(package, field))
                    .flat_map(|entries| entries.keys().map(String::as_str))
            })
            .collect()
    } else {
        HashSet::new()
    };
    let mut shadows: HashMap<&str, BTreeSet<usize>> = HashMap::with_capacity(keys.len());
    let mut masks: HashMap<&str, BTreeSet<usize>> = HashMap::with_capacity(keys.len());
    let mut parents: HashMap<String, Vec<&str>> = HashMap::new();
    for &key in &keys {
        let body = &snapshots[key];
        let package = &doc["packages"][pin::package_key(key)];
        let direct_peers: BTreeSet<String> = graph::direct_peer_names(doc, package, body)
            .map(str::to_owned)
            .collect();
        let mut shadow = BTreeSet::new();
        for (_, name, value) in graph::dep_edges(body) {
            if let Some(value) = value.as_str()
                && !direct_peers.contains(name.as_str())
            {
                let canonical = peer::canonical_binding(name, value).0;
                if canonical == name
                    || alias_by_real_name != Some(false)
                    || peer_names.contains(name.as_str())
                {
                    if let Some(&i) = index.get(name.as_str()) {
                        shadow.insert(i);
                    }
                    if let Some(&i) = index.get(canonical) {
                        shadow.insert(i);
                    }
                }
            }
        }
        shadows.insert(key, shadow);
        let mut mask = BTreeSet::new();
        let mut expose = |name: &str| {
            if let Some(&i) = index.get(name) {
                mask.insert(i);
            }
        };
        for name in graph::direct_peer_names(doc, package, body) {
            expose(name);
        }
        for name in graph::transitive(body) {
            expose(name);
        }
        if key.contains('(')
            && let Some(tokens) = peer::explicit_bindings(key)
        {
            for name in tokens.keys() {
                expose(name);
            }
        }
        masks.insert(key, mask);
        for (_, name, value) in graph::dep_edges(body) {
            if let Some(reference) = value.as_str().filter(|r| !r.starts_with("link:")) {
                let child = graph::snapshot_key(name, reference, Some(snapshots));
                parents.entry(child).or_default().push(key);
            }
        }
    }
    let mut queue: VecDeque<&str> = keys.iter().copied().collect();
    let mut queued: HashSet<&str> = keys.iter().copied().collect();
    while let Some(child) = queue.pop_front() {
        queued.remove(child);
        let mask = masks[child].clone();
        if mask.is_empty() {
            continue;
        }
        for &parent in parents.get(child).into_iter().flatten() {
            let shadow = &shadows[parent];
            let entry = masks.get_mut(parent).expect("snapshot parent");
            let before = entry.len();
            entry.extend(mask.iter().copied().filter(|i| !shadow.contains(i)));
            if entry.len() != before && queued.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    let mut affected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut queued: HashSet<(String, usize)> = HashSet::new();
    for (key, names) in roots {
        for name in names {
            let i = index[name.as_str()];
            if masks
                .get(key.as_str())
                .is_some_and(|mask| mask.contains(&i))
                && queued.insert((key.clone(), i))
            {
                affected
                    .entry(key.clone())
                    .or_default()
                    .insert(name.clone());
                queue.push_back((key.clone(), i));
            }
        }
    }
    while let Some((parent, i)) = queue.pop_front() {
        queued.remove(&(parent.clone(), i));
        if shadows.get(parent.as_str()).is_some_and(|s| s.contains(&i)) {
            continue;
        }
        let body = &snapshots[&parent];
        let name = &interest[i];
        for (_, dependency, value) in graph::dep_edges(body) {
            if let Some(reference) = value.as_str().filter(|r| !r.starts_with("link:")) {
                let child = graph::snapshot_key(dependency, reference, Some(snapshots));
                if snapshots.contains_key(&child)
                    && masks
                        .get(child.as_str())
                        .is_some_and(|mask| mask.contains(&i))
                    && affected
                        .entry(child.clone())
                        .or_default()
                        .insert(name.clone())
                    && queued.insert((child.clone(), i))
                {
                    queue.push_back((child, i));
                }
            }
        }
    }
    affected
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn affected_instances_handles_shadows_transitive_peers_links_and_cycles() {
        let doc = json!({
            "packages": {
                "plain@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "shadow@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "child@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "plugin@1.0.0": {"resolution": {}},
                "leaf@1.0.0": {"resolution": {}}
            },
            "snapshots": {
                "plain@1.0.0": {
                    "dependencies": {
                        "child": "1.0.0(leaf@1.0.0)",
                        "linkdep": "link:../outside",
                        "bad": 5
                    },
                    "transitivePeerDependencies": ["leaf"]
                },
                "shadow@1.0.0": {
                    "dependencies": {"alias": "leaf@1.0.0"}
                },
                "child@1.0.0(leaf@1.0.0)": {
                    "dependencies": {"leaf": "1.0.0", "plain": "1.0.0"}
                },
                "plugin@1.0.0(leaf@1.0.0)": {"dependencies": {"leaf": "1.0.0"}},
                "leaf@1.0.0": {}
            }
        });
        let roots = BTreeMap::from([
            (
                "plain@1.0.0".to_owned(),
                BTreeSet::from(["leaf".to_owned()]),
            ),
            (
                "shadow@1.0.0".to_owned(),
                BTreeSet::from(["leaf".to_owned()]),
            ),
        ]);
        let affected = affected_instances(&doc, &roots, None);
        assert!(affected["plain@1.0.0"].contains("leaf"));
        assert!(affected["shadow@1.0.0"].contains("leaf"));
        assert!(affected["child@1.0.0(leaf@1.0.0)"].contains("leaf"));
        assert!(!affected.contains_key("plugin@1.0.0(leaf@1.0.0)"));
        assert!(affected_instances(&json!({"packages": {}}), &roots, None).is_empty());

        let alias_doc = json!({
            "packages": {
                "root@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "child@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "leaf@1.0.0": {"resolution": {}}
            },
            "snapshots": {
                "root@1.0.0": {"dependencies": {"archive-view": "leaf@1.0.0", "child": "child@1.0.0"}},
                "child@1.0.0": {"dependencies": {"leaf": "1.0.0"}},
                "leaf@1.0.0": {}
            }
        });
        let alias_roots =
            BTreeMap::from([("root@1.0.0".to_owned(), BTreeSet::from(["leaf".to_owned()]))]);
        let modern = affected_instances(&alias_doc, &alias_roots, Some(true));
        assert!(!modern.contains_key("child@1.0.0"));
        let legacy = affected_instances(&alias_doc, &alias_roots, Some(false));
        assert!(legacy.contains_key("child@1.0.0"));
        let mut named_doc = alias_doc.clone();
        named_doc["packages"]["consumer@1.0.0"] =
            json!({"resolution": {}, "peerDependencies": {"archive-view": "*"}});
        let named = affected_instances(&named_doc, &alias_roots, Some(false));
        assert!(!named.contains_key("child@1.0.0"));
    }

    #[test]
    fn affected_instances_keeps_optional_v13_peer_edges_visible_to_descendants() {
        let doc = json!({
            "lockfileVersion": "13.0",
            "packages": {
                "bridge@1.0.0": {"resolution": {}, "peerDependenciesMeta": {"engine": {"optional": true}}},
                "mid@1.0.0": {"resolution": {}, "peerDependencies": {"widget": "^1"}},
                "widget@1.0.0": {"resolution": {}, "peerDependencies": {"engine": "*"}},
                "engine@1.0.0": {"resolution": {}}
            },
            "snapshots": {
                "bridge@1.0.0": {
                    "dependencies": {"mid": "1.0.0"},
                    "optionalDependencies": {"engine": "1.0.0"}
                },
                "mid@1.0.0": {"dependencies": {"widget": "1.0.0(engine@1.0.0)"}},
                "widget@1.0.0(engine@1.0.0)": {"dependencies": {"engine": "1.0.0"}},
                "engine@1.0.0": {}
            }
        });
        let roots = BTreeMap::from([(
            "bridge@1.0.0".to_owned(),
            BTreeSet::from(["engine".to_owned()]),
        )]);
        let affected = affected_instances(&doc, &roots, None);
        assert!(affected["bridge@1.0.0"].contains("engine"));
        assert!(affected["mid@1.0.0"].contains("engine"));
        assert!(affected["widget@1.0.0(engine@1.0.0)"].contains("engine"));
    }
}
