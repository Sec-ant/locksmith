//! A candidate is a complete live instance. Prove its exposed provider
//! requirements from the concrete records before joining it to other roots.

use super::{ChangeSet, Root};
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, patch, pin},
    peer, resolve,
    resolve::required_peers::PeerChecks,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) struct Variant<'a> {
    pub key: &'a str,
    pub demands: BTreeMap<usize, &'a str>,
    pub changes: usize,
    pub new_issues: usize,
    pub added: BTreeSet<&'a str>,
    pub forwarded: BTreeSet<&'a str>,
    pub version: node_semver::Version,
}

struct Witness<'a> {
    unmet: bool,
    exposed: BTreeMap<String, Option<&'a str>>,
    closure: BTreeSet<&'a str>,
}

pub(super) struct Evidence<'a> {
    baseline: &'a Lockfile,
    installed: &'a Value,
    result: &'a Lockfile,
    doc: &'a Value,
    peers: peer::Merger<'a>,
    checked: HashSet<&'a str>,
    roles: resolve::DirectBindings<'a>,
    baseline_peers: PeerChecks<'a>,
    incumbent_peers: PeerChecks<'a>,
    config: &'a WorkspaceConfig,
}

impl<'a> Evidence<'a> {
    pub(super) fn new(
        [baseline, installed, result]: [&'a Lockfile; 3],
        inputs: ChangeSet<'a>,
        config: &'a WorkspaceConfig,
    ) -> Self {
        let doc = result.project().expect("converged project");
        let sources = [Some(result), None, None];
        Self {
            baseline,
            installed: installed.project().expect("installed project"),
            result,
            doc,
            peers: peer::Merger::from_locks(DocumentKind::Project, sources),
            checked: HashSet::new(),
            roles: resolve::DirectBindings::new(sources),
            baseline_peers: PeerChecks::new(
                baseline.project().expect("baseline project"),
                doc,
                config,
                inputs.projects,
            ),
            incumbent_peers: PeerChecks::new(doc, doc, config, inputs.projects),
            config,
        }
    }

    /// Propagate a concrete peer upwards only until the nearest ordinary
    /// provider. This also catches a peer of a peer hidden behind a flattened
    /// outer key. Each (snapshot, peer) must agree on a single instance.
    fn witness(&mut self, root: &'a str) -> Option<Witness<'a>> {
        if !resolve::immutable_subtree(self.result, self.result, root, &mut self.checked) {
            return None;
        }
        let mut pending = vec![root];
        let mut closure = BTreeSet::new();
        let mut parents = HashMap::<_, Vec<_>>::new();
        let mut needs = Vec::new();
        let mut unmet = false;
        let mut scratch = String::new();
        while let Some(key) = pending.pop() {
            if !closure.insert(key) {
                continue;
            }
            let release = pin::package_key(key);
            let package = &self.doc["packages"][release];
            if self.installed["packages"]
                .get(release)
                .is_some_and(|other| {
                    other["resolution"]["integrity"] != package["resolution"]["integrity"]
                })
            {
                return None;
            }
            unmet = unmet
                || self
                    .baseline_peers
                    .new_issues(None, key, &self.config.peer_rules)
                    != 0;
            let body = &self.doc["snapshots"][key];
            for (group, name, raw) in graph::dep_edges(body) {
                let child =
                    resolve::resolved_snapshot(self.doc, name, raw.as_str()?, &mut scratch)?;
                parents
                    .entry(child)
                    .or_default()
                    .push((key, group, name.as_str()));
                pending.push(child);
            }
            let bindings = self.peers.recorded_bindings(0, key)?;
            for (name, raw) in bindings.iter() {
                let provider = resolve::resolved_snapshot(self.doc, name, raw, &mut scratch)?;
                needs.push((key, name.clone(), Some(provider)));
            }
            // A missing optional peer is a property of the supplying scope.
            // The same release under a visible provider needs a bound instance.
            for name in graph::peer_names(self.doc, package, body) {
                if !bindings.contains_key(name) {
                    needs.push((key, name.to_owned(), None));
                }
            }
        }
        let mut seen = HashMap::new();
        let mut exposed = BTreeMap::new();
        while let Some((node, name, target)) = needs.pop() {
            if let Some(prior) = seen.insert((node, name.clone()), target) {
                (prior == target).then_some(())?;
                continue;
            }
            if node == root {
                exposed.insert(name.clone(), target);
            }
            for &(parent, group, edge) in parents.get(node).into_iter().flatten() {
                if let Some((provider, _)) =
                    peer::snapshot_binding(self.doc, parent, &name, Some((group, edge)))
                {
                    (resolve::resolved_snapshot(self.doc, &name, &provider, &mut scratch)
                        == target)
                        .then_some(())?;
                } else {
                    needs.push((parent, name.clone(), target));
                }
            }
        }
        Some(Witness {
            unmet,
            exposed,
            closure,
        })
    }

    /// A peer-context change is not permission to move the consumer's
    /// ordinary dependencies, even if some other project uses that variant.
    fn retains_children(&mut self, from: &'a str, to: &'a str) -> bool {
        let mut pending = vec![(from, to)];
        let mut seen = HashSet::new();
        let mut scratch = String::new();
        while let Some((a, b)) = pending.pop() {
            if a == b || !seen.insert((a, b)) {
                continue;
            }
            if pin::package_key(a) != pin::package_key(b)
                || patch::hash_in_key(a) != patch::hash_in_key(b)
                || !graph::matching_snapshot_edges(
                    &self.doc["snapshots"][a],
                    &self.doc["snapshots"][b],
                    |_, name, left, right| {
                        let package = &self.doc["packages"][pin::package_key(a)];
                        let actual_peers = [(a, left), (b, right)].map(|(key, raw)| {
                            graph::declares_peer(self.doc, package, name)
                                && self.roles.matches(0, key, name, raw)
                        });
                        if actual_peers[0] != actual_peers[1] {
                            return false;
                        }
                        if !actual_peers[0] && left != right {
                            let pair = [left, right].map(|r| {
                                resolve::resolved_snapshot(self.doc, name, r, &mut scratch)
                                    .expect("immutable child")
                            });
                            pending.push((pair[0], pair[1]));
                        }
                        true
                    },
                )
            {
                return false;
            }
        }
        true
    }

    fn variant(
        &mut self,
        root: Root<'a>,
        roots: &[Root<'a>],
        current: &Witness<'a>,
        key: &'a str,
    ) -> Option<Variant<'a>> {
        let version = pin::package_parts(pin::package_key(key))?.1;
        let version = pin::extended_version(version)?;
        let substitute;
        let witness = if key == root.key {
            current
        } else {
            (resolve::resolved_snapshot(
                self.doc,
                root.name,
                &root.reference(key),
                &mut String::new(),
            ) == Some(key))
            .then_some(())?;
            substitute = self.witness(key)?;
            let same_release = pin::package_key(key) == pin::package_key(root.key);
            if patch::hash_in_key(key) != patch::hash_in_key(root.key)
                || same_release
                    && (!self.retains_children(root.key, key)
                        || current.exposed.keys().ne(substitute.exposed.keys()))
                || !resolve::accepts_platform((self.doc, root.key), (self.doc, key), |_| false)
            {
                return None;
            }
            &substitute
        };
        let mut demands = BTreeMap::new();
        for (name, &provider) in &witness.exposed {
            if let Some(id) = provider_slot(roots, root.importer, name, self.config)? {
                let provider = provider?;
                if demands
                    .insert(id, provider)
                    .is_some_and(|prior| prior != provider)
                {
                    return None;
                }
            } else if let Some(provider) = provider {
                // Automatic peers have no independently selectable importer
                // release. Their own peer contexts may follow the edited root.
                let before = current.exposed.get(name).copied().flatten()?;
                if !self.retains_children(before, provider) {
                    return None;
                }
            }
        }
        Some(Variant {
            key,
            demands,
            version,
            changes: self.changed_edges(root.before, key),
            new_issues: if witness.unmet {
                self.peer_cost(root, key)?
            } else {
                0
            },
            added: witness.closure.clone(),
            forwarded: BTreeSet::new(),
        })
    }

    pub(super) fn domain(
        &mut self,
        root: Root<'a>,
        roots: &[Root<'a>],
        candidates: Vec<&'a str>,
    ) -> Option<Vec<Variant<'a>>> {
        let current = self.witness(root.key)?;
        let choices: Vec<_> = candidates
            .into_iter()
            .filter_map(|key| self.variant(root, roots, &current, key))
            .collect();
        choices.iter().any(|v| v.key == root.key).then_some(choices)
    }

    /// A violation in another workspace cannot authorize it here. Follow
    /// matching aliases and groups from this importer, including a reader
    /// reached via several different paths. An alternative cannot introduce
    /// a failure absent from the incumbent; the incumbent itself can still
    /// have introduced failures since the baseline.
    fn peer_cost(&mut self, root: Root<'a>, key: &'a str) -> Option<usize> {
        let base = self.baseline.project().expect("baseline project");
        let rules = &self.config.peer_rules;
        let mut pending = vec![(root.before, Some(root.key), key)];
        let mut seen = HashSet::new();
        let mut scratch = String::new();
        let mut added = 0;
        while let Some(path @ (before, incumbent, selected)) = pending.pop() {
            if !seen.insert(path) {
                continue;
            }
            if incumbent != Some(selected)
                && self.incumbent_peers.new_issues(incumbent, selected, rules) != 0
            {
                return None;
            }
            added += self.baseline_peers.new_issues(before, selected, rules);
            for (group, name, _) in graph::dep_edges(&self.doc["snapshots"][selected]) {
                let mut child = |doc: &'a Value, parent: &'a str| {
                    let raw = doc["snapshots"][parent][group][name].as_str()?;
                    resolve::resolved_snapshot(doc, name, raw, &mut scratch)
                };
                pending.push((
                    before.and_then(|parent| child(base, parent)),
                    incumbent.and_then(|parent| child(self.doc, parent)),
                    child(self.doc, selected).expect("immutable child"),
                ));
            }
        }
        Some(added)
    }

    /// Count old edges no longer selecting the same concrete target. Compare
    /// like dependency groups and aliases, including v13's separate selections.
    pub(super) fn changed_edges(&self, before: Option<&'a str>, key: &'a str) -> usize {
        let Some(before) = before else { return 0 };
        let base = self.baseline.project().expect("baseline project");
        let mut seen = HashSet::new();
        let mut pending = vec![(before, key)];
        let mut scratch = String::new();
        let mut changes = usize::from(before != key);
        while let Some((old, selected)) = pending.pop() {
            if !seen.insert((old, selected)) {
                continue;
            }
            let previous = &base["snapshots"][old];
            let next = &self.doc["snapshots"][selected];
            for (group, name, raw) in graph::dep_edges(previous) {
                let a = raw
                    .as_str()
                    .and_then(|r| resolve::resolved_snapshot(base, name, r, &mut scratch));
                let b = next[group][name]
                    .as_str()
                    .and_then(|r| resolve::resolved_snapshot(self.doc, name, r, &mut scratch));
                changes += usize::from(a != b);
                if let Some(pair) = a.zip(b) {
                    pending.push(pair);
                }
            }
            changes +=
                usize::from(old == selected && !self.baseline.same_project_peers(self.result, old));
        }
        changes
    }
}

// A declared dependency hides the inherited one. A competing set of aliases
// is not enough evidence to assign a new concrete provider by real name.
fn provider_slot(
    roots: &[Root<'_>],
    id: &str,
    name: &str,
    config: &WorkspaceConfig,
) -> Option<Option<usize>> {
    let scopes = [
        Some(id),
        (id != "." && config.resolution.workspace_root_peers).then_some("."),
    ];
    for owner in scopes.into_iter().flatten() {
        if let Some(index) = roots
            .iter()
            .position(|r| r.importer == owner && r.name == name)
        {
            return Some(Some(index));
        }
    }
    let mut aliases = roots
        .iter()
        .enumerate()
        .filter(|(_, r)| scopes.contains(&Some(r.importer)) && r.package() == name);
    let preferred = aliases.next().map(|(i, _)| i);
    aliases.next().is_none().then_some(preferred)
}
