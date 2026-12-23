//! Track newly exposed optional peers through the paths actually selected.
use std::collections::{BTreeMap, BTreeSet};

use super::instance;
use crate::resolve::published::PriorInstances;
use crate::{
    DocumentKind, Lockfile, Value,
    model::{graph, patch, pin},
};

#[derive(Default)]
pub(super) struct ReleaseChanges(BTreeMap<[String; 5], bool>);

impl ReleaseChanges {
    pub(super) fn record(
        &mut self,
        parent: &str,
        group: &str,
        name: &str,
        old: &str,
        new: &str,
        improved: bool,
    ) {
        fn artifact(key: &str) -> String {
            let release = pin::package_key(key);
            match patch::hash_in_key(key) {
                Some(hash) => format!("{release}(patch_hash={hash})"),
                None => release.into(),
            }
        }
        self.0.insert(
            [
                artifact(parent),
                group.into(),
                name.into(),
                artifact(old),
                artifact(new),
            ],
            improved,
        );
    }
}

pub(crate) struct Assignment {
    names: BTreeSet<String>,
    pub(super) versions: BTreeSet<(String, String)>,
    changes: ReleaseChanges,
    local: bool,
}

impl Assignment {
    pub(super) fn new(
        names: BTreeSet<String>,
        changes: ReleaseChanges,
        local: bool,
        versions: BTreeSet<(String, String)>,
    ) -> Self {
        Self {
            names,
            versions,
            changes,
            local,
        }
    }
    pub(super) fn complete(&self) -> bool {
        self.changes.0.values().all(|improved| *improved)
    }
    pub(super) fn local(&self) -> bool {
        self.local && (!self.names.is_empty() || !self.versions.is_empty())
    }
}

pub(crate) fn apply(
    result: &mut Lockfile,
    donor: &Lockfile,
    choices: &[(Assignment, crate::Conflict)],
) -> bool {
    let doc = result.project().expect("assembled project");
    let installed = donor.project().expect("installed project");
    let live = graph::reachable_snapshots_from(
        doc,
        graph::section(doc, "importers").into_iter().flatten(),
    );
    let mut improved = BTreeSet::new();
    let mut roots: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (scope, c) in choices {
        let parent = c.path[1].as_str();
        if !live.contains(parent) {
            continue;
        }
        let chosen = c.theirs.as_ref().expect("selected shared snapshot");
        if !graph::same_snapshot(chosen, &doc["snapshots"][parent]) {
            return false;
        }
        improved.extend(scope.changes.0.iter().filter_map(|(r, ok)| ok.then_some(r)));
        for name in &scope.names {
            roots.entry(name).or_default().insert(parent);
        }
    }
    if choices.iter().any(|(scope, c)| {
        live.contains(c.path[1].as_str()) && scope.changes.0.keys().any(|r| !improved.contains(r))
    }) {
        return false;
    }
    let prior = PriorInstances::new(installed);
    let mut additions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, selected) in roots {
        if ![result, donor].into_iter().all(|lock| {
            let source = lock.project().expect("project");
            super::group::no_provider(source, name)
                && lock
                    .peer_selections(DocumentKind::Project)
                    .into_iter()
                    .flat_map(|s| s.values())
                    .all(|p| !p.contains_key(name))
        }) {
            return false;
        }
        let affected = graph::affected_by(doc, |k| selected.contains(k));
        let witnesses = graph::affected_by(installed, |k| selected.contains(k));
        for key in affected.iter().filter(|k| live.contains(k.as_str())) {
            let release = pin::package_key(key);
            let record = &doc["snapshots"][key];
            if !graph::same_package(&doc["packages"][release], &installed["packages"][release]) {
                return false;
            }
            let edges: Vec<_> = graph::dep_edges(record)
                .filter_map(|(group, alias, raw)| {
                    let child = instance(doc, alias, raw.as_str()?)?;
                    affected.contains(child).then_some((group, alias, child))
                })
                .collect();
            let mut seen = None;
            for (witness, body) in prior.sources(key).filter(|(w, _)| witnesses.contains(*w)) {
                if !edges.iter().all(|(group, alias, key)| {
                    body[*group][*alias]
                        .as_str()
                        .and_then(|v| instance(installed, alias, v))
                        .is_some_and(|child| {
                            witnesses.contains(child)
                                && pin::package_key(child) == pin::package_key(key)
                                && patch::hash_in_key(child) == patch::hash_in_key(key)
                        })
                }) {
                    continue;
                }
                let has = graph::transitive(&installed["snapshots"][witness]).any(|n| n == name);
                if seen.is_some_and(|previous| previous != has) {
                    return false;
                }
                seen = Some(has);
            }
            let Some(propagates) = seen else { return false };
            if propagates && !graph::transitive(record).any(|n| n == name) {
                additions
                    .entry(key.clone())
                    .or_default()
                    .insert(name.to_owned());
            }
        }
    }
    // Only the donor's witnessed propagation is copied. Other optional peers
    // keep their assignments and unbound names do not rekey a snapshot.
    if !additions.is_empty() {
        let doc = result
            .document_mut(DocumentKind::Project)
            .expect("assembled project");
        for (key, mut added) in additions {
            let body = &mut doc["snapshots"][key];
            added.extend(graph::transitive(body).map(str::to_owned));
            body["transitivePeerDependencies"] =
                Value::Array(added.into_iter().map(Value::from).collect());
        }
    }
    true
}
