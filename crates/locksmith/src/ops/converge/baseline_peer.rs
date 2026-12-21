//! Check a missing baseline provider before its closure is added to the result.

use crate::{
    Value, WorkspaceConfig,
    model::{graph, manifest, pin},
    peer,
};
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

pub(super) struct BaselinePeer<'a> {
    rules: [manifest::Overrides<'a>; 2],
    changed_catalog_names: HashSet<&'a str>,
    baseline: &'a Value,
    recorded: &'a Value,
    blocked: OnceCell<BTreeSet<String>>,
}

impl<'a> BaselinePeer<'a> {
    pub(super) fn new(
        [before, after]: [&'a WorkspaceConfig; 2],
        baseline: &'a Value,
        staged: &'a Value,
        recorded: &'a Value,
    ) -> Option<Self> {
        if baseline.get("patchedDependencies") != staged.get("patchedDependencies") {
            return None;
        }
        let mut changed_catalog_names = HashSet::new();
        let mut comparison = Cow::Borrowed(before);
        if before.catalogs != after.catalogs {
            if baseline.get("patchedDependencies") != recorded.get("patchedDependencies") {
                return None;
            }
            comparison.to_mut().catalogs.clone_from(&after.catalogs);
            for (catalog, entries) in before.catalogs.iter().chain(&after.catalogs) {
                let earlier = before.catalogs.get(catalog);
                let later = after.catalogs.get(catalog);
                changed_catalog_names.extend(
                    entries
                        .keys()
                        .filter(|name| {
                            earlier.and_then(|m| m.get(*name)) != later.and_then(|m| m.get(*name))
                        })
                        .map(String::as_str),
                );
            }
        }
        comparison
            .same_resolution_configuration(after)
            .then(|| Self {
                rules: [
                    manifest::Overrides::new(baseline, before),
                    manifest::Overrides::new(staged, after),
                ],
                changed_catalog_names,
                baseline,
                recorded,
                blocked: OnceCell::new(),
            })
    }

    pub(super) fn admits(&self, key: &str) -> bool {
        let release = pin::package_key(key);
        let package = &self.baseline["packages"][release];
        let Some((name, version)) = pin::manifest_identity(release, package) else {
            return false;
        };
        self.rules[0].same_parent_rules(&self.rules[1], name, version)
            && (self.changed_catalog_names.is_empty()
                || !self
                    .blocked
                    .get_or_init(|| self.affected_closures())
                    .contains(key))
    }

    fn affected_closures(&self) -> BTreeSet<String> {
        let installed: HashSet<_> = graph::reachable_snapshots_from(
            self.recorded,
            graph::section(self.recorded, "importers")
                .into_iter()
                .flatten(),
        )
        .into_iter()
        .map(|key| pin::package_key(key.into_str()))
        .collect();
        graph::affected_by(self.baseline, |key| {
            let release = pin::package_key(key);
            let package = &self.baseline["packages"][release];
            !installed.contains(release)
                || !pin::manifest_identity(release, package)
                    .is_some_and(|(name, _)| self.catalog_independent(key, release, name, package))
        })
    }

    fn catalog_independent(&self, key: &str, release: &str, name: &str, package: &Value) -> bool {
        let changed = &self.changed_catalog_names;
        let snapshot = &self.baseline["snapshots"][key];
        !changed.contains(name)
            && package["resolution"]["integrity"].is_string()
            && graph::same_package(package, &self.recorded["packages"][release])
            && !graph::dep_edges(snapshot).any(|(_, alias, reference)| {
                changed.contains(alias.as_str())
                    || changed.contains(
                        peer::canonical_binding(
                            alias,
                            reference.as_str().expect("checked reference"),
                        )
                        .0,
                    )
            })
            && !graph::transitive(snapshot).any(|name| changed.contains(name))
            && !["peerDependencies", "peerDependenciesMeta", "specifiers"]
                .into_iter()
                .any(|field| {
                    graph::section(package, field)
                        .into_iter()
                        .flatten()
                        .any(|(name, _)| changed.contains(name.as_str()))
                })
    }
}
