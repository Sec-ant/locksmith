//! Assemble peer-bound instances from an ordinary dependency graph and its locked witness.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    rc::Rc,
};

use crate::{
    Value,
    model::{graph, pin},
    peer,
    resolve::peer_names,
};

type Bindings = BTreeMap<String, String>;

pub(super) fn binding_names(doc: &Value, key: &str) -> BTreeSet<String> {
    let mut names = peer_names(doc, key);
    if key.contains('(')
        && let Some(bindings) = peer::explicit_bindings(key)
    {
        names.extend(
            bindings
                .into_keys()
                .filter(|n| *n != "patch_hash")
                .map(str::to_owned),
        );
    }
    names
}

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

struct Instance {
    key: String,
    changes: BTreeSet<String>,
}

impl Projection<'_> {
    fn instance(&self, peers: &mut peer::Merger<'_>, input: &Input) -> Option<Instance> {
        let [doc, other] = [self.docs[self.side], self.docs[1 - self.side]];
        let key = input.key.as_str();
        let mut instance = Instance {
            key: key.into(),
            changes: BTreeSet::new(),
        };
        let mut names = binding_names(doc, key);
        if let Some(witness) = input.witness.as_deref() {
            names.extend(binding_names(other, witness));
        }
        if !names.iter().any(|n| input.inherited.contains(n)) {
            return Some(instance);
        }
        let witness = input.witness.as_deref()?;
        let old = peers.original_context(self.side, key, &self.previous[self.side])?;
        let seen = peers.original_context(1 - self.side, witness, &self.previous[1 - self.side])?;
        let mut target = (*old).clone();
        for name in names.intersection(&input.inherited) {
            // A locally supplied peer or a different automatic binding is not
            // evidence that this child inherited the root's provider.
            if old.get(name) != self.original.get(name) || seen.get(name) != self.observed.get(name)
            {
                continue;
            }
            if let Some(binding) = self.desired.get(name) {
                target.insert(name.clone(), binding.clone());
            } else {
                target.remove(name);
            }
            if target.get(name) != old.get(name) {
                instance.changes.insert(name.clone());
            }
        }
        if !instance.changes.is_empty() {
            if !graph::same_package(
                &doc["packages"][pin::package_key(key)],
                &other["packages"][pin::package_key(witness)],
            ) {
                return None;
            }
            instance.key = if target == *seen {
                witness.into()
            } else {
                peer::projected_identity(
                    [key, witness],
                    [&old, &seen],
                    &target,
                    self.config,
                    other,
                )?
            };
        }
        Some(instance)
    }

    pub(super) fn project(
        &self,
        peers: &mut peer::Merger<'_>,
        key: &str,
        witness: &str,
        supplied: &mut Vec<String>,
    ) -> Option<(String, BTreeMap<String, Value>)> {
        let [doc, other] = [self.docs[self.side], self.docs[1 - self.side]];
        let inherited = self
            .original
            .keys()
            .chain(self.desired.keys())
            .filter(|n| self.original.get(*n) != self.desired.get(*n))
            .cloned()
            .collect();
        let root = Input {
            key: key.into(),
            witness: Some(witness.into()),
            inherited: Rc::new(inherited),
        };
        let initial = self.instance(peers, &root)?;
        let reference = initial.key.clone();
        let mut visited = HashSet::from([root.clone()]);
        let mut pending = vec![(root, initial)];
        let mut records = BTreeMap::new();
        let mut counterparts = None;
        while let Some((input, instance)) = pending.pop() {
            let package = &doc["packages"][pin::package_key(&input.key)];
            let original = doc["snapshots"].get(&input.key)?;
            let candidate = input
                .witness
                .as_deref()
                .and_then(|key| other["snapshots"].get(key));
            let mut body = original.clone();
            let inherited = child_scope(&input.inherited, original, package)?;
            for group in ["dependencies", "optionalDependencies"] {
                for (name, value) in graph::section(original, group).into_iter().flatten() {
                    if package["peerDependencies"].get(name).is_some()
                        && instance.changes.contains(name)
                    {
                        continue;
                    }
                    let reference = value.as_str()?;
                    if reference.starts_with("link:") {
                        continue;
                    }
                    let old =
                        graph::snapshot_key(name, reference, graph::section(doc, "snapshots"));
                    let mut new =
                        candidate
                            .and_then(|r| r[group][name].as_str())
                            .and_then(|next| {
                                graph::matching_child_instances([doc, other], name, reference, next)
                                    .map(|(_, k)| k)
                            });
                    if new.is_none()
                        && binding_names(doc, &old)
                            .iter()
                            .any(|n| inherited.contains(n))
                    {
                        // An unchanged release can be reached again through a cycle
                        // whose intermediate ordinary child differs in the other lock.
                        let matches = counterparts.get_or_insert_with(|| {
                            corresponding_instances(doc, key, other, witness)
                        });
                        new = match matches.get(&old) {
                            Some(keys) if keys.len() == 1 => keys.first().cloned(),
                            Some(_) => return None,
                            None => self.importer_child(peers, &old, name, &inherited),
                        };
                    }
                    let child = Input {
                        key: old,
                        witness: new,
                        inherited: inherited.clone(),
                    };
                    let next = self.instance(peers, &child)?;
                    if next.key != child.key {
                        body[group][name] = pin::reference(name, &next.key).into();
                    }
                    if visited.insert(child.clone()) {
                        pending.push((child, next));
                    }
                }
            }
            if let Some(record) = candidate
                && !instance.changes.is_empty()
            {
                self.apply_peers(&instance, package, record, &mut body, supplied)?;
                update_transitive(&mut body, record, &instance.changes)?;
            }
            match records.entry(instance.key) {
                std::collections::btree_map::Entry::Occupied(entry) if entry.get() != &body => {
                    return None;
                }
                entry => {
                    entry.or_insert(body);
                }
            }
        }
        Some((reference, records))
    }

    // An importer declaration can witness a retained child whose incoming
    // ordinary edge drifted. Local peers must agree too: the alias lives at
    // the importer, while the original edge may sit below another provider.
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
                let expected = if inherited.contains(&name) && local == self.original.get(&name) {
                    self.observed.get(&name)
                } else {
                    local
                };
                bindings.get(&name) == expected
            })
            .then_some(witness)
    }

    fn apply_peers(
        &self,
        instance: &Instance,
        package: &Value,
        candidate: &Value,
        body: &mut Value,
        supplied: &mut Vec<String>,
    ) -> Option<()> {
        let other = self.docs[1 - self.side];
        for name in &instance.changes {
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

fn child_scope(
    inherited: &Rc<BTreeSet<String>>,
    original: &Value,
    package: &Value,
) -> Option<Rc<BTreeSet<String>>> {
    let mut inherited = inherited.clone();
    for group in ["dependencies", "optionalDependencies"] {
        for (name, value) in graph::section(original, group).into_iter().flatten() {
            if package["peerDependencies"].get(name).is_none() {
                let actual = peer::canonical_binding(name, value.as_str()?).0;
                for n in [name.as_str(), actual] {
                    if inherited.contains(n) {
                        Rc::make_mut(&mut inherited).remove(n);
                    }
                }
            }
        }
    }
    Some(inherited)
}

fn update_transitive(
    body: &mut Value,
    candidate: &Value,
    changes: &BTreeSet<String>,
) -> Option<()> {
    let field = "transitivePeerDependencies";
    for name in changes {
        let old = graph::transitive(body).any(|n| n == name);
        let observed = graph::transitive(candidate).any(|n| n == name);
        if old == observed {
            continue;
        }
        if observed {
            body.as_object_mut()?
                .entry(field)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()?
                .push(name.as_str().into());
        } else {
            let entries = body[field].as_array_mut()?;
            entries.retain(|value| value.as_str() != Some(name));
            if entries.is_empty() {
                body.as_object_mut()?.remove(field);
            }
        }
    }
    Some(())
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
