use std::collections::{BTreeSet, HashMap, HashSet};

use super::{WorkspaceProjects, compare, restrictions};
use crate::{
    DependencyVersion, Lockfile, Value, WorkspaceConfig,
    model::{config::ResolutionCompatibility, graph, manifest, patch, pin, schema},
    peer,
    resolve::{locked_subtree::resolved, ordinary::shared::same_artifact},
};

/// A projected root is installed evidence when its changed direct peers follow
/// the actual suppliers of that importer in each source.
pub(crate) fn supplied_peer_change(
    locks: [&Lockfile; 2],
    id: &str,
    group: &str,
    alias: &str,
    configs: [&WorkspaceConfig; 2],
) -> bool {
    let docs = locks.map(|lock| lock.project().expect("checked project"));
    let mut scratch = String::new();
    let [Some(a), Some(b)] = docs.map(|doc| {
        let raw = doc["importers"][id][group][alias]["version"].as_str()?;
        resolved(doc, alias, raw, &mut scratch)
    }) else {
        return false;
    };
    let release = pin::package_key(a);
    if !same_artifact(docs, a, b) {
        return false;
    }
    let bodies = [&docs[0]["snapshots"][a], &docs[1]["snapshots"][b]];
    let scopes = [0, 1].map(|side| {
        peer::importer_scope(
            &docs[side]["importers"],
            id,
            configs[side].resolution.workspace_root_peers,
        )
    });
    let mut changed = false;
    let peers =
        [0, 1].map(|i| graph::direct_peer_names(docs[i], &docs[i]["packages"][release], bodies[i]));
    for name in peers.into_iter().flatten() {
        let raw = bodies.map(|body| graph::dependency(body, name).map(|(_, v)| v));
        let flows = raw.map(|pin| pin.map(|v| peer::canonical_binding(name, v)));
        let wires = [0, 1].map(|i| {
            locks[i]
                .peer_selections(crate::DocumentKind::Project)
                .and_then(|table| table.get([a, b][i]))
                .and_then(|bindings| bindings.get(name))
        });
        if flows[0] == flows[1] {
            if wires[0] != wires[1] {
                return false;
            }
            continue;
        }
        if [0, 1].into_iter().any(|i| {
            flows[i]
                != scopes[i]
                    .get(name)
                    .map(|v| peer::canonical_binding(name, v))
                || raw[i].is_some_and(|reference| {
                    if schema::is_v13(docs[i]) {
                        wires[i] != Some(&graph::PeerBinding::Direct)
                    } else {
                        !matches!(
                            crate::resolve::published::verified_peer_binding(
                                [a, b][i],
                                name,
                                Some(reference),
                                || None
                            ),
                            Ok(true)
                        )
                    }
                })
        }) {
            return false;
        }
        changed = true;
    }
    changed
}

/// The old edge would exclude a concrete Node release supported by the installed
/// group and an adopting project. A retained importer must explicitly pin this
/// same immutable instance in both inputs.
pub(crate) fn preserves_node_support<'c>(
    locks: [&Lockfile; 2],
    mut groups: impl Iterator<Item = (&'c str, &'c Value, &'c Value)>,
    roots: [&Value; 2],
    unchanged: &HashSet<String>,
    projects: &WorkspaceProjects<'_>,
    configs: [&WorkspaceConfig; 2],
    selected_edge: impl Fn(&str, &str, &str, &Value) -> bool,
) -> bool {
    let [base, native] = locks.map(|l| l.project().expect("checked project"));
    let reverse = [std::cell::OnceCell::new(), std::cell::OnceCell::new()];
    let mut immutable = [HashSet::new(), HashSet::new()];
    groups.all(|(key, old, chosen)| {
        if !same_artifact([base, native], key, key) || !locks[0].same_project_peers(locks[1], key) {
            return false;
        }
        for (side, lock) in locks.into_iter().enumerate() {
            let entries = graph::section(lock.project().expect("checked project"), "snapshots")
                .expect("shared snapshot");
            let (root, _) = entries.get_key_value(key).expect("shared snapshot");
            if !crate::resolve::locked_subtree::immutable_subtree(
                lock,
                lock,
                root,
                &mut immutable[side],
            ) {
                return false;
            }
        }
        let before = &base["snapshots"][key];
        let installed = &native["snapshots"][key];
        if !graph::same_snapshot(before, old)
            || !graph::matching_snapshot_edges(old, chosen, |group, name, a, b| {
                a == b || installed[group][name] == b
            })
            || !ordinary_group([base, native], key, configs)
        {
            return false;
        }
        let old_ancestors = ancestors_of(
            base,
            key,
            reverse[0].get_or_init(|| graph::ReverseOwners::through(base, |_, _| true)),
        );
        if !retained_pin(
            [base, native],
            key,
            roots[0],
            unchanged,
            projects,
            &old_ancestors,
        ) {
            return false;
        }
        let prior = restrictions((base, key));
        let fresh = restrictions((native, key));
        // Every previously usable platform must still work with the incoming
        // subtree. A platform-only discrepancy cannot justify a Node recovery.
        let mut owners = graph::SourceOwnership::new(base);
        if !compare(&prior, &fresh, |needed| {
            projects.admits(&mut owners, key, needed)
        }) {
            return false;
        }
        let owners = corresponding_owners([base, native], key, configs);
        let Some(owners) = owners else { return false };
        let mut scratch = String::new();
        // Only roots on a real path to this group can witness a lost Node version.
        let ancestors = ancestors_of(
            native,
            key,
            reverse[1].get_or_init(|| graph::ReverseOwners::through(native, |_, _| true)),
        );
        roots[1]
            .as_object()
            .into_iter()
            .flatten()
            .any(|(id, edges)| {
                if !owners.contains(id) {
                    return false;
                }
                let Some(engine) = projects.node_ranges.get(id.as_str()) else {
                    return false;
                };
                schema::DEPENDENCY_GROUPS.iter().any(|&group| {
                    let Some(selected) = graph::section(edges, group) else {
                        return false;
                    };
                    let required = if group == "devDependencies" {
                        group
                    } else {
                        "dependencies"
                    };
                    let Some(mut allowed) = project_requirements(native, projects, id, required)
                    else {
                        return false;
                    };
                    allowed.insert(engine);
                    selected.iter().any(|(alias, entry)| {
                        let Some(root) = entry["version"]
                            .as_str()
                            .and_then(|raw| resolved(native, alias, raw, &mut scratch))
                        else {
                            return false;
                        };
                        if !ancestors.contains(root) {
                            return false;
                        }
                        let path = NodePath {
                            doc: native,
                            ancestors: &ancestors,
                            selected_edge: &selected_edge,
                            prior: &prior.node,
                        };
                        path.admits(root, key, &allowed)
                    })
                })
            })
    })
}

fn ancestors_of<'a>(
    doc: &'a Value,
    key: &str,
    reverse: &graph::ReverseOwners<'a>,
) -> HashSet<&'a str> {
    let (instance, _) = graph::section(doc, "snapshots")
        .and_then(|s| s.get_key_value(key))
        .expect("conflicting snapshot");
    let mut roots = HashSet::new();
    let mut pending = vec![instance.as_str()];
    while let Some(node) = pending.pop() {
        if roots.insert(node) {
            pending.extend(reverse.parents_of(node));
        }
    }
    roots
}

fn retained_pin(
    [base, native]: [&Value; 2],
    key: &str,
    retained_roots: &Value,
    unchanged: &HashSet<String>,
    projects: &WorkspaceProjects<'_>,
    ancestors: &HashSet<&str>,
) -> bool {
    let mut pinned = false;
    let mut scratch = String::new();
    for (id, source) in graph::section(base, "importers").into_iter().flatten() {
        let retained = if unchanged.contains(id) {
            source
        } else {
            &retained_roots[id]
        };
        for field in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(retained, field).into_iter().flatten() {
                let raw = entry["version"]
                    .as_str()
                    .expect("checked retained importer pin");
                let Some(old) =
                    resolved(base, alias, raw, &mut scratch).filter(|k| ancestors.contains(k))
                else {
                    continue;
                };
                let fresh = &native["importers"][id][field][alias];
                let Some(selected) = fresh["version"]
                    .as_str()
                    .and_then(|s| resolved(native, alias, s, &mut scratch))
                else {
                    return false;
                };
                if fresh.get("specifier") != entry.get("specifier")
                    || !same_routes([base, native], [old, selected], key, ancestors)
                {
                    return false;
                }
                if old == key {
                    if entry != fresh
                        || !projects
                            .manifests
                            .get(id.as_str())
                            .is_some_and(|m| m[field].get(alias).is_some())
                    {
                        return false;
                    }
                    pinned = true;
                }
            }
        }
    }
    pinned
}

/// A second root in the same importer cannot stand in for a retained path.
fn same_routes<'a>(
    [base, native]: [&'a Value; 2],
    root: [&'a str; 2],
    shared: &str,
    ancestors: &HashSet<&str>,
) -> bool {
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some([a, b]) = pending.pop() {
        if !seen.insert((a, b)) {
            continue;
        }
        if a == shared {
            if b != shared {
                return false;
            }
            continue;
        }
        if !same_artifact([base, native], a, b) {
            return false;
        }
        for (group, alias, raw) in graph::dep_edges(&base["snapshots"][a]) {
            if let Some(old) = raw
                .as_str()
                .and_then(|s| resolved(base, alias, s, &mut scratch))
                .filter(|k| ancestors.contains(k))
            {
                let Some(next) = native["snapshots"][b][group][alias]
                    .as_str()
                    .and_then(|s| resolved(native, alias, s, &mut scratch))
                else {
                    return false;
                };
                pending.push([old, next]);
            }
        }
    }
    true
}

fn corresponding_owners(
    [base, native]: [&Value; 2],
    key: &str,
    configs: [&WorkspaceConfig; 2],
) -> Option<BTreeSet<String>> {
    let installed = &native["snapshots"][key];
    let interface = graph::peer_names(
        native,
        &native["packages"][pin::package_key(key)],
        installed,
    );
    let owners_of = |doc: &Value| {
        let mut result = BTreeSet::new();
        graph::SourceOwnership::new(doc).visit(&BTreeSet::from([key]), |_, id| {
            result.insert(id.to_owned());
        });
        result
    };
    let owners = owners_of(base);
    let installed_owners = owners_of(native);
    if !owners.is_subset(&installed_owners)
        || !installed_owners.iter().all(|id| {
            let [left, right] = [(base, configs[0]), (native, configs[1])].map(|(d, c)| {
                peer::importer_scope(&d["importers"], id, c.resolution.workspace_root_peers)
            });
            interface.iter().all(|name| {
                let explicit = right.get(*name);
                (!owners.contains(id) || left.get(*name) == explicit)
                    && explicit.is_none_or(|raw| {
                        graph::dependency(installed, name).is_some_and(|(_, pin)| {
                            peer::canonical_binding(name, raw) == peer::canonical_binding(name, pin)
                        })
                    })
            })
        })
    {
        return None;
    }
    Some(installed_owners)
}

fn ordinary_group(
    [base, native]: [&Value; 2],
    key: &str,
    [old_config, config]: [&WorkspaceConfig; 2],
) -> bool {
    let release = pin::package_key(key);
    let Some((parent, version)) = pin::package_parts(release) else {
        return false;
    };
    if DependencyVersion::parse(version, config.runner_semantics()).is_none()
        || !ResolutionCompatibility::for_documents(old_config, config, base, native)
            .unchanged(release)
    {
        return false;
    }
    let [before, after] =
        [(base, old_config), (native, config)].map(|(doc, c)| manifest::Overrides::new(doc, c));
    let mut scratch = String::new();
    graph::matching_snapshot_edges(
        &base["snapshots"][key],
        &native["snapshots"][key],
        |_, name, old, new| {
            if old == new {
                return true;
            }
            if graph::declares_peer(base, &base["packages"][release], name)
                || graph::declares_peer(native, &native["packages"][release], name)
                || !before.same_applicable_rules(&after, name, parent, version)
            {
                return false;
            }
            let children = [(base, old), (native, new)].map(|(doc, raw)| {
                let k = resolved(doc, name, raw, &mut scratch)?;
                let pkg = &doc["packages"][pin::package_key(k)];
                pkg["resolution"]["integrity"].as_str()?;
                let (actual, version) = pin::package_parts(pin::package_key(k))?;
                DependencyVersion::parse(version, config.runner_semantics())?;
                Some((actual, patch::hash_in_key(k)))
            });
            children[0].is_some() && children[0] == children[1]
        },
    )
}

/// Required dependencies of linked workspace members are part of the same
/// installation. An external link with no supplied project has no Node evidence.
fn project_requirements<'a>(
    doc: &'a Value,
    projects: &WorkspaceProjects<'a>,
    id: &str,
    group: &'static str,
) -> Option<HashSet<&'a str>> {
    let mut ranges = HashSet::new();
    let mut pending = vec![(id.to_owned(), group)];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some((project, group)) = pending.pop() {
        if !seen.insert((project.clone(), group)) {
            continue;
        }
        let record = doc["importers"].get(&project)?;
        let manifest = projects.manifests.get(project.as_str())?;
        if manifest["engines"]
            .get("node")
            .is_some_and(|v| !v.is_string())
        {
            return None;
        }
        ranges.extend(projects.node_ranges.get(project.as_str()).copied());
        for (name, entry) in graph::section(record, group).into_iter().flatten() {
            let raw = entry["version"].as_str()?;
            if let Some(path) = raw.strip_prefix("link:") {
                pending.push((graph::linked_importer(&project, path), "dependencies"));
            } else {
                let key = resolved(doc, name, raw, &mut scratch)?;
                let needs = restrictions((doc, key));
                if needs.platforms.iter().any(|r| !r.is_empty()) {
                    return None;
                }
                ranges.extend(needs.node);
            }
        }
    }
    Some(ranges)
}

struct NodePath<'a, 'doc, F> {
    doc: &'doc Value,
    ancestors: &'a HashSet<&'doc str>,
    selected_edge: &'a F,
    prior: &'a HashSet<&'doc str>,
}

impl<'doc, F: Fn(&str, &str, &str, &Value) -> bool> NodePath<'_, 'doc, F> {
    fn admits(&self, root: &'doc str, target: &str, requirements: &HashSet<&'doc str>) -> bool {
        let mut stack = vec![(root, requirements.clone())];
        let mut visited = HashMap::<_, Vec<HashSet<&str>>>::new();
        let mut scratch = String::new();
        while let Some((key, mut allowed)) = stack.pop() {
            let needs = restrictions((self.doc, key));
            if needs.platforms.iter().any(|r| !r.is_empty()) {
                continue;
            }
            allowed.extend(needs.node);
            // Paths with fewer restrictions already cover this installation mode.
            let paths = visited.entry(key).or_default();
            if paths.iter().any(|known| known.is_subset(&allowed)) {
                continue;
            }
            if key == target {
                if lost_version(&allowed, self.prior) {
                    return true;
                }
                continue;
            }
            paths.push(allowed.clone());
            for (group, alias, raw) in graph::dep_edges(&self.doc["snapshots"][key]) {
                if (self.selected_edge)(key, group, alias, raw)
                    && let Some(child) = raw
                        .as_str()
                        .and_then(|r| resolved(self.doc, alias, r, &mut scratch))
                    && self.ancestors.contains(child)
                {
                    stack.push((child, allowed.clone()));
                }
            }
        }
        false
    }
}

fn lost_version(allowed: &HashSet<&str>, before: &HashSet<&str>) -> bool {
    use node_semver::{Range, Version};
    let Some(available) = allowed
        .iter()
        .try_fold(Range::any(), |a, s| a.intersect(&Range::parse(s).ok()?))
    else {
        return false;
    };
    before.difference(allowed).any(|old| {
        let gap = old.split("||").try_fold(available.clone(), |a, arm| {
            a.difference(&Range::parse(arm.trim()).ok()?)
        });
        let Some(first) = gap.and_then(|g| g.min_version()) else {
            return false;
        };
        let v = Version::new(
            first.major(),
            first.minor(),
            first.patch(),
            Vec::new(),
            Vec::new(),
        );
        let npm_version = js_semver::Version::new(first.major(), first.minor(), first.patch());
        let accepts = |s: &str, yes: bool| {
            Range::parse(s).is_ok_and(|r| r.satisfies(&v) == yes)
                && js_semver::Range::parse(s).is_ok_and(|r| r.satisfies(&npm_version) == yes)
        };
        accepts(old, false) && allowed.iter().all(|s| accepts(s, true))
    })
}
