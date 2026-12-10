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
        source: &ObservableMarks,
        reassigned: &ObservableMarks,
    ) -> Option<SiblingScopeId> {
        let scope = self.get(id)?;
        let mut next = scope.clone();
        for (i, names) in next.coincident.iter_mut().enumerate() {
            names.retain(|name| source[i].contains(name) || reassigned[i].contains(name));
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

/// Which coincidence bits the two importer-evidence branches can read.
/// If the source edge is the importer pin, the original branch subsumes
/// the same-artifact branch and needs both bits. Otherwise only the latter
/// can apply, and it reads the donor coincidence bit alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImporterRole {
    Both,
    Donor,
}

impl ImporterRole {
    fn observed(self) -> [bool; 2] {
        match self {
            Self::Both => [true, true],
            Self::Donor => [false, true],
        }
    }

    fn binds(self, coincident: [bool; 2]) -> bool {
        match self {
            Self::Both => !coincident[0] || !coincident[1],
            Self::Donor => !coincident[1],
        }
    }
}

struct RoleEvidence<'a> {
    docs: [&'a Value; 2],
    before: &'a Bindings,
    installed: &'a Bindings,
    selected: &'a Bindings,
}

impl RoleEvidence<'_> {
    /// Potential importer-role transitions must have a selected provider
    /// and a different installed importer pin. The observability index and
    /// concrete rewrites use precisely the same precondition.
    fn candidate(&self, name: &str) -> Option<(&String, &String)> {
        let selected = self.selected.get(name)?;
        let installed = self.installed.get(name)?;
        (self.before.get(name) != Some(installed)).then_some((installed, selected))
    }

    fn role(&self, name: &str, old: &str, new: &str) -> Option<(ImporterRole, &String)> {
        let (installed, selected) = self.candidate(name)?;
        if old == new || installed != new {
            return None;
        }
        if self.before.get(name).map(String::as_str) == Some(old) {
            return Some((ImporterRole::Both, selected));
        }
        let [doc, other] = self.docs;
        if selected == new
            && graph::matching_child_instances(self.docs, name, old, new).is_some_and(|(key, _)| {
                let locator = pin::package_key(&key);
                graph::same_package(&doc["packages"][locator], &other["packages"][locator])
            })
        {
            return Some((ImporterRole::Donor, selected));
        }
        None
    }
}

type ObservableIndex = HashMap<String, Rc<BTreeSet<String>>>;
type ObservableMarks = [Rc<BTreeSet<String>>; 2];

/// The source reachability index bounds every direct peer role decision,
/// even if an alternative witness is chosen. An active reassignment map may
/// redirect an edge outside a child's raw closure, so cache the observable
/// union of its source consumers and targets once per interned map.
struct ProvenanceObservability<'a> {
    role: RoleEvidence<'a>,
    donor: usize,
    pins: &'a Bindings,
    supported: HashMap<(String, String), bool>,
    names: ObservableMarks,
    empty: ObservableMarks,
    index: Option<[ObservableIndex; 2]>,
    reassigned: HashMap<SiblingBindingsId, ObservableMarks>,
}

impl<'a> ProvenanceObservability<'a> {
    fn new(
        role: RoleEvidence<'a>,
        donor: usize,
        root: &str,
        pins: &'a Bindings,
        peers: &peer::Merger<'_>,
    ) -> Self {
        let names = Rc::new(pins.keys().cloned().collect::<BTreeSet<_>>());
        let mut result = Self {
            role,
            donor,
            pins,
            names: [names.clone(), names],
            empty: std::array::from_fn(|_| Rc::new(BTreeSet::new())),
            index: None,
            supported: HashMap::new(),
            reassigned: HashMap::new(),
        };
        result.index = result.observe(root, peers);
        result
    }

    fn observe(&mut self, root: &str, peers: &peer::Merger<'_>) -> Option<[ObservableIndex; 2]> {
        let [doc, witness] = self.role.docs;
        // Any alternative counterpart still belongs to this release in the
        // immutable witness graph. Check all its locked variants with the
        // shared release index, not just the originally paired path.
        peer_observability(doc, root, self.pins, |key, name, old, installed| {
            let Some((role, _)) = self.role.role(name, old, installed) else {
                return [false; 2];
            };
            let release = pin::package_key(key);
            let supported = *self
                .supported
                .entry((release.into(), name.into()))
                .or_insert_with(|| {
                    peers
                        .locked_instances(self.donor, release)
                        .any(|candidate| {
                            graph::dependency(&witness["snapshots"][candidate], name)
                                .is_some_and(|(_, pin)| pin == installed)
                        })
                });
            if supported {
                role.observed()
            } else {
                [false; 2]
            }
        })
    }

    fn for_key(&mut self, key: &str, peers: &peer::Merger<'_>) -> ObservableMarks {
        if let Some(index) = &self.index {
            if index[0].contains_key(key) {
                return std::array::from_fn(|i| index[i][key].clone());
            }
            // An active reassignment may enter a closure outside this key.
            // Failure to inspect a branch only disables pruning.
            if let Some(additional) = self.observe(key, peers) {
                let index = self.index.as_mut().expect("existing index");
                for (index, additional) in index.iter_mut().zip(additional) {
                    index.extend(additional);
                }
                return std::array::from_fn(|i| index[i][key].clone());
            }
            self.index = None;
        }
        self.names.clone()
    }

    fn for_reassigned(
        &mut self,
        id: Option<SiblingBindingsId>,
        scopes: &SiblingScopes,
        peers: &peer::Merger<'_>,
    ) -> ObservableMarks {
        let Some(id) = id else {
            return self.empty.clone();
        };
        if let Some(names) = self.reassigned.get(&id) {
            return names.clone();
        }
        let mut names: [BTreeSet<String>; 2] = Default::default();
        let mut extend = |marks: ObservableMarks| {
            for (i, mark) in marks.iter().enumerate() {
                names[i].extend(mark.iter().cloned());
            }
        };
        for ((source, _), bindings) in scopes.bindings[id.0].iter() {
            extend(self.for_key(source, peers));
            for (name, reference) in bindings {
                if !reference.starts_with("link:") {
                    let target = graph::snapshot_key(
                        name,
                        reference,
                        graph::section(self.role.docs[0], "snapshots"),
                    );
                    extend(self.for_key(&target, peers));
                }
            }
        }
        let names = names.map(Rc::new);
        self.reassigned.insert(id, names.clone());
        names
    }
}

impl Projection<'_> {
    fn role_evidence(&self) -> RoleEvidence<'_> {
        RoleEvidence {
            docs: [self.docs[self.side], self.docs[1 - self.side]],
            before: &self.previous[self.side],
            installed: &self.previous[1 - self.side],
            selected: self.final_scope,
        }
    }

    /// Necessary conditions shared with changes(): the witness direct edge
    /// must equal its importer pin, differ from the source importer pin,
    /// and have a selected final provider. Equal importers cannot observe
    /// coincident local provenance, even if the name is a direct peer.
    fn provenance_pins(&self) -> Bindings {
        let evidence = self.role_evidence();
        evidence
            .installed
            .keys()
            .filter_map(|name| {
                evidence
                    .candidate(name)
                    .map(|(pin, _)| (name.clone(), pin.clone()))
            })
            .collect()
    }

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
                let (Some((_, old)), Some((_, new))) = (
                    graph::dependency(original, name),
                    graph::dependency(candidate, name),
                ) else {
                    continue;
                };
                let evidence = self.role_evidence();
                let Some((role, selected)) = evidence.role(name, old, new) else {
                    continue;
                };
                // Equal concrete pins do not prove a local edge was supplied
                // by the importer. Only the bits relevant to this role can
                // distinguish identical locked references.
                let coincident = std::array::from_fn(|i| {
                    scope.is_some_and(|scope| scope.coincident[i].contains(name))
                });
                if role.binds(coincident) {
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
        let provenance_pins = self.provenance_pins();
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
                    self.record_local_providers(
                        side,
                        parent,
                        &provenance_pins,
                        &mut sibling_scope.coincident[index],
                    );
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
                                self.role_evidence(),
                                1 - self.side,
                                key,
                                &provenance_pins,
                                peers,
                            )
                        });
                        let source = observable.for_key(&old, peers);
                        let reassigned =
                            observable.for_reassigned(scope.reassigned, &scopes, peers);
                        scopes.restrict(child_scope, &source, &reassigned)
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
    fn record_local_providers(
        &self,
        side: usize,
        parent: &str,
        observable_pins: &Bindings,
        local: &mut BTreeSet<String>,
    ) {
        if observable_pins.is_empty() {
            return;
        }
        let doc = self.docs[side];
        let package = &doc["packages"][pin::package_key(parent)];
        let body = &doc["snapshots"][parent];
        let providers: Bindings = graph::dep_edges(body)
            .filter(|(_, name, _)| package["peerDependencies"].get(*name).is_none())
            .filter_map(|(_, name, value)| {
                let reference = value.as_str()?;
                let (canonical, _) = peer::canonical_binding(name, reference);
                (observable_pins.contains_key(name) || observable_pins.contains_key(canonical))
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
    fn alias_provider_provenance_is_visible_by_either_name() {
        use serde_json::json;
        let doc = json!({"packages":{"root@1.0.0":{}},"snapshots":{"root@1.0.0":{"dependencies":{"host-alias":"host@1.0.0"}}}});
        let pins = Bindings::from([
            ("host-alias".into(), "host@1.0.0".into()),
            ("host".into(), "1.0.0".into()),
        ]);
        let previous = [pins.clone(), pins.clone()];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&doc, &doc],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &pins,
            original: &empty,
            observed: &empty,
            desired: &empty,
        };
        for observable in [
            Bindings::from([("host-alias".into(), "host@1.0.0".into())]),
            Bindings::from([("host".into(), "1.0.0".into())]),
            pins.clone(),
        ] {
            let mut local = BTreeSet::new();
            projection.record_local_providers(0, "root@1.0.0", &observable, &mut local);
            assert_eq!(local, BTreeSet::from(["host-alias".into(), "host".into()]));
        }
        let mut local = BTreeSet::new();
        projection.record_local_providers(
            0,
            "root@1.0.0",
            &Bindings::from([("unrelated".into(), "1.0.0".into())]),
            &mut local,
        );
        assert!(local.is_empty());
    }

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

    fn diamond_terminal(doc: &mut Value, levels: usize, bindings: &Bindings) -> String {
        use serde_json::json;
        let release = format!("join-{levels}@1.0.0");
        let suffix = bindings
            .iter()
            .map(|(name, pin)| format!("({name}@{pin})"))
            .collect::<String>();
        let terminal = format!("{release}{suffix}");
        doc["packages"][&release]["peerDependencies"] = json!(
            bindings
                .keys()
                .map(|name| (name.as_str(), "*"))
                .collect::<BTreeMap<_, _>>()
        );
        doc["snapshots"].as_object_mut().unwrap().remove(&release);
        doc["snapshots"][&terminal] = json!({"dependencies":bindings});
        for branch in ["left", "right"] {
            doc["snapshots"][format!("{branch}-{}@1.0.0", levels - 1)]["dependencies"]
                [format!("join-{levels}")] = format!("1.0.0{suffix}").into();
        }
        for (name, pin) in bindings {
            doc["packages"][format!("{name}@{pin}")] = json!({});
            doc["snapshots"][format!("{name}@{pin}")] = json!({});
        }
        terminal
    }

    #[test]
    fn equal_peer_roles_do_not_multiply_diamond_visits_but_real_shadows_do() {
        let levels = 20;
        for case in 0..4 {
            let (mut source, previous) = diamonds(levels);
            let mut witness = source.clone();
            let mut installed = previous.clone();
            let mut source_bindings = previous.clone();
            let mut witness_bindings = previous.clone();
            match case {
                0 => {} // equal importer pins and equal direct peer edges
                1 => {
                    // importer changed, but no witness release binds the new peer
                    for pin in installed.values_mut() {
                        *pin = "2.0.0".into();
                    }
                }
                2 => {
                    // the source peer already binds the new importer release
                    for pin in installed.values_mut() {
                        *pin = "2.0.0".into();
                    }
                    source_bindings = installed.clone();
                    witness_bindings = installed.clone();
                }
                _ => {
                    // one genuinely changed peer is shadowed by an ordinary sibling
                    installed.insert("p0".into(), "2.0.0".into());
                    witness_bindings = installed.clone();
                    witness["snapshots"]["left-0@1.0.0"]["dependencies"]["p0"] = "2.0.0".into();
                }
            }
            let source_terminal = diamond_terminal(&mut source, levels, &source_bindings);
            diamond_terminal(&mut witness, levels, &witness_bindings);
            let previous = [previous, installed];
            let empty = Bindings::new();
            let config = crate::WorkspaceConfig::default();
            let projection = Projection {
                docs: [&source, &witness],
                importer: ".",
                side: 0,
                config: &config,
                previous: &previous,
                final_scope: &previous[1],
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
            let terminal: Vec<_> = nodes
                .iter()
                .filter(|node| node.key == source_terminal)
                .collect();
            if case != 3 {
                let additional = if case == 2 { levels } else { 0 };
                assert_eq!(nodes.len(), 4 * levels + 1 + additional, "case {case}");
                assert_eq!(terminal.len(), 1);
                assert!(terminal[0].changes.is_empty());
                let (actual, _) = projection
                    .project(&mut peers, root, root, &mut supplied)
                    .unwrap();
                assert_eq!(actual, root);
                assert!(supplied.is_empty());
            } else {
                assert_eq!(
                    nodes.len(),
                    7 * levels - 1,
                    "only one genuine shadow splits paths"
                );
                assert_eq!(terminal.len(), 2);
                assert_eq!(
                    terminal
                        .iter()
                        .filter(|node| node.changes.is_empty())
                        .count(),
                    1
                );
                assert_eq!(
                    terminal
                        .iter()
                        .filter(|node| node.changes.get("p0")
                            == Some(&Evidence::Importer("2.0.0".into())))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn unrelated_wrapper_pins_do_not_observe_earlier_importer_coincidences() {
        use serde_json::json;
        let levels = 20;
        let (mut source, before) = diamonds(levels);
        let mut witness = source.clone();
        let installed: Bindings = before
            .keys()
            .map(|name| (name.clone(), "2.0.0".into()))
            .collect();
        let local: Bindings = before
            .keys()
            .map(|name| (name.clone(), "3.0.0".into()))
            .collect();
        for i in 0..levels {
            witness["snapshots"][format!("left-{i}@1.0.0")]["dependencies"][format!("p{i}")] =
                "2.0.0".into();
        }
        let wrapper = format!("join-{levels}@1.0.0");
        for (doc, bindings) in [(&mut source, &local), (&mut witness, &installed)] {
            let suffix = bindings
                .iter()
                .map(|(name, pin)| format!("({name}@{pin})"))
                .collect::<String>();
            let terminal = format!("terminal@1.0.0{suffix}");
            doc["packages"]["terminal@1.0.0"]["peerDependencies"] = json!(
                bindings
                    .keys()
                    .map(|name| (name.as_str(), "*"))
                    .collect::<BTreeMap<_, _>>()
            );
            doc["snapshots"][&terminal] = json!({"dependencies":bindings});
            let mut ordinary = bindings.clone();
            ordinary.insert("terminal".into(), format!("1.0.0{suffix}"));
            doc["snapshots"][&wrapper] = json!({"dependencies":ordinary});
            for (name, pin) in bindings {
                doc["packages"][format!("{name}@{pin}")] = json!({});
                doc["snapshots"][format!("{name}@{pin}")] = json!({});
            }
        }
        let previous = [before, installed];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&source, &witness],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[1],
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
        assert_eq!(nodes.len(), 5 * levels + 2);
        assert!(nodes.iter().all(|node| node.changes.is_empty()));
        let (actual, records) = projection
            .project(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert_eq!(actual, root);
        assert_eq!(records[&wrapper], source["snapshots"][&wrapper]);
    }

    #[test]
    fn donor_only_role_does_not_accumulate_irrelevant_source_marks() {
        use serde_json::json;
        let levels = 20;
        let (mut source, names) = diamonds(levels);
        let mut witness = source.clone();
        let old = "1.0.0(host@1.0.0)";
        let donor = "1.0.0(host@2.0.0)";
        let source_importer = "1.0.0(host@3.0.0)";
        let before: Bindings = names
            .keys()
            .map(|name| (name.clone(), source_importer.into()))
            .collect();
        let installed: Bindings = names
            .keys()
            .map(|name| (name.clone(), donor.into()))
            .collect();
        for i in 0..levels {
            source["snapshots"][format!("left-{i}@1.0.0")]["dependencies"][format!("p{i}")] =
                source_importer.into();
            witness["snapshots"][format!("left-{i}@1.0.0")]["dependencies"][format!("p{i}")] =
                old.into();
        }
        let terminal = |doc: &mut Value, bindings: &Bindings, local: &str| {
            let release = format!("join-{levels}@1.0.0");
            let suffix = bindings
                .iter()
                .map(|(name, pin)| format!("({name}@{pin})"))
                .collect::<String>();
            let key = format!("{release}{suffix}");
            doc["packages"][&release]["peerDependencies"] = json!(
                bindings
                    .keys()
                    .map(|name| (name.as_str(), "*"))
                    .collect::<BTreeMap<_, _>>()
            );
            doc["snapshots"].as_object_mut().unwrap().remove(&release);
            doc["snapshots"][&key] = json!({"dependencies":bindings});
            for branch in ["left", "right"] {
                doc["snapshots"][format!("{branch}-{}@1.0.0", levels - 1)]["dependencies"]
                    [format!("join-{levels}")] = format!("1.0.0{suffix}").into();
            }
            for (name, pin) in bindings {
                doc["packages"][format!("{name}@1.0.0")]["peerDependencies"] = json!({"host":"*"});
                doc["snapshots"]
                    .as_object_mut()
                    .unwrap()
                    .remove(&format!("{name}@1.0.0"));
                for instance in [local, pin.as_str()] {
                    let host =
                        peer::explicit_bindings(&format!("{name}@{instance}")).unwrap()["host"]
                            .to_owned();
                    doc["packages"][format!("host@{host}")] = json!({});
                    doc["snapshots"][format!("host@{host}")] = json!({});
                    doc["snapshots"][format!("{name}@{instance}")] =
                        json!({"dependencies":{"host":host}});
                }
            }
            key
        };
        let source_bindings: Bindings = names
            .keys()
            .map(|name| (name.clone(), old.into()))
            .collect();
        let key = terminal(&mut source, &source_bindings, source_importer);
        terminal(&mut witness, &installed, old);
        let previous = [before, installed];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&source, &witness],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[1],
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
        assert_eq!(nodes.len(), 4 * levels + 2);
        let consumer: Vec<_> = nodes.iter().filter(|node| node.key == key).collect();
        assert_eq!(consumer.len(), 1);
        assert_eq!(consumer[0].changes.len(), levels);
        for name in names.keys() {
            assert!(consumer[0].changes.get(name) == Some(&Evidence::Importer(donor.into())));
        }
    }

    #[test]
    fn importer_role_evidence_tracks_only_the_bits_read_by_either_branch() {
        use serde_json::json;
        let old = "1.0.0(host@1.0.0)";
        let new = "1.0.0(host@2.0.0)";
        let mut source = json!({"packages":{"p@1.0.0":{"resolution":{"integrity":"same"}}},
            "snapshots":{(format!("p@{old}")):{}}});
        let witness = json!({"packages":{"p@1.0.0":{"resolution":{"integrity":"same"}}},
            "snapshots":{(format!("p@{new}")):{}}});
        let installed = Bindings::from([("p".into(), new.into())]);
        let mut before = Bindings::from([("p".into(), old.into())]);
        for (previous, expected) in [
            (old, ImporterRole::Both),
            ("1.0.0(host@3.0.0)", ImporterRole::Donor),
        ] {
            before.insert("p".into(), previous.into());
            let role = RoleEvidence {
                docs: [&source, &witness],
                before: &before,
                installed: &installed,
                selected: &installed,
            };
            let (actual, selected) = role.role("p", old, new).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(selected, new);
            for old_local in [false, true] {
                for new_local in [false, true] {
                    assert_eq!(
                        actual.binds([old_local, new_local]),
                        if expected == ImporterRole::Both {
                            !old_local || !new_local
                        } else {
                            !new_local
                        }
                    );
                }
            }
            assert_eq!(
                actual.observed(),
                if expected == ImporterRole::Both {
                    [true, true]
                } else {
                    [false, true]
                }
            );
        }
        source["packages"]["p@1.0.0"]["resolution"]["integrity"] = "different".into();
        let role = RoleEvidence {
            docs: [&source, &witness],
            before: &before,
            installed: &installed,
            selected: &installed,
        };
        assert!(role.role("p", old, new).is_none());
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
        let mut installed = previous.clone();
        for i in 0..levels {
            let name = format!("p{i}");
            installed.insert(name.clone(), "2.0.0".into());
            witness["packages"][format!("{name}@2.0.0")] = json!({});
            witness["snapshots"][format!("{name}@2.0.0")] = json!({});
            witness["snapshots"][format!("left-{i}@1.0.0")]["dependencies"][&name] = "2.0.0".into();
        }
        let previous = [previous, installed];
        let empty = Bindings::new();
        let config = crate::WorkspaceConfig::default();
        let projection = Projection {
            docs: [&source, &witness],
            importer: ".",
            side: 0,
            config: &config,
            previous: &previous,
            final_scope: &previous[1],
            original: &empty,
            observed: &empty,
            desired: &empty,
        };
        assert_eq!(projection.provenance_pins().len(), levels);
        let root = "join-0@1.0.0";
        let mut peers = peer::Merger::new([Some(&source), Some(&witness), None]);
        let mut supplied = Vec::new();
        let nodes = projection
            .collect(&mut peers, root, root, &mut supplied)
            .unwrap();
        assert!(
            nodes.len() <= 5 * levels + 5,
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
                "target@1.0.0":{"peerDependencies":{"p":"*"}},
                "target@2.0.0":{},
                "p@1.0.0":{}
            },
            "snapshots":{
                "root@1.0.0":{},
                "consumer@1.0.0":{"dependencies":{"target":"2.0.0"}},
                "target@1.0.0":{"dependencies":{"p":"1.0.0"}},
                "target@2.0.0":{},
                "p@1.0.0":{}
            }
        });
        let pins = Bindings::from([
            ("target".into(), "3.0.0".into()),
            ("p".into(), "2.0.0".into()),
            ("unused".into(), "2.0.0".into()),
        ]);
        let mut witness = source.clone();
        witness["snapshots"]["consumer@1.0.0"]["dependencies"]["target"] = "3.0.0".into();
        witness["snapshots"]["target@1.0.0"]["dependencies"]["p"] = "2.0.0".into();
        witness["snapshots"]["target@3.0.0"] = json!({});
        witness["snapshots"]["p@2.0.0"] = json!({});
        witness["packages"]["target@3.0.0"] = json!({});
        witness["packages"]["p@2.0.0"] = json!({});
        let peers = peer::Merger::new([Some(&source), Some(&witness), None]);
        let before = Bindings::from([
            ("target".into(), "2.0.0".into()),
            ("p".into(), "1.0.0".into()),
            ("unused".into(), "1.0.0".into()),
        ]);
        let mut observable = ProvenanceObservability::new(
            RoleEvidence {
                docs: [&source, &witness],
                before: &before,
                installed: &pins,
                selected: &pins,
            },
            1,
            "root@1.0.0",
            &pins,
            &peers,
        );
        let mut scopes = SiblingScopes::default();
        let id = Some(scopes.intern_bindings(SiblingBindings::from([(
            ("consumer@1.0.0".into(), "consumer@1.0.0".into()),
            Bindings::from([
                ("target".into(), "1.0.0".into()),
                ("local".into(), "link:../local".into()),
            ]),
        )])));
        let names = observable.for_reassigned(id, &scopes, &peers);
        let expected = BTreeSet::from(["target".into(), "p".into()]);
        assert_eq!(names, [Rc::new(expected.clone()), Rc::new(expected)]);
        let cached = observable.for_reassigned(id, &scopes, &peers);
        assert!(
            names
                .iter()
                .zip(cached)
                .all(|(first, second)| Rc::ptr_eq(first, &second))
        );
        let initial = scopes.intern(SiblingScope {
            coincident: std::array::from_fn(|_| pins.keys().cloned().collect()),
            reassigned: id,
        });
        let restricted = scopes.restrict(
            initial,
            &std::array::from_fn(|_| Rc::new(BTreeSet::new())),
            &names,
        );
        let retained = scopes.get(restricted).unwrap();
        assert_eq!(retained.reassigned, id);
        assert_eq!(retained.coincident, names.map(|names| (*names).clone()));
        // Incomplete source fallback paths retain the whole name set.
        assert_eq!(
            observable.for_key("missing@1.0.0", &peers),
            observable.names
        );
        // Once a source closure cannot be inspected, later keys must not
        // silently revive a partial index and lose a possible provider mark.
        assert_eq!(observable.for_key("root@1.0.0", &peers), observable.names);
    }

    #[test]
    fn only_source_bound_peers_different_from_the_donor_pin_observe_provenance() {
        use serde_json::json;
        let mut doc = json!({
            "packages":{"root@1.0.0":{},"leaf@1.0.0":{"peerDependencies":{"p":"*"}},"p@1.0.0":{}},
            "snapshots":{"root@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"p@1.0.0":{}}
        });
        let pins = Bindings::from([
            ("p".into(), "1.0.0".into()),
            ("unused".into(), "2.0.0".into()),
        ]);
        // A source declaration alone is insufficient, whether or not a
        // witness has a different peer declaration.
        assert!(
            peer_observability(&doc, "root@1.0.0", &pins, |_, _, _, _| [true;2]).unwrap()[0]["root@1.0.0"]
                .is_empty()
        );
        doc["snapshots"]["leaf@1.0.0"]["dependencies"] = json!({"p":"1.0.0"});
        assert!(
            peer_observability(&doc, "root@1.0.0", &pins, |_, _, _, _| [true;2]).unwrap()[0]["root@1.0.0"]
                .is_empty()
        );
        let pins = Bindings::from([("p".into(), "2.0.0".into())]);
        assert_eq!(
            *peer_observability(&doc, "root@1.0.0", &pins, |_, _, _, _| [true; 2]).unwrap()[0]["root@1.0.0"],
            BTreeSet::from(["p".into()])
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
        let previous = [
            Bindings::from([("p".into(), "1.0.0".into())]),
            Bindings::from([("p".into(), "2.0.0".into())]),
        ];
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
