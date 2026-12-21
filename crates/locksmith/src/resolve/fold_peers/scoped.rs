//! Reuse an already installed peer consumer on paths with an automatic provider.
//! Explicit providers can keep the source instance live in another scope.
use super::*;

pub(super) fn reuse(
    result: &mut Lockfile,
    target: &Lockfile,
    config: &WorkspaceConfig,
    supplied: Option<&WorkspaceConfig>,
    projects: &crate::resolve::WorkspaceProjects<'_>,
    hook: Option<&crate::resolve::published::HookWitness<'_>>,
) -> Result<bool, LockfileError> {
    let doc = result.project().expect("project lock");
    let base = target.project().expect("target project");
    let snapshots = graph::section(doc, "snapshots");
    let mut added = HashMap::<_, BTreeSet<_>>::new();
    let mut scratch = String::new();
    // Only a new *consumer* of a release with an existing target instance
    // can retire a snapshot by reusing that instance.
    for (key, body) in snapshots.into_iter().flatten() {
        let pkg = pin::package_key(key);
        if key == pkg || base["snapshots"].get(key).is_some() || base["packages"].get(pkg).is_none()
        {
            continue;
        }
        for name in graph::direct_peer_names(doc, &doc["packages"][pkg], body) {
            if let Some(("dependencies", raw)) = graph::dependency(body, name)
                && let Some(source) = resolved(doc, name, raw, &mut scratch)
            {
                added.entry((pkg, name)).or_default().insert(source);
            }
        }
    }
    if added.is_empty() {
        return Ok(false);
    }
    let retained = std::cell::OnceCell::new();
    let mut pairs = BTreeMap::<_, BTreeSet<_>>::new();
    for (key, body) in snapshots.into_iter().flatten() {
        let pkg = pin::package_key(key);
        if key == pkg || base["snapshots"].get(key).is_none() {
            continue;
        }
        for name in graph::direct_peer_names(doc, &doc["packages"][pkg], body) {
            let Some(sources) = added.get(&(pkg, name)) else {
                continue;
            };
            let Some(dest) = graph::dependency(body, name)
                .and_then(|(_, raw)| resolved(doc, name, raw, &mut scratch))
            else {
                continue;
            };
            for &source in sources {
                if pin::package_key(source) != pin::package_key(dest)
                    && retained
                        .get_or_init(|| retained_instances(doc, base))
                        .contains(key.as_str())
                {
                    pairs.entry((name, source)).or_default().insert(dest);
                }
            }
        }
    }
    if pairs.is_empty() {
        return Ok(false);
    }
    let retained = retained.into_inner().expect("retained witness");
    let wire = result.peer_selections(PROJECT);
    let parents = parent_uses(doc, wire).expect("validated project");
    let mut peers = peer::Merger::from_locks(PROJECT, [Some(result), Some(target), None]);
    peers.configure_context(
        [0, 1, 2, 3],
        config.resolution.lock.dedupe_peers,
        supplied.map(|c| c.linked_peer_encoding),
    );
    let patches = patch::index(doc);
    let rules = Overrides::new(doc, config);
    let mut ownership = graph::SourceOwnership::new(doc);
    let mut required_peers =
        crate::resolve::required_peers::PeerChecks::new(doc, doc, config, projects);
    let mut verified = HashSet::new();
    let live_target = std::cell::OnceCell::new();
    let additions = |graph: &Value| {
        let prior = live_target.get_or_init(|| live_instances(base));
        live_instances(graph)
            .iter()
            .filter(|key| !prior.contains(key.as_str()))
            .count()
    };
    let original_cost = std::cell::OnceCell::new();
    for (&(name, source), choices) in &pairs {
        let mut choices = choices.iter().copied();
        let dest = choices.next().expect("witnessed destination");
        if choices.next().is_some() {
            continue;
        }
        let Some(version) = pin::package_parts(pin::package_key(dest))
            .and_then(|(_, v)| v.parse::<node_semver::Version>().ok())
        else {
            continue;
        };
        if ![source, dest].into_iter().all(|k| {
            pin::package_parts(pin::package_key(k))
                .is_some_and(|(n, v)| n == name && v.parse::<node_semver::Version>().is_ok())
                && doc["packages"][pin::package_key(k)]["resolution"]["integrity"].is_string()
                && patch::desired_hash_with_index(k, doc, [doc; 4], Some(&patches)).ok()
                    == Some(patch::hash_in_key(k))
        }) || !retained.contains(dest)
            || !verified_subtree(result, target, dest, &mut verified)
            || !super::super::platform::accepts_with((doc, source), (doc, dest), |needed| {
                projects.admits(&mut ownership, source, needed)
            })
            || !required_peers.preserves(source, dest, Adopter::Candidate)
        {
            continue;
        }
        // The destination's own peers may be supplied by ancestors of the
        // newly added root. Only substitute providers with identical bindings.
        let Some(old_scope) = peers.recorded_bindings(0, source) else {
            continue;
        };
        let destination_peers = graph::peer_names(
            doc,
            &doc["packages"][pin::package_key(dest)],
            &doc["snapshots"][dest],
        );
        if peers.recorded_bindings(0, dest).as_ref() != Some(&old_scope)
            || destination_peers
                .iter()
                .any(|name| !old_scope.contains_key(*name))
        {
            continue;
        }
        let swap = Swap {
            doc,
            base,
            config,
            projects,
            name,
            source,
            dest,
            version,
            rules: &rules,
            wire,
            parents: &parents,
            retained: &retained,
        };
        // The cost is a nonnegative integer over installed instances. Every
        // accepted projection strictly decreases it, including cyclic graphs.
        if let Some(next) =
            swap.project(result, target, &mut peers, &mut verified, supplied, hook)?
            && additions(next.project().expect("project lock"))
                < *original_cost.get_or_init(|| additions(doc))
        {
            if let Some(witness) = hook
                && !witness.admits_fold(result, &next)?
            {
                continue;
            }
            *result = next;
            return Ok(true);
        }
    }
    Ok(false)
}

struct Swap<'a, 'i> {
    doc: &'a Value,
    base: &'a Value,
    config: &'i WorkspaceConfig,
    projects: &'i crate::resolve::WorkspaceProjects<'i>,
    name: &'a str,
    source: &'a str,
    dest: &'a str,
    version: node_semver::Version,
    rules: &'i Overrides<'a>,
    wire: Option<&'a graph::PeerSelections>,
    parents: &'i ParentUses<'a>,
    retained: &'i HashSet<&'a str>,
}

type Record = (Value, Option<graph::InstancePeers>);
type Copies<'a> = BTreeMap<&'a str, (String, Record)>;

fn take_rejected<'a>(
    roots: &mut Vec<projection::Root<'a>>,
    rejected: &BTreeSet<witness::RootEdge<'_>>,
) -> Vec<projection::Root<'a>> {
    roots
        .extract_if(.., |r| rejected.contains(&(r.0, r.1, r.2)))
        .collect()
}
impl<'a> Swap<'a, '_> {
    fn direct(&self, key: &str) -> bool {
        self.wire.is_none_or(|w| {
            w.get(key).and_then(|t| t.get(self.name)) == Some(&graph::PeerBinding::Direct)
        }) && peer_ranges(self.doc, self.rules, key, self.name)
            .is_some_and(|ranges| ranges.iter().all(|r| r.accepts(&self.version)))
    }

    fn exposed(&self, key: &str) -> bool {
        let record = &self.doc["snapshots"][key];
        graph::declares_peer(
            self.doc,
            &self.doc["packages"][pin::package_key(key)],
            self.name,
        ) || graph::transitive(record).any(|p| p == self.name)
    }

    fn admissible_parent(&self, key: &str, witnesses: &HashSet<&str>) -> Option<()> {
        let record = &self.doc["snapshots"][key];
        let pkg = pin::package_key(key);
        let (actual, _) = pin::package_parts(pkg)?;
        if actual == self.name || !self.doc["packages"][pkg]["resolution"]["integrity"].is_string()
        {
            return None;
        }
        // An ordinary dependency (including an npm alias) supplies a local
        // provider to its children. Stop at that parent, keeping its old body.
        for (group, dep, raw) in graph::dep_edges(record) {
            let raw = raw.as_str()?;
            if dep != self.name && peer::canonical_binding(dep, raw).0 != self.name {
                continue;
            }
            if dep != self.name
                || group != "dependencies"
                || !witnesses.contains(pkg)
                || !self.direct(key)
                || resolved(self.doc, dep, raw, &mut String::new()) != Some(self.source)
            {
                return None;
            }
        }
        Some(())
    }

    fn identity(&self, peers: &mut peer::Merger<'_>, key: &str) -> Option<String> {
        let before = peers.recorded_bindings(0, key)?;
        if resolved(
            self.doc,
            self.name,
            before.get(self.name)?,
            &mut String::new(),
        ) != Some(self.source)
        {
            return None;
        }
        let mut after = (*before).clone();
        after.insert(self.name.into(), pin::reference(self.name, self.dest));
        let next = projected_key(peers, self.doc, key, &before, &after, self.config)?;
        (next != key).then_some(next)
    }

    // A provider installed beside a consumer supplies that consumer's own or
    // inherited peer. Moving the provider alone would leave two instances in
    // the same scope, even if their flattened version tokens are identical.
    fn requested(&self, keys: impl Iterator<Item = &'a str>) -> HashSet<&'a str> {
        let mut needed = HashSet::new();
        for key in keys {
            let record = &self.doc["snapshots"][key];
            let package = &self.doc["packages"][pin::package_key(key)];
            for name in
                graph::direct_peer_names(self.doc, package, record).chain(graph::transitive(record))
            {
                needed.insert(name);
                let concrete = graph::dependency(record, name)
                    .map(|(_, raw)| raw)
                    .or_else(|| self.wire?.get(key)?.get(name)?.below());
                if let Some(raw) = concrete {
                    needed.insert(peer::canonical_binding(name, raw).0);
                }
            }
        }
        needed
    }

    fn importer_requests(&self, id: &str) -> HashSet<&'a str> {
        let importers = &self.doc["importers"];
        let direct = |id: &str| {
            let mut scratch = String::new();
            self.requested(
                graph::references(
                    &importers[id],
                    PROJECT,
                    "importers",
                    id,
                    true,
                    &mut Vec::new(),
                )
                .into_iter()
                .filter_map(|(_, dep, raw)| resolved(self.doc, dep, raw, &mut scratch)),
            )
        };
        let mut needed = direct(id);
        if id == "." && self.config.resolution.workspace_root_peers {
            for app in importers
                .as_object()
                .into_iter()
                .flat_map(|items| items.keys())
                .filter(|app| *app != ".")
            {
                let local = peer::importer_scope(importers, app, false);
                needed.extend(
                    direct(app)
                        .into_iter()
                        .filter(|name| !local.contains_key(*name)),
                );
            }
        }
        needed
    }

    // Within this ordinary parent, a moving dependency also provides its
    // concrete instance to sibling peers. Project those consumers in this
    // scope only. Each pass introduces at least one distinct sibling copy.
    fn siblings(
        &self,
        children: &[(&'a str, &'a str)],
        primary: &HashMap<&str, String>,
        peers: &mut peer::Merger<'_>,
    ) -> Option<Copies<'a>> {
        let mut copies = Copies::new();
        if children.len() < 2 || !children.iter().any(|(_, key)| primary.contains_key(key)) {
            return Some(copies);
        }
        let requests: HashMap<_, _> = children
            .iter()
            .map(|&(_, key)| (key, self.requested(std::iter::once(key))))
            .collect();
        let mut scratch = String::new();
        loop {
            let moving: Vec<_> = children
                .iter()
                .filter_map(|&(alias, old)| {
                    let new = primary
                        .get(old)
                        .or_else(|| copies.get(old).map(|(k, _)| k))?;
                    Some((alias, old, new))
                })
                .collect();
            let mut additions = Vec::new();
            for &(_, child) in children {
                let needed = &requests[child];
                let mut replacements = BTreeMap::new();
                let original = &self.doc["snapshots"][child];
                for &(alias, old, new) in &moving {
                    let actual = pin::package_parts(pin::package_key(old))?.0;
                    for name in [alias, actual] {
                        if !needed.contains(name) {
                            continue;
                        }
                        let (group, raw) = graph::dependency(original, name)?;
                        if !graph::declares_peer(
                            self.doc,
                            &self.doc["packages"][pin::package_key(child)],
                            name,
                        ) || resolved(self.doc, name, raw, &mut scratch) != Some(old)
                            || self.wire.is_some_and(|w| {
                                w.get(child).and_then(|t| t.get(name))
                                    != Some(&graph::PeerBinding::Direct)
                            })
                        {
                            return None;
                        }
                        replacements.insert(name, (group, new));
                    }
                }
                if replacements.is_empty() {
                    continue;
                }
                // This projected identity has one agreed concrete binding for
                // every changed peer. Other providers or ordinary descendants
                // which inherit those peers require a separate scope proof.
                if primary.contains_key(child)
                    || !self.doc["packages"][pin::package_key(child)]["resolution"]["integrity"]
                        .is_string()
                {
                    return None;
                }
                let descendants = graph::dep_edges(original).filter_map(|(_, dep, raw)| {
                    if replacements.contains_key(dep.as_str()) {
                        return None;
                    }
                    resolved(self.doc, dep, raw.as_str()?, &mut scratch)
                });
                let below = self.requested(descendants);
                if replacements.keys().any(|n| below.contains(n)) {
                    return None;
                }
                let before = peers.recorded_bindings(0, child)?;
                let mut after = (*before).clone();
                let mut body = original.clone();
                for (name, (group, new)) in replacements {
                    let raw = pin::reference(name, new);
                    *after.get_mut(name)? = raw.clone();
                    body[group][name] = raw.into();
                }
                let new = projected_key(peers, self.doc, child, &before, &after, self.config)?;
                if new == child {
                    return None;
                }
                let record = (body, self.wire.and_then(|w| w.get(child)).cloned());
                if let Some(prior) = copies.get(child) {
                    if prior.0 != new || prior.1 != record {
                        return None;
                    }
                } else {
                    additions.push((child, (new, record)));
                }
            }
            if additions.is_empty() {
                return Some(copies);
            }
            copies.extend(additions);
        }
    }

    fn matches_locked(&self, new: &str, record: &Record, target: &Lockfile) -> bool {
        let (body, hints) = record;
        self.doc["snapshots"].get(new).is_none_or(|r| {
            graph::same_snapshot(r, body) && self.wire.and_then(|w| w.get(new)) == hints.as_ref()
        }) && self.base["snapshots"].get(new).is_none_or(|r| {
            let pkg = pin::package_key(new);
            graph::same_snapshot(r, body)
                && graph::same_package(&self.doc["packages"][pkg], &self.base["packages"][pkg])
                && target.peer_selections(PROJECT).and_then(|w| w.get(new)) == hints.as_ref()
        })
    }

    fn record(
        &self,
        key: &'a str,
        keys: &HashMap<&str, String>,
        peers: &mut peer::Merger<'_>,
    ) -> Option<(Record, Copies<'a>)> {
        let body = &self.doc["snapshots"][key];
        let mut next = body.clone();
        let mut hints = self.wire.and_then(|w| w.get(key)).cloned();
        let mut scratch = String::new();
        let children: Vec<_> = graph::dep_edges(body)
            .filter_map(|(_, dep, raw)| {
                Some((
                    dep.as_str(),
                    resolved(self.doc, dep, raw.as_str()?, &mut scratch)?,
                ))
            })
            .collect();
        let copies = self.siblings(&children, keys, peers)?;
        let mut reference = |dep: &str, raw: &str| -> Option<Option<String>> {
            let Some(child) = resolved(self.doc, dep, raw, &mut scratch) else {
                return Some(None);
            };
            if child == self.source {
                return (dep == self.name).then(|| Some(pin::reference(dep, self.dest)));
            }
            if let Some(new) = keys
                .get(child)
                .or_else(|| copies.get(child).map(|(k, _)| k))
            {
                return Some(Some(pin::reference(dep, new)));
            }
            // Every child which inherits this provider must move with the
            // parent. This also rules out ambiguous or flattened child scopes.
            (!self.exposed(child)).then_some(None)
        };
        for (group, dep, raw) in graph::dep_edges(body) {
            if let Some(raw) = reference(dep, raw.as_str()?)? {
                next[group][dep] = raw.into();
            }
        }
        for (dep, binding) in hints.iter_mut().flatten() {
            if let graph::PeerBinding::Below(raw) = binding
                && let Some(new) = reference(dep, raw)?
            {
                *raw = new;
            }
        }
        // The proposed identity only substitutes this named provider. If a
        // different peer's concrete identity moves too, it needs its own proof.
        let bindings = peers.recorded_bindings(0, key)?;
        for (name, raw) in bindings
            .iter()
            .filter(|(name, _)| name.as_str() != self.name)
        {
            if resolved(self.doc, name, raw, &mut scratch)
                .is_some_and(|c| keys.contains_key(c) || copies.contains_key(c))
            {
                return None;
            }
        }
        Some(((next, hints), copies))
    }

    // Only the redirected roots and their projected records can introduce a
    // new sibling binding. Existing callers continue to use their old bodies.
    fn retain_sibling_scopes(
        &self,
        doc: &mut Value,
        roots: &mut Vec<projection::Root<'a>>,
        records: &BTreeMap<&str, &Record>,
        bindings: &BTreeSet<(&str, &str, &str)>,
    ) -> bool {
        let restore = |doc: &mut Value, blocked: Vec<projection::Root<'a>>| {
            for (id, group, dep, _) in blocked {
                doc["importers"][id][group][dep]["version"] =
                    self.doc["importers"][id][group][dep]["version"].clone();
            }
        };
        let unmet = projection::roots_with_new_peer_issues(
            self.doc,
            doc,
            roots,
            self.config,
            self.projects,
        );
        if !unmet.is_empty() {
            let blocked = take_rejected(roots, &unmet);
            restore(doc, blocked);
            if roots.is_empty() {
                return false;
            }
        }
        if bindings.is_empty() {
            return true;
        }
        loop {
            let mut parents = ParentUses::new();
            let mut pending = Vec::new();
            let mut seen = HashSet::new();
            let mut scratch = String::new();
            for &(id, group, dep, _) in roots.iter() {
                let pin = doc["importers"][id][group][dep]["version"]
                    .as_str()
                    .expect("projected version");
                let key = resolved(doc, dep, pin, &mut scratch).expect("projected root");
                parents
                    .entry(key)
                    .or_default()
                    .push(Use::Root(id, group, dep));
                pending.push(key);
            }
            while let Some(key) = pending.pop() {
                if !seen.insert(key) {
                    continue;
                }
                for (group, dep, pin) in graph::dep_edges(&doc["snapshots"][key]) {
                    if let Some(child) = pin
                        .as_str()
                        .and_then(|r| resolved(doc, dep, r, &mut scratch))
                        && records.contains_key(child)
                    {
                        parents
                            .entry(child)
                            .or_default()
                            .push(Use::Edge(key, group, dep));
                        pending.push(child);
                    }
                }
            }
            let index = Index {
                doc,
                base: self.base,
                parents,
                providers: BTreeMap::new(),
            };
            let mut rejected = BTreeSet::new();
            for &(receiver, name, pin) in bindings {
                if !seen.contains(receiver) {
                    continue;
                }
                // Every changed binding names an installed projection. The
                // index records a path from a projected importer to each seen receiver.
                rejected.extend(
                    witness::conflicting_suppliers(
                        &index,
                        receiver,
                        name,
                        pin,
                        self.config,
                        witness::Scope::SuppliedPeer,
                    )
                    .expect("projected provider below a reachable importer"),
                );
            }
            // Restoring a root can also restore a provider visible to another
            // root. Each pass removes at least one proposed importer edit.
            let blocked = take_rejected(roots, &rejected);
            if blocked.is_empty() {
                return true;
            }
            if roots.is_empty() {
                return false;
            }
            restore(doc, blocked);
        }
    }

    // A parent may copy an otherwise unrekeyable child when that child takes
    // a concrete peer from one of the parent's other dependencies.
    fn may_copy_sibling(&self, parent: &str, child: &str) -> bool {
        let body = &self.doc["snapshots"][child];
        let metadata = &self.doc["packages"][pin::package_key(child)];
        let mut scratch = String::new();
        graph::direct_peer_names(self.doc, metadata, body).any(|name| {
            let Some(provider) = graph::dependency(body, name)
                .and_then(|(_, raw)| resolved(self.doc, name, raw, &mut scratch))
            else {
                return false;
            };
            graph::dep_edges(&self.doc["snapshots"][parent]).any(|(_, alias, value)| {
                let raw = value.as_str().expect("checked snapshot reference");
                (alias == name
                    || pin::package_parts(pin::package_key(provider))
                        .is_some_and(|(actual, _)| actual == name))
                    && resolved(self.doc, alias, raw, &mut scratch) == Some(provider)
            })
        })
    }

    fn projected_keys(
        &self,
        reachable: HashSet<&'a str>,
        roots: &[projection::Root<'a>],
        peers: &mut peer::Merger<'_>,
    ) -> Option<HashMap<&'a str, String>> {
        let mut attempted = HashMap::new();
        let mut rejected = HashSet::new();
        for &key in &reachable {
            if graph::dependency(&self.doc["snapshots"][key], self.name).is_some() {
                let next = self.identity(peers, key);
                if next.as_deref().is_none_or(|n| !self.retained.contains(n)) {
                    rejected.insert(key);
                }
                attempted.insert(key, next);
            }
        }
        // A direct automatic consumer must end at a retained instance. If it
        // cannot, its callers cannot commit a primary projection through it.
        // The only exception is a sibling copy, which requires no primary key.
        let mut pending: Vec<_> = rejected.iter().copied().collect();
        while let Some(key) = pending.pop() {
            for use_ in self.parents.get(key).into_iter().flatten() {
                let (Use::Edge(parent, ..) | Use::Below(parent, _)) = *use_ else {
                    continue;
                };
                if !reachable.contains(parent) || rejected.contains(parent) {
                    continue;
                }
                if !attempted.get(key).is_some_and(Option::is_some)
                    && self.may_copy_sibling(parent, key)
                {
                    let primary = attempted
                        .entry(key)
                        .or_insert_with(|| self.identity(peers, key));
                    if primary.is_none() {
                        continue;
                    }
                }
                rejected.insert(parent);
                pending.push(parent);
            }
        }
        if roots.iter().all(|root| rejected.contains(root.3)) {
            return None;
        }
        Some(
            reachable
                .into_iter()
                .filter_map(|key| {
                    let new = attempted
                        .remove(key)
                        .unwrap_or_else(|| self.identity(peers, key))?;
                    Some((key, new))
                })
                .collect(),
        )
    }

    fn project(
        &self,
        lock: &'a Lockfile,
        target: &Lockfile,
        peers: &mut peer::Merger<'_>,
        verified: &mut HashSet<&'a str>,
        supplied: Option<&WorkspaceConfig>,
        hook: Option<&crate::resolve::published::HookWitness<'_>>,
    ) -> Result<Option<Lockfile>, LockfileError> {
        // A direct automatic consumer can only move to a concrete instance of
        // this same release already retained with the destination provider.
        let witnesses: HashSet<_> = self
            .parents
            .get(self.dest)
            .into_iter()
            .flatten()
            .filter_map(|use_| match *use_ {
                Use::Edge(parent, _, name)
                    if name == self.name && self.retained.contains(parent) =>
                {
                    Some(pin::package_key(parent))
                }
                _ => None,
            })
            .collect();
        let mut descendants = HashMap::new();
        let mut pending = vec![self.source];
        let mut roots = Vec::new();
        let mut scopes = HashMap::new();
        while let Some(child) = pending.pop() {
            for use_ in self.parents.get(child).into_iter().flatten() {
                match *use_ {
                    Use::Root(id, group, dep) => {
                        if child != self.source
                            && !*scopes.entry(id).or_insert_with(|| {
                                peer::importer_scope(
                                    &self.doc["importers"],
                                    id,
                                    self.config.resolution.workspace_root_peers,
                                )
                                .contains_key(self.name)
                            })
                            && self.base["importers"][id][group][dep]["version"]
                                != self.doc["importers"][id][group][dep]["version"]
                        {
                            roots.push((id, group, dep, child));
                        }
                    }
                    Use::Edge(key, _, _) | Use::Below(key, _) => {
                        let children = descendants.entry(key).or_insert_with(|| {
                            if !self.exposed(key)
                                || self.admissible_parent(key, &witnesses).is_none()
                            {
                                return None;
                            }
                            pending.push(key);
                            Some(Vec::new())
                        });
                        if let Some(children) = children {
                            children.push(child);
                        }
                    }
                }
            }
        }
        let mut requests = HashMap::new();
        roots.retain(|&(id, _, dep, key)| {
            let needed = requests
                .entry(id)
                .or_insert_with(|| self.importer_requests(id));
            !needed.contains(dep)
                && !pin::package_parts(pin::package_key(key))
                    .is_some_and(|(actual, _)| needed.contains(actual))
        });
        if roots.is_empty() {
            return Ok(None);
        }
        // An opaque identity is expensive to reconstruct. Only a path from
        // an eligible importer to this provider can contribute a projected
        // record. Follow just those paths before solving any identities.
        let mut pending: Vec<_> = roots.iter().map(|root| root.3).collect();
        let mut reachable = HashSet::new();
        while let Some(key) = pending.pop() {
            if let Some(Some(children)) = descendants.remove(key) {
                pending.extend(children);
                reachable.insert(key);
            }
        }
        let Some(mut keys) = self.projected_keys(reachable, &roots, peers) else {
            return Ok(None);
        };
        roots.retain(|&(_, _, _, key)| keys.contains_key(key));
        if roots.is_empty() {
            return Ok(None);
        }
        let mut records = HashMap::new();
        let mut invalid = Vec::new();
        for (&old, new) in &keys {
            let Some((record, copies)) = self.record(old, &keys, peers) else {
                invalid.push(old);
                continue;
            };
            let direct = graph::dependency(&self.doc["snapshots"][old], self.name).is_some();
            if direct
                && !self
                    .retained
                    .get(new.as_str())
                    .is_some_and(|&key| verified_subtree(lock, target, key, verified))
                || hook.is_some_and(|witness| {
                    !witness.has_peer_identity(new, &record.0, record.1.as_ref())
                        || copies.values().any(|(key, (body, hints))| {
                            !witness.has_peer_identity(key, body, hints.as_ref())
                        })
                })
                || !self.matches_locked(new, &record, target)
                || copies
                    .values()
                    .any(|(k, r)| !self.matches_locked(k, r, target))
            {
                invalid.push(old);
            } else {
                records.insert(old, (record, copies));
            }
        }
        // A cycle survives only when every member verifies against precisely the
        // proposed identities. Rejecting one record invalidates all its callers.
        while let Some(old) = invalid.pop() {
            if keys.remove(old).is_none() {
                continue;
            }
            for use_ in self.parents.get(old).into_iter().flatten() {
                if let Use::Edge(parent, ..) | Use::Below(parent, _) = *use_ {
                    invalid.push(parent);
                }
            }
        }
        roots.retain(|&(_, _, _, key)| keys.contains_key(key));
        if roots.is_empty() {
            return Ok(None);
        }
        // Install only copies actually referenced by redirected importer edges.
        // Other users (including explicit provider scopes) retain the original.
        let mut pending: Vec<_> = roots.iter().map(|r| r.3).collect();
        let mut seen = HashSet::new();
        let mut generated: BTreeMap<&str, &Record> = BTreeMap::new();
        let mut changed_bindings = BTreeSet::new();
        let mut scratch = String::new();
        while let Some(old) = pending.pop() {
            if !seen.insert(old) {
                continue;
            }
            let new = &keys[old];
            let (record, copies) = &records[old];
            for (&source, (copy, (body, _))) in copies {
                for (group, dep, raw) in graph::dep_edges(body) {
                    if self.doc["snapshots"][source][group][dep] != *raw {
                        changed_bindings.insert((
                            copy.as_str(),
                            dep.as_str(),
                            raw.as_str().expect("projected binding"),
                        ));
                    }
                }
            }
            for (key, record) in
                std::iter::once((new, record)).chain(copies.values().map(|(k, r)| (k, r)))
            {
                if let Some((body, hints)) = generated.insert(key, record)
                    && (!graph::same_snapshot(body, &record.0) || hints != &record.1)
                {
                    return Ok(None);
                }
            }
            let edges = graph::dep_edges(&self.doc["snapshots"][old])
                .filter_map(|(_, dep, raw)| Some((dep, raw.as_str()?)));
            let below = self
                .wire
                .and_then(|w| w.get(old))
                .into_iter()
                .flatten()
                .filter_map(|(dep, binding)| Some((dep, binding.below()?)));
            for (dep, raw) in edges.chain(below) {
                if let Some(child) = resolved(self.doc, dep, raw, &mut scratch)
                    && keys.contains_key(child)
                {
                    pending.push(child);
                }
            }
        }
        let mut out = lock.clone();
        let next = out.document_mut(PROJECT).unwrap();
        for &(id, group, dep, key) in &roots {
            next["importers"][id][group][dep]["version"] = pin::reference(dep, &keys[key]).into();
        }
        let mut selections = graph::PeerSelections::new();
        for (&new, &(body, hints)) in &generated {
            if next["snapshots"].get(new).is_none() {
                next["snapshots"][new] = body.clone();
                if let Some(hints) = hints {
                    selections.insert(new.into(), hints.clone());
                }
            }
        }
        if !self.retain_sibling_scopes(next, &mut roots, &generated, &changed_bindings) {
            return Ok(None);
        }
        graph::prune_scoped(next, PROJECT, self.doc, supplied)?;
        selections.retain(|key, _| next["snapshots"].get(key).is_some());
        out.restore_project_peer_selections(selections);
        Ok(Some(out))
    }
}
