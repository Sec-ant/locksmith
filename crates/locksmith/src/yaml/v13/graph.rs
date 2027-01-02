//! Resolve the short references on disk before exposing graph edges. The
//! same selection rules tell the writer when a reference needs a "with".
mod keys;
use super::{GROUPS, Object, PEERS, Result, entries, invalid, put, take_map, version};
use crate::{Value, model::graph::CompactReference, model::pin};
use petgraph::{
    algo::kosaraju_scc,
    graph::{DiGraph, NodeIndex},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default)]
pub(super) struct Instances {
    // Instances of a given package are contiguous, in the order in its array.
    // Project roots follow all packages, in path order.
    pub(super) nodes: Vec<(String, Value)>,
    pub(super) packages: HashMap<String, std::ops::Range<usize>>,
    pub(super) roots: usize,
    pub(super) repairing: bool,
    pub(super) variant_lists: HashSet<String>,
    pub(super) patch_policy: crate::model::patch::RangePolicy,
}

pub(super) type Targets = Vec<BTreeMap<String, usize>>;

pub(super) struct Selection {
    pub(super) children: Targets,
    pub(super) providers: Targets,
}

pub(super) fn children(data: &Value) -> impl Iterator<Item = (&String, &Value)> {
    GROUPS.into_iter().flat_map(|g| entries(data, g))
}

// Even a currently unambiguous reference must carry a well-formed
// selector: adding another instance can make the selector significant.
fn selector<'a>(dep: &'a Value, name: &str) -> Result<Option<&'a Object>> {
    let Some(with) = dep.get("with") else {
        return Ok(None);
    };
    let entries = with
        .as_object()
        .ok_or_else(|| invalid(format!("expected a with mapping for {name}")))?;
    for (alias, peer) in entries {
        super::reference(peer, name, alias)?;
        selector(peer, alias)?;
    }
    Ok(Some(entries))
}

fn target(
    name: &str,
    reference: &str,
    packages: &HashMap<String, std::ops::Range<usize>>,
) -> Option<std::ops::Range<usize>> {
    if reference.starts_with("link:") {
        return None;
    }
    packages
        .get(&format!("{name}@{reference}"))
        .or_else(|| packages.get(reference))
        .cloned()
}

impl Instances {
    pub(super) fn add_package(&mut self, wire_key: &str, package: &str, variants: Vec<Value>) {
        let start = self.nodes.len();
        self.nodes
            .extend(variants.into_iter().map(|v| (package.into(), v)));
        self.packages
            .insert(wire_key.into(), start..self.nodes.len());
    }

    pub(super) fn add_projects(&mut self, projects: Object) {
        self.roots = self.nodes.len();
        self.nodes.extend(projects);
        self.nodes[self.roots..].sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }

    // Prefer agreement with the most providers, then the fewest absent
    // providers. The original array order decides ties, as in pnpm.
    fn agreement(
        &self,
        owner: usize,
        candidate: usize,
    ) -> Option<(std::cmp::Reverse<usize>, usize)> {
        let (id, data) = &self.nodes[owner];
        let mut same = 0;
        let mut absent = 0;
        for (name, peer) in entries(&self.nodes[candidate].1, PEERS) {
            let in_scope = GROUPS
                .into_iter()
                .chain([PEERS])
                .find_map(|g| data[g].get(name));
            if let Some(dep) = in_scope {
                let (ours, theirs) = (version(dep)?, version(peer)?);
                if ours != theirs
                    && target(name, ours, &self.packages)
                        .is_none_or(|a| Some(a) != target(name, theirs, &self.packages))
                {
                    return None;
                }
                same += 1;
            } else if owner < self.roots
                && pin::package_parts(id).is_some_and(|(n, _)| n == name)
                && target(name, version(peer)?, &self.packages)
                    .is_some_and(|range| range.contains(&owner))
            {
                same += 1;
            } else {
                absent += 1;
            }
        }
        Some((std::cmp::Reverse(same), absent))
    }

    fn same_reference(&self, alias: &str, a: &str, b: &str) -> bool {
        let resolve = |v| target(alias, v, &self.packages);
        match (resolve(a), resolve(b)) {
            (Some(x), Some(y)) => x == y,
            (None, None) => {
                // The release can itself be missing from a repair input.
                pin::package_parts(a) == Some((alias, b))
                    || pin::package_parts(b) == Some((alias, a))
            }
            _ => false,
        }
    }

    fn matches_selector(&self, j: usize, wanted: &Object, resolved: Option<&Targets>) -> bool {
        wanted.iter().all(|(alias, peer)| {
            let Some(actual) = self.nodes[j].1[PEERS].get(alias) else {
                return false;
            };
            let a = version(peer).expect("validated selector");
            version(actual)
                .is_some_and(|b| a == b || (self.repairing && self.same_reference(alias, a, b)))
                && peer.get("with").is_none_or(|nested| {
                    let wanted = nested.as_object().expect("validated selector");
                    actual
                        .get("with")
                        .map_or_else(|| wanted.is_empty(), |v| v == nested)
                        || resolved.is_some_and(|providers| {
                            providers[j].get(alias).is_some_and(|&child| {
                                self.matches_selector(child, wanted, resolved)
                            })
                        })
                })
        })
    }

    // On disk, a provider may omit an implicit part of its own selector.
    // Check the resolved chain before detaching a fallback. Otherwise an
    // absent variant can collapse distinct consumers onto one snapshot.
    fn detach_fallbacks(&self, providers: &mut Targets) {
        let mut missing = Vec::new();
        for (i, selected) in providers.iter().enumerate() {
            for (name, &j) in selected {
                if let Some(wanted) = self.nodes[i].1[PEERS][name]
                    .get("with")
                    .and_then(Value::as_object)
                    && !self.matches_selector(j, wanted, Some(providers))
                {
                    missing.push((i, name.clone()));
                }
            }
        }
        for (i, name) in missing {
            providers[i].remove(&name);
        }
    }

    // An empty or partial selector can still match a worse candidate.
    // Only reconsider such matches on a collision. Ordinary partial
    // selectors on healthy consumers continue to use their chosen target.
    fn detach_collisions(&self, keys: &[String], providers: &mut Targets) -> bool {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for key in keys {
            if !seen.insert(key) {
                duplicates.insert(key);
            }
        }
        if duplicates.is_empty() {
            return false;
        }
        for (i, selected) in providers.iter_mut().enumerate() {
            if duplicates.contains(&keys[i]) {
                selected.retain(|name, j| {
                    self.nodes[i].1[PEERS][name]
                        .get("with")
                        .and_then(Value::as_object)
                        .is_none_or(|w| w.len() >= entries(&self.nodes[*j].1, PEERS).count())
                });
            }
        }
        true
    }

    fn inherited(
        &self,
        mut owner: usize,
        name: &str,
        candidates: std::ops::Range<usize>,
        parents: &[Option<usize>],
        children: &Targets,
    ) -> Option<(usize, usize)> {
        while let Some(ancestor) = parents[owner] {
            let linked = children[ancestor].get(name).copied().or_else(|| {
                (ancestor < self.roots && pin::package_parts(&self.nodes[ancestor].0)?.0 == name)
                    .then_some(ancestor)
            });
            if let Some(found) = linked.filter(|found| candidates.contains(found)) {
                return Some((ancestor, found));
            }
            owner = ancestor;
        }
        None
    }

    fn select(
        &self,
        owner: usize,
        name: &str,
        dep: &Value,
        above: Option<(&[Option<usize>], &Targets)>,
    ) -> Result<Option<usize>> {
        let reference = super::reference(dep, &self.nodes[owner].0, name)?;
        let with = selector(dep, name)?;
        let Some(candidates) = target(name, reference, &self.packages) else {
            return Ok(None);
        };
        if let Some(wanted) = with
            && let Some(found) = candidates
                .clone()
                .filter(|&j| self.matches_selector(j, wanted, None))
                .min_by_key(|&j| entries(&self.nodes[j].1, PEERS).count())
        {
            return Ok(Some(found));
        }
        if candidates.len() == 1 {
            return Ok(Some(candidates.start));
        }
        if let Some((parent, children)) = above
            && let Some((_, found)) =
                self.inherited(owner, name, candidates.clone(), parent, children)
        {
            return Ok(Some(found));
        }
        Ok(Some(
            candidates
                .clone()
                .filter_map(|j| Some((self.agreement(owner, j)?, j)))
                .min()
                .map_or(candidates.start, |(_, j)| j),
        ))
    }

    // The first path to a snapshot supplies the scope for a peer whose own
    // provider has several instances. Visit projects in pnpm's path order.
    fn parents(&self, children: &Targets) -> Vec<Option<usize>> {
        let mut parents = vec![None; self.nodes.len()];
        let mut visited = vec![false; self.nodes.len()];
        let mut orphans: Vec<_> = (0..self.roots).collect();
        orphans.sort_by_key(|&i| &self.nodes[i].0);
        let mut stack = Vec::new();
        let mut scoped = Vec::new();
        for start in (self.roots..self.nodes.len()).chain(orphans) {
            stack.push(start);
            while let Some(i) = stack.pop() {
                if std::mem::replace(&mut visited[i], true) {
                    continue;
                }
                // pnpm orders children by (optional scope, bare name). The map
                // already orders unscoped names, but '/' can reorder prefix scopes.
                for (name, &child) in &children[i] {
                    if visited[child] {
                        continue;
                    }
                    parents[child].get_or_insert(i);
                    if let Some((scope, bare)) =
                        name.strip_prefix('@').and_then(|s| s.split_once('/'))
                    {
                        scoped.push((scope, bare, child));
                    } else {
                        stack.push(child);
                    }
                }
                scoped.sort_unstable();
                stack.extend(scoped.drain(..).map(|(_, _, child)| child));
            }
        }
        parents
    }

    pub(super) fn resolve(&self) -> Result<(Selection, Vec<Option<usize>>)> {
        let mut chosen = vec![BTreeMap::new(); self.nodes.len()];
        for (i, (id, data)) in self.nodes.iter().enumerate() {
            // pnpm resolves children by alias. A manifest can repeat a name,
            // but a lockfile must record only the effective group for that name.
            for (index, group) in GROUPS.into_iter().enumerate() {
                for (name, dep) in entries(data, group) {
                    if let Some(previous) = GROUPS[..index]
                        .iter()
                        .find(|&&g| data[g].get(name).is_some())
                    {
                        return Err(invalid(format!(
                            "duplicate dependency {id}/{name} in {previous} and {group}"
                        )));
                    }
                    if let Some(child) = self.select(i, name, dep, None)? {
                        chosen[i].insert(name.clone(), child);
                    }
                }
            }
        }
        let parents = self.parents(&chosen);
        let mut providers = vec![BTreeMap::new(); self.roots];
        for (i, (_, data)) in self.nodes[..self.roots].iter().enumerate() {
            for (name, peer) in entries(data, PEERS) {
                if let Some(provider) = self.select(i, name, peer, Some((&parents, &chosen)))? {
                    providers[i].insert(name.clone(), provider);
                }
            }
        }
        Ok((
            Selection {
                children: chosen,
                providers,
            },
            parents,
        ))
    }

    // Propagate unsatisfied peer names through dependency cycles as a unit.
    pub(super) fn unbound<'p>(
        &self,
        children: &Targets,
        packages: &'p Value,
    ) -> Result<Vec<Vec<&'p str>>> {
        let graph = directed(&children[..self.roots]);
        let mut all = vec![Vec::new(); self.roots];
        let mut remaining = super::EXPANSION_LIMIT;
        let mut union_budget = super::EXPANSION_LIMIT;
        // All members of a completed component export the same set. Until
        // then its internal edges contribute nothing to the union.
        let mut exports = vec![(0, 0); self.roots];
        for component in kosaraju_scc(&graph) {
            let mut names = BTreeSet::new();
            let mut visited = HashSet::new();
            for node in &component {
                let i = node.index();
                let (key, data) = &self.nodes[i];
                for (name, _) in entries(&packages[key], PEERS) {
                    if !["dependencies", "optionalDependencies", PEERS]
                        .iter()
                        .any(|g| data[g].get(name).is_some())
                    {
                        names.insert(name.as_str());
                    }
                }
                for &j in children[i].values() {
                    let (child, cost) = exports[j];
                    if cost != 0 && visited.insert(child) {
                        // Overlapping sets can be expensive even when the
                        // deduplicated output is small. Charge before visiting.
                        union_budget = union_budget
                            .checked_sub(cost)
                            .ok_or_else(|| invalid("transitive peer unions exceed 64 MiB"))?;
                        names.extend(all[child].iter().copied());
                    }
                }
            }
            // An optional peer at every level of a chain produces quadratic
            // output. Charge the materialized strings before copying any set.
            let bytes = names
                .iter()
                .map(|name| size_of::<Value>() + name.len())
                .sum::<usize>();
            remaining = remaining
                .checked_sub(bytes.saturating_mul(component.len()))
                .ok_or_else(|| invalid("transitive peer expansion exceeds 64 MiB"))?;
            let representative = component[0].index();
            for node in component {
                exports[node.index()] = (representative, bytes);
                all[node.index()].extend(names.iter().copied());
            }
        }
        for (i, names) in all.iter_mut().enumerate() {
            let package = &packages[&self.nodes[i].0];
            names.retain(|name| package[PEERS].get(*name).is_none());
        }
        Ok(all)
    }

    pub(super) fn restore(
        self,
        root: &mut Object,
        unresolved: Option<(&mut Vec<CompactReference>, &mut BTreeSet<String>)>,
    ) -> Result<super::Table> {
        let (mut selection, parents) = self.resolve()?;
        if self.repairing {
            self.detach_fallbacks(&mut selection.providers);
        }
        let doc = Value::Object(std::mem::take(root));
        let mut keys = self.keys(&doc, &selection.providers)?;
        if self.repairing && self.detach_collisions(&keys, &mut selection.providers) {
            keys = self.keys(&doc, &selection.providers)?;
        }
        if let Some((gaps, inferred)) = unresolved {
            let mut pinned = HashSet::new();
            for (i, (id, data)) in self.nodes.iter().enumerate() {
                for group in GROUPS.into_iter().chain((i < self.roots).then_some(PEERS)) {
                    let targets = if group == PEERS {
                        &selection.providers
                    } else {
                        &selection.children
                    };
                    for (name, dep) in entries(data, group) {
                        let mut rank = None;
                        let mut inherited_from = None;
                        let mut sole_variant = false;
                        if let Some(&j) = targets[i].get(name) {
                            if let Some(wanted) = dep.get("with").and_then(Value::as_object) {
                                // A consumer can specify the provider's nested
                                // binding even when that provider omits its own
                                // selector. A parent must not displace it on a tie.
                                if self.matches_selector(j, wanted, Some(&selection.providers)) {
                                    for (alias, peer) in wanted {
                                        if peer.get("with").is_some() {
                                            pinned.insert((keys[j].as_str(), alias.as_str()));
                                        }
                                    }
                                }
                                if self.matches_selector(j, wanted, None)
                                    && entries(&self.nodes[j].1, PEERS).count() == wanted.len()
                                {
                                    continue;
                                }
                            } else {
                                // A deleted variant with fewer or more optional
                                // peers may leave a compatible but worse match.
                                rank = self.agreement(i, j);
                                if rank.is_some() && !self.variant_lists.contains(&self.nodes[j].0)
                                {
                                    continue;
                                }
                                if group == PEERS && rank.is_some() {
                                    let range = target(
                                        name,
                                        version(dep).expect("resolved edge"),
                                        &self.packages,
                                    )
                                    .expect("selected package");
                                    sole_variant = range.len() == 1;
                                    inherited_from = self
                                        .inherited(i, name, range, &parents, &selection.children)
                                        .map(|(a, _)| {
                                            if a < self.roots {
                                                ("snapshots", keys[a].clone())
                                            } else {
                                                ("importers", self.nodes[a].0.clone())
                                            }
                                        });
                                }
                            }
                        } else if version(dep).is_some_and(|v| v.starts_with("link:")) {
                            continue;
                        }
                        gaps.push(CompactReference {
                            rank,
                            inherited_from,
                            sole_variant,
                            section: if i < self.roots {
                                "snapshots"
                            } else {
                                "importers"
                            },
                            id: keys.get(i).unwrap_or(id).clone(),
                            group,
                            name: name.clone(),
                            selector: dep.get("with").cloned(),
                        });
                    }
                }
            }
            gaps.retain(|gap| {
                gap.group != PEERS
                    || gap.selector.is_some()
                    || gap.rank.is_none()
                    || !pinned.contains(&(gap.id.as_str(), gap.name.as_str()))
            });
            if !gaps.is_empty() {
                for (i, key) in keys.iter().enumerate() {
                    let data = &self.nodes[i].1;
                    if data.get("unboundPeerDependencies").is_none()
                        && children(data).next().is_some()
                    {
                        inferred.insert(key.clone());
                    }
                }
            }
        }
        *root = super::object(doc, "document")?;
        self.materialize(root, selection, keys, super::duplicate_snapshot)
    }

    pub(super) fn materialize(
        self,
        root: &mut Object,
        selection: Selection,
        keys: Vec<String>,
        duplicate: fn(&str) -> crate::LockfileError,
    ) -> Result<super::Table> {
        let mut bindings = BTreeMap::new();
        let packages = root.get("packages").unwrap_or(&Value::Null);
        let unbound = if self.nodes[..self.roots]
            .iter()
            .all(|(_, data)| data.get("unboundPeerDependencies").is_some())
        {
            Vec::new()
        } else {
            self.unbound(&selection.children, packages)?
        };
        let mut snapshots = Object::new();
        let mut projects = Object::new();
        for (i, (id, mut record)) in self.nodes.into_iter().enumerate() {
            let instance = i < self.roots;
            let data = record.as_object_mut().expect("expanded record");
            for group in GROUPS {
                let Some(values) = data.get_mut(group) else {
                    continue;
                };
                for (name, dep) in values.as_object_mut().expect("expanded dependency group") {
                    let pin = qualified(name, dep, &selection.children[i], &keys);
                    if instance {
                        *dep = pin.into();
                    } else {
                        dep.as_object_mut()
                            .expect("expanded project pin")
                            .remove("with");
                        dep["version"] = pin.into();
                    }
                }
            }
            if !instance {
                projects.insert(id, record);
                continue;
            }
            let mut below = match data.remove("unboundPeerDependencies") {
                Some(list) => serde_json::from_value::<BTreeSet<String>>(list)
                    .map_err(|_| invalid(format!("invalid unbound peers for {id}")))?,
                None => unbound[i].iter().map(|name| (*name).to_owned()).collect(),
            };
            let mut hints = super::Peers::new();
            for (name, peer) in take_map(data, PEERS)? {
                let target = qualified(&name, &peer, &selection.providers[i], &keys);
                if peer["below"] == true {
                    hints.insert(name.clone(), super::Binding::Below(target));
                    below.insert(name);
                } else {
                    hints.insert(name.clone(), super::Binding::Direct);
                    let group = if packages[&id]["peerDependenciesMeta"][&name]["optional"] == true
                    {
                        "optionalDependencies"
                    } else {
                        "dependencies"
                    };
                    record[group][&name] = target.into();
                }
            }
            if !hints.is_empty() {
                bindings.insert(keys[i].clone(), hints);
            }
            if !below.is_empty() {
                record["transitivePeerDependencies"] = Value::from(Vec::from_iter(below));
            }
            if snapshots.insert(keys[i].clone(), record).is_some() {
                return Err(duplicate(&keys[i]));
            }
        }
        put(root, "snapshots", snapshots);
        root.insert("importers".into(), projects.into());
        Ok(bindings)
    }
}

fn qualified(
    name: &str,
    dep: &Value,
    targets: &BTreeMap<String, usize>,
    keys: &[String],
) -> String {
    let raw = version(dep).expect("resolved reference");
    let Some(&j) = targets.get(name) else {
        return raw.into();
    };
    let key = &keys[j];
    // Preserve the original choice of a full (alias) or name-relative pin.
    // Use the resolved key so literal path parentheses are never duplicated.
    key.strip_prefix(name)
        .and_then(|v| v.strip_prefix('@'))
        .filter(|v| v.starts_with(raw))
        .unwrap_or(key)
        .into()
}

/// Provider-first order and the component of each instance. References
/// inside a cycle carry versions only, both in suffixes and selectors.
pub(super) fn components(edges: &Targets) -> (Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(edges.len());
    let mut component = vec![0; edges.len()];
    for (id, members) in kosaraju_scc(&directed(edges)).into_iter().enumerate() {
        for member in members {
            component[member.index()] = id;
            order.push(member.index());
        }
    }
    (order, component)
}

fn directed(edges: &[BTreeMap<String, usize>]) -> DiGraph<(), ()> {
    let mut graph = DiGraph::new();
    for _ in edges {
        graph.add_node(());
    }
    for (i, out) in edges.iter().enumerate() {
        for &j in out.values() {
            graph.add_edge(NodeIndex::new(i), NodeIndex::new(j), ());
        }
    }
    graph
}
