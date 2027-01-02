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

/// Restore only genuine consolidations. Each installed release must replace
/// multiple proposed releases, and every reader of a replaced release must
/// participate. Otherwise the next convergence can undo the apparent dedupe.
fn split_releases(locks: [&Lockfile; 2]) -> HashSet<(&str, &str)> {
    let mut targets = HashMap::<_, HashSet<_>>::new();
    let mut sources = HashMap::<_, Vec<_>>::new();
    let mut covered = HashSet::new();
    let mut retained = HashSet::new();
    let slot = |owner| match owner {
        AlignedOwner::Importer(id, group) => (id, Some(group)),
        AlignedOwner::Snapshot([_, parent]) => (parent, None),
    };
    resolve::SharedRootEdits::compare_installation(locks, |owner, alias, pair| {
        let [installed, proposed] = pair.map(pin::package_key);
        if installed == proposed {
            retained.insert(installed);
        } else if !installed.contains(':') && !proposed.contains(':') {
            covered.insert((slot(owner), alias, pair[1]));
            if targets.entry(installed).or_default().insert(proposed) {
                sources.entry(proposed).or_default().push(installed);
            }
        }
    });
    let shared = |release, choices: &HashSet<_>| choices.len() > 1 || retained.contains(release);
    if !targets
        .iter()
        .any(|(&release, choices)| shared(release, choices))
    {
        return HashSet::new();
    }
    let mut blocked = Vec::new();
    for (&release, choices) in &targets {
        if !shared(release, choices) {
            blocked.extend(choices);
        }
    }
    // An unaligned path (e.g. a dependency removed from a newer wrapper)
    // can keep a release live on either side. Include peer edges and skip orphans.
    let [native, selected] = locks;
    let packages = &native.project().expect("installed project")["packages"];
    if sources
        .keys()
        .any(|&release| packages.get(release).is_some())
    {
        resolve::SharedRootEdits::compare_installation([native; 2], |_, _, [key, _]| {
            let release = pin::package_key(key);
            if sources.contains_key(release) {
                blocked.push(release);
            }
        });
    }
    resolve::SharedRootEdits::compare_installation([selected; 2], |owner, alias, [key, _]| {
        let release = pin::package_key(key);
        if sources.contains_key(release) && !covered.contains(&(slot(owner), alias, key)) {
            blocked.push(release);
        }
    });
    // A veto can leave another installed release with a single witness.
    // Walk the affected pairs once, without rebuilding the lockfile.
    while let Some(old) = blocked.pop() {
        for new in sources.remove(old).into_iter().flatten() {
            let choices = targets.get_mut(new).expect("aligned release");
            choices.remove(old);
            if !shared(new, choices) {
                blocked.extend(choices.iter());
            }
        }
    }
    sources
        .into_iter()
        .flat_map(|(old, releases)| releases.into_iter().map(move |new| (new, old)))
        .collect()
}

fn only_transitive(
    [base, native]: [&Value; 2],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    config: &WorkspaceConfig,
) -> bool {
    inputs.manifests.iter().all(|m| m.before == m.after)
        && base["importers"] == native["importers"]
        && inputs
            .pruned_baseline
            .or(options.baseline_configuration)
            .is_none_or(|c| c.same_resolution_configuration(config))
        && (inputs.pruned_baseline.is_some()
            || base["patchedDependencies"] == native["patchedDependencies"])
        && crate::model::schema::same_override_order(base, native)
        && [
            "lockfileVersion",
            "overrides",
            "packageExtensionsChecksum",
            "pnpmfileChecksum",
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
    retained: Vec<checked_roots::RetainedChild<'a>>,
}

impl Updates<'_> {
    fn has_edits(&self) -> bool {
        !self.roots.is_empty() || !self.shared.is_empty()
    }

    fn apply(
        self,
        locks: [&Lockfile; 3],
        config: &WorkspaceConfig,
        projects: &resolve::WorkspaceProjects<'_>,
    ) -> Result<Option<Lockfile>, LockfileError> {
        let [baseline, candidate, selected] = locks;
        if !self.has_edits() {
            return Ok(None);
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
            result = checked_roots::installed(
                [candidate, &result],
                &self.roots,
                config,
                &self.direct,
                &self.retained,
                projects,
            )?;
        }
        if !resolve::SharedRootEdits::keeps_ordinary_relations([
            baseline, candidate, selected, &result,
        ]) {
            return Err(crate::model::error::missing(
                &["snapshots"],
                "preserving the installed update would change which dependencies share an instance",
            ));
        }
        Ok(Some(result))
    }
}

pub(super) fn preserve<'a>(
    locks: [&'a Lockfile; 3],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    mut reasons: Option<&mut Reasons<'a>>,
) -> Result<Option<Lockfile>, LockfileError> {
    let [baseline, candidate, selected] = locks;
    let [base, native, output] = locks.map(|l| l.project().expect("convergence input"));
    if std::ptr::eq(native, output) || native.get("snapshots").is_none() {
        return Ok(None);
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
                    AlignedOwner::Snapshot(parents) => {
                        // Restoring an ancestor never grants permission to
                        // replace an independently selected ordinary child.
                        plan.retained.push(checked_roots::RetainedChild {
                            parents,
                            alias,
                            children: [installed, proposed],
                        });
                        return;
                    }
                    _ => return,
                };
                let (site, root) = match owner {
                    AlignedOwner::Importer(id, group) => {
                        plan.direct.insert((id, group, alias), [new, old]);
                        (Site::Importer(id), installed)
                    }
                    AlignedOwner::Snapshot([parent, _]) => (Site::Snapshot(parent), parent),
                };
                if let Some(report) = &mut reasons {
                    report.insert((site, alias), reason);
                }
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
    if !plan.has_edits() && missing.is_empty() {
        return Ok(None);
    }
    let source = super::installed::update_source(locks, options, config)?;
    if !missing.is_empty() {
        let native = source.project().expect("checked installation");
        let mut peers =
            resolve::required_peers::PeerChecks::new(native, output, config, inputs.projects);
        for (installed, proposed, name) in missing {
            if peers.repaired_missing(installed, proposed, name, &config.peer_rules) {
                plan.roots.insert(installed);
                if let Some(report) = &mut reasons {
                    report.insert((Site::Snapshot(installed), name), Update::RequiredPeer);
                }
            }
        }
    }
    plan.apply([baseline, &source, selected], config, inputs.projects)
}
