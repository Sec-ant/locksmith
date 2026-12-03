//! Assemble peer-bound instances from an ordinary dependency graph and its locked witness.
mod identities;

use identities::{Changes, Evidence};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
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

impl Projection<'_> {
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
        let witness_scope = child_scope(
            inherited,
            &other["snapshots"][witness],
            &other["packages"][pin::package_key(witness)],
        )?;
        let mut changes = Changes::new();
        for name in names {
            if old.get(&name) != self.original.get(&name)
                || old.get(&name) == self.desired.get(&name)
            {
                continue;
            }
            let witnessed = seen.get(&name) == self.observed.get(&name);
            let external = doc["packages"][pin::package_key(key)]["peerDependencies"]
                .get(&name)
                .is_none()
                && graph::transitive(&doc["snapshots"][key]).any(|n| n == name);
            let evidence = if external && (!witnessed || !witness_scope.contains(&name)) {
                // A candidate's local provider hides its descendants' external interface,
                // including when both roots report the inherited optional peer as absent.
                Evidence::Descendants
            } else if witnessed {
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
        let mut pending = VecDeque::from([root.clone()]);
        let mut ids = HashMap::from([(root, 0)]);
        let mut nodes = Vec::new();
        let mut counterparts = None;
        while let Some(input) = pending.pop_front() {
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
            let inherited = child_scope(&input.inherited, original, package)?;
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
                        inherited: inherited.clone(),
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
                update_transitive(&mut body, record, &changes)?;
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

fn update_transitive(body: &mut Value, candidate: &Value, changes: &Changes) -> Option<()> {
    let field = "transitivePeerDependencies";
    for (name, evidence) in changes {
        if *evidence == Evidence::Descendants {
            continue;
        }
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
