//! Assemble peer-bound instances from an ordinary dependency graph and its locked witness.
mod identities;
mod inherited_scope;

pub(super) use inherited_scope::binding_names;
use inherited_scope::{local_names, observable_names, peer_observability};

use identities::{Changes, Evidence};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    rc::Rc,
};

use crate::{
    Value,
    model::{graph, pin},
    peer,
};

type Bindings = BTreeMap<String, String>;

/// The witness supplies evidence for changes in this root's enclosing scope.
/// Other bindings and the ordinary dependency graph belong to the selected input.
pub(super) struct Projection<'a> {
    pub(super) docs: [&'a Value; 2],
    pub(super) importer: &'a str,
    pub(super) side: usize,
    pub(super) config: &'a crate::WorkspaceConfig,
    pub(super) previous: &'a [Bindings; 2],
    pub(super) final_scope: &'a Bindings,
    pub(super) original: &'a Bindings,
    pub(super) observed: &'a Bindings,
    pub(super) desired: &'a Bindings,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Input {
    key: String,
    witness: Option<String>,
    inherited: Rc<BTreeSet<String>>,
    siblings: Option<SiblingScopeId>,
}

/// Local provider evidence survives ordinary descent, even when the local and
/// importer references happen to have the same spelling. Reassigned sibling
/// edges are specific to the immediate enclosing parent.
#[derive(Clone, Default, Eq, Hash, PartialEq)]
struct SiblingScope {
    coincident: [BTreeSet<String>; 2],
    reassigned: Option<SiblingBindingsId>,
}

/// An interned scope identity, distinct from a projected snapshot's ID.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct SiblingScopeId(usize);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct SiblingBindingsId(usize);

#[derive(Default)]
struct SiblingScopes {
    scopes: Vec<Rc<SiblingScope>>,
    ids: HashMap<Rc<SiblingScope>, SiblingScopeId>,
    bindings: Vec<Rc<SiblingBindings>>,
    binding_ids: HashMap<Rc<SiblingBindings>, SiblingBindingsId>,
}

impl SiblingScopes {
    fn intern(&mut self, scope: SiblingScope) -> Option<SiblingScopeId> {
        if scope.coincident.iter().all(BTreeSet::is_empty) && scope.reassigned.is_none() {
            return None;
        }
        let scope = Rc::new(scope);
        let next = SiblingScopeId(self.scopes.len());
        Some(*self.ids.entry(scope.clone()).or_insert_with(|| {
            self.scopes.push(scope);
            next
        }))
    }

    fn get(&self, id: Option<SiblingScopeId>) -> Option<&SiblingScope> {
        id.map(|id| self.scopes[id.0].as_ref())
    }

    // Only sibling_bindings constructs these maps, returning None when empty.
    fn intern_bindings(&mut self, bindings: SiblingBindings) -> SiblingBindingsId {
        let bindings = Rc::new(bindings);
        let next = SiblingBindingsId(self.bindings.len());
        *self.binding_ids.entry(bindings.clone()).or_insert_with(|| {
            self.bindings.push(bindings);
            next
        })
    }

    fn restrict(
        &mut self,
        id: Option<SiblingScopeId>,
        source: &BTreeSet<String>,
        witness: &BTreeSet<String>,
        reassigned: &BTreeSet<String>,
    ) -> Option<SiblingScopeId> {
        let scope = self.get(id)?;
        let mut next = scope.clone();
        for names in &mut next.coincident {
            names.retain(|name| {
                source.contains(name) || witness.contains(name) || reassigned.contains(name)
            });
        }
        if next == *scope {
            id
        } else {
            self.intern(next)
        }
    }

    fn reassigned(&self, id: Option<SiblingScopeId>) -> Option<Rc<SiblingBindings>> {
        let id = self.get(id)?.reassigned?;
        Some(self.bindings[id.0].clone())
    }
}

type ObservableIndex = HashMap<String, Rc<BTreeSet<String>>>;

/// A projection's paired reachability indexes. The active reassignment map may
/// redirect peer edges outside a child's own raw closures; compute its union
/// once per interned map, independent of the number of siblings or visits.
struct ProvenanceObservability<'a> {
    docs: [&'a Value; 2],
    names: Rc<BTreeSet<String>>,
    empty: Rc<BTreeSet<String>>,
    indexes: [Option<ObservableIndex>; 2],
    reassigned: HashMap<SiblingBindingsId, Rc<BTreeSet<String>>>,
}

impl<'a> ProvenanceObservability<'a> {
    fn new(docs: [&'a Value; 2], roots: [&str; 2], previous: &[Bindings; 2]) -> Self {
        let names = Rc::new(
            previous
                .iter()
                .flat_map(|scope| scope.keys().cloned())
                .collect(),
        );
        let indexes = std::array::from_fn(|i| peer_observability(docs[i], roots[i], &names));
        Self {
            docs,
            names,
            empty: Rc::new(BTreeSet::new()),
            indexes,
            reassigned: HashMap::new(),
        }
    }

    fn for_key(&mut self, side: usize, key: Option<&str>) -> Rc<BTreeSet<String>> {
        let Some(key) = key else {
            return self.empty.clone();
        };
        if let Some(index) = &mut self.indexes[side] {
            if let Some(names) = index.get(key) {
                return names.clone();
            }
            // Fallback witnesses can enter a closure outside the paired root.
            // Failure to inspect any branch only disables pruning for this side.
            if let Some(additional) = peer_observability(self.docs[side], key, &self.names) {
                index.extend(additional);
                return index[key].clone();
            }
            self.indexes[side] = None;
        }
        self.names.clone()
    }

    fn for_reassigned(
        &mut self,
        id: Option<SiblingBindingsId>,
        scopes: &SiblingScopes,
    ) -> Rc<BTreeSet<String>> {
        let Some(id) = id else {
            return self.empty.clone();
        };
        if let Some(names) = self.reassigned.get(&id) {
            return names.clone();
        }
        let mut names = BTreeSet::new();
        for ((source, witness), bindings) in scopes.bindings[id.0].iter() {
            // A direct or indirect peer edge may preserve the enclosing map.
            // Include both consumers and every actual redirected source target.
            names.extend(self.for_key(0, Some(source)).iter().cloned());
            names.extend(self.for_key(1, Some(witness)).iter().cloned());
            for (name, reference) in bindings {
                if !reference.starts_with("link:") {
                    let target = graph::snapshot_key(
                        name,
                        reference,
                        graph::section(self.docs[0], "snapshots"),
                    );
                    names.extend(self.for_key(0, Some(&target)).iter().cloned());
                }
            }
        }
        let names = Rc::new(names);
        self.reassigned.insert(id, names.clone());
        names
    }
}

impl Projection<'_> {
    fn same_binding(
        &self,
        name: &str,
        a: Option<&String>,
        b: Option<&String>,
        sides: [usize; 2],
    ) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => super::snapshot_equivalence::same_reference(
                name,
                (a, sides[0]),
                (b, sides[1]),
                self.docs.map(|doc| graph::section(doc, "snapshots")),
                false,
            ),
            _ => a.is_none() && b.is_none(),
        }
    }

    fn changes(
        &self,
        peers: &mut peer::Merger<'_>,
        key: &str,
        witness: Option<&str>,
        inherited: &Rc<BTreeSet<String>>,
        scope: Option<&SiblingScope>,
    ) -> Option<Changes> {
        let side = self.side;
        let other_side = 1 - side;
        let [doc, other] = [self.docs[side], self.docs[other_side]];
        let mut changes = Changes::new();
        let package = &doc["packages"][pin::package_key(key)];
        if let Some(witness) = witness {
            let original = &doc["snapshots"][key];
            let candidate = &other["snapshots"][witness];
            for (name, _) in graph::section(package, "peerDependencies")
                .into_iter()
                .flatten()
            {
                let (Some((_, old)), Some((_, new)), Some(selected)) = (
                    graph::dependency(original, name),
                    graph::dependency(candidate, name),
                    self.final_scope.get(name),
                ) else {
                    continue;
                };
                if old == new {
                    continue;
                }
                let before = self.previous[side].get(name).map(String::as_str);
                let installed = self.previous[other_side].get(name).map(String::as_str);
                if before == Some(new) || installed != Some(new) {
                    continue;
                }
                // Pin equality alone cannot identify the provider: a local
                // sibling can share the importer's instance until either scope
                // changes. A distinct importer reference in either input
                // witnesses that role. If both inputs coincide locally, keep
                // the local edge instead of creating an importer binding.
                let old_local = scope.is_some_and(|scope| scope.coincident[0].contains(name));
                let new_local = scope.is_some_and(|scope| scope.coincident[1].contains(name));
                if before == Some(old) && (!old_local || !new_local)
                    || !new_local
                        && selected == new
                        && graph::matching_child_instances([doc, other], name, old, new)
                            .is_some_and(|(key, _)| {
                                let locator = pin::package_key(&key);
                                graph::same_package(
                                    &doc["packages"][locator],
                                    &other["packages"][locator],
                                )
                            })
                {
                    changes.insert(name.clone(), Evidence::Importer(selected.clone()));
                }
            }
        }
        let mut names = BTreeSet::new();
        if !inherited.is_empty() {
            names = binding_names(doc, key);
            if let Some(witness) = witness {
                names.extend(binding_names(other, witness));
            }
            names.retain(|name| inherited.contains(name));
        }
        if names.is_empty() && changes.is_empty() {
            return Some(changes);
        }
        let witness = witness?;
        let old = peers.original_context(side, key, &self.previous[side])?;
        let seen = peers.original_context(other_side, witness, &self.previous[other_side])?;
        for name in names {
            if !self.same_binding(
                &name,
                old.get(&name),
                self.original.get(&name),
                [side, side],
            ) || self.same_binding(
                &name,
                old.get(&name),
                self.desired.get(&name),
                [side, 1 - side],
            ) {
                continue;
            }
            let external = doc["packages"][pin::package_key(key)]["peerDependencies"]
                .get(&name)
                .is_none();
            let evidence = if external {
                // The selected children own the transitive interface, even if a
                // deeper local provider hid it from every ancestor in the witness.
                Evidence::Descendants
            } else if self.same_binding(
                &name,
                seen.get(&name),
                self.observed.get(&name),
                [1 - side; 2],
            ) {
                Evidence::Witness
            } else {
                return None;
            };
            changes.insert(name, evidence);
        }
        if !changes.is_empty()
            && !graph::same_package(
                &doc["packages"][pin::package_key(key)],
                &other["packages"][pin::package_key(witness)],
            )
        {
            return None;
        }
        Some(changes)
    }

    pub(super) fn project(
        &self,
        peers: &mut peer::Merger<'_>,
        key: &str,
        witness: &str,
        supplied: &mut Vec<String>,
    ) -> Option<(String, BTreeMap<String, Value>)> {
        let nodes = self.collect(peers, key, witness, supplied)?;
        identities::Context {
            docs: self.docs,
            side: self.side,
            previous: self.previous,
            desired: self.desired,
            config: self.config,
        }
        .assemble(peers, nodes)
    }

    fn collect(
        &self,
        peers: &mut peer::Merger<'_>,
        key: &str,
        witness: &str,
        supplied: &mut Vec<String>,
    ) -> Option<Vec<identities::Snapshot>> {
        let [doc, other] = [self.docs[self.side], self.docs[1 - self.side]];
        let changed: BTreeSet<_> = self
            .original
            .keys()
            .chain(self.desired.keys())
            .filter(|n| self.original.get(*n) != self.desired.get(*n))
            .cloned()
            .collect();
        let changed = Rc::new(changed);
        let mut relevant: Option<HashMap<String, Rc<BTreeSet<String>>>> = None;
        let root = Input {
            key: key.into(),
            witness: Some(witness.into()),
            inherited: changed.clone(),
            siblings: None,
        };
        let mut pending = VecDeque::from([root.clone()]);
        let mut ids = HashMap::from([(root, 0)]);
        let mut nodes = Vec::new();
        let mut counterparts = None;
        let mut scopes = SiblingScopes::default();
        let mut observable = None;
        while let Some(mut input) = pending.pop_front() {
            if let Some(names) = &relevant {
                input.inherited = intersect_scope(&input.inherited, &names[&input.key]);
            }
            let changes = self.changes(
                peers,
                &input.key,
                input.witness.as_deref(),
                &input.inherited,
                scopes.get(input.siblings),
            )?;
            let mut edges = Vec::new();
            let package = &doc["packages"][pin::package_key(&input.key)];
            let original = doc["snapshots"].get(&input.key)?;
            let candidate = input
                .witness
                .as_deref()
                .and_then(|key| other["snapshots"].get(key));
            let mut body = original.clone();
            let inherited = child_scope(&input.inherited, original, package);
            if relevant.is_none() && !Rc::ptr_eq(&inherited, &input.inherited) {
                // Until the first shadow, every queued state has the same scope.
                // Index those visits by observable names before the paths diverge.
                let names = observable_names(doc, key, &changed)?;
                ids = ids
                    .into_iter()
                    .map(|(mut input, id)| {
                        input.inherited = names[&input.key].clone();
                        (input, id)
                    })
                    .collect();
                relevant = Some(names);
            }
            let mut sibling_scope = SiblingScope {
                coincident: scopes
                    .get(input.siblings)
                    .map_or_else(Default::default, |scope| scope.coincident.clone()),
                reassigned: input
                    .witness
                    .as_deref()
                    .and_then(|w| self.sibling_bindings(&input.key, w))
                    .map(|bindings| scopes.intern_bindings(bindings)),
            };
            for (index, parent) in [Some(input.key.as_str()), input.witness.as_deref()]
                .into_iter()
                .enumerate()
            {
                if let Some(parent) = parent {
                    let side = if index == 0 { self.side } else { 1 - self.side };
                    self.record_local_providers(side, parent, &mut sibling_scope.coincident[index]);
                }
            }
            let sibling_scope = scopes.intern(sibling_scope);
            let enclosing_bindings = scopes.reassigned(input.siblings);
            let local_pins = enclosing_bindings
                .as_ref()
                .and_then(|bindings| bindings.get(&(input.key.clone(), input.witness.clone()?)));
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(original, group).into_iter().flatten() {
                    if package["peerDependencies"].get(name).is_some() && changes.contains_key(name)
                    {
                        continue;
                    }
                    let child_scope = if package["peerDependencies"].get(name).is_some() {
                        input.siblings
                    } else {
                        sibling_scope
                    };
                    let source_reference = value.as_str()?;
                    let sibling = local_pins.and_then(|pins| pins.get(name));
                    let reference = sibling.map_or(source_reference, String::as_str);
                    if reference.starts_with("link:") {
                        continue;
                    }
                    let old =
                        graph::snapshot_key(name, reference, graph::section(doc, "snapshots"));
                    let inherited = relevant.as_ref().map_or_else(
                        || inherited.clone(),
                        |names| intersect_scope(&inherited, &names[&old]),
                    );
                    let mut new =
                        candidate
                            .and_then(|r| r[group][name].as_str())
                            .and_then(|next| {
                                graph::matching_child_instances([doc, other], name, reference, next)
                                    .map(|(_, k)| k)
                            });
                    if self
                        .changes(
                            peers,
                            &old,
                            new.as_deref(),
                            &inherited,
                            scopes.get(child_scope),
                        )
                        .is_none()
                    {
                        // Check other paired paths first, including cycle entries.
                        let matches = counterparts.get_or_insert_with(|| {
                            corresponding_instances(doc, key, other, witness)
                        });
                        let mut alternatives =
                            matches.get(&old).into_iter().flatten().filter(|k| {
                                self.changes(
                                    peers,
                                    &old,
                                    Some(k),
                                    &inherited,
                                    scopes.get(child_scope),
                                )
                                .is_some()
                            });
                        new = match (alternatives.next(), alternatives.next()) {
                            (Some(k), None) => Some(k.clone()),
                            (None, None) => self.importer_child(peers, &old, name, &inherited),
                            _ => return None,
                        };
                    }
                    // Only the names observable below this paired state may
                    // distinguish visits. Otherwise independent ordinary
                    // diamonds accumulate a power set of irrelevant marks.
                    let child_scope = if let Some(scope) = scopes.get(child_scope)
                        && scope.coincident.iter().any(|names| !names.is_empty())
                    {
                        let observable = observable.get_or_insert_with(|| {
                            ProvenanceObservability::new(
                                [doc, other],
                                [key, witness],
                                self.previous,
                            )
                        });
                        let source = observable.for_key(0, Some(&old));
                        let candidate = observable.for_key(1, new.as_deref());
                        let reassigned = observable.for_reassigned(scope.reassigned, &scopes);
                        scopes.restrict(child_scope, &source, &candidate, &reassigned)
                    } else {
                        child_scope
                    };
                    let child = Input {
                        key: old,
                        witness: new,
                        inherited,
                        siblings: child_scope,
                    };
                    let next_id = ids.len();
                    let target = *ids.entry(child.clone()).or_insert_with(|| {
                        pending.push_back(child);
                        next_id
                    });
                    edges.push(identities::Edge {
                        reassigned: sibling.is_some(),
                        group,
                        name: name.clone(),
                        target,
                    });
                }
            }
            if let Some(record) = candidate
                && !changes.is_empty()
            {
                self.apply_peers(&changes, package, record, &mut body, supplied)?;
            }
            nodes.push(identities::Snapshot {
                key: input.key,
                witness: input.witness,
                changes,
                edges,
                body,
            });
        }
        Some(nodes)
    }

    /// Track local ordinary providers that alias the importer's concrete pin.
    /// Other local pins distinguish themselves by their references; they also
    /// shadow any earlier matching provider in this scope.
    fn record_local_providers(&self, side: usize, parent: &str, local: &mut BTreeSet<String>) {
        let doc = self.docs[side];
        let package = &doc["packages"][pin::package_key(parent)];
        let body = &doc["snapshots"][parent];
        let providers: Bindings = graph::dep_edges(body)
            .filter(|(_, name, _)| package["peerDependencies"].get(*name).is_none())
            .filter_map(|(_, name, value)| {
                let reference = value.as_str()?;
                let (canonical, _) = peer::canonical_binding(name, reference);
                (self.previous[side].contains_key(name)
                    || self.previous[side].contains_key(canonical))
                .then(|| (name.clone(), reference.to_owned()))
            })
            .collect();
        let providers = peer::canonical_providers(&providers);
        for (name, reference) in providers.iter() {
            if self.previous[side].get(name) == Some(reference) {
                local.insert(name.clone());
            } else {
                local.remove(name);
            }
        }
    }

    /// Bind peers to the ordinary siblings in this parent before projecting
    /// them. Two ordinary parents can legitimately retain different pins.
    fn sibling_bindings(&self, parent: &str, witness: &str) -> Option<SiblingBindings> {
        let side = self.side;
        let other = 1 - side;
        let docs = [self.docs[side], self.docs[other]];
        let locator = pin::package_key(parent);
        let package = &docs[0]["packages"][locator];
        if !graph::same_package(package, &docs[1]["packages"][locator]) {
            return None;
        }
        let records = [
            &docs[0]["snapshots"][parent],
            &docs[1]["snapshots"][witness],
        ];
        // These are the parent's ordinary dependencies with corresponding
        // installed instances of the same release, patch and artifact.
        let children: BTreeMap<_, _> = graph::dep_edges(records[0])
            .filter(|(_, name, _)| package["peerDependencies"].get(*name).is_none())
            .filter_map(|(_, name, value)| {
                let source = value.as_str()?;
                let (_, installed) = graph::dependency(records[1], name)?;
                let keys = graph::matching_child_instances(docs, name, source, installed)?;
                let release = pin::package_key(&keys.0);
                graph::same_package(&docs[0]["packages"][release], &docs[1]["packages"][release])
                    .then_some((name.as_str(), (source, installed, keys)))
            })
            .collect();
        let mut bindings = SiblingBindings::new();
        for (_, _, (left, right)) in children.values() {
            let consumer = &docs[0]["packages"][pin::package_key(left)];
            let local: Bindings = graph::section(consumer, "peerDependencies")
                .into_iter()
                .flatten()
                .filter_map(|(name, _)| {
                    let &(source, installed, _) = children.get(name.as_str())?;
                    let (_, before) = graph::dependency(&docs[0]["snapshots"][left], name)?;
                    let (_, after) = graph::dependency(&docs[1]["snapshots"][right], name)?;
                    // The old peer used the importer. The installed peer instead
                    // names this sibling. Project the source sibling as its provider.
                    (before != source
                        && self.previous[side].get(name).map(String::as_str) == Some(before)
                        && after == installed
                        && self.previous[other].get(name).map(String::as_str) != Some(after))
                    .then(|| (name.clone(), source.to_owned()))
                })
                .collect();
            if !local.is_empty() {
                bindings.insert((left.clone(), right.clone()), local);
            }
        }
        (!bindings.is_empty()).then_some(bindings)
    }

    fn importer_child(
        &self,
        peers: &mut peer::Merger<'_>,
        source: &str,
        name: &str,
        inherited: &BTreeSet<String>,
    ) -> Option<String> {
        let side = self.side;
        let other = 1 - side;
        let Ok(Some((witness, bindings))) = crate::resolve::importer_witness(
            (self.docs[side], source),
            [Some((other, self.docs[other]))],
            self.importer,
            name,
            crate::resolve::WitnessUse::ProjectBindings,
            |i, key| peers.original_context(i, key, &self.previous[i]),
        ) else {
            return None;
        };
        let old = peers.original_context(side, source, &self.previous[side])?;
        let mut names = binding_names(self.docs[side], source);
        names.extend(binding_names(self.docs[other], &witness));
        names
            .into_iter()
            .all(|name| {
                let local = old.get(&name);
                let (expected, origin) = if inherited.contains(&name)
                    && self.same_binding(&name, local, self.original.get(&name), [side; 2])
                {
                    (self.observed.get(&name), other)
                } else {
                    (local, side)
                };
                self.same_binding(&name, bindings.get(&name), expected, [other, origin])
            })
            .then_some(witness)
    }

    fn apply_peers(
        &self,
        changes: &Changes,
        package: &Value,
        candidate: &Value,
        body: &mut Value,
        supplied: &mut Vec<String>,
    ) -> Option<()> {
        let other = self.docs[1 - self.side];
        for (name, evidence) in changes {
            if package["peerDependencies"].get(name).is_none() {
                continue;
            }
            let desired = evidence.binding(name, self.desired);
            let mut bound = false;
            for group in ["dependencies", "optionalDependencies"] {
                if let Some((binding, observed)) = desired.zip(candidate[group][name].as_str()) {
                    bound = true;
                    if let Evidence::Importer(pin) = evidence {
                        // The final importer already supplies this concrete instance.
                        body[group][name] = pin.as_str().into();
                        continue;
                    }
                    let reference = if desired == self.observed.get(name) {
                        observed
                    } else {
                        binding
                    };
                    body[group][name] = reference.into();
                    if !reference.starts_with("link:") {
                        let provider = graph::snapshot_key(
                            name,
                            reference,
                            graph::section(other, "snapshots"),
                        );
                        if other["snapshots"].get(&provider).is_some() {
                            supplied.push(provider);
                        }
                    }
                } else if let Some(entries) = body.get_mut(group).and_then(Value::as_object_mut)
                    && entries.remove(name).is_some()
                    && entries.is_empty()
                    && candidate.get(group).is_none()
                {
                    body.as_object_mut()?.remove(group);
                }
            }
            if desired.is_some() && !bound {
                return None;
            }
        }
        Some(())
    }
}

fn intersect_scope(a: &Rc<BTreeSet<String>>, b: &Rc<BTreeSet<String>>) -> Rc<BTreeSet<String>> {
    if b.is_subset(a) {
        b.clone()
    } else if a.is_subset(b) {
        a.clone()
    } else {
        Rc::new(a.intersection(b).cloned().collect())
    }
}

fn child_scope(
    inherited: &Rc<BTreeSet<String>>,
    original: &Value,
    package: &Value,
) -> Rc<BTreeSet<String>> {
    let mut scope = inherited.clone();
    for name in local_names(original, package) {
        if scope.contains(name) {
            Rc::make_mut(&mut scope).remove(name);
        }
    }
    scope
}

/// Follow corresponding edges in both inputs. A missing edge may reuse an
/// already witnessed cycle entry only when every matching path names one instance.
fn corresponding_instances(
    doc: &Value,
    root: &str,
    other: &Value,
    witness: &str,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut by_source = BTreeMap::<String, BTreeSet<String>>::new();
    let mut pending = vec![(root.to_owned(), witness.to_owned())];
    while let Some((left, right)) = pending.pop() {
        if !by_source
            .entry(left.clone())
            .or_default()
            .insert(right.clone())
        {
            continue;
        }
        let source = &doc["snapshots"][&left];
        let candidate = &other["snapshots"][&right];
        for group in ["dependencies", "optionalDependencies"] {
            for (name, value) in graph::section(source, group).into_iter().flatten() {
                if let Some((a, b)) = value.as_str().zip(candidate[group][name].as_str())
                    && !a.starts_with("link:")
                    && let Some(pair) = graph::matching_child_instances([doc, other], name, a, b)
                {
                    pending.push(pair);
                }
            }
        }
    }
    by_source
}

type SiblingBindings = BTreeMap<(String, String), Bindings>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_scope_ids_are_interned_by_value_and_keep_provider_provenance() {
        let mut scopes = SiblingScopes::default();
        assert_eq!(scopes.intern(SiblingScope::default()), None);
        let local = SiblingScope {
            coincident: [BTreeSet::from(["peer".into()]), BTreeSet::new()],
            reassigned: Some(scopes.intern_bindings(SiblingBindings::from([(
                ("consumer@1.0.0".into(), "consumer@1.0.0".into()),
                Bindings::from([("peer".into(), "1.0.0".into())]),
            )]))),
        };
        let id = scopes.intern(local.clone());
        assert_eq!(scopes.intern(local.clone()), id);
        let mut different = local.clone();
        different.coincident.swap(0, 1);
        let different_id = scopes.intern(different);
        assert_ne!(id, different_id);
        assert!(scopes.get(id) == Some(&local));
        assert!(scopes.get(None).is_none());
        assert_eq!(scopes.scopes.len(), 2);
    }

    fn diamonds(levels: usize) -> (Value, Bindings) {
        use serde_json::json;
        let mut doc = json!({"packages":{}, "snapshots":{}});
        let mut previous = Bindings::new();
        for i in 0..levels {
            let name = format!("p{i}");
            let next = format!("join-{}", i + 1);
            let left = format!("left-{i}");
            let right = format!("right-{i}");
            let join = format!("join-{i}");
            for package in [&name, &left, &right, &join] {
                doc["packages"][format!("{package}@1.0.0")] = json!({});
            }
            doc["snapshots"][format!("{name}@1.0.0")] = json!({});
            doc["snapshots"][format!("{left}@1.0.0")] =
                json!({"dependencies":{(&name):"1.0.0",(&next):"1.0.0"}});
            doc["snapshots"][format!("{right}@1.0.0")] = json!({"dependencies":{(&next):"1.0.0"}});
            doc["snapshots"][format!("{join}@1.0.0")] =
                json!({"dependencies":{(&left):"1.0.0",(&right):"1.0.0"}});
            previous.insert(name, "1.0.0".into());
        }
        let terminal = format!("join-{levels}@1.0.0");
        doc["packages"][&terminal] = json!({});
        doc["snapshots"][&terminal] = json!({});
        (doc, previous)
    }

    #[test]
    fn independent_diamonds_do_not_multiply_irrelevant_provenance_states() {
        let levels = 14;
        let (doc, previous) = diamonds(levels);
        let previous = [previous.clone(), previous];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&doc, &doc],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[0],
            original: &empty,
            observed: &empty,
            desired: &empty,
        };
        let root = "join-0@1.0.0";
        let mut peers = peer::Merger::new([Some(&doc), Some(&doc), None]);
        let mut supplied = Vec::new();
        let nodes = projection
            .collect(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert_eq!(nodes.len(), 4 * levels + 1);
        assert!(nodes.iter().all(|node| node.changes.is_empty()));
        let (actual, _) = projection
            .project(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert_eq!(actual, root);
        assert!(supplied.is_empty());
    }

    #[test]
    fn active_sibling_reassignment_also_merges_unobservable_diamond_paths() {
        use serde_json::json;
        let levels = 14;
        let (mut source, mut previous) = diamonds(levels);
        source["packages"]["switch@1.0.0"] = json!({"peerDependencies":{"q":"*"}});
        source["packages"]["q@1.0.0"] = json!({"peerDependencies":{"host":"*"}});
        source["packages"]["host@1.0.0"] = json!({});
        source["packages"]["host@2.0.0"] = json!({});
        source["snapshots"]["host@1.0.0"] = json!({});
        source["snapshots"]["host@2.0.0"] = json!({});
        let local = "1.0.0(host@1.0.0)";
        let importer = "1.0.0(host@2.0.0)";
        let consumer = "1.0.0(q@1.0.0)";
        source["snapshots"][format!("q@{local}")] = json!({"dependencies":{"host":"1.0.0"}});
        source["snapshots"][format!("q@{importer}")] = json!({"dependencies":{"host":"2.0.0"}});
        source["snapshots"][format!("switch@{consumer}")] = json!({"dependencies":{"q":importer}});
        previous.insert("q".into(), importer.into());
        for i in 0..levels {
            for path in ["left", "right"] {
                let deps = &mut source["snapshots"][format!("{path}-{i}@1.0.0")]["dependencies"];
                deps["q"] = local.into();
                deps["switch"] = consumer.into();
            }
        }
        let mut witness = source.clone();
        witness["snapshots"][format!("switch@{consumer}")]["dependencies"]["q"] = local.into();
        let previous = [previous.clone(), previous];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&source, &witness],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[0],
            original: &empty,
            observed: &empty,
            desired: &empty,
        };
        let root = "join-0@1.0.0";
        let mut peers = peer::Merger::new([Some(&source), Some(&witness), None]);
        let mut supplied = Vec::new();
        let nodes = projection
            .collect(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert!(
            nodes.len() <= 4 * levels + 5,
            "visited {} states",
            nodes.len()
        );
        let consumer_key = format!("switch@{consumer}");
        let switch = nodes.iter().find(|node| node.key == consumer_key).unwrap();
        let edge = switch.edges.iter().find(|edge| edge.name == "q").unwrap();
        assert!(edge.reassigned);
        assert_eq!(nodes[edge.target].key, format!("q@{local}"));
        let (actual, records) = projection
            .project(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert_eq!(actual, root);
        assert_eq!(records[&consumer_key]["dependencies"]["q"], local);
    }

    #[test]
    fn active_reassignment_conservatively_observes_its_outside_targets() {
        use serde_json::json;
        let source = json!({
            "packages":{
                "root@1.0.0":{},
                "consumer@1.0.0":{"peerDependencies":{"target":"*"}},
                "target@1.0.0":{"peerDependencies":{"p":"*"}}
            },
            "snapshots":{
                "root@1.0.0":{},
                "consumer@1.0.0":{},
                "target@1.0.0":{}
            }
        });
        let mut witness = source.clone();
        witness["packages"]["consumer@1.0.0"]["peerDependencies"]["q"] = "*".into();
        let previous = std::array::from_fn(|_| {
            ["target", "p", "q", "unused"]
                .into_iter()
                .map(|name| (name.to_owned(), "1.0.0".into()))
                .collect()
        });
        let mut observable =
            ProvenanceObservability::new([&source, &witness], ["root@1.0.0"; 2], &previous);
        let mut scopes = SiblingScopes::default();
        let id = Some(scopes.intern_bindings(SiblingBindings::from([(
            ("consumer@1.0.0".into(), "consumer@1.0.0".into()),
            Bindings::from([
                ("target".into(), "1.0.0".into()),
                ("local".into(), "link:../local".into()),
            ]),
        )])));
        let names = observable.for_reassigned(id, &scopes);
        assert_eq!(
            *names,
            BTreeSet::from(["target".into(), "p".into(), "q".into()])
        );
        assert!(Rc::ptr_eq(&names, &observable.for_reassigned(id, &scopes)));
        let initial = scopes.intern(SiblingScope {
            coincident: std::array::from_fn(|_| previous[0].keys().cloned().collect()),
            reassigned: id,
        });
        let restricted = scopes.restrict(initial, &BTreeSet::new(), &BTreeSet::new(), &names);
        let retained = scopes.get(restricted).unwrap();
        assert_eq!(retained.reassigned, id);
        assert_eq!(retained.coincident, [(*names).clone(), (*names).clone()]);
        // Incomplete alternative witness paths retain the whole name set.
        assert_eq!(
            observable.for_key(1, Some("missing@1.0.0")),
            observable.names
        );
    }

    #[test]
    fn witness_only_direct_peer_keeps_its_provenance_relevant() {
        use serde_json::json;
        let doc = json!({
            "packages":{"root@1.0.0":{},"leaf@1.0.0":{"peerDependencies":{"p":"*"}}},
            "snapshots":{"root@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}
        });
        let mut source = doc.clone();
        source["packages"]["leaf@1.0.0"] = json!({});
        let names = BTreeSet::from(["p".into(), "unused".into()]);
        let source = peer_observability(&source, "root@1.0.0", &names).unwrap();
        let witness = peer_observability(&doc, "root@1.0.0", &names).unwrap();
        let mut scopes = SiblingScopes::default();
        let initial = scopes.intern(SiblingScope {
            coincident: [names.clone(), names],
            reassigned: None,
        });
        let restricted = scopes.restrict(
            initial,
            &source["root@1.0.0"],
            &witness["root@1.0.0"],
            &BTreeSet::new(),
        );
        let retained = &scopes.get(restricted).unwrap().coincident;
        assert_eq!(
            retained,
            &[BTreeSet::from(["p".into()]), BTreeSet::from(["p".into()])]
        );
    }

    #[test]
    fn unusable_witness_only_branch_does_not_invalidate_selected_projection() {
        use serde_json::json;
        let source = json!({
            "packages":{"root@1.0.0":{},"p@1.0.0":{},"child@1.0.0":{}},
            "snapshots":{
                "root@1.0.0":{"dependencies":{"p":"1.0.0","child":"1.0.0"}},
                "p@1.0.0":{},
                "child@1.0.0":{}
            }
        });
        let mut witness = source.clone();
        witness["snapshots"]["root@1.0.0"]["dependencies"]["unavailable"] = "1.0.0".into();
        let previous = std::array::from_fn(|_| Bindings::from([("p".into(), "1.0.0".into())]));
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&source, &witness],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[0],
            original: &empty,
            observed: &empty,
            desired: &empty,
        };
        let mut peers = peer::Merger::new([Some(&source), Some(&witness), None]);
        let mut supplied = Vec::new();
        let nodes = projection
            .collect(&mut peers, "root@1.0.0", "root@1.0.0", &mut supplied)
            .unwrap();
        assert_eq!(nodes.len(), 3);
        assert!(nodes.iter().all(|node| node.changes.is_empty()));
    }
}
