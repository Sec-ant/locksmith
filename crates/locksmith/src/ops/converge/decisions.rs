//! Describe the installed and accepted graphs against the same baseline.
mod edges;
mod evidence;
mod records;
mod trace;

use crate::model::graph::impact::{Exposure, Site};
use edges::Source;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use trace::Comparison;

use super::{ChangeSet, ConvergeOptions, ConvergeStrategy, selection::Selection};
use crate::{Lockfile, Value, model::graph, model::pin};

/// The result of one successful convergence, including changes that survived it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct ConvergeReport {
    /// Version of the serialized decision report.
    pub schema_version: u32,
    /// Policy used when multiple installed assignments were available.
    pub strategy: ConvergeStrategy,
    /// Difference between the baseline and the original installation.
    pub installed: ConvergeDelta,
    /// Difference between the baseline and the accepted result.
    pub converged: ConvergeDelta,
    /// Changes grouped under the dependency or rule that led to them.
    pub groups: Vec<ConvergeGroup>,
}

/// Changes in the project graph relative to the baseline.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct ConvergeDelta {
    /// New snapshot keys.
    pub snapshots_added: usize,
    /// Added snapshots whose release was already recorded in the baseline.
    pub of_existing_releases: usize,
    /// New release metadata keys.
    pub packages_added: usize,
    /// Snapshot keys missing from the new graph.
    pub snapshots_removed: usize,
    /// Release metadata keys missing from the new graph.
    pub packages_removed: usize,
    /// Ordinary dependency edges that switched releases.
    pub version_changes: usize,
    /// Peer dependencies that switched provider instances.
    pub peer_rebindings: usize,
    /// Snapshot records changed under the same identity.
    pub snapshot_changes: usize,
    /// Reachable release keys whose artifact identity changed.
    pub artifact_changes: usize,
    /// Catalog entries added, changed or removed, counted by slot and name.
    pub catalog_changes: usize,
    /// Dependencies that changed group or binding role.
    pub role_changes: usize,
    /// Importer records added, modified or deleted.
    pub changed_importers: Vec<String>,
    /// Other workspaces with a path to a change.
    pub additional_workspaces: Vec<String>,
}

/// Changes associated with the same dependency or rule. Reachability indicates
/// potential impact; it does not imply an invalid consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct ConvergeGroup {
    /// Location of the initiating change in the normalized graph.
    pub path: Vec<String>,
    /// A concrete path from a workspace, when reachable.
    pub example_path: Option<Vec<String>>,
    /// Workspaces with changed importer entries in this group.
    pub changed_importers: Vec<String>,
    /// Other workspaces reaching a change in this group.
    pub additional_workspaces: Vec<String>,
    /// Separately justified changes to declarations, targets and bindings.
    pub decisions: Vec<ConvergeDecision>,
}

/// A single fact about a dependency decision and the evidence supporting it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct ConvergeDecision {
    /// What the available evidence establishes.
    pub kind: DecisionKind,
    /// Field or dependency in the normalized graph.
    pub path: Vec<String>,
    /// Index of the parent edge in this group's decisions, starting at zero.
    /// Its three targets identify the owner of this edge in each graph.
    pub parent_decision: Option<usize>,
    /// The constraint, evidence, or policy used for this decision.
    pub reason: String,
    /// Value before the edit, absent for a new dependency.
    pub baseline: Option<String>,
    /// Value selected by the original installation.
    pub installed: Option<String>,
    /// Value accepted by convergence.
    pub converged: Option<String>,
    /// Witnessed targets, including the selected alternative.
    pub alternatives: Vec<String>,
    /// The available evidence or search budget limited the comparison.
    pub limited: bool,
}

/// What the evidence establishes about one aspect of a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum DecisionKind {
    /// A constraint excludes the old value.
    Required,
    /// Convergence recovered the baseline value.
    Restored,
    /// An explicit preference selected an admissible value.
    Choice,
    /// The available evidence could not establish necessity or an alternative.
    Unresolved,
}

impl ConvergeDelta {
    fn between(base: &Value, current: &Value) -> Self {
        let additions = |key| {
            graph::section(current, key)
                .into_iter()
                .flat_map(|rows| rows.keys())
                .filter(move |id| base[key].get(*id).is_none())
        };
        let removed = |key| {
            graph::section(base, key)
                .into_iter()
                .flat_map(|rows| rows.keys())
                .filter(|id| current[key].get(*id).is_none())
                .count()
        };
        let mut delta = Self {
            packages_added: additions("packages").count(),
            packages_removed: removed("packages"),
            snapshots_removed: removed("snapshots"),
            ..Self::default()
        };
        for id in additions("snapshots") {
            delta.snapshots_added += 1;
            delta.of_existing_releases +=
                usize::from(base["packages"].get(pin::package_key(id)).is_some());
        }
        delta
    }
}

// URLs can contain credentials in userinfo, paths or query strings. They can
// also be embedded in peer-qualified keys. Keep identities intact for comparison.
fn shown(value: &str) -> String {
    if value.contains("//") {
        "[redacted URL]".into()
    } else {
        value.into()
    }
}

#[derive(Default)]
struct Group {
    changed: BTreeSet<String>,
    reached: BTreeSet<String>,
    witness: Option<(bool, Vec<String>)>,
    decisions: Vec<ConvergeDecision>,
}

fn origins<'a>(source: Source<'a>, sites: &BTreeSet<Site<'a>>) -> BTreeMap<Site<'a>, Exposure> {
    let sites: Vec<_> = sites
        .iter()
        .copied()
        .filter(|site| match site {
            Site::Importer(id) => source.doc["importers"].get(*id).is_some(),
            Site::Snapshot(key) => source.doc["snapshots"].get(*key).is_some(),
        })
        .collect();
    if sites.is_empty() {
        return BTreeMap::new();
    }
    let (_, exposures) = source.impact().attribute(sites.iter().map(|&site| [site]));
    sites.into_iter().zip(exposures).collect()
}

impl Comparison<'_> {
    // Two reachable workspaces can use unrelated providers. Group a shared
    // record with an importer only when the actual old/new target pair, or the
    // selected record itself, identifies a unique edit in its ownership set.
    fn group_shared_changes(&mut self, result: &BTreeMap<Site<'_>, Exposure>) {
        let mut direct = BTreeMap::<_, Vec<_>>::new();
        let mut first = BTreeMap::new();
        let mut linked = petgraph::unionfind::UnionFind::new(self.traces.len());
        for (index, trace) in self.traces.iter().enumerate().filter(|(_, t)| t.changed[1]) {
            if let Site::Importer(id) = trace.site {
                if let Some(&(from, to)) = trace.references.first() {
                    for pair in [(from, to), (to, to)] {
                        direct.entry(pair).or_default().push((id, index));
                    }
                }
            } else {
                for &pair in &trace.references {
                    if let Some(previous) = first.insert(pair, index) {
                        linked.union(previous, index);
                    }
                }
            }
        }
        let mut components = BTreeMap::<_, Vec<_>>::new();
        for (index, trace) in self.traces.iter().enumerate() {
            if let Site::Snapshot(key) = trace.site
                && trace.changed[1]
                && trace.cause[0] == "snapshots"
            {
                components
                    .entry(linked.find(index))
                    .or_default()
                    .push((index, key));
            }
        }
        for members in components.values() {
            let mut candidates = BTreeSet::new();
            for &(index, key) in members {
                let trace = &self.traces[index];
                for pair in trace.references.iter().chain([&(key, key)]) {
                    candidates.extend(direct.get(pair).into_iter().flatten().copied());
                }
            }
            let mut origins = candidates.into_iter().filter(|(id, _)| {
                members.iter().all(|&(index, _)| {
                    result[&self.traces[index].site]
                        .reachable
                        .binary_search_by(|r| r.as_str().cmp(id))
                        .is_ok()
                })
            });
            if let (Some((_, index)), None) = (origins.next(), origins.next()) {
                let cause = self.traces[index].cause.clone();
                for &(member, _) in members {
                    self.traces[member].cause.clone_from(&cause);
                }
            }
        }
    }

    fn finish(mut self, strategy: ConvergeStrategy) -> ConvergeReport {
        let records = records::changes(self.sources, self.evidence.keep);
        let sites = self
            .traces
            .iter()
            .map(|t| t.site)
            .chain(records.iter().flat_map(records::Record::sites))
            .collect();
        let exposures = self.sources.map(|source| origins(source, &sites));
        self.group_shared_changes(&exposures[2]);
        let mut groups = BTreeMap::<Vec<String>, Group>::new();
        let mut additional: [BTreeSet<String>; 2] = Default::default();
        for record in records {
            record.apply(&exposures, &mut self.deltas, &mut groups, &mut additional);
        }
        // Move the initiating edge ahead of its effects as a complete trace.
        // This preserves parent references even when several traces share a cause.
        self.traces.sort_by_key(|trace| {
            !trace
                .decisions
                .first()
                .is_some_and(|d| d.path.starts_with(&trace.cause))
        });
        for mut trace in self.traces {
            let group = groups.entry(trace.cause).or_default();
            if let Site::Importer(id) = trace.site {
                group.changed.insert(id.into());
            }
            for (i, changed) in trace.changed.into_iter().enumerate() {
                if !changed {
                    continue;
                }
                for side in [0, i + 1] {
                    if trace.runtime[side]
                        && let Some(found) = exposures[side].get(&trace.site)
                    {
                        group.reached.extend(found.reachable.iter().cloned());
                        additional[i].extend(found.reachable.iter().cloned());
                    }
                }
            }
            let (is_peer, side, tail) = trace.witness.unwrap_or_else(|| (false, 2, Vec::new()));
            if let Some(prefix) = exposures[side]
                .get(&trace.site)
                .and_then(|e| e.example_path.as_ref())
            {
                let mut path = prefix.clone();
                path.extend(tail);
                let preferred = group.witness.as_ref().is_none_or(|(was_peer, best)| {
                    (!was_peer && is_peer) || (*was_peer == is_peer && path.len() < best.len())
                });
                if preferred {
                    group.witness = Some((is_peer, path));
                }
            }
            let offset = group.decisions.len();
            for decision in &mut trace.decisions {
                decision.parent_decision = decision.parent_decision.map(|i| offset + i);
            }
            group.decisions.extend(trace.decisions);
        }
        for (delta, mut reached) in self.deltas.iter_mut().zip(additional) {
            for id in &mut delta.changed_importers {
                reached.remove(id);
                *id = shown(id);
            }
            delta.additional_workspaces = reached.iter().map(|id| shown(id)).collect();
        }
        let [installed, converged] = self.deltas;
        let groups = groups
            .into_iter()
            .map(|(path, group)| {
                let mut decisions = group.decisions;
                for decision in &mut decisions {
                    for part in &mut decision.path {
                        *part = shown(part);
                    }
                }
                ConvergeGroup {
                    path: path.iter().map(|v| shown(v)).collect(),
                    changed_importers: group.changed.iter().map(|id| shown(id)).collect(),
                    additional_workspaces: group
                        .reached
                        .difference(&group.changed)
                        .map(|id| shown(id))
                        .collect(),
                    example_path: group
                        .witness
                        .map(|(_, p)| p.iter().map(|s| shown(s)).collect()),
                    decisions,
                }
            })
            .collect();
        ConvergeReport {
            schema_version: 1,
            strategy,
            installed,
            converged,
            groups,
        }
    }
}

pub(super) fn build(
    [baseline, installed, result]: [&Lockfile; 3],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    strategy: ConvergeStrategy,
    selections: &[Selection],
    updates: &super::updates::Reasons<'_>,
) -> ConvergeReport {
    let sources = [baseline, installed, result].map(Source::new);
    let docs = sources.map(|s| s.doc);
    let default = crate::WorkspaceConfig {
        pnpm_version: result.recorded_pnpm_version(),
        ..Default::default()
    };
    let config = options.configuration.unwrap_or(&default);
    let mut comparison = Comparison {
        sources,
        selected: crate::resolve::DirectBindings::new([Some(result), None, None]),
        bindings: edges::Roles::new(sources),
        deltas: [docs[1], docs[2]].map(|other| ConvergeDelta::between(docs[0], other)),
        evidence: evidence::Evidence::new(docs, config, inputs, options, selections, updates),
        traces: Vec::new(),
        seen: Default::default(),
    };
    comparison.compare();
    comparison.finish(strategy)
}
