//! Substitute an agreed provider, including bindings inherited by its ancestors.
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn project(
    lock: &Lockfile,
    target: &Lockfile,
    config: &WorkspaceConfig,
    supplied: Option<&WorkspaceConfig>,
    index: &Index<'_>,
    peers: &mut peer::Merger<'_>,
    source: &str,
    destination: &str,
    consumers: &BTreeSet<&str>,
    projects: &crate::resolve::WorkspaceProjects<'_>,
) -> Result<Option<Lockfile>, LockfileError> {
    let doc = index.doc;
    let base = index.base;
    let (name, _) = pin::package_parts(pin::package_key(source)).unwrap();
    let Some((affected, roots)) = ancestors(index, source, name, consumers, config) else {
        return Ok(None);
    };
    // A separate inherited binding of the provider's own peer can also
    // originate from a sibling. Moving it requires independent evidence.
    let empty = BTreeMap::new();
    let old_scope = peers
        .binding_context(0, source, &empty)
        .expect("verified provider");
    let new_scope = peers
        .binding_context(0, destination, &empty)
        .expect("verified provider");
    if old_scope.keys().chain(new_scope.keys()).any(|peer| {
        new_scope.get(peer) != old_scope.get(peer)
            && affected.iter().any(|&key| {
                key != source && graph::transitive(&doc["snapshots"][key]).any(|p| p == peer)
            })
    }) {
        return Ok(None);
    }
    let current = pin::reference(name, source);
    let replacement = pin::reference(name, destination);
    let mut keys = BTreeMap::from([(source, destination.to_owned())]);
    let mut unknown = Vec::new();
    let mut before = BTreeMap::new();
    // An unresolved importer pin keeps its original key after pruning.
    // Verify these mandatory records before recovering the other ancestors.
    let root_keys: BTreeSet<_> = roots.iter().map(|root| root.3).collect();
    for &key in root_keys
        .iter()
        .chain(affected.difference(&root_keys))
        .filter(|&&k| k != source)
    {
        let mut pins = peers.binding_context(0, key, &BTreeMap::new());
        // A flattened transitive token carries only the release. Recover
        // its concrete provider from the actual descendant bindings.
        if pins
            .as_ref()
            .and_then(|p| p.get(name))
            .is_some_and(|p| p != &current && p != &replacement)
        {
            pins = peers.recorded_bindings(0, key).map(|p| (*p).clone());
        }
        if let Some(pins) = pins {
            before.insert(key, pins);
        } else if root_keys.contains(key) {
            return Ok(None);
        } else {
            unknown.push(key);
        }
    }
    // In the nested encoding, a provider's new identity is part of each
    // consuming identity. Dependencies outside the affected subgraph stay fixed.
    let mut scratch = String::new();
    let mut graph = petgraph::graph::DiGraph::new();
    let nodes: HashMap<_, _> = before.keys().map(|&k| (k, graph.add_node(k))).collect();
    for (&key, bindings) in &before {
        if !config.resolution.lock.dedupe_peers {
            for (dep, raw) in bindings {
                if let Some(child) = resolved(doc, dep, raw, &mut scratch)
                    && before.contains_key(child)
                {
                    graph.add_edge(nodes[child], nodes[key], ());
                }
            }
        }
    }
    let Ok(order) = petgraph::algo::toposort(&graph, None) else {
        return Ok(None);
    };
    for node in order {
        let key = graph[node];
        let old = &before[key];
        let mut desired = old.clone();
        for (dep, raw) in &mut desired {
            if let Some(child) = resolved(doc, dep, raw, &mut scratch)
                && let Some(new) = keys.get(child)
            {
                *raw = pin::reference(dep, new);
            }
        }
        if old
            .get(name)
            .is_some_and(|pin| pin != &current && pin != &replacement)
        {
            return Ok(None);
        }
        if desired != *old {
            let Some(new) = projected_key(peers, doc, key, old, &desired, config) else {
                unknown.push(key);
                continue;
            };
            if key != new {
                if base["snapshots"].get(key).is_some() {
                    return Ok(None);
                }
                keys.insert(key, new);
            }
        }
    }
    if !consumers.iter().all(|key| keys.contains_key(key)) {
        return Ok(None);
    }

    let wire = lock.peer_selections(PROJECT);
    let mut witnesses = Vec::new();
    let mut generated = BTreeMap::<&str, (Value, Option<graph::InstancePeers>)>::new();
    for &key in affected.iter().filter(|&&k| k != source) {
        let body = &doc["snapshots"][key];
        let mut next = body.clone();
        for (group, dep, v) in graph::dep_edges(body) {
            if let Some(child) = resolved(doc, dep, v.as_str().unwrap(), &mut scratch)
                && let Some(new) = keys.get(child)
            {
                next[group][dep] = pin::reference(dep, new).into();
            }
        }
        let mut hints = wire.and_then(|w| w.get(key)).cloned();
        for (dep, binding) in hints.iter_mut().flatten() {
            if let graph::PeerBinding::Below(raw) = binding
                && let Some(child) = resolved(doc, dep, raw, &mut scratch)
                && let Some(new) = keys.get(child)
            {
                *raw = pin::reference(dep, new);
            }
        }
        let new = keys.get(key).map_or(key, String::as_str);
        if let Some((existing, recorded)) = generated.get(new) {
            if !graph::same_snapshot(existing, &next) || recorded != &hints {
                return Ok(None);
            }
            continue;
        }
        if new != key
            && let Some(existing) = doc["snapshots"].get(new)
        {
            if wire.and_then(|w| w.get(new)) != hints.as_ref() {
                return Ok(None);
            }
            if !graph::same_snapshot(existing, &next) {
                // pnpm's flattened identity can already select a different
                // concrete instance of an ordinary child. Reuse the *whole*
                // recorded snapshot only when both locks witness that choice.
                let pkg = pin::package_key(new);
                if wire.is_some()
                    || !config.resolution.lock.dedupe_peers
                    || consumers.contains(key)
                    || !doc["packages"][pkg]["resolution"]["integrity"].is_string()
                    || !graph::same_package(&doc["packages"][pkg], &base["packages"][pkg])
                    || !graph::same_snapshot(existing, &base["snapshots"][new])
                    || !peer::same_releases(existing, &next)
                {
                    return Ok(None);
                }
                witnesses.push((key, new, existing, next));
            }
            continue;
        }
        // An absent baseline instance can have been deliberately pruned.
        // Recreating its key requires the same metadata, record and bindings.
        if new != key
            && let Some(witness) = base["snapshots"].get(new)
        {
            let pkg = pin::package_key(new);
            if !graph::same_package(&doc["packages"][pkg], &base["packages"][pkg])
                || !graph::same_snapshot(&next, witness)
                || target.peer_selections(PROJECT).and_then(|w| w.get(new)) != hints.as_ref()
            {
                return Ok(None);
            }
        }
        generated.insert(new, (next, hints));
    }

    let mut out = lock.clone();
    let next = out.document_mut(PROJECT).unwrap();
    for &(id, group, dep, key) in &roots {
        if let Some(new) = keys.get(key) {
            next["importers"][id][group][dep]["version"] = pin::reference(dep, new).into();
        }
    }
    let mut selections = graph::PeerSelections::new();
    for (key, (body, hints)) in generated {
        next["snapshots"][key] = body;
        if let Some(hints) = hints {
            selections.insert(key.to_owned(), hints);
        }
    }
    let collisions = witnesses.iter().map(|(key, _, _, _)| *key).collect();
    let choices = path_reuse::choices(
        lock,
        target,
        next,
        index,
        peers,
        &roots,
        &affected,
        &keys,
        &collisions,
        config,
    );
    let mut default = Some(out);
    // An alternative is optional. If its own scope proof fails, check the
    // original projection independently. Most projections have no alternatives.
    let attempts = (!choices.is_empty())
        .then_some(choices.as_slice())
        .into_iter()
        .chain(std::iter::once(&[][..]));
    'attempt: for alternatives in attempts {
        let mut out = if alternatives.is_empty() {
            default.take().expect("default projection")
        } else {
            default.as_ref().expect("default projection").clone()
        };
        let next = out.document_mut(PROJECT).unwrap();
        for choice in alternatives {
            next["snapshots"][&choice.parent][choice.group][&choice.alias] =
                pin::reference(&choice.alias, &choice.target).into();
        }
        graph::prune_scoped(next, PROJECT, doc, supplied)?;
        if next["snapshots"].get(source).is_some()
            || unknown
                .iter()
                .any(|&key| next["snapshots"].get(key).is_some())
        {
            continue 'attempt;
        }
        if !witnesses.is_empty() {
            // A witnessed parent may cut an entire original branch. Only the
            // paths that actually reach the projected parent can supply its peers.
            let (surviving, scopes) =
                witness::projected_paths(index, next, &affected, &roots, &keys, alternatives);
            for choice in &choices {
                if next["snapshots"].get(&choice.parent).is_none() {
                    continue;
                }
                let admissible = if alternatives.is_empty() {
                    // A choice records a collision on the default projected edge.
                    let key = &keys[choice.old.as_str()];
                    witness::admits_direct(
                        index,
                        &scopes,
                        peers,
                        &choice.parent,
                        &choice.alias,
                        [&choice.old, key],
                        config,
                    )
                } else {
                    witness::scope_admits(
                        &scopes,
                        &choice.parent,
                        &choice.alias,
                        Some(&pin::reference(&choice.alias, &choice.target)),
                        config,
                        witness::Scope::SuppliedPeer,
                    )
                };
                if !admissible {
                    continue 'attempt;
                }
            }
            for &(key, new, existing, ref expected) in &witnesses {
                for choice in alternatives.iter().filter(|c| c.old == key) {
                    if surviving.contains(&(key, choice.target.as_str()))
                        && !witness::admits_children(
                            index,
                            &scopes,
                            peers,
                            (key, &choice.target),
                            &doc["snapshots"][&choice.target],
                            expected,
                            config,
                        )
                    {
                        continue 'attempt;
                    }
                }
                if surviving.contains(&(key, new))
                    && !witness::admits_children(
                        index,
                        &scopes,
                        peers,
                        (key, new),
                        existing,
                        expected,
                        config,
                    )
                {
                    continue 'attempt;
                }
            }
        }
        if !roots_with_new_peer_issues(doc, next, &roots, config, projects).is_empty() {
            continue 'attempt;
        }
        out.restore_project_peer_selections(selections);
        return Ok(Some(out));
    }
    Ok(None)
}

pub(super) type Root<'a> = (&'a str, &'static str, &'a str, &'a str);

pub(super) fn roots_with_new_peer_issues<'a>(
    before: &Value,
    after: &Value,
    roots: &[Root<'a>],
    config: &WorkspaceConfig,
    projects: &crate::resolve::WorkspaceProjects<'_>,
) -> BTreeSet<witness::RootEdge<'a>> {
    let mut checks =
        crate::resolve::required_peers::PeerChecks::new(before, after, config, projects);
    let mut scratch = String::new();
    roots
        .iter()
        .filter_map(|&(id, group, alias, old)| {
            let raw = after["importers"][id][group][alias]["version"]
                .as_str()
                .expect("projected importer pin");
            let next = resolved(after, alias, raw, &mut scratch).expect("projected snapshot");
            (!checks.preserves(old, next, Adopter::Importer(id))).then_some((id, group, alias))
        })
        .collect()
}

fn ancestors<'a>(
    index: &Index<'a>,
    provider: &'a str,
    name: &str,
    consumers: &BTreeSet<&str>,
    config: &WorkspaceConfig,
) -> Option<(BTreeSet<&'a str>, Vec<Root<'a>>)> {
    let mut roots = Vec::new();
    let mut affected = BTreeSet::new();
    let mut pending = vec![provider];
    let mut checked_importers = HashSet::new();
    while let Some(key) = pending.pop() {
        if !affected.insert(key) {
            continue;
        }
        if key != provider
            && (pin::package_parts(pin::package_key(key)).is_some_and(|(n, _)| n == name)
                || graph::dep_edges(&index.doc["snapshots"][key]).any(|(_, dep, value)| {
                    let same = dep == name
                        || value
                            .as_str()
                            .is_some_and(|v| peer::canonical_binding(dep, v).0 == name);
                    same && !(consumers.contains(key) && dep == name)
                }))
        {
            return None;
        }
        for use_ in index.parents.get(key).into_iter().flatten() {
            match *use_ {
                Use::Edge(parent, _, _) | Use::Below(parent, _) => pending.push(parent),
                Use::Root(id, group, alias) => {
                    if checked_importers.insert(id)
                        && peer::importer_scope(
                            &index.doc["importers"],
                            id,
                            config.resolution.workspace_root_peers,
                        )
                        .contains_key(name)
                    {
                        return None;
                    }
                    roots.push((id, group, alias, key));
                }
            }
        }
    }
    (!roots.is_empty()).then_some((affected, roots))
}
