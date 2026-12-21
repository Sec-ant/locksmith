//! Restore a shared importer provider together with its native peer consumers.
use std::collections::{BTreeSet, HashMap, HashSet};

use super::{Edge, Restorations};
use crate::{
    DocumentKind, Lockfile, LockfileError, PeerVersionMatching, Value, WorkspaceConfig,
    model::{graph, manifest, patch, pin, schema},
    peer::range::PeerRange,
    resolve,
};

#[derive(Default)]
pub(super) struct Groups<'a> {
    checked: HashMap<(String, String), bool>,
    immutable: HashSet<&'a str>,
    proposed: HashMap<String, Group<'a>>,
}

struct Group<'a> {
    baseline: String,
    allowed: bool,
    roots: BTreeSet<(String, &'static str, String)>,
    edits: Vec<Edge<'a>>,
}

fn target<'a>(doc: &'a Value, name: &str, raw: &str, scratch: &mut String) -> Option<&'a str> {
    schema::resolve_snapshot_record(
        name,
        pin::SnapshotLocator::from_raw(raw)?,
        graph::section(doc, "snapshots"),
        scratch,
    )
    .map(|(key, _)| key.into_str())
}

fn direct(wire: Option<&graph::PeerSelections>, key: &str, name: &str) -> bool {
    wire.is_none_or(|rows| {
        rows.get(key).and_then(|peers| peers.get(name)) == Some(&graph::PeerBinding::Direct)
    })
}

/// Look for an installed peer that moved outside its unchanged declaration.
/// Only compare the same published requester reached through the same named edges.
fn restores_support(
    [baseline, current]: [&Value; 2],
    [before, after]: [&str; 2],
    config: &WorkspaceConfig,
    roles: [Option<&graph::PeerSelections>; 2],
) -> bool {
    let rules = manifest::Overrides::new(current, config);
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut seen = HashSet::new();
    let mut pending = vec![(before, after)];
    let mut scratch = String::new();
    while let Some((a, b)) = pending.pop() {
        let release = pin::package_key(a);
        if a == b
            || release != pin::package_key(b)
            || !seen.insert((a, b))
            || patch::hash_in_key(a) != patch::hash_in_key(b)
        {
            continue;
        }
        let package = &baseline["packages"][release];
        let Some((owner, version)) = pin::manifest_identity(release, package) else {
            continue;
        };
        for (group, name, old) in graph::dep_edges(&baseline["snapshots"][a]) {
            let Some((old, new)) = old
                .as_str()
                .zip(current["snapshots"][b][group][name].as_str())
            else {
                continue;
            };
            let Some((left, right)) = target(baseline, name, old, &mut scratch).zip(target(
                current,
                name,
                new,
                &mut scratch,
            )) else {
                continue;
            };
            if left == right {
                continue;
            }
            if let Some(range) = package["peerDependencies"][name].as_str()
                && direct(roles[0], a, name)
                && direct(roles[1], b, name)
                && let Some((old_name, old_version)) = pin::package_parts(pin::package_key(left))
                && let Some((new_name, new_version)) = pin::package_parts(pin::package_key(right))
                && old_name == new_name
                && let (Ok(good), Ok(bad)) = (old_version.parse(), new_version.parse())
                && rules.relevant(name, owner, version).is_empty()
                && !config.peer_rules.allows_binding(
                    (owner, Some(version)),
                    name,
                    Some(new),
                    Some(&bad),
                )
            {
                let declared = PeerRange::new(range, mode);
                if declared.accepts_provider(range, old_version, Some(&good), None) == Some(true)
                    && declared.accepts_provider(range, new_version, Some(&bad), None)
                        == Some(false)
                {
                    return true;
                }
            }
            pending.push((left, right));
        }
    }
    false
}

impl<'a> Groups<'a> {
    pub(super) fn improves(
        &mut self,
        [base, installed]: [&'a Lockfile; 2],
        current: &Value,
        keys @ [old, new]: [&str; 2],
        config: &WorkspaceConfig,
    ) -> bool {
        if pin::package_key(old) != pin::package_key(new) {
            return false;
        }
        *self
            .checked
            .entry((old.into(), new.into()))
            .or_insert_with(|| {
                let doc = base.project().expect("checked baseline");
                let (old, _) = graph::section(doc, "snapshots")
                    .and_then(|s| s.get_key_value(old))
                    .expect("validated importer snapshot");
                resolve::immutable_subtree(base, installed, old, &mut self.immutable)
                    && restores_support(
                        [doc, current],
                        keys,
                        config,
                        [base, installed].map(|lock| lock.peer_selections(DocumentKind::Project)),
                    )
            })
    }

    pub(super) fn propose(&mut self, [old, new]: &[String; 2], edge: Edge<'a>) {
        let group = self.proposed.entry(new.clone()).or_insert_with(|| Group {
            baseline: old.clone(),
            allowed: true,
            roots: BTreeSet::new(),
            edits: Vec::new(),
        });
        group.allowed &= group.baseline == *old;
        group.roots.insert((edge.1.clone(), edge.2, edge.3.clone()));
        group.edits.push(edge);
    }

    pub(super) fn finish(
        mut self,
        [baseline, installed]: [&'a Lockfile; 2],
        current: &Value,
        config: &WorkspaceConfig,
        hook: Option<&resolve::published::HookWitness<'_>>,
        plan: &mut Restorations<'a>,
    ) -> Result<(), LockfileError> {
        if self.proposed.is_empty() {
            return Ok(());
        }
        let base = baseline.project().expect("checked baseline");
        let wire = installed.peer_selections(DocumentKind::Project);
        let mut owners = graph::SourceOwnership::with_selections(current, wire);
        let mut scratch = String::new();
        for (id, record) in graph::section(current, "importers").into_iter().flatten() {
            for group in schema::DEPENDENCY_GROUPS {
                for (name, pin) in graph::section(record, group).into_iter().flatten() {
                    if let Some(chosen) = pin["version"]
                        .as_str()
                        .and_then(|r| target(current, name, r, &mut scratch))
                        && let Some(proposal) = self.proposed.get_mut(chosen)
                        && !proposal.roots.contains(&(id.clone(), group, name.clone()))
                    {
                        proposal.allowed = false;
                    }
                }
            }
        }
        // A shortened identity may hide a changed direct peer in its record.
        // Its existing baseline body must witness the exact replacement, and
        // every importer reaching it must participate in the same move.
        for (key, record) in graph::section(current, "snapshots").into_iter().flatten() {
            for (group, name, value) in graph::dep_edges(record) {
                let Some(proposal) = value
                    .as_str()
                    .and_then(|r| target(current, name, r, &mut scratch))
                    .and_then(|key| self.proposed.get_mut(key))
                    .filter(|g| g.allowed)
                else {
                    continue;
                };
                let previous = &base["snapshots"][key];
                let prior = previous[group][name].as_str();
                let release = pin::package_key(key);
                if !graph::declares_peer(current, &current["packages"][release], name)
                    || !direct(wire, key, name)
                    || !baseline.same_project_peers(installed, key)
                    || !graph::same_package(
                        &base["packages"][release],
                        &current["packages"][release],
                    )
                    || prior.and_then(|p| target(base, name, p, &mut scratch))
                        != Some(proposal.baseline.as_str())
                {
                    proposal.allowed = false;
                    continue;
                }
                let mut restored = record.clone();
                restored[group][name] = previous[group][name].clone();
                if !graph::same_snapshot(&restored, previous) {
                    proposal.allowed = false;
                    continue;
                }
                owners.visit(&BTreeSet::from([key.as_str()]), |_, id| {
                    // A consumer can also live in a workspace which already
                    // retained the supported provider on both sides.
                    proposal.allowed &= proposal.roots.iter().any(|(root, _, _)| root == id)
                        || [base, current].into_iter().all(|doc| {
                            crate::peer::importer_scope(
                                &doc["importers"],
                                id,
                                config.resolution.workspace_root_peers,
                            )
                            .get(name)
                            .and_then(|raw| target(doc, name, raw, &mut scratch))
                                == Some(proposal.baseline.as_str())
                        });
                });
                if proposal.allowed
                    && let Some(hook) = hook
                {
                    proposal.allowed = hook.admits(base, key)?;
                }
                proposal.edits.push((
                    "snapshots",
                    key.clone(),
                    group,
                    name.clone(),
                    prior.expect("witnessed peer"),
                ));
            }
        }
        for record in wire.into_iter().flat_map(|w| w.values()) {
            for (name, peer) in record {
                if let Some(key) = peer
                    .below()
                    .and_then(|r| target(current, name, r, &mut scratch))
                    && let Some(proposal) = self.proposed.get_mut(key)
                {
                    proposal.allowed = false;
                }
            }
        }
        for proposal in self.proposed.into_values().filter(|g| g.allowed) {
            plan.edges.extend(proposal.edits);
        }
        Ok(())
    }
}
