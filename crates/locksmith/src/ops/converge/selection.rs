//! Evaluate complete, already witnessed alternatives to an installed range pin.
//!
//! The checked graph supplies both the domain and the immutable snapshot bodies.
//! A choice only redirects importer roots. Its consumers must find their exact
//! instances in the same graph, so no new peer identity or child pin is guessed.

mod evidence;
mod search;

use super::{ChangeSet, ConvergeOptions, ConvergeStrategy};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    resolve,
};
use petgraph::unionfind::UnionFind;
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(super) struct Selection {
    pub importer: String,
    pub name: String,
    pub alternatives: Vec<String>,
    pub reason: String,
    pub limited: bool,
}

#[derive(Clone, Copy)]
struct Root<'a> {
    importer: &'a str,
    group: &'static str,
    name: &'a str,
    key: &'a str,
    raw: &'a str,
    before: Option<&'a str>,
    specifier: &'a str,
    edited_range: bool,
    keep: bool,
    protect_project: bool,
}

impl<'a> Root<'a> {
    fn package(self) -> &'a str {
        pin::package_parts(pin::package_key(self.key)).map_or(self.name, |(name, _)| name)
    }

    fn reference(self, key: &str) -> String {
        pin::reference(self.name, key)
    }

    fn selection(self, alternatives: Vec<String>, reason: &str, limited: bool) -> Selection {
        Selection {
            importer: self.importer.into(),
            name: self.name.into(),
            alternatives,
            reason: reason.into(),
            limited,
        }
    }
}

fn roots<'a>([before, after]: [&'a Value; 2], inputs: ChangeSet<'_>) -> Vec<Root<'a>> {
    let edited: BTreeSet<_> = inputs
        .manifests
        .iter()
        .filter(|change| change.before != change.after)
        .map(|change| change.importer)
        .collect();
    let mut roots = Vec::new();
    let mut scratch = String::new();
    for (id, importer) in graph::section(after, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, entry) in graph::section(importer, group).into_iter().flatten() {
                let raw = entry["version"]
                    .as_str()
                    .expect("checked importer reference");
                // Moving a dependency between groups can retain its previous release.
                let old = super::importer_dependency(before, id, name).map(|(_, edge)| edge);
                let specifier = entry["specifier"]
                    .as_str()
                    .expect("checked importer specifier");
                roots.push(Root {
                    importer: id,
                    group,
                    name,
                    key: resolve::resolved_snapshot(after, name, raw, &mut scratch).unwrap_or(raw),
                    raw,
                    before: old
                        .and_then(|entry| entry["version"].as_str())
                        .and_then(|r| resolve::resolved_snapshot(before, name, r, &mut scratch)),
                    specifier,
                    keep: !inputs.keep_installed.is_empty()
                        && inputs.keep_installed.contains(&(id.clone(), name.clone())),
                    edited_range: old.is_none_or(|d| d["specifier"] != specifier),
                    protect_project: !edited.contains(id.as_str()),
                });
            }
        }
    }
    roots.sort_unstable_by_key(|root| (root.importer, root.name, root.group));
    roots
}

type Index<'a> = BTreeMap<&'a str, Vec<&'a str>>;

/// Only a new or changed registry range with no retained release can initiate
/// a choice. A compatible historical pin takes precedence over any version rank.
fn ranges<'a>(
    roots: &[Root<'a>],
    live: &Index<'a>,
    config: &WorkspaceConfig,
) -> BTreeMap<usize, Vec<&'a str>> {
    let mut ranges = BTreeMap::new();
    for (index, &root) in roots.iter().enumerate() {
        if root.keep
            || !root.edited_range
            || root
                .before
                .is_some_and(|before| pin::package_key(before) == pin::package_key(root.key))
        {
            continue;
        }
        let selector = pin::pinned_specifier(root.specifier, root.raw, Some(config));
        let matches = |key| pin::range_accepts(root.name, selector, &root.reference(key), config);
        if root.before.is_some_and(matches) || !matches(root.key) {
            continue;
        }
        let candidates: Vec<_> = live
            .get(root.package())
            .into_iter()
            .flatten()
            .copied()
            .filter(|&key| matches(key))
            .collect();
        if candidates
            .iter()
            .any(|key| pin::package_key(key) != pin::package_key(root.key))
        {
            ranges.insert(index, candidates);
        }
    }
    ranges
}

/// Include consumers of a consumer's own peers, even for flattened keys.
/// The initial relation can overapproximate. The concrete checks below decide
/// which bindings are actually inherited and which are supplied locally.
fn components(
    roots: &[Root<'_>],
    pivots: impl Iterator<Item = usize>,
    result: &Lockfile,
    inherit: bool,
) -> (UnionFind<usize>, BTreeSet<usize>) {
    let doc = result.project().expect("converged project");
    let wire = result.peer_selections(DocumentKind::Project);
    let reverse = graph::ReverseOwners::with_selections(doc, wire);
    let mut readers = BTreeMap::<_, Vec<_>>::new();
    for (key, record) in graph::section(doc, "snapshots").into_iter().flatten() {
        let package = &doc["packages"][pin::package_key(key)];
        for name in graph::direct_peer_names(doc, package, record) {
            readers.entry(name).or_default().push(key.as_str());
        }
    }
    let mut groups = UnionFind::new(roots.len());
    let mut affected = BTreeSet::new();
    for id in pivots {
        let pivot = roots[id];
        affected.insert(id);
        let mut pending: Vec<_> = [pivot.name, pivot.package()]
            .into_iter()
            .flat_map(|name| readers.get(name).into_iter().flatten().copied())
            .collect();
        let mut consumers = BTreeSet::new();
        while let Some(key) = pending.pop() {
            if consumers.insert(key) {
                pending.extend(reverse.parents_of(key));
            }
        }
        for (i, root) in roots.iter().enumerate() {
            if (root.importer == pivot.importer || (inherit && pivot.importer == "."))
                && consumers.contains(root.key)
            {
                groups.union(id, i);
                affected.insert(i);
            }
        }
    }
    (groups, affected)
}

fn couple_projects<'a>(
    roots: &mut [Root<'a>],
    domains: &mut search::Domains<'a>,
    affected: &BTreeSet<usize>,
    evidence: &evidence::Evidence<'a>,
    components: &mut UnionFind<usize>,
) {
    // An unedited project contributes once, even if several independent
    // providers can change it. A fixed change is common to every solution.
    let mut variable_projects = BTreeSet::new();
    for (&i, domain) in domains.iter_mut() {
        if let Some(variants) = domain {
            variants.retain(|v| {
                v.demands.iter().all(|(&provider, &expected)| {
                    affected.contains(&provider) || roots[provider].key == expected
                })
            });
            if roots[i].protect_project && variants.iter().any(|v| v.changes > 0) {
                variable_projects.insert(roots[i].importer);
            }
        }
    }
    for (i, root) in roots.iter().enumerate() {
        if variable_projects.contains(root.importer) {
            let fixed_change = match domains.get(&i) {
                Some(Some(options)) => options.iter().all(|v| v.changes > 0),
                _ => evidence.changed_edges(root.before, root.key) > 0,
            };
            if fixed_change {
                variable_projects.remove(root.importer);
            }
        }
    }
    let mut projects = BTreeMap::new();
    for (&i, domain) in domains.iter() {
        let root = &mut roots[i];
        root.protect_project = variable_projects.contains(root.importer);
        if root.protect_project
            && domain.iter().flatten().any(|v| v.changes > 0)
            && let Some(other) = projects.insert(root.importer, i)
        {
            components.union(i, other);
        }
    }
}

type Forwarded<'a> = BTreeMap<usize, Vec<(Option<&'a str>, &'a str)>>;

fn couple_instances<'a>(
    base: &Value,
    result: &'a Lockfile,
    live: &HashSet<pin::SnapshotKey<&str>>,
    roots: &[Root<'_>],
    affected: &BTreeSet<usize>,
    domains: &mut search::Domains<'a>,
    components: &mut UnionFind<usize>,
) -> Forwarded<'a> {
    let doc = result.project().expect("converged project");
    // A snapshot reachable from a fixed root is present under every assignment.
    // Only the remaining new instances can couple otherwise independent groups.
    let fixed = graph::reachable_from_references(
        doc,
        roots
            .iter()
            .enumerate()
            .filter(|(i, _)| !affected.contains(i) || domains[i].as_ref().is_none_or(Vec::is_empty))
            .filter_map(|(_, r)| Some((r.name, pin::SnapshotLocator::from_raw(r.raw)?))),
        None,
    );
    let prior = graph::reachable_snapshots_from(
        base,
        graph::section(base, "importers").into_iter().flatten(),
    );
    // Scoped pruning preserves each existing orphan and its ordinary edges.
    // Those edges keep records on disk without making them reachable from
    // a workspace for scoring. A v13 Below selection alone cannot do that.
    let orphan_edges = graph::section(doc, "snapshots")
        .filter(|rows| schema::is_v13(doc) && rows.len() != live.len())
        .into_iter()
        .flatten()
        .filter(|(key, _)| !live.contains(key.as_str()))
        .flat_map(|(_, body)| graph::dep_edges(body))
        .filter_map(|(_, name, raw)| {
            Some((
                name.as_str(),
                pin::SnapshotReference::from_record(raw)?.snapshot()?,
            ))
        });
    let preserved = graph::reachable_from_references(doc, orphan_edges, None);
    let always_present = |key: &str| fixed.contains(key) || preserved.contains(key);
    let mut scratch = String::new();
    let mut forwarded = Vec::new();
    let mut participants = BTreeSet::new();
    for (source, bindings) in result
        .peer_selections(DocumentKind::Project)
        .into_iter()
        .flatten()
    {
        for (name, role) in bindings {
            if let Some(key) = role
                .below()
                .and_then(|r| resolve::resolved_snapshot(doc, name, r, &mut scratch))
                && !always_present(key)
                && doc["snapshots"].get(source).is_some()
            {
                participants.insert(key);
                participants.insert(source.as_str());
                forwarded.push((source.as_str(), key));
            }
        }
    }
    let mut holders = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for (&i, domain) in domains.iter_mut() {
        for choice in domain.iter_mut().flatten() {
            for &provider in choice.demands.keys() {
                if affected.contains(&provider) {
                    components.union(i, provider);
                }
            }
            for &key in choice.added.intersection(&participants) {
                choice.forwarded.insert(key);
                if !always_present(key)
                    && let Some(other) = holders.insert(key, i)
                {
                    components.union(i, other);
                }
            }
            choice
                .added
                .retain(|&key| !fixed.contains(key) && !prior.contains(key));
            for &key in &choice.added {
                if let Some(other) = owners.insert(key, i) {
                    components.union(i, other);
                }
            }
        }
    }

    let mut requirements = BTreeMap::<_, Vec<_>>::new();
    for (source, target) in forwarded {
        if let Some(&holder) = holders.get(target) {
            let selected = holders.get(source).map(|&other| {
                components.union(holder, other);
                source
            });
            requirements
                .entry(holder)
                .or_default()
                .push((selected, target));
        }
    }
    requirements
}

pub(super) fn choose(
    baseline: &Lockfile,
    installed: &Lockfile,
    mut result: Lockfile,
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    strategy: ConvergeStrategy,
) -> Result<(Lockfile, Vec<Selection>), LockfileError> {
    let base = baseline.project().expect("baseline project");
    let doc = result.project().expect("converged project");
    let mut roots = roots([base, doc], inputs);
    let inferred;
    let configuration = match options.configuration {
        Some(config) => config,
        None => {
            inferred = WorkspaceConfig {
                pnpm_version: result.recorded_pnpm_version(),
                ..WorkspaceConfig::default()
            };
            &inferred
        }
    };
    let mut live = Index::new();
    let records = graph::section(doc, "importers").into_iter().flatten();
    let reachable = graph::reachable_snapshots_from(doc, records);
    for key in &reachable {
        let key = key.into_str();
        if let Some((package, _)) = pin::package_parts(pin::package_key(key)) {
            live.entry(package).or_default().push(key);
        }
    }
    for keys in live.values_mut() {
        keys.sort_unstable();
    }
    let ranges = ranges(&roots, &live, configuration);
    if ranges.is_empty() {
        return Ok((result, Vec::new()));
    }
    let mut evidence =
        evidence::Evidence::new([baseline, installed, &result], inputs, configuration);
    let (mut components, affected) = components(
        &roots,
        ranges.keys().copied(),
        &result,
        configuration.resolution.workspace_root_peers,
    );
    let mut domains = BTreeMap::new();
    for &i in &affected {
        let root = roots[i];
        let candidates = if let Some(pins) = ranges.get(&i) {
            pins.clone()
        } else if root.keep {
            vec![root.key]
        } else {
            live.get(root.package())
                .into_iter()
                .flatten()
                .copied()
                .filter(|key| pin::package_key(key) == pin::package_key(root.key))
                .collect()
        };
        domains.insert(i, evidence.domain(root, &roots, candidates));
    }

    couple_projects(
        &mut roots,
        &mut domains,
        &affected,
        &evidence,
        &mut components,
    );
    let requirements = couple_instances(
        base,
        &result,
        &reachable,
        &roots,
        &affected,
        &mut domains,
        &mut components,
    );
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for i in affected {
        groups.entry(components.find(i)).or_default().push(i);
    }
    let mut selections = Vec::new();
    let mut edits = Vec::new();
    for group in groups.values() {
        let pivots = group.iter().copied().filter(|i| ranges.contains_key(i));
        let required: Vec<_> = group
            .iter()
            .flat_map(|i| requirements.get(i).into_iter().flatten())
            .copied()
            .collect();
        let outcome = search::solve(group, &roots, &domains, &required);
        for i in pivots {
            selections.push(outcome.report(i, &roots, strategy));
        }
        if strategy == ConvergeStrategy::Stable {
            for (i, key) in outcome.selected {
                let root = roots[i];
                if root.key != key {
                    edits.push((
                        root.importer.to_owned(),
                        root.group,
                        root.name.to_owned(),
                        root.reference(key),
                    ));
                }
            }
        }
    }
    if !edits.is_empty() {
        let previous = result.clone();
        let project = result
            .document_mut(DocumentKind::Project)
            .expect("converged project");
        for (id, group, name, target) in edits {
            project["importers"][id][group][name]["version"] = Value::String(target);
        }
        graph::prune_scoped(
            project,
            DocumentKind::Project,
            previous.project().expect("source"),
            options.configuration,
        )?;
        if let Some(times) = resolve::metadata::publication_times(
            project,
            [base, installed.project().expect("installed project")],
            options.configuration,
        ) {
            project["time"] = times;
        }
        result.validate_with_config(options.configuration)?;
    }
    Ok((result, selections))
}
