//! Check peer requirements on the path that would adopt a different subtree.
mod adopted_group;
mod linked;
pub(crate) use adopted_group::preserves_adopted_group;
pub(crate) mod recovery;
mod shared_provider;
pub(crate) use linked::{file_peer_changes, instance};
pub(crate) use shared_provider::improves_shared_provider;

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::{
    PeerVersionMatching, Value, WorkspaceConfig,
    model::{graph, pin},
    peer::range::PeerRange,
};

use super::locked_subtree::resolved;

#[derive(PartialEq, Eq)]
enum Problem<'a> {
    Missing,
    Unverified(linked::Instance<'a>),
    OutOfRange(&'a str, &'a str, Option<&'a str>),
}

#[derive(PartialEq, Eq)]
struct Unmet<'a> {
    requester: &'a str,
    name: &'a str,
    range: &'a str,
    problem: Problem<'a>,
}

type Pair<'a> = (Option<&'a str>, &'a str);

#[derive(Clone, Copy)]
pub(crate) enum Adopter<'a> {
    Candidate,
    Importer(&'a str),
    Parent(&'a str),
}

/// Cache comparisons only while both input graphs and the runner are fixed.
pub(crate) struct PeerChecks<'a> {
    docs: [&'a Value; 2],
    projects: &'a super::WorkspaceProjects<'a>,
    ownership: graph::SourceOwnership<'a>,
    inherit_root: bool,
    policy: PeerVersionMatching,
    out_of_range: HashMap<(&'a str, graph::PeerProvider<'a>), Option<bool>>,
    issues: [HashMap<&'a str, Vec<Unmet<'a>>>; 2],
    checked: HashMap<Pair<'a>, bool>,
}

impl<'a> PeerChecks<'a> {
    pub(crate) fn new(
        from: &'a Value,
        to: &'a Value,
        config: &WorkspaceConfig,
        projects: &'a super::WorkspaceProjects<'a>,
    ) -> Self {
        Self {
            docs: [from, to],
            projects,
            ownership: graph::SourceOwnership::new(from),
            inherit_root: config.resolution.workspace_root_peers,
            policy: PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref()),
            out_of_range: HashMap::new(),
            issues: Default::default(),
            checked: HashMap::new(),
        }
    }

    /// Follow matching dependency groups and aliases. Only the corresponding
    /// consumer on this path can witness a previously unmet requirement.
    pub(crate) fn preserves(&mut self, from: &str, to: &str, adopter: Adopter<'_>) -> bool {
        let [before, after] = self.docs;
        let root = |doc: &'a Value, key: &str| {
            graph::section(doc, "snapshots")
                .and_then(|rows| rows.get_key_value(key))
                .expect("selected snapshot")
                .0
                .as_str()
        };
        let first = (Some(root(before, from)), root(after, to));
        let mut seen = HashSet::new();
        let mut displaced = HashSet::new();
        let mut pending = vec![first];
        let mut scratch = String::new();
        while let Some(pair @ (old, next)) = pending.pop() {
            if std::ptr::eq(before, after) && old == Some(next) || !seen.insert(pair) {
                continue;
            }
            if let Some(&accepted) = self.checked.get(&pair) {
                if !accepted {
                    self.checked.insert(first, false);
                    return false;
                }
                continue;
            }
            self.inspect(1, next);
            if !self.issues[1][next].is_empty() {
                let inherited = old.is_some_and(|key| {
                    self.inspect(0, key);
                    self.issues[1][next]
                        .iter()
                        .all(|issue| self.issues[0][key].contains(issue))
                });
                if !inherited {
                    self.checked.insert(pair, false);
                    self.checked.insert(first, false);
                    return false;
                }
            }
            for (group, name, value) in graph::dep_edges(&after["snapshots"][next]) {
                let raw = value.as_str().expect("snapshot dependency reference");
                if let Some(child) = resolved(after, name, raw, &mut scratch) {
                    let prior = old
                        .and_then(|k| before["snapshots"][k][group][name].as_str())
                        .and_then(|r| resolved(before, name, r, &mut scratch));
                    pending.push((prior, child));
                }
            }
            if let Some(old) = old {
                linked::displaced(self.docs, [old, next], &mut displaced, &mut scratch);
            }
        }
        if displaced.is_empty() {
            self.checked
                .extend(seen.into_iter().map(|pair| (pair, true)));
            return true;
        }
        // Workspace directories are runtime identities even when their package
        // names and versions agree. Keep a peer shared with the adopting project.
        let shares_link =
            |id| linked::retains_instance(self.docs, id, self.inherit_root, &displaced);
        match adopter {
            Adopter::Candidate => true, // The projection checks each redirected importer.
            Adopter::Importer(id) => !shares_link(id),
            Adopter::Parent(key) => {
                let mut shared = false;
                self.ownership
                    .visit(&BTreeSet::from([key]), |_, id| shared |= shares_link(id));
                !shared
            }
        }
    }

    /// Compare the children that a shared parent would change. Equal references
    /// already select the same slot and may have been restored independently.
    pub(crate) fn preserves_children(&mut self, parent: &str, from: &Value, to: &Value) -> bool {
        let [before, after] = self.docs;
        let mut scratch = String::new();
        graph::dep_edges(from).all(|(group, name, raw)| {
            let proposed = &to[group][name];
            if raw == proposed {
                return true;
            }
            let old = resolved(
                before,
                name,
                raw.as_str().expect("snapshot pin"),
                &mut scratch,
            );
            let new = proposed
                .as_str()
                .and_then(|reference| resolved(after, name, reference, &mut scratch));
            old.zip(new)
                .is_some_and(|(a, b)| self.preserves(a, b, Adopter::Parent(parent)))
        })
    }

    fn exempt(&self, side: usize, key: &str, name: &str, rules: &crate::PeerRules) -> bool {
        let doc = self.docs[side];
        let release = pin::package_key(key);
        let owner = pin::package_identity(release, &doc["packages"][release]);
        let raw = graph::dependency(&doc["snapshots"][key], name).map(|(_, r)| r);
        let version = raw
            .and_then(|r| linked::instance(doc, ".", name, r, &mut String::new()))
            .and_then(|id| provider_identity(&id, name, doc, self.projects).parsed());
        rules.allows_binding(owner, name, raw, version.as_ref())
    }

    /// Count failed requirements on the selected instance, excluding only
    /// failures already observed on the corresponding path in the first graph.
    pub(crate) fn new_issues(
        &mut self,
        before: Option<&'a str>,
        key: &'a str,
        rules: &crate::PeerRules,
    ) -> usize {
        self.inspect(1, key);
        if self.issues[1][key].is_empty() {
            return 0;
        }
        if let Some(old) = before {
            self.inspect(0, old);
        }
        self.issues[1][key]
            .iter()
            .filter(|issue| {
                !self.exempt(1, key, issue.name, rules)
                    && !before.is_some_and(|old| {
                        self.issues[0][old].contains(issue)
                            && !self.exempt(0, old, issue.name, rules)
                    })
            })
            .count()
    }

    /// The installed provider must satisfy this requirement. An out-of-range
    /// or unknown provider is not evidence of a repaired missing peer.
    pub(crate) fn repaired_missing(
        &mut self,
        installed: &'a str,
        selected: &'a str,
        name: &str,
        rules: &crate::PeerRules,
    ) -> bool {
        self.inspect(0, installed);
        !self.exempt(1, selected, name, rules)
            && !self.issues[0][installed]
                .iter()
                .any(|issue| issue.name == name)
    }

    /// Check the recorded peer requirements of an installed snapshot under the
    /// final workspace policy.
    pub(in crate::resolve) fn accepted(&mut self, key: &'a str, rules: &crate::PeerRules) -> bool {
        self.inspect(1, key);
        self.issues[1][key]
            .iter()
            .all(|issue| self.exempt(1, key, issue.name, rules))
    }

    fn inspect(&mut self, side: usize, key: &'a str) {
        let doc = self.docs[side];
        self.issues[side].entry(key).or_insert_with(|| {
            let release = pin::package_key(key);
            let package = &doc["packages"][release];
            let (requester, _) = pin::package_identity(release, package);
            let record = &doc["snapshots"][key];
            let mut issues = Vec::new();
            let mut scratch = String::new();
            for (name, declaration) in graph::section(package, "peerDependencies")
                .into_iter()
                .flatten()
            {
                let range = declaration.as_str().expect("validated peer declaration");
                let problem = match graph::dependency(record, name) {
                    None if package["peerDependenciesMeta"][name]["optional"] == true => continue,
                    None => Problem::Missing,
                    Some((_, raw)) => {
                        let provider = linked::instance(doc, ".", name, raw, &mut scratch)
                            .expect("validated peer provider");
                        let identity = provider_identity(&provider, name, doc, self.projects);
                        let rejected =
                            self.out_of_range
                                .entry((range, identity))
                                .or_insert_with(|| {
                                    let parsed = identity.parsed();
                                    let version = identity.version(parsed.as_ref())?;
                                    let policy = PeerRange::new(range, self.policy);
                                    if identity.local_tarball.is_none()
                                        && let Some(v) = &parsed
                                    {
                                        return Some(policy.reports_out_of_range(v));
                                    }
                                    policy
                                        .accepts_provider(
                                            range,
                                            version,
                                            parsed.as_ref(),
                                            identity.local_tarball,
                                        )
                                        .map(|accepted| !accepted)
                                });
                        match rejected {
                            Some(true) => Problem::OutOfRange(
                                identity.name,
                                identity.raw_version.expect("rejected provider version"),
                                identity.local_tarball,
                            ),
                            Some(false) => continue,
                            None if self.policy.accepts_unversioned_provider(range) => continue,
                            None => Problem::Unverified(provider),
                        }
                    }
                };
                issues.push(Unmet {
                    requester,
                    name,
                    range,
                    problem,
                });
            }
            issues
        });
    }
}

fn provider_identity<'a>(
    provider: &linked::Instance<'a>,
    alias: &'a str,
    doc: &'a Value,
    projects: &super::WorkspaceProjects<'a>,
) -> graph::PeerProvider<'a> {
    let manifest = |path: &str| projects.manifests.get(path).copied();
    match provider {
        linked::Instance::Directory(path) => {
            graph::PeerProvider::from_manifest(alias, manifest(path))
        }
        linked::Instance::Snapshot(key) => {
            let release = pin::package_key(key);
            graph::PeerProvider::from_snapshot(alias, release, &doc["packages"][release], manifest)
        }
    }
}

/// Positive recovery requires evidence for the resolver and the actual source.
pub(in crate::resolve) fn accepts(
    identity: graph::PeerProvider<'_>,
    specifier: &str,
    mode: PeerVersionMatching,
) -> Option<bool> {
    let parsed = identity.parsed();
    PeerRange::new(specifier, mode).accepts_provider(
        specifier,
        identity.version(parsed.as_ref())?,
        parsed.as_ref(),
        identity.local_tarball,
    )
}
