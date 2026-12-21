//! Ordinary dependencies can form a cycle between a wrapper and its implementation.
//! An exact importer upgrade can move the two together when both installations
//! recorded the same sharing and the final graph has no independent incoming edge.
use super::{Contexts, instance, registry_instance, same_artifact};
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{config::ResolutionCompatibility, graph, manifest::Overrides, patch, pin, schema},
    peer::{
        self,
        range::{PeerRange, PeerVersionMatching},
    },
    resolve::platform::{self, WorkspaceProjects},
};
use std::collections::BTreeSet;

type Roots = BTreeSet<(String, &'static str)>;

pub(crate) struct RootCycle {
    wrapper: String,
    implementation: String,
    roots: Roots,
    inherit_root_peers: bool,
}

impl RootCycle {
    pub(crate) fn recorded(
        locks: [&Lockfile; 2],
        wrapper: &str,
        previous: &Value,
        chosen: &Value,
        configs: [&WorkspaceConfig; 2],
        projects: &WorkspaceProjects<'_>,
    ) -> Option<Self> {
        let docs = locks.map(|l| l.project().expect("checked project"));
        let bodies = docs.map(|d| &d["snapshots"][wrapper]);
        if !graph::same_snapshot(previous, bodies[0])
            || !graph::same_snapshot(chosen, bodies[1])
            || !locks[0].same_project_peers(locks[1], wrapper)
            || !same_artifact(docs, wrapper, wrapper)
        {
            return None;
        }
        let (name, owner_version) = pin::package_parts(pin::package_key(wrapper))?;
        let mut edges = graph::dep_edges(bodies[0]);
        let ("dependencies", alias, raw) = edges.next()? else {
            return None;
        };
        if edges.next().is_some()
            || !graph::matching_snapshot_edges(bodies[0], bodies[1], |_, _, _, _| true)
        {
            return None;
        }
        let old = instance(docs[0], alias, raw.as_str()?)?;
        let new = instance(docs[1], alias, bodies[1]["dependencies"][alias].as_str()?)?;
        let [old_release, new_release] = [old, new].map(pin::package_key);
        if old_release == new_release || patch::hash_in_key(old) != patch::hash_in_key(new) {
            return None;
        }
        let compatibility =
            ResolutionCompatibility::for_documents(configs[0], configs[1], docs[0], docs[1]);
        let rules = [0, 1].map(|i| Overrides::new(docs[i], configs[i]));
        if !rules[0].same_applicable_rules(&rules[1], alias, name, owner_version)
            || ![wrapper, old_release, new_release]
                .into_iter()
                .all(|k| compatibility.unchanged(k))
        {
            return None;
        }
        for (i, key) in [old, new].into_iter().enumerate() {
            let doc = docs[i];
            let (implementation, _) = registry_instance(doc, key, configs[i])?;
            let package = &doc["packages"][pin::package_key(key)];
            if alias != implementation
                || graph::declares_peer(doc, &doc["packages"][pin::package_key(wrapper)], alias)
                || graph::declares_peer(doc, package, name)
                || doc["snapshots"][key]["dependencies"][name]
                    .as_str()
                    .and_then(|r| instance(doc, name, r))
                    != Some(wrapper)
            {
                return None;
            }
        }
        let mut contexts = Contexts::new(locks);
        if contexts.bindings(0, old)? != contexts.bindings(1, new)?
            || !satisfied_peers(locks[1], new, configs[1])
        {
            return None;
        }
        let mut owners = graph::SourceOwnership::new(docs[1]);
        if !platform::accepts_with((docs[0], old), (docs[1], new), |ranges| {
            // paired_roots below requires this exact implementation directly in
            // every required importer group using the wrapper. matches checks it again.
            projects.admits(&mut owners, wrapper, ranges)
                || platform::paired_engine_covers(docs[1], new_release, ranges)
        }) {
            return None;
        }
        let before = paired_roots(locks[0], wrapper, old)?;
        let roots = paired_roots(locks[1], wrapper, new)?;
        (before == roots).then(|| Self {
            wrapper: wrapper.into(),
            implementation: new.into(),
            roots,
            inherit_root_peers: configs[1].resolution.workspace_root_peers,
        })
    }

    pub(crate) fn matches(&self, result: &Lockfile, donor: &Lockfile) -> bool {
        let docs = [result, donor].map(|l| l.project().expect("assembled project"));
        let keys = [&self.wrapper, &self.implementation];
        if !keys.into_iter().all(|k| {
            same_artifact(docs, k, k)
                && result.same_project_peers(donor, k)
                && graph::same_snapshot(&docs[0]["snapshots"][k], &docs[1]["snapshots"][k])
        }) || paired_roots(result, &self.wrapper, &self.implementation).as_ref()
            != Some(&self.roots)
        {
            return false;
        }
        let names = keys
            .into_iter()
            .flat_map(|k| {
                graph::peer_names(
                    docs[1],
                    &docs[1]["packages"][pin::package_key(k)],
                    &docs[1]["snapshots"][k],
                )
            })
            .map(str::to_owned)
            .collect();
        self.roots.iter().all(|(id, _)| {
            let scopes = docs.map(|d| {
                peer::peer_provider_subset(&d["importers"], id, self.inherit_root_peers, &names)
            });
            scopes[0] == scopes[1]
        })
    }
}

fn paired_roots(lock: &Lockfile, wrapper: &str, implementation: &str) -> Option<Roots> {
    let doc = lock.project()?;
    let reverse =
        graph::ReverseOwners::with_selections(doc, lock.peer_selections(DocumentKind::Project));
    if reverse.parents_of(wrapper).any(|p| p != implementation)
        || reverse.parents_of(implementation).any(|p| p != wrapper)
    {
        return None;
    }
    let (name, version) = pin::package_parts(pin::package_key(implementation))?;
    let mut roots = BTreeSet::new();
    let ids = reverse
        .importers_of(wrapper)
        .chain(reverse.importers_of(implementation))
        .collect::<BTreeSet<_>>();
    for id in ids {
        for group in schema::DEPENDENCY_GROUPS {
            let mut pair = [false; 2];
            for (alias, entry) in graph::section(&doc["importers"][id], group)
                .into_iter()
                .flatten()
            {
                let target = entry["version"]
                    .as_str()
                    .and_then(|r| instance(doc, alias, r));
                if target == Some(wrapper) {
                    pair[0] = true;
                } else if target == Some(implementation) {
                    if alias != name || entry["specifier"].as_str() != Some(version) {
                        return None;
                    }
                    pair[1] = true;
                }
            }
            if pair[0] || pair[1] {
                if pair != [true, true] || group == "optionalDependencies" {
                    return None;
                }
                roots.insert((id.to_owned(), group));
            }
        }
    }
    (!roots.is_empty()).then_some(roots)
}

fn satisfied_peers(lock: &Lockfile, key: &str, config: &WorkspaceConfig) -> bool {
    let doc = lock.project().expect("checked project");
    let body = &doc["snapshots"][key];
    let package = &doc["packages"][pin::package_key(key)];
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    graph::direct_peer_names(doc, package, body).all(|name| {
        let Some((_, raw)) = graph::dependency(body, name) else {
            return package["peerDependenciesMeta"][name]["optional"] == true;
        };
        let Some((target, version)) =
            instance(doc, name, raw).and_then(|k| pin::package_parts(pin::package_key(k)))
        else {
            return false;
        };
        let selected = graph::SelectedPeers {
            snapshot: body,
            bindings: lock
                .peer_selections(DocumentKind::Project)
                .and_then(|t| t.get(key)),
        };
        let direct = if schema::is_v13(doc) {
            selected.direct(name) == Some(true)
        } else {
            matches!(
                crate::resolve::published::verified_peer_binding(key, name, Some(raw), || None),
                Ok(true)
            )
        };
        direct
            && version.parse().is_ok_and(|provider| {
                package["peerDependencies"][name]
                    .as_str()
                    .is_some_and(|range| {
                        if let Some(alias) = range.strip_prefix("npm:") {
                            pin::package_parts(alias) == Some((target, version))
                        } else {
                            name == target && PeerRange::new(range, mode).accepts(&provider)
                        }
                    })
            })
    })
}
