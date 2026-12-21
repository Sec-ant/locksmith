//! Recover a compatible ordinary child when no complete shared parent fits both sources.
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    peer,
    resolve::{WorkspaceProjects, adopted_paths, required_peers::improves_shared_provider},
};
use std::cell::OnceCell;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Alternatives(Vec<Child>);

#[derive(Ord, PartialOrd, Eq, PartialEq)]
struct Child {
    parent: String,
    group: &'static str,
    alias: String,
    installed: String,
}

impl Alternatives {
    pub(super) fn record(
        &mut self,
        parent: &str,
        previous: &Value,
        chosen: &Value,
        sources: [&Lockfile; 2],
    ) {
        let [base, native] = sources.map(|s| s.project().expect("project sources"));
        let package = &native["packages"][pin::package_key(parent)];
        let roles = sources[1]
            .peer_selections(DocumentKind::Project)
            .and_then(|p| p.get(parent));
        for (group, alias, old) in graph::dep_edges(previous) {
            let new = &chosen[group][alias];
            if new == old
                || old != &base["snapshots"][parent][group][alias]
                || new != &native["snapshots"][parent][group][alias]
                || graph::declares_peer(native, package, alias)
                || roles.is_some_and(|r| r.contains_key(alias))
            {
                continue;
            }
            self.0.push(Child {
                parent: parent.to_owned(),
                group,
                alias: alias.to_owned(),
                installed: new.as_str().expect("matching child pin").to_owned(),
            });
        }
    }

    pub(super) fn apply(
        mut self,
        result: &mut Lockfile,
        sources: [&Lockfile; 2],
        config: &WorkspaceConfig,
        projects: &WorkspaceProjects<'_>,
    ) {
        if self.0.is_empty() {
            return;
        }
        let [base, native] = sources.map(|s| s.project().expect("project sources"));
        let out = result.project().expect("assembled project");
        let paths = adopted_paths(base, native, out);
        self.0.retain(|c| paths.contains_key(c.parent.as_str()));
        self.0.sort_unstable();
        let native_scope = Scopes::new(sources[1], config);
        for c in self.0 {
            let out = result.project().expect("assembled project");
            let prior = out["snapshots"][&c.parent][c.group][&c.alias]
                .as_str()
                .expect("retained ordinary child");
            let scope = Scopes::new(result, config);
            let Some(changes) = improves_shared_provider(
                result,
                sources[1],
                &c.alias,
                [prior, &c.installed],
                config,
                projects,
                |name, wanted| {
                    native_scope.all(&c, name, |pin| pin == Some(wanted))
                        && scope.all(&c, name, |pin| pin == Some(wanted))
                },
            ) else {
                continue;
            };
            if changes
                .iter()
                .all(|(name, old, _)| scope.all(&c, name, |pin| pin != Some(old)))
            {
                let out = result
                    .document_mut(DocumentKind::Project)
                    .expect("assembled project");
                out["snapshots"][c.parent][c.group][c.alias] = c.installed.into();
            }
        }
    }
}

struct Scopes<'a> {
    lock: &'a Lockfile,
    paths: OnceCell<graph::ReverseOwners<'a>>,
    inherit_root: bool,
}

impl<'a> Scopes<'a> {
    fn new(lock: &'a Lockfile, config: &WorkspaceConfig) -> Self {
        Self {
            lock,
            paths: OnceCell::new(),
            inherit_root: config.resolution.workspace_root_peers,
        }
    }

    /// Follow every path to this shared parent. An exact binding shadows outer
    /// scopes, while an alias can supply the peer in the absence of a named one.
    fn all(&self, child: &Child, name: &str, test: impl Fn(Option<&str>) -> bool) -> bool {
        let doc = self.lock.project().expect("project source");
        let paths = self.paths.get_or_init(|| {
            graph::ReverseOwners::with_selections(
                doc,
                self.lock.peer_selections(DocumentKind::Project),
            )
        });
        let snapshots = graph::section(doc, "snapshots");
        let mut scratch = String::new();
        let mut admits = |raw: &str| {
            test(
                pin::SnapshotLocator::from_raw(raw)
                    .and_then(|r| schema::resolve_snapshot_record(name, r, snapshots, &mut scratch))
                    .map(|(k, _)| k.into_str()),
            )
        };
        let mut pending = vec![(child.parent.as_str(), None)];
        let mut seen = HashSet::new();
        let mut observed = false;
        while let Some((key, mut alias)) = pending.pop() {
            if !seen.insert((key, alias)) {
                continue;
            }
            let exclude = (key == child.parent).then_some((child.group, child.alias.as_str()));
            if let Some((raw, kind)) = peer::snapshot_binding(doc, key, name, exclude) {
                match kind {
                    peer::BindingName::Exact => {
                        if !admits(&raw) {
                            return false;
                        }
                        observed = true;
                        continue;
                    }
                    peer::BindingName::Alias => alias = Some(admits(&raw)),
                }
            }
            for id in paths.importers_of(key) {
                let supplied = peer::importer_scope(&doc["importers"], id, self.inherit_root);
                let ok = supplied
                    .get(name)
                    .map_or_else(|| alias.unwrap_or_else(|| test(None)), |r| admits(r));
                if !ok {
                    return false;
                }
                observed = true;
            }
            pending.extend(paths.parents_of(key).map(|p| (p, alias)));
        }
        observed
    }
}
