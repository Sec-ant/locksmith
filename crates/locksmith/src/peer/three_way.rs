//! Merge three lockfile snapshots without a final workspace context.
use std::collections::{BTreeMap, BTreeSet};

use crate::{Value, model::graph, model::patch::hash_in_key, model::pin, model::pin::reference};

use super::{
    Merger,
    bindings::bindings,
    identity::{encode, v13_identity},
};

enum ThreeWay<T> {
    Agreed(T),
    Conflict,
}

// For optional fields an agreed None is a deletion, distinct from conflict.
fn choose<T: PartialEq>(base: T, ours: T, theirs: T) -> ThreeWay<T> {
    if ours == theirs || theirs == base {
        ThreeWay::Agreed(ours)
    } else if ours == base {
        ThreeWay::Agreed(theirs)
    } else {
        ThreeWay::Conflict
    }
}

impl<'a> Merger<'a> {
    pub fn dependency(
        &mut self,
        name: &str,
        b: Option<&Value>,
        o: Option<&Value>,
        t: Option<&Value>,
    ) -> Option<Value> {
        let (b, o, t) = (b?, o?, t?);
        let ThreeWay::Agreed(Some(specifier)) =
            choose(b.get("specifier"), o.get("specifier"), t.get("specifier"))
        else {
            return None;
        };
        if o.as_object()?.len() != 2 || t.as_object()?.len() != 2 {
            return None;
        }
        let version = self.reference(
            name,
            b.get("version")?.as_str()?,
            o.get("version")?.as_str()?,
            t.get("version")?.as_str()?,
        )?;
        if o.get("specifier") != t.get("specifier") {
            let range = specifier.as_str()?.parse::<node_semver::Range>().ok()?;
            let resolved = version
                .split('(')
                .next()?
                .parse::<node_semver::Version>()
                .ok()?;
            if !resolved.satisfies(&range) {
                return None;
            }
        }
        let mut result = o.clone();
        result["specifier"] = specifier.clone();
        result["version"] = Value::String(version);
        Some(result)
    }

    pub fn snapshot(
        &mut self,
        key: &str,
        b: Option<&Value>,
        o: Option<&Value>,
        t: Option<&Value>,
    ) -> Option<Option<Value>> {
        let merged = self.value(None, b, o, t)?;
        if let Some(value) = &merged {
            for (side, doc) in self.documents.into_iter().enumerate() {
                let Some(doc) = doc else { continue };
                if doc.get("snapshots").and_then(|m| m.get(key)).is_some()
                    && let Some(context) = bindings(
                        doc,
                        &mut self.binding_graphs[side],
                        key,
                        self.index.links(side),
                        None,
                    )
                {
                    let mut changed = context.peers.as_ref().clone();
                    let mut rebound = std::borrow::Cow::Borrowed(context.peers.as_ref());
                    for group in ["dependencies", "optionalDependencies"] {
                        for (name, actual) in graph::section(value, group).into_iter().flatten() {
                            if [o, t].into_iter().flatten().any(|record| {
                                record.get(group).and_then(|m| m.get(name)) == Some(actual)
                            }) {
                                changed.remove(name);
                            } else if crate::model::schema::is_v13(doc)
                                && changed.contains_key(name)
                            {
                                // A cycle can change its concrete provider while retaining
                                // the same shortened key. Verify the entire rebuilt suffix.
                                rebound
                                    .to_mut()
                                    .insert(name.clone(), actual.as_str()?.into());
                            }
                        }
                    }
                    if let std::borrow::Cow::Owned(target) = rebound {
                        (self.rebound_identity(side, key, &context, &target, hash_in_key(key))
                            == key)
                            .then_some(())?;
                        changed.retain(|name, binding| binding == &target[name]);
                    }
                    Self::check_bindings(
                        self.documents.into_iter().flatten(),
                        pin::package_key(key),
                        &changed,
                        value,
                    )?;
                    break;
                }
            }
        }
        Some(merged)
    }

    pub fn reference(
        &mut self,
        name: &str,
        base: &str,
        ours: &str,
        theirs: &str,
    ) -> Option<String> {
        if let ThreeWay::Agreed(value) = choose(base, ours, theirs) {
            return Some(value.to_owned());
        }
        let keys: Vec<_> = [base, ours, theirs]
            .into_iter()
            .zip(self.documents)
            .map(|(r, d)| {
                graph::snapshot_key(name, r, d.and_then(|d| graph::section(d, "snapshots")))
            })
            .collect();
        let triple = (keys[0].clone(), keys[1].clone(), keys[2].clone());
        if let Some(result) = self.cache.get(&triple) {
            return result.as_ref().map(|k| reference(name, k));
        }
        // A cycle with conflicting identities has no finite local proof. Retain
        // its conflict instead of choosing an arbitrary traversal order.
        if !self.active.insert(triple.clone()) {
            return None;
        }
        let result = self.instance(&keys);
        self.active.remove(&triple);
        self.cache.insert(triple, result.clone());
        result.map(|key| reference(name, &key))
    }

    fn instance(&mut self, keys: &[String]) -> Option<String> {
        let packages: Vec<_> = keys.iter().map(|k| pin::package_key(k)).collect();
        // A new package release can have different dependency declarations.
        // Rebind that release's graph without copying old-release dependencies
        // or substituting a different consumer's regular resolutions.
        let ThreeWay::Agreed(package) = choose(packages[0], packages[1], packages[2]) else {
            return None;
        };
        let contexts: Option<Vec<_>> = keys
            .iter()
            .enumerate()
            .map(|(side, key)| {
                let cache_key = (side, key.clone());
                self.bindings
                    .entry(cache_key)
                    .or_insert_with(|| {
                        bindings(
                            self.documents[side]?,
                            &mut self.binding_graphs[side],
                            key,
                            self.index.links(side),
                            None,
                        )
                    })
                    .clone()
            })
            .collect();
        let desired = if let Some(contexts) = contexts {
            let ThreeWay::Agreed(patch) = choose(
                hash_in_key(&keys[0]),
                hash_in_key(&keys[1]),
                hash_in_key(&keys[2]),
            ) else {
                return None;
            };
            let mut merged = BTreeMap::new();
            let names: BTreeSet<_> = contexts.iter().flat_map(|c| c.peers.keys()).collect();
            for name in names {
                let values: Vec<_> = contexts
                    .iter()
                    .map(|c| c.peers.get(name).map(String::as_str))
                    .collect();
                let value = if let ThreeWay::Agreed(v) = choose(values[0], values[1], values[2]) {
                    v.map(str::to_owned)
                } else {
                    Some(self.reference(name, values[0]?, values[1]?, values[2]?)?)
                };
                if let Some(value) = value {
                    merged.insert(name.clone(), value);
                }
            }
            let key = if self.documents[..3]
                .iter()
                .flatten()
                .all(|doc| crate::model::schema::is_v13(doc))
            {
                // Preserve provider variants until pruning has determined the
                // final cycles. The v13 reader's key builder applies both
                // settings from the merged document to the surviving graph.
                v13_identity(package, patch, &merged, 1000, |_, _| false)
            } else {
                let style = contexts.iter().filter_map(|c| c.hash).max();
                let flat = contexts.iter().any(|c| c.flat);
                let encoding = contexts
                    .iter()
                    .map(|c| c.linked_peer_encoding)
                    .max()
                    .expect("input contexts");
                encode(
                    package,
                    patch,
                    &merged,
                    style,
                    flat,
                    self.linked_peer_encoding.unwrap_or(encoding),
                )
            };
            Some((key, merged))
        } else {
            None
        };
        let records: Option<Vec<_>> = self
            .documents
            .iter()
            .zip(keys)
            .map(|(d, k)| (*d)?.get("snapshots")?.get(k))
            .collect();
        let records = records?;
        if packages.iter().any(|p| *p != package)
            || keys.iter().any(|k| hash_in_key(k) != hash_in_key(&keys[0]))
        {
            let (desired_key, peers) = desired?;
            let mut rebound = None;
            for (side, source) in packages.iter().enumerate() {
                if *source == package && hash_in_key(&keys[side]) == hash_in_key(&desired_key) {
                    let key = self.rebind(side, &keys[side], &peers, &BTreeMap::new())?;
                    if rebound.as_ref().is_some_and(|previous| *previous != key) {
                        return None;
                    }
                    rebound = Some(key);
                }
            }
            return rebound;
        }
        let merged = self.value(None, Some(records[0]), Some(records[1]), Some(records[2]))??;
        if let Some((key, bindings)) = desired {
            Self::check_bindings(
                self.documents.into_iter().flatten(),
                package,
                &bindings,
                &merged,
            )?;
            if let Some(existing) = self.generated.get(&key) {
                if existing != &merged {
                    return None;
                }
            } else {
                self.generated.insert(key.clone(), merged);
            }
            Some(key)
        } else {
            // Opaque peer hashes are identities, not strings to splice. Reuse
            // an existing identity only when its entire instance matches.
            let matches: BTreeSet<_> = self
                .release_candidates(pin::PackageKey::from_record(package))?
                .iter()
                .filter(|(_, v)| **v == merged)
                .map(|(k, _)| *k)
                .collect();
            if matches.len() != 1 {
                return None;
            }
            Some(matches.first()?.as_str().to_owned())
        }
    }

    // A cyclic provider may keep its short key while its return edge still
    // points to a parent from one branch. Redirect only witnessed replacements
    // of that exact parent when all owners of the provider agree.
    pub(crate) fn close_cycles(&self, doc: &mut Value) {
        let mut replacements = BTreeMap::<_, BTreeSet<_>>::new();
        for ((b, o, t), target) in &self.cache {
            if let Some(target) = target {
                for previous in [b, o, t] {
                    if previous != target && pin::package_key(previous) == pin::package_key(target)
                    {
                        replacements
                            .entry(previous.as_str())
                            .or_default()
                            .insert(target.as_str());
                    }
                }
            }
        }
        if replacements.is_empty() {
            return;
        }
        let cycles = graph::PeerCycles::default();
        let snapshots = graph::section(doc, "snapshots");
        let mut pending = BTreeMap::<_, Vec<_>>::new();
        for (key, record) in snapshots.into_iter().flatten() {
            for (group, name, value) in graph::dep_edges(record) {
                let Some(raw) = value.as_str().filter(|r| r.contains('(')) else {
                    continue;
                };
                let previous = graph::snapshot_key(name, raw, snapshots);
                if let Some(targets) = replacements.get(previous.as_str())
                    && cycles.binding(doc, key, name, &previous)
                {
                    pending
                        .entry(key.as_str())
                        .or_default()
                        .push((group, name, targets));
                }
            }
        }
        let mut owners = BTreeMap::<_, BTreeSet<_>>::new();
        graph::for_each_snapshot_owner(doc, &pending.keys().copied().collect(), |key, id| {
            owners.entry(key).or_default().insert(id);
        });
        let mut updates = Vec::new();
        for (key, ids) in owners {
            for &(group, name, targets) in &pending[key] {
                let selected = ids
                    .iter()
                    .map(|id| {
                        graph::DEPENDENCIES
                            .into_iter()
                            .find_map(|g| doc["importers"][id][g][name]["version"].as_str())
                    })
                    .collect::<BTreeSet<_>>();
                if let Some(Some(raw)) = selected.first()
                    && selected.len() == 1
                    && targets.contains(graph::snapshot_key(name, raw, snapshots).as_str())
                {
                    updates.push((key.to_owned(), group, name.clone(), (*raw).to_owned()));
                }
            }
        }
        for (key, group, name, raw) in updates {
            doc["snapshots"][key][group][name] = raw.into();
        }
    }

    // Snapshot maps merge by dependency edge; flags remain ordinary three-way
    // values. Each recursive reference is memoized across workspace consumers.
    pub fn value(
        &mut self,
        field: Option<&str>,
        b: Option<&Value>,
        o: Option<&Value>,
        t: Option<&Value>,
    ) -> Option<Option<Value>> {
        if let ThreeWay::Agreed(v) = choose(b, o, t) {
            return Some(v.cloned());
        }
        if field == Some("transitivePeerDependencies") {
            let arrays: Option<Vec<_>> = [b, o, t]
                .into_iter()
                .map(|v| match v {
                    None => Some(BTreeSet::new()),
                    Some(v) => v
                        .as_array()?
                        .iter()
                        .map(Value::as_str)
                        .collect::<Option<BTreeSet<_>>>(),
                })
                .collect();
            let arrays = arrays?;
            let names: BTreeSet<_> = arrays.iter().flat_map(|s| s.iter().copied()).collect();
            let selected: Vec<_> = names
                .into_iter()
                .filter(|n| {
                    let [b, o, t] = [
                        arrays[0].contains(n),
                        arrays[1].contains(n),
                        arrays[2].contains(n),
                    ];
                    if o == t || t == b { o } else { t }
                })
                .map(|s| Value::String(s.into()))
                .collect();
            return Some(Some(Value::Array(selected)));
        }
        if let (Some(o), Some(t)) = (o.and_then(Value::as_object), t.and_then(Value::as_object)) {
            let b = b.and_then(Value::as_object);
            let names: BTreeSet<_> = b
                .into_iter()
                .flat_map(|m| m.keys())
                .chain(o.keys())
                .chain(t.keys())
                .collect();
            let mut result = serde_json::Map::new();
            for name in names {
                let values = [b.and_then(|m| m.get(name)), o.get(name), t.get(name)];
                let v = if matches!(field, Some("dependencies" | "optionalDependencies")) {
                    if let ThreeWay::Agreed(v) = choose(values[0], values[1], values[2]) {
                        v.cloned()
                    } else {
                        Some(Value::String(self.reference(
                            name,
                            values[0]?.as_str()?,
                            values[1]?.as_str()?,
                            values[2]?.as_str()?,
                        )?))
                    }
                } else {
                    self.value(Some(name), values[0], values[1], values[2])?
                };
                if let Some(v) = v {
                    result.insert(name.clone(), v);
                }
            }
            return Some(Some(Value::Object(result)));
        }
        None
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn opaque_peer_identity_reuses_only_a_unique_witness_for_the_merged_instance() {
        // These legacy suffixes are syntactically valid hashes but their peer
        // bindings are unavailable. Independent ordinary changes can still
        // share an already recorded exact instance; guessing a hash is unsafe.
        let key = |c: &str| format!("1.0.0({})", c.repeat(32));
        let [base, ours, theirs, witness, alternate] = ["a", "b", "c", "d", "e"].map(key);
        let document = |reference: &str, x: &str, y: &str| {
            json!({
                "packages":{"plugin@1.0.0":{}},
                "snapshots":{
                    (format!("plugin@{reference}")):{"dependencies":{"x":x,"y":y}},
                    "x@1.0.0":{},"x@2.0.0":{},"y@1.0.0":{},"y@2.0.0":{}
                }
            })
        };
        let b = document(&base, "1.0.0", "1.0.0");
        let o = document(&ours, "2.0.0", "1.0.0");
        let mut t = document(&theirs, "1.0.0", "2.0.0");
        let expected = json!({"dependencies":{"x":"2.0.0","y":"2.0.0"}});
        let merge = |t: &Value| {
            Merger::new([Some(&b), Some(&o), Some(t)]).reference("plugin", &base, &ours, &theirs)
        };
        assert_eq!(merge(&t), None);
        t["snapshots"][format!("plugin@{witness}")] = expected.clone();
        assert_eq!(merge(&t).as_deref(), Some(witness.as_str()));
        t["snapshots"][format!("plugin@{alternate}")] = expected;
        assert_eq!(
            merge(&t),
            None,
            "identical bodies do not disambiguate two opaque identities"
        );
    }
}
