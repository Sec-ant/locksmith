//! Retry a shared-parent disagreement only when the actual assembled graph
//! recovers the witnessed immutable subtree and offers no binding to the
//! optional peer on any path adopting it.
use super::{Contexts, group, instance};
use crate::{
    Conflict, ConflictKind, DocumentKind, Lockfile, Value,
    model::{graph, pin, schema},
    resolve::locked_subtree,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

struct Parent {
    names: BTreeSet<String>,
    edges: BTreeMap<(String, String), (String, String)>,
}
pub(crate) struct OptionalParents(BTreeMap<String, Parent>);

impl OptionalParents {
    pub(crate) fn from_conflicts(locks: [&Lockfile; 2], conflicts: &[Conflict]) -> Option<Self> {
        let [base, installed] = locks.map(|l| l.project().expect("ordinary project"));
        let mut contexts = Contexts::new(locks);
        let mut parents = BTreeMap::new();
        for conflict in conflicts {
            let key = match conflict.path.as_slice() {
                [section, key]
                    if section == "snapshots"
                        && conflict.document == DocumentKind::Project
                        && conflict.kind == ConflictKind::SharedDependency
                        && locks[0].same_project_peers(locks[1], key) =>
                {
                    key
                }
                _ => return None,
            };
            let before = &base["snapshots"][key];
            let chosen = conflict.theirs.as_ref()?;
            if !graph::same_snapshot(conflict.ours.as_ref()?, before) {
                return None;
            }
            let mut aligned = chosen.clone();
            if let Some(names) = before.get("transitivePeerDependencies") {
                aligned["transitivePeerDependencies"] = names.clone();
            } else {
                aligned
                    .as_object_mut()?
                    .remove("transitivePeerDependencies");
            }
            let mut proposal = Parent {
                names: BTreeSet::new(),
                edges: BTreeMap::new(),
            };
            if !graph::matching_snapshot_edges(before, &aligned, |group, name, old, new| {
                if old == new {
                    return true;
                }
                if installed["snapshots"][key][group][name] != new {
                    return false;
                }
                let Some((a, b)) = instance(base, name, old).zip(instance(installed, name, new))
                else {
                    return false;
                };
                let Some(names) = contexts.optional_only_transition(key, name, a, b) else {
                    return false;
                };
                proposal.names.extend(names);
                proposal.edges.insert(
                    (group.to_owned(), name.to_owned()),
                    (a.to_owned(), b.to_owned()),
                );
                true
            }) || proposal.edges.is_empty()
            {
                return None;
            }
            let a: BTreeSet<_> = graph::transitive(before).collect();
            let b: BTreeSet<_> = graph::transitive(chosen).collect();
            if !a
                .symmetric_difference(&b)
                .all(|n| proposal.names.contains(*n))
            {
                return None;
            }
            parents.insert(key.to_owned(), proposal);
        }
        (!parents.is_empty()).then_some(Self(parents))
    }

    pub(super) fn allows(
        &self,
        parent: &str,
        group: &str,
        name: &str,
        old: &str,
        new: &str,
    ) -> bool {
        self.0.get(parent).is_some_and(|p| {
            p.edges
                .iter()
                .any(|((g, n), (a, b))| g == group && n == name && a == old && b == new)
        })
    }

    pub(crate) fn accepts(&self, locks: [&Lockfile; 3], inherit_root: bool) -> bool {
        let [base, installed, out] = locks.map(|l| l.project().expect("ordinary project"));
        let [mut prior, mut native, mut result] = locks.map(Scope::new);
        let mut verified = HashSet::new();
        for (key, parent) in &self.0 {
            if !locked_subtree::immutable_subtree(locks[2], locks[0], key, &mut verified) {
                return false;
            }
            for name in &parent.names {
                if prior.clear(key, name, inherit_root).is_none()
                    || native.clear(key, name, inherit_root).is_none()
                {
                    return false;
                }
                let Some(ancestors) = result.clear(key, name, inherit_root) else {
                    return false;
                };
                let exposes = |doc: &Value, k: &str| {
                    graph::transitive(&doc["snapshots"][k]).any(|n| n == name)
                };
                if exposes(base, key) == exposes(installed, key) {
                    continue;
                }
                // A changed inherited interface must come from a real input at
                // every affected ancestor. A newly introduced parent may keep its
                // native interface if the final children still witness it.
                for ancestor in ancestors {
                    if base["snapshots"].get(ancestor).is_some() {
                        if exposes(out, ancestor) != exposes(base, ancestor) {
                            return false;
                        }
                        if exposes(installed, ancestor) != exposes(base, ancestor)
                            && !locked_subtree::immutable_subtree(
                                locks[2],
                                locks[0],
                                ancestor,
                                &mut verified,
                            )
                        {
                            return false;
                        }
                    } else if exposes(out, ancestor)
                        && !result
                            .contexts
                            .only_missing_optional(1, ancestor, name, false)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

struct Scope<'a> {
    doc: &'a Value,
    index: graph::ReverseOwners<'a>,
    consumers: HashMap<String, Vec<&'a str>>,
    contexts: Contexts<'a>,
}
impl<'a> Scope<'a> {
    fn new(lock: &'a Lockfile) -> Self {
        let doc = lock.project().expect("ordinary project");
        let projects = graph::LinkedProjects::new(doc.get("importers"));
        let local_project = |id: &str, alias: &str, value: &Value| {
            let reference = pin::ImporterReference::from_record(value)?;
            let (from, path) = if let Some(path) = reference.link_path() {
                (id, path)
            } else {
                let key = instance(doc, alias, reference.as_str())?;
                (
                    ".",
                    doc["packages"][pin::package_key(key)]["resolution"]["directory"].as_str()?,
                )
            };
            Some(projects.resolve(from, path))
        };
        let mut consumers: HashMap<_, Vec<_>> = HashMap::new();
        for (id, record) in graph::section(doc, "importers").into_iter().flatten() {
            for field in schema::DEPENDENCY_GROUPS {
                for (alias, value) in graph::section(record, field).into_iter().flatten() {
                    if let Some(member) = local_project(id, alias, value) {
                        consumers.entry(member).or_default().push(id.as_str());
                    }
                }
            }
        }
        Self {
            doc,
            index: graph::ReverseOwners::with_selections(
                doc,
                lock.peer_selections(DocumentKind::Project),
            ),
            consumers,
            contexts: Contexts::new([lock, lock]),
        }
    }

    fn clear(&mut self, parent: &str, name: &str, inherit_root: bool) -> Option<BTreeSet<&'a str>> {
        if inherit_root && group::importer_provides(&self.doc["importers"]["."], name) {
            return None;
        }
        let mut pending = vec![
            graph::section(self.doc, "snapshots")?
                .get_key_value(parent)?
                .0
                .as_str(),
        ];
        let mut keys = BTreeSet::new();
        let mut ids = HashSet::new();
        while let Some(key) = pending.pop() {
            if !keys.insert(key) {
                continue;
            }
            let pkg = pin::package_key(key);
            let meta = &self.doc["packages"][pkg];
            let body = &self.doc["snapshots"][key];
            if pin::package_parts(pkg).is_some_and(|(actual, _)| actual == name)
                || meta["name"] == name
                || graph::dep_edges(body).any(|(_, alias, v)| group::provides(alias, v, name))
                || self
                    .contexts
                    .merger
                    .selected_peers(0, key)
                    .and_then(|p| p.bindings)
                    .is_some_and(|b| b.contains_key(name))
                || (graph::peer_names(self.doc, meta, body).contains(name)
                    && self
                        .contexts
                        .bindings(0, key)
                        .is_none_or(|b| b.contains_key(name)))
            {
                return None;
            }
            ids.extend(self.index.importers_of(key));
            pending.extend(self.index.parents_of(key));
        }
        let mut pending: Vec<_> = ids.iter().copied().collect();
        while let Some(id) = pending.pop() {
            if group::importer_provides(&self.doc["importers"][id], name) {
                return None;
            }
            for &consumer in self.consumers.get(id).into_iter().flatten() {
                if ids.insert(consumer) {
                    pending.push(consumer);
                }
            }
        }
        (!ids.is_empty()).then_some(keys)
    }
}
