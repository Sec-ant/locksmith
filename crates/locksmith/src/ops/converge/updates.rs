//! Check what would be lost by restoring a historical pin. A normal
//! dependency edit still converges independently of these installed choices.
use super::{ChangeSet, ConvergeOptions, DecisionKind, importer_dependency};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, graph::impact::Site, pin},
    resolve::{self, AlignedOwner, ordinary::checked_roots},
};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum Update {
    Requested,
    Transitive,
    Deduplicated,
    RequiredPeer,
}

impl Update {
    pub(super) fn kind(self) -> DecisionKind {
        match self {
            Self::RequiredPeer => DecisionKind::Required,
            _ => DecisionKind::Choice,
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Requested => "An explicit request preserves this installed dependency tree.",
            Self::Transitive => {
                "Preserved a transitive update with unchanged workspace declarations and direct pins."
            }
            Self::Deduplicated => "Preserved the shared release selected by autoDedupe.",
            Self::RequiredPeer => "The installation supplies a previously missing required peer.",
        }
    }
}

pub(super) type Reasons<'a> = BTreeMap<(Site<'a>, &'a str), Update>;

/// Only paths sharing an installed release can witness its split. Another
/// version of the same package may have drifted independently.
fn split_releases(locks: [&Lockfile; 2]) -> HashSet<(&str, &str)> {
    let mut first = HashMap::new();
    let mut split = HashSet::new();
    resolve::SharedRootEdits::compare_installation(locks, |_, _, pair| {
        let [installed, proposed] = pair.map(pin::package_key);
        if !installed.contains(':') && !proposed.contains(':') {
            let prior = *first.entry(installed).or_insert(proposed);
            if prior != proposed {
                split.extend([(installed, prior), (installed, proposed)]);
            }
        }
    });
    // Reusing another live release (for example an existing peer provider)
    // does not add a version to the graph.
    split.retain(|(_, proposed)| !first.contains_key(proposed));
    split
}

fn only_transitive(
    [base, native]: [&Value; 2],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    config: &WorkspaceConfig,
) -> bool {
    inputs.manifests.iter().all(|m| m.before == m.after)
        && base["importers"] == native["importers"]
        && options
            .baseline_configuration
            .is_none_or(|c| c.same_resolution_configuration(config))
        && crate::model::schema::same_override_order(base, native)
        && [
            "lockfileVersion",
            "overrides",
            "packageExtensionsChecksum",
            "pnpmfileChecksum",
            "patchedDependencies",
            "catalogs",
            "settings",
            "ignoredOptionalDependencies",
        ]
        .into_iter()
        .all(|field| base[field] == native[field])
}

#[derive(Default)]
struct Requested<'a> {
    snapshots: HashSet<&'a str>,
    linked: HashSet<&'a str>,
}

/// A workspace link loads the member's runtime dependencies. Links in
/// snapshots are relative to the lockfile, those in importers to the member.
fn requested<'a>(lock: &'a Lockfile, inputs: ChangeSet<'_>) -> Requested<'a> {
    let doc = lock.project().expect("convergence input");
    let links = graph::LinkedProjects::new(doc.get("importers"));
    let mut seen = Requested::default();
    let mut scratch = String::new();
    let mut pending: Vec<_> = inputs
        .keep_installed
        .iter()
        .filter_map(|(id, alias)| {
            let (_, entry) = importer_dependency(doc, id, alias)?;
            Some((id.as_str(), alias.as_str(), entry["version"].as_str()?))
        })
        .collect();
    while let Some((from, alias, raw)) = pending.pop() {
        if let Some(path) = raw.strip_prefix("link:") {
            let target = links.resolve(from, path);
            if let Some((id, member)) =
                graph::section(doc, "importers").and_then(|m| m.get_key_value(&target))
                && seen.linked.insert(id)
            {
                pending.extend(graph::dep_edges(member).filter_map(|(_, name, dep)| {
                    Some((id.as_str(), name.as_str(), dep["version"].as_str()?))
                }));
            }
        } else if let Some(key) = resolve::resolved_snapshot(doc, alias, raw, &mut scratch)
            && seen.snapshots.insert(key)
        {
            let children = graph::dep_edges(&doc["snapshots"][key])
                .filter_map(|(_, name, raw)| Some((".", name.as_str(), raw.as_str()?)));
            let below = lock
                .project_peer_selection(key)
                .into_iter()
                .flatten()
                .filter_map(|(name, role)| Some((".", name.as_str(), role.below()?)));
            pending.extend(children.chain(below));
        }
    }
    seen
}

#[derive(Default)]
struct Updates<'a> {
    roots: HashSet<&'a str>,
    shared: Vec<(&'a str, &'static str, &'a str, &'a str)>,
    direct: checked_roots::DirectUpdates<'a>,
    reasons: Reasons<'a>,
}

impl<'a> Updates<'a> {
    fn apply(
        self,
        locks: [&Lockfile; 3],
        config: &WorkspaceConfig,
    ) -> Result<(Option<Lockfile>, Reasons<'a>), LockfileError> {
        let [baseline, candidate, selected] = locks;
        if self.reasons.is_empty() {
            return Ok((None, self.reasons));
        }
        let mut result = selected.clone();
        if !self.shared.is_empty() {
            let doc = result
                .document_mut(DocumentKind::Project)
                .expect("selected project");
            for (parent, group, alias, pin) in self.shared {
                doc["snapshots"][parent][group][alias] = pin.into();
            }
            graph::prune_scoped(
                doc,
                DocumentKind::Project,
                selected.project().unwrap(),
                Some(config),
            )?;
            result.checked_project_with_config(Some(config))?;
        }
        if !self.roots.is_empty() {
            result =
                checked_roots::installed([candidate, &result], &self.roots, config, &self.direct)?;
        }
        if !resolve::SharedRootEdits::keeps_ordinary_relations([
            baseline, candidate, selected, &result,
        ]) {
            return Err(crate::model::error::missing(
                &["snapshots"],
                "preserving the installed update would change which dependencies share an instance",
            ));
        }
        Ok((Some(result), self.reasons))
    }
}

pub(super) fn preserve<'a>(
    locks: [&'a Lockfile; 3],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
) -> Result<(Option<Lockfile>, Reasons<'a>), LockfileError> {
    let [_, candidate, selected] = locks;
    let [base, native, output] = locks.map(|l| l.project().expect("convergence input"));
    if std::ptr::eq(native, output) || native.get("snapshots").is_none() {
        return Ok((None, Reasons::new()));
    }
    let inferred;
    let config = match options.configuration {
        Some(config) => config,
        None => {
            inferred = WorkspaceConfig::from_lock_settings(
                native,
                candidate.recorded_pnpm_version().as_ref(),
            )?;
            &inferred
        }
    };
    let split = if config.auto_dedupe_for(native) || native["settings"]["autoDedupe"] == true {
        split_releases([candidate, selected])
    } else {
        HashSet::new()
    };
    let transitive_only = only_transitive([base, native], inputs, options, config);
    let [wanted, prior] = [candidate, selected].map(|l| requested(l, inputs));
    let mut plan = Updates::default();
    let mut missing = HashSet::new();
    resolve::SharedRootEdits::compare_installation(
        [candidate, selected],
        |owner, alias, [installed, proposed]| {
            let [new, old] = [installed, proposed].map(pin::package_key);
            if new != old {
                // pnpm audit can update a parent and its child without
                // changing a direct declaration or pin.
                let reason = match owner {
                    AlignedOwner::Importer(id, group)
                        if wanted.linked.contains(id)
                            && prior.linked.contains(id)
                            && graph::SNAPSHOT_GROUPS.contains(&group) =>
                    {
                        Update::Requested
                    }
                    // Co-owners of the same instance in both graphs must
                    // stay together when an installed child is kept.
                    AlignedOwner::Snapshot(_)
                        if wanted.snapshots.contains(installed)
                            && prior.snapshots.contains(proposed) =>
                    {
                        Update::Requested
                    }
                    AlignedOwner::Snapshot([parent, previous])
                        if transitive_only
                            && output["snapshots"][previous] == base["snapshots"][previous]
                            && !graph::declares_peer(
                                native,
                                &native["packages"][pin::package_key(parent)],
                                alias,
                            )
                            && !graph::transitive(&native["snapshots"][parent])
                                .any(|name| name == alias) =>
                    {
                        Update::Transitive
                    }
                    _ if split.contains(&(new, old)) => Update::Deduplicated,
                    _ => return,
                };
                let (site, root) = match owner {
                    AlignedOwner::Importer(id, group) => {
                        plan.direct.insert((id, group, alias), [new, old]);
                        (Site::Importer(id), installed)
                    }
                    AlignedOwner::Snapshot([parent, _]) => (Site::Snapshot(parent), parent),
                };
                plan.reasons.insert((site, alias), reason);
                if matches!(reason, Update::Deduplicated)
                    && let AlignedOwner::Snapshot([parent, previous]) = owner
                    && let Some((group, pin)) = checked_roots::shared_child(
                        [candidate, selected],
                        [parent, previous],
                        alias,
                        installed,
                    )
                {
                    plan.shared.push((parent, group, alias, pin));
                } else {
                    plan.roots.insert(root);
                }
                return;
            }
            let pkg = &output["packages"][old];
            for (name, range) in graph::section(pkg, "peerDependencies")
                .into_iter()
                .flatten()
            {
                if pkg["peerDependenciesMeta"][name]["optional"] != true
                    && graph::dependency(&output["snapshots"][proposed], name).is_none()
                    && native["packages"][new]["peerDependencies"].get(name) == Some(range)
                    && graph::dependency(&native["snapshots"][installed], name).is_some()
                    && !matches!(
                        candidate
                            .project_peer_selection(installed)
                            .and_then(|peers| peers.get(name)),
                        Some(graph::PeerBinding::Below(_))
                    )
                {
                    missing.insert((installed, proposed, name.as_str()));
                }
            }
        },
    );
    if !plan.reasons.is_empty() || !missing.is_empty() {
        candidate.checked_project_with_config(Some(config))?;
        let mut peers =
            resolve::required_peers::PeerChecks::new(native, output, config, inputs.projects);
        for (installed, proposed, name) in missing {
            if peers.repaired_missing(installed, proposed, name, &config.peer_rules) {
                plan.roots.insert(installed);
                plan.reasons
                    .insert((Site::Snapshot(installed), name), Update::RequiredPeer);
            }
        }
    }
    plan.apply(locks, config)
}
