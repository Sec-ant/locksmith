//! Compare complete lockfile subtrees, including concrete v13 selections.
pub(super) mod importers;
pub(in crate::resolve) mod paths;
use crate::{
    DocumentKind, Lockfile, Value,
    model::{graph, pin, schema},
};
use std::collections::{HashMap, HashSet};

/// A restored snapshot needs its immutable package record. Preserve the
/// existing spelling when the destination already has the same artifact.
pub(super) fn restore_package(output: &mut Value, source: &Value, key: &str) -> Option<()> {
    let release = pin::package_key(key);
    let package = &source["packages"][release];
    if let Some(existing) = output["packages"].get(release) {
        graph::same_package(existing, package).then_some(())?;
    } else {
        output["packages"][release] = package.clone();
    }
    Some(())
}

pub(crate) fn resolved<'a>(
    doc: &'a Value,
    alias: &str,
    raw: &str,
    scratch: &mut String,
) -> Option<&'a str> {
    schema::resolve_snapshot_record(
        alias,
        pin::SnapshotLocator::from_raw(raw)?,
        graph::section(doc, "snapshots"),
        scratch,
    )
    .map(|(key, _)| key.into_str())
}

/// A v13 binding has an explicit role. Older formats encode the same
/// evidence in the peer suffix or its recorded hash expansion.
pub(super) fn direct_binding(
    lock: &Lockfile,
    key: &str,
    name: &str,
    raw: &str,
    hashed: impl FnOnce() -> Option<std::collections::BTreeMap<String, String>>,
) -> bool {
    if schema::is_v13(lock.project().expect("project graph")) {
        lock.project_peer_selection(key)
            .and_then(|roles| roles.get(name))
            == Some(&graph::PeerBinding::Direct)
    } else {
        super::published::verified_peer_binding(key, name, Some(raw), hashed)
            .is_ok_and(|direct| direct)
    }
}

/// Share the decoded hash suffixes across all comparisons of the same inputs.
pub(crate) struct DirectBindings<'a> {
    locks: [Option<&'a Lockfile>; 3],
    merger: Option<crate::peer::Merger<'a>>,
}

impl<'a> DirectBindings<'a> {
    pub(crate) fn new(locks: [Option<&'a Lockfile>; 3]) -> Self {
        Self {
            locks,
            merger: None,
        }
    }

    pub(crate) fn matches(&mut self, side: usize, key: &str, name: &str, raw: &str) -> bool {
        direct_binding(
            self.locks[side].expect("binding source"),
            key,
            name,
            raw,
            || {
                self.merger
                    .get_or_insert_with(|| {
                        crate::peer::Merger::from_locks(DocumentKind::Project, self.locks)
                    })
                    .recorded_bindings(side, key)
                    .map(|bindings| (*bindings).clone())
            },
        )
    }
}

/// Visit importer roots that select the same concrete instance in a parent
/// and the merged graph. Distinguish new roots from ones already in the base.
pub(super) fn matching_roots<'a>(
    base: &Value,
    parent: &Value,
    output: &'a Value,
    mut visit: impl FnMut(&'a str, &'a str, bool),
) {
    let mut scratch = String::new();
    for (id, importer) in graph::section(output, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, entry) in graph::section(importer, group).into_iter().flatten() {
                let Some(key) = entry["version"]
                    .as_str()
                    .and_then(|raw| resolved(output, name, raw, &mut scratch))
                else {
                    continue;
                };
                let mut selects = |doc: &Value| {
                    doc["importers"][id][group][name]["version"]
                        .as_str()
                        .and_then(|raw| resolved(doc, name, raw, &mut scratch))
                        == Some(key)
                };
                if selects(parent) {
                    visit(id, key, !selects(base));
                }
            }
        }
    }
}

/// Follow unchanged group, alias and concrete target along a witnessed path.
pub(super) fn matching_children<'a>(
    parent: &Value,
    output: &'a Value,
    key: &str,
    scratch: &mut String,
    mut visit: impl FnMut(&'a str),
) {
    let source = &parent["snapshots"][key];
    for (group, name, value) in graph::dep_edges(&output["snapshots"][key]) {
        let Some(child) = value
            .as_str()
            .and_then(|r| resolved(output, name, r, scratch))
        else {
            continue;
        };
        if source[group][name]
            .as_str()
            .and_then(|r| resolved(parent, name, r, scratch))
            == Some(child)
        {
            visit(child);
        }
    }
}

/// Index the paths adopted from the installation, matching each importer,
/// dependency group, alias and concrete instance in both graphs.
pub(crate) fn adopted_paths<'a>(
    base: &Value,
    installed: &Value,
    output: &'a Value,
) -> HashMap<&'a str, Vec<&'a str>> {
    let mut parents = HashMap::<_, Vec<_>>::new();
    let mut pending = Vec::new();
    let mut scratch = String::new();
    matching_roots(base, installed, output, |_, key, adopted| {
        if adopted && parents.insert(key, Vec::new()).is_none() {
            pending.push(key);
        }
    });
    while let Some(parent) = pending.pop() {
        matching_children(installed, output, parent, &mut scratch, |child| {
            parents
                .entry(child)
                .or_insert_with(|| {
                    pending.push(child);
                    Vec::new()
                })
                .push(parent);
        });
    }
    parents
}

pub(super) fn verified_subtree<'a>(
    lock: &'a Lockfile,
    target: &Lockfile,
    root: &'a str,
    verified: &mut HashSet<&'a str>,
) -> bool {
    matches(
        lock,
        target.project().unwrap(),
        root,
        verified,
        false,
        |key| lock.same_project_peers(target, key),
    )
}

pub(crate) fn immutable_subtree<'a>(
    lock: &'a Lockfile,
    target: &Lockfile,
    root: &'a str,
    verified: &mut HashSet<&'a str>,
) -> bool {
    immutable_in_project(lock, target.project().unwrap(), root, verified, |key| {
        lock.same_project_peers(target, key)
    })
}

pub(super) fn immutable_in_project<'a>(
    lock: &'a Lockfile,
    project: &Value,
    root: &'a str,
    verified: &mut HashSet<&'a str>,
    same_roles: impl Fn(&str) -> bool,
) -> bool {
    matches(lock, project, root, verified, true, same_roles)
}

fn matches<'a>(
    lock: &'a Lockfile,
    base: &Value,
    root: &'a str,
    verified: &mut HashSet<&'a str>,
    immutable: bool,
    same_roles: impl Fn(&str) -> bool,
) -> bool {
    let doc = lock.project().unwrap();
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some(key) = pending.pop() {
        if verified.contains(key) || !seen.insert(key) {
            continue;
        }
        let pkg = pin::package_key(key);
        let record = &doc["snapshots"][key];
        if (immutable && !doc["packages"][pkg]["resolution"]["integrity"].is_string())
            || !graph::same_package(&doc["packages"][pkg], &base["packages"][pkg])
            || !graph::same_snapshot(record, &base["snapshots"][key])
            || !same_roles(key)
        {
            return false;
        }
        let edges = graph::dep_edges(record).filter_map(|(_, n, v)| Some((n, v.as_str()?)));
        let below = lock
            .peer_selections(DocumentKind::Project)
            .and_then(|w| w.get(key))
            .into_iter()
            .flatten()
            .filter_map(|(n, b)| match b {
                graph::PeerBinding::Below(v) => Some((n, v.as_str())),
                _ => None,
            });
        for (name, raw) in edges.chain(below) {
            let child = resolved(doc, name, raw, &mut scratch);
            if (immutable && child.is_none()) || child != resolved(base, name, raw, &mut scratch) {
                return false;
            }
            pending.extend(child);
        }
    }
    verified.extend(seen);
    true
}

/// Shared keys are checked against the entire baseline by `incompatible_subgraphs`.
/// Different releases must expose the same dependency groups and peer bindings
/// throughout both published subtrees. Ordinary children can differ in release.
pub(crate) fn compatible_peer_releases(
    locks: [&Lockfile; 2],
    docs: [&Value; 2],
    roots: [&str; 2],
) -> bool {
    let wire = locks.map(|lock| lock.peer_selections(DocumentKind::Project));
    let mut pending = vec![roots];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some(keys @ [a, b]) = pending.pop() {
        if a == b || !seen.insert(keys) {
            continue;
        }
        let releases = keys.map(pin::package_key);
        let names = releases.map(|key| {
            let (name, version) = pin::package_parts(key)?;
            version
                .parse::<node_semver::Version>()
                .is_ok()
                .then_some(name)
        });
        let [old, new] = [0, 1].map(|i| &docs[i]["packages"][releases[i]]);
        if names[0].is_none()
            || names[0] != names[1]
            || ![old, new]
                .iter()
                .all(|p| p["resolution"]["integrity"].is_string())
            || a[releases[0].len()..] != b[releases[1].len()..]
            || wire[0].and_then(|w| w.get(a)) != wire[1].and_then(|w| w.get(b))
            || [
                "peerDependencies",
                "peerDependenciesMeta",
                "engines",
                "os",
                "cpu",
                "libc",
            ]
            .iter()
            .any(|&field| old[field] != new[field])
        {
            return false;
        }
        if !graph::matching_snapshot_edges(
            &docs[0]["snapshots"][a],
            &docs[1]["snapshots"][b],
            |_, name, left, right| {
                let Some((left, right)) = resolved(docs[0], name, left, &mut scratch)
                    .zip(resolved(docs[1], name, right, &mut scratch))
                else {
                    return false;
                };
                if left != right && graph::declares_peer(docs[0], old, name) {
                    return false;
                }
                pending.push([left, right]);
                true
            },
        ) {
            return false;
        }
    }
    true
}
