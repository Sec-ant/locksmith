//! Reuse a complete installed root when an independently named workspace child
//! selects the same release and restores a required peer on that child.
use super::super::{instance, registry_instance};
use crate::{
    Conflict, DocumentKind, Lockfile, PeerVersionMatching, Value, WorkspaceConfig,
    model::{
        catalog, graph,
        manifest::{OverrideTarget, Overrides},
        patch, pin, schema,
    },
    peer,
    resolve::{
        WorkspaceProjects,
        locked_subtree::immutable_subtree,
        platform,
        published::verified_peer_binding,
        required_peers::{self, PeerChecks},
    },
};
use std::{cell::OnceCell, collections::HashSet};

struct Child<'a> {
    alias: &'a str,
    old: &'a str,
    new: &'a str,
    package: &'a str,
}

fn changed_child<'a>(
    [base, installed]: [&'a Lockfile; 2],
    key: &str,
    config: &WorkspaceConfig,
) -> Option<Child<'a>> {
    let docs = [base, installed].map(|lock| lock.project().expect("checked project"));
    let [a, b] = docs.map(|doc| &doc["snapshots"][key]);
    let package = pin::package_key(key);
    let metadata = &docs[0]["packages"][package];
    if !super::same_artifact(docs, key, key) || !base.same_project_peers(installed, key) {
        return None;
    }
    let mut child = None;
    let mut unchanged = HashSet::new();
    let matches = graph::matching_snapshot_edges(a, b, |group, alias, before, after| {
        if before == after {
            return instance(docs[0], alias, before).is_some_and(|old| {
                Some(old) == instance(docs[1], alias, after)
                    && immutable_subtree(base, installed, old, &mut unchanged)
            });
        }
        if child.is_some()
            || group != "dependencies"
            || graph::declares_peer(docs[0], metadata, alias)
            || graph::transitive(a).any(|forwarded| forwarded == alias)
            || base
                .project_peer_selection(key)
                .is_some_and(|roles| roles.contains_key(alias))
        {
            return false;
        }
        let Some(old) = instance(docs[0], alias, before) else {
            return false;
        };
        let Some(new) = instance(docs[1], alias, after) else {
            return false;
        };
        let [Some((left, _)), Some((right, _))] =
            [0, 1].map(|i| registry_instance(docs[i], [old, new][i], config))
        else {
            return false;
        };
        if left != right
            || pin::package_key(old) == pin::package_key(new)
            || patch::hash_in_key(old) != patch::hash_in_key(new)
        {
            return false;
        }
        child = Some(Child {
            alias,
            old,
            new,
            package: right,
        });
        true
    });
    matches.then_some(child).flatten()
}

// The two releases load the same bound peer. A new declaration must admit
// that physical provider where the old declaration, including its policy, did not.
fn fixes_peer(
    [base, installed]: [&Lockfile; 2],
    child: &Child<'_>,
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> bool {
    let locks = [base, installed];
    let docs = locks.map(|l| l.project().unwrap());
    let keys = [child.old, child.new];
    let bodies = [0, 1].map(|i| &docs[i]["snapshots"][keys[i]]);
    let packages = [0, 1].map(|i| &docs[i]["packages"][pin::package_key(keys[i])]);
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut merger = None;
    graph::section(packages[1], "peerDependencies")
        .into_iter()
        .flatten()
        .any(|(name, range)| {
            let Some(previous) = packages[0]["peerDependencies"][name].as_str() else {
                return false;
            };
            let wanted = range.as_str().expect("checked peer declaration");
            if previous == wanted
                || packages
                    .iter()
                    .any(|p| p["peerDependenciesMeta"][name]["optional"] == true)
            {
                return false;
            }
            let [Some((_, a)), Some((_, b))] = bodies.map(|body| graph::dependency(body, name))
            else {
                return false;
            };
            let [Some(old), Some(new)] = [0, 1].map(|i| instance(docs[i], name, [a, b][i])) else {
                return false;
            };
            if old != new || !immutable_subtree(base, installed, old, &mut HashSet::new()) {
                return false;
            }
            if !(0..2).all(|i| {
                if schema::is_v13(docs[i]) {
                    return locks[i]
                        .project_peer_selection(keys[i])
                        .and_then(|roles| roles.get(name))
                        == Some(&graph::PeerBinding::Direct);
                }
                verified_peer_binding(keys[i], name, Some([a, b][i]), || {
                    merger
                        .get_or_insert_with(|| {
                            peer::Merger::from_locks(
                                DocumentKind::Project,
                                [Some(base), Some(installed), None],
                            )
                        })
                        .recorded_bindings(i, keys[i])
                        .map(|m| (*m).clone())
                })
                .ok()
                    == Some(true)
            }) {
                return false;
            }
            let release = pin::package_key(new);
            let provider = graph::PeerProvider::from_snapshot(
                name,
                release,
                &docs[1]["packages"][release],
                |id| projects.manifests.get(id).copied(),
            );
            required_peers::accepts(provider, previous, mode) == Some(false)
                && required_peers::accepts(provider, wanted, mode) == Some(true)
                && !config.peer_rules.allows_binding(
                    pin::package_identity(pin::package_key(child.old), packages[0]),
                    name,
                    Some(a),
                    provider.parsed().as_ref(),
                )
        })
}

// Account for every direct user of this instance, including aliases for the
// changed child. Two explicitly different siblings cannot share one parent body.
fn owners_agree(
    docs: [&Value; 3],
    owners: &graph::ReverseOwners<'_>,
    key: &str,
    child: &Child<'_>,
    adopted: &Value,
    projects: &WorkspaceProjects<'_>,
) -> bool {
    let [base, native, output] = docs;
    if owners.parents_of(key).next().is_some() {
        return false;
    }
    let mut witnessed = false;
    for id in owners.importers_of(key) {
        let mut added = false;
        let mut sibling = false;
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(&output["importers"][id], group)
                .into_iter()
                .flatten()
            {
                let raw = entry["version"].as_str().expect("selected importer pin");
                let selected = instance(output, alias, raw);
                let prior = |doc: &Value| {
                    doc["importers"][id][group][alias]["version"]
                        .as_str()
                        .is_some_and(|r| instance(doc, alias, r) == selected)
                };
                if selected == Some(key) {
                    if !prior(native) {
                        return false;
                    }
                    added |= adopted[id][group].get(alias) == Some(entry);
                    continue;
                }
                let package = selected
                    .and_then(|k| pin::package_parts(pin::package_key(k)).map(|(name, _)| name))
                    .or_else(|| {
                        raw.strip_prefix("link:").and_then(|path| {
                            projects
                                .manifests
                                .get(graph::linked_importer(id, path).as_str())?["name"]
                                .as_str()
                        })
                    });
                if alias == child.alias || package == Some(child.package) {
                    if selected != Some(child.new) || !prior(native) {
                        return false;
                    }
                    sibling = true;
                }
            }
        }
        if added && sibling {
            let existing = graph::references(
                &base["importers"][id],
                DocumentKind::Project,
                "importers",
                id,
                true,
                &mut Vec::new(),
            )
            .into_iter()
            .any(|(_, name, raw)| instance(base, name, raw) == Some(key));
            witnessed |= !existing;
        }
    }
    witnessed
}

pub(crate) fn adopt_shared_roots(
    [base, installed, output]: [&Lockfile; 3],
    adopted: &Value,
    conflicts: &[Conflict],
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> bool {
    let docs = [base, installed, output].map(|l| l.project().expect("assembled project"));
    let owners = OnceCell::new();
    let mut live = None;
    let mut certified = HashSet::new();
    let mut checks = PeerChecks::new(docs[0], docs[2], config, projects);
    let rules = Overrides::new(docs[2], config);
    let complete = conflicts.iter().all(|c| {
        // The caller passes only collisions between retained and adopted snapshots.
        let key = &c.path[1];
        if !c
            .ours
            .as_ref()
            .is_some_and(|v| graph::same_snapshot(v, &docs[0]["snapshots"][key]))
            || !c
                .theirs
                .as_ref()
                .is_some_and(|v| graph::same_snapshot(v, &docs[1]["snapshots"][key]))
        {
            return false;
        }
        let Some(child) = changed_child([base, installed], key, config) else {
            return false;
        };
        let release = pin::package_key(key);
        let Some((parent, version)) =
            pin::manifest_identity(release, &docs[2]["packages"][release])
        else {
            return false;
        };
        let overrides = rules.relevant(child.alias, parent, version);
        (overrides.is_empty()
            || OverrideTarget::all_unconditional(&overrides)
                && overrides.iter().all(|rule| {
                    rule.value.as_str().is_some_and(|selector| {
                        catalog::snapshot_selector_matches(
                            docs[2],
                            config,
                            child.alias,
                            selector,
                            docs[2]["snapshots"][key]["dependencies"][child.alias]
                                .as_str()
                                .unwrap(),
                            None,
                        )
                    })
                }))
            && owners_agree(
                docs,
                owners.get_or_init(|| {
                    graph::ReverseOwners::with_selections(
                        docs[2],
                        output.peer_selections(DocumentKind::Project),
                    )
                }),
                key,
                &child,
                adopted,
                projects,
            )
            && immutable_subtree(installed, output, key, &mut certified)
            && fixes_peer([base, installed], &child, config, projects)
            && platform::accepts_with((docs[0], child.old), (docs[2], child.new), |needed| {
                projects.admits(
                    live.get_or_insert_with(|| {
                        graph::SourceOwnership::with_selections(
                            docs[2],
                            output.peer_selections(DocumentKind::Project),
                        )
                    }),
                    key,
                    needed,
                )
            })
    });
    complete
        && certified
            .into_iter()
            .all(|snapshot| checks.accepted(snapshot, &config.peer_rules))
}
