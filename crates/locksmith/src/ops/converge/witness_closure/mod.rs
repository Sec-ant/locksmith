//! Assemble peer-bound instances from an ordinary dependency graph and its locked witness.
mod identities;
mod inherited_scope;

pub(super) use inherited_scope::binding_names;
use inherited_scope::{local_names, observable_names};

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
    pub(super) original: &'a Bindings,
    pub(super) observed: &'a Bindings,
    pub(super) desired: &'a Bindings,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Input {
    key: String,
    witness: Option<String>,
    inherited: Rc<BTreeSet<String>>,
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
    ) -> Option<Changes> {
        if inherited.is_empty() {
            return Some(Changes::new());
        }
        let [doc, other] = [self.docs[self.side], self.docs[1 - self.side]];
        let mut names = binding_names(doc, key);
        if let Some(witness) = witness {
            names.extend(binding_names(other, witness));
        }
        names.retain(|n| inherited.contains(n));
        if names.is_empty() {
            return Some(Changes::new());
        }
        let witness = witness?;
        let old = peers.original_context(self.side, key, &self.previous[self.side])?;
        let seen = peers.original_context(1 - self.side, witness, &self.previous[1 - self.side])?;
        let mut changes = Changes::new();
        for name in names {
            let side = self.side;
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
        };
        let mut pending = VecDeque::from([root.clone()]);
        let mut ids = HashMap::from([(root, 0)]);
        let mut nodes = Vec::new();
        let mut counterparts = None;
        while let Some(mut input) = pending.pop_front() {
            if let Some(names) = &relevant {
                input.inherited = intersect_scope(&input.inherited, &names[&input.key]);
            }
            let changes = self.changes(
                peers,
                &input.key,
                input.witness.as_deref(),
                &input.inherited,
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
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(original, group).into_iter().flatten() {
                    if package["peerDependencies"].get(name).is_some() && changes.contains_key(name)
                    {
                        continue;
                    }
                    let reference = value.as_str()?;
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
                        .changes(peers, &old, new.as_deref(), &inherited)
                        .is_none()
                    {
                        // Check other paired paths first, including cycle entries.
                        let matches = counterparts.get_or_insert_with(|| {
                            corresponding_instances(doc, key, other, witness)
                        });
                        let mut alternatives =
                            matches.get(&old).into_iter().flatten().filter(|k| {
                                self.changes(peers, &old, Some(k), &inherited).is_some()
                            });
                        new = match (alternatives.next(), alternatives.next()) {
                            (Some(k), None) => Some(k.clone()),
                            (None, None) => self.importer_child(peers, &old, name, &inherited),
                            _ => return None,
                        };
                    }
                    let child = Input {
                        key: old,
                        witness: new,
                        inherited,
                    };
                    let next_id = ids.len();
                    let target = *ids.entry(child.clone()).or_insert_with(|| {
                        pending.push_back(child);
                        next_id
                    });
                    edges.push(identities::Edge {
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
        drop(ids);
        drop(counterparts);
        identities::Context {
            docs: self.docs,
            side: self.side,
            previous: self.previous,
            desired: self.desired,
            config: self.config,
        }
        .assemble(peers, nodes)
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
        for name in changes.keys() {
            if package["peerDependencies"].get(name).is_none() {
                continue;
            }
            let desired = self.desired.get(name);
            let mut bound = false;
            for group in ["dependencies", "optionalDependencies"] {
                if let Some((binding, observed)) = desired.zip(candidate[group][name].as_str()) {
                    let reference = if desired == self.observed.get(name) {
                        observed
                    } else {
                        binding
                    };
                    body[group][name] = reference.into();
                    bound = true;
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
