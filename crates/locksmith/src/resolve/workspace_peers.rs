//! Choose the concrete providers hidden by shared, flattened peer identities.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

mod adopted;
mod local;
mod local_pairs;
mod native_group;
mod ordinary_group;
mod ranges;
pub(crate) use ranges::RangePolicy;
mod shared_roots;
pub(crate) use shared_roots::SharedRootEdits;
type LocalEdit = (String, &'static str, String, String);
pub(crate) use adopted::loses_adopted_local_provider;
pub(crate) use local::preserve_local_providers;

use crate::{
    LockfileError, Value,
    model::{graph, pin},
};

/// Reconciliation only fails when a shared installed peer assignment lacks a
/// compatible witness. Keep that reason distinct from invalid input or I/O,
/// so convergence can safely choose its independently checked installed path.
#[derive(Debug)]
pub(crate) struct PeerReconcileFailure {
    path: Vec<String>,
    reason: &'static str,
    pub(super) range_detail: Option<String>,
}

impl PeerReconcileFailure {
    fn new(path: &[&str], reason: &'static str) -> Self {
        Self {
            path: path.iter().map(|part| (*part).to_owned()).collect(),
            reason,
            range_detail: None,
        }
    }
}

impl From<PeerReconcileFailure> for LockfileError {
    fn from(failure: PeerReconcileFailure) -> Self {
        Self::ResolutionRequired {
            path: failure.path,
            message: failure
                .range_detail
                .unwrap_or_else(|| failure.reason.into()),
            request: None,
        }
    }
}

type WorkspaceScopes = [BTreeMap<String, String>; 3];

#[cfg(test)]
use crate::peer::importer_scope as workspace_scope;

struct Dispute<'a> {
    key: &'a str,
    group: &'static str,
    name: &'a str,
    refs: [&'a str; 2],
}

/// A native choice identifies both the reference and its actual installed
/// source. A composed role can use either independently compatible source.
#[derive(Debug, PartialEq, Eq)]
struct ProviderChoice {
    reference: String,
    native: Option<usize>,
}

impl ProviderChoice {
    fn new(reference: &str, native: Option<usize>) -> Self {
        Self {
            reference: reference.to_owned(),
            native,
        }
    }

    fn intersect(&mut self, other: &Self) -> bool {
        if self.reference != other.reference {
            return false;
        }
        // Native votes are constructed from the dispute's two distinct
        // references. Equal references therefore identify the same side.
        self.native = self.native.or(other.native);
        true
    }
}

impl Dispute<'_> {
    fn scope_names(&self, docs: [&Value; 3]) -> BTreeSet<String> {
        let provider = graph::snapshot_key(
            self.name,
            self.refs[0],
            graph::section(docs[0], "snapshots"),
        );
        let mut names = super::peer_names(docs[2], self.key);
        names.extend(super::peer_names(docs[0], &provider));
        names
    }

    fn choices(
        &self,
        docs: [&Value; 3],
        owners: [&BTreeSet<&str>; 3],
        workspaces: &BTreeMap<&str, WorkspaceScopes>,
        original_owners: &BTreeSet<String>,
    ) -> Result<Vec<ProviderChoice>, PeerReconcileFailure> {
        let Self {
            key,
            group,
            name,
            refs,
        } = *self;
        let output = docs[2];
        let path = ["snapshots", key, group, name];
        let names = self.scope_names(docs);
        let mut common: Option<Vec<ProviderChoice>> = None;
        let matching_owners = [owners[0] == owners[2], owners[1] == owners[2]];
        for &id in owners[2] {
            let scopes = &workspaces[id];
            if !names
                .iter()
                .any(|n| scopes.iter().any(|scope| scope.contains_key(n)))
            {
                // This importer only retains the shared key; it supplies no
                // provider to the consumer or its peer.
                continue;
            }
            let selected_provider = scopes[2].get(name).map(String::as_str);
            let mut choices = Vec::new();
            let mut uses_importer = false;
            for side in 0..2 {
                if !owners[side].contains(id) {
                    continue;
                }
                let same_owners = matching_owners[side];
                let source_provider = scopes[side].get(name).map(String::as_str);
                if same_owners
                    && names
                        .iter()
                        .all(|n| scopes[side].get(n) == scopes[2].get(n))
                {
                    // The same consumers observe the same provider scopes.
                    // A native edge can return to a local sibling or the importer.
                    choices.push(ProviderChoice::new(refs[side], Some(side)));
                } else if source_provider == Some(refs[side])
                    && (same_owners || selected_provider == source_provider)
                {
                    // This layout witnesses a peer supplied by the importer.
                    // Compose that role with the independently selected provider.
                    uses_importer = true;
                }
            }
            if choices.is_empty() && uses_importer {
                choices.extend(
                    selected_provider.map(|reference| ProviderChoice::new(reference, None)),
                );
            }
            if choices.is_empty() {
                // An existing consumer without an independent native witness
                // retains the binding established by assembly. This is not
                // permission to switch that binding: include it in the
                // intersection. A consumer reached for the first time by our
                // rewrite needs its own evidence.
                if !original_owners.contains(id) {
                    return Err(PeerReconcileFailure::new(
                        &path,
                        "a newly reached consumer has no compatible concrete provider witness",
                    ));
                }
                choices.push(ProviderChoice::new(
                    output["snapshots"][key][group][name]
                        .as_str()
                        .expect("disputed reference"),
                    None,
                ));
            }
            if let Some(allowed) = &mut common {
                allowed.retain_mut(|pin| choices.iter().any(|choice| pin.intersect(choice)));
                if allowed.is_empty() {
                    return Err(PeerReconcileFailure::new(
                        &path,
                        "workspaces require different concrete providers for a shared peer instance",
                    ));
                }
            } else {
                common = Some(choices);
            }
        }
        Ok(common.unwrap_or_default())
    }

    fn provider(
        &self,
        inputs: [&Value; 2],
        output: &Value,
        choice: &ProviderChoice,
    ) -> Option<String> {
        let chosen = choice.reference.as_str();
        let Self {
            key, name, refs, ..
        } = *self;
        let same_artifact = |locator: &str| {
            let a = &inputs[0]["packages"][locator];
            graph::same_package(a, &inputs[1]["packages"][locator])
                && output["packages"]
                    .get(locator)
                    .is_none_or(|b| graph::same_package(a, b))
        };
        // Resolve a chosen reference in a graph where the full instance exists,
        // including aliases. Metadata equality alone does not witness a snapshot.
        let existing = graph::snapshot_key(name, chosen, graph::section(output, "snapshots"));
        let (source, provider) = if let Some(side) = choice.native {
            let doc = inputs[side];
            let provider = graph::snapshot_key(name, chosen, graph::section(doc, "snapshots"));
            doc["snapshots"].get(&provider)?;
            if output["snapshots"].get(&existing).is_some() && existing != provider {
                return None;
            }
            graph::matching_child_instances([inputs[0], doc], name, refs[0], chosen)
        } else {
            // A composed importer vote refers to an already assembled root;
            // a retained vote refers to an already assembled edge. Neither
            // authorizes adopting a different source closure by itself.
            output["snapshots"].get(&existing)?;
            graph::matching_child_instances([inputs[0], output], name, refs[0], chosen)
        }?;
        (same_artifact(pin::package_key(key)) && same_artifact(pin::package_key(&source)))
            .then_some(provider)
    }
}

fn collect_disputes<'a>(
    current: &'a Value,
    inputs: [&'a Value; 2],
    eligible: &mut BTreeSet<(String, &'static str, String)>,
) -> Vec<Dispute<'a>> {
    instance_disputes(current, inputs, eligible, DisputeScope::Peers)
}

enum DisputeScope {
    Peers,
    All,
}

fn instance_disputes<'a>(
    current: &'a Value,
    inputs: [&'a Value; 2],
    eligible: &mut BTreeSet<(String, &'static str, String)>,
    scope: DisputeScope,
) -> Vec<Dispute<'a>> {
    let mut disputes = Vec::new();
    let records = inputs.map(|doc| &doc["snapshots"]);
    let packages = &current["packages"];
    for (key, body) in graph::section(current, "snapshots").into_iter().flatten() {
        let peers = match scope {
            DisputeScope::All => None,
            DisputeScope::Peers => {
                let Some(names) = packages[pin::package_key(key)].get("peerDependencies") else {
                    continue;
                };
                Some(names)
            }
        };
        let [Some(a), Some(b)] = records.map(|d| d.get(key)) else {
            continue;
        };
        if a == b {
            continue;
        }
        for (group, name, value) in graph::dep_edges(body) {
            if peers.is_some_and(|names| names.get(name).is_none()) {
                continue;
            }
            let Some((left, right)) = a[group][name].as_str().zip(b[group][name].as_str()) else {
                continue;
            };
            if left == right {
                continue;
            }
            let edge = (key.clone(), group, name.clone());
            // A synthesized third binding from the main solver is outside
            // this pass. Once this pass elects a binding, keep it eligible
            // for subsequent owner checks, even if it is an importer pin.
            if (eligible.contains(&edge)
                || value
                    .as_str()
                    .is_some_and(|pin| [left, right].contains(&pin)))
                && graph::matching_child_instances(inputs, name, left, right).is_some()
            {
                eligible.insert(edge);
                disputes.push(Dispute {
                    key,
                    group,
                    name,
                    refs: [left, right],
                });
            }
        }
    }
    disputes
}

/// An adopted closure can introduce further shared consumers. Cache each
/// batch of source owners as those consumers become reachable.
fn source_ownership<'a>(
    inputs: [&'a Value; 2],
    targets: &BTreeSet<&str>,
    owners: &mut BTreeMap<String, [BTreeSet<&'a str>; 2]>,
    indexes: &mut Option<[graph::SourceOwnership<'a>; 2]>,
) {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("workspace_peer_source_ownership");
    let missing: BTreeSet<_> = targets
        .iter()
        .copied()
        .filter(|key| !owners.contains_key(*key))
        .collect();
    if missing.is_empty() {
        return;
    }
    for &key in &missing {
        owners.insert(key.to_owned(), Default::default());
    }
    let indexes = indexes.get_or_insert_with(|| inputs.map(graph::SourceOwnership::new));
    for (side, index) in indexes.iter_mut().enumerate() {
        index.visit(&missing, |key, id| {
            owners.get_mut(key).expect("requested target")[side].insert(id);
        });
    }
}

/// A key such as plugin@1(partner@1) can point at partner@1(host@1) in one
/// install and partner@1(host@2) in another. Compare its consuming workspaces
/// before choosing a concrete peer from either graph. The first input wins
/// when all final consumers accept both concrete layouts.
/// Reconcile the disputed bindings against the actual final reachability graph.
/// Staging is atomic: a failed provider choice cannot leave partially rewritten
/// edges in the output. Source closures may be adopted only when the caller
/// establishes that their declaration/patch configuration is still applicable.
#[cfg(test)]
pub(crate) fn reconcile_workspace_peers(
    output: &Value,
    inputs: [&Value; 2],
    inherit_root: [bool; 3],
    can_adopt: &dyn Fn(usize, &str, &Value) -> bool,
) -> Result<Option<Value>, PeerReconcileFailure> {
    reconcile_workspace_peers_with_hook(
        output,
        inputs,
        inherit_root,
        None,
        None,
        can_adopt,
        RangePolicy {
            rules: &crate::PeerRules::default(),
            matching: crate::PeerVersionMatching::Unspecified,
            manifest: &|_| None,
            bindings: &|_, _| None,
            original_candidate: None,
        },
    )
    .map(|plan| plan.map(|p| p.document))
}

/// A concrete provider can bring new instances into a shared graph. Carry
/// their wire roles from the very source that authorized each adoption.
pub(crate) struct ReconciledProject {
    pub(crate) document: Value,
    pub(crate) selections: crate::lockfile::PeerUpdates,
}

pub(crate) fn reconcile_workspace_peers_with_hook(
    output: &Value,
    inputs: [&Value; 2],
    inherit_root: [bool; 3],
    hook_witness: Option<&super::published::HookWitness<'_>>,
    mut shared: Option<&mut SharedRootEdits>,
    can_adopt: &dyn Fn(usize, &str, &Value) -> bool,
    ranges: RangePolicy<'_>,
) -> Result<Option<ReconciledProject>, PeerReconcileFailure> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("workspace_peer_reconcile");
    let mut ranges = ranges::RangeChecks::new([inputs[0], inputs[1], output], ranges);
    let mut current = Cow::Borrowed(output);
    let mut seen = BTreeSet::new();
    let mut eligible = BTreeSet::new();
    let mut initial_owners = BTreeMap::<String, BTreeSet<String>>::new();
    let mut source_owners = BTreeMap::new();
    let mut source_indexes = None;
    let mut live_providers = std::cell::OnceCell::new();
    let initial_providers = std::cell::OnceCell::new();
    let mut retained = None;
    let mut cache = NativeClosureCache::default();
    let mut writes = BTreeMap::new();
    loop {
        let disputes = collect_disputes(&current, inputs, &mut eligible);
        let mut owners: BTreeMap<_, BTreeSet<_>> =
            disputes.iter().map(|d| (d.key, BTreeSet::new())).collect();
        if disputes.is_empty() {
            break;
        }
        let docs = [inputs[0], inputs[1], &*current];
        let targets = owners.keys().copied().collect();
        source_ownership(inputs, &targets, &mut source_owners, &mut source_indexes);
        // A checked installation can be both the source and the output.
        // The first edit detaches the output and requires a fresh owner walk.
        if let Some(side) = inputs.iter().position(|doc| std::ptr::eq(*doc, &*current)) {
            for (key, set) in &mut owners {
                set.clone_from(&source_owners[*key][side]);
            }
        } else {
            graph::for_each_snapshot_owner(&current, &targets, |key, id| {
                owners.get_mut(key).expect("requested target").insert(id);
            });
        }
        if seen.is_empty() {
            initial_owners = owners
                .iter()
                .map(|(key, consumers)| {
                    (
                        (*key).to_owned(),
                        consumers.iter().map(|id| (*id).to_owned()).collect(),
                    )
                })
                .collect();
        }
        let relevant = disputes
            .iter()
            .flat_map(|edge| {
                let mut names = edge.scope_names(docs);
                names.insert(edge.name.to_owned());
                names
            })
            .collect();
        let mut workspaces = BTreeMap::new();
        for id in owners.values().flatten() {
            workspaces.entry(*id).or_insert_with(|| {
                std::array::from_fn(|i| {
                    crate::peer::peer_provider_subset(
                        &docs[i]["importers"],
                        id,
                        inherit_root[i],
                        &relevant,
                    )
                })
            });
        }
        let mut plans = Vec::new();
        let no_owners = BTreeSet::new();
        for edge in disputes {
            let mut choices = edge.choices(
                docs,
                [
                    &source_owners[edge.key][0],
                    &source_owners[edge.key][1],
                    &owners[edge.key],
                ],
                &workspaces,
                initial_owners.get(edge.key).unwrap_or(&no_owners),
            )?;
            if let Some(shared) = shared.as_deref_mut() {
                shared.record_merge_choices(&edge, docs, &choices);
                shared.require(&edge, docs, &mut choices)?;
            }
            if !choices.is_empty() {
                plans.push((
                    edge.key.to_owned(),
                    edge.group,
                    edge.name.to_owned(),
                    edge.refs.map(str::to_owned),
                    choices,
                ));
            }
        }
        let mut changed = false;
        for (key, group, name, refs, mut choices) in plans {
            let dispute = Dispute {
                key: &key,
                group,
                name: &name,
                refs: refs.each_ref().map(String::as_str),
            };
            if choices.len() > 1
                && choices.iter().any(|c| c.native == Some(1))
                && ranges.prefer_installed(&current, &dispute)
            {
                choices.sort_by_key(|c| c.native != Some(1));
            }
            let check_installed = shared
                .as_deref()
                .is_some_and(|roots| roots.has_installed_alternative(&choices));
            let mut selected = false;
            let mut range_detail = None;
            for choice in choices {
                let reference = &choice.reference;
                let previous = current["snapshots"][&key][group][&name]
                    .as_str()
                    .expect("disputed reference");
                let same_reference = previous == reference;
                let Some(provider) = dispute.provider(inputs, &current, &choice) else {
                    continue;
                };
                // The existing body reserves its key. Making a previously
                // unreachable provider live still requires a compatible source.
                if !same_reference
                    && current["snapshots"].get(&provider).is_some()
                    && choice
                        .native
                        .is_some_and(|side| !can_adopt(side, &provider, &current))
                    && !live_providers
                        .get_or_init(|| {
                            graph::reachable_snapshots_from(
                                &current,
                                graph::section(&current, "importers").into_iter().flatten(),
                            )
                            .into_iter()
                            .map(|k| k.into_str().to_owned())
                            .collect::<HashSet<_>>()
                        })
                        .contains(&provider)
                {
                    // Another edit can temporarily remove the last incoming
                    // edge to an already selected provider.
                    let unchanged = output["snapshots"].get(&provider).is_some_and(|initial| {
                        graph::same_snapshot(initial, &current["snapshots"][&provider])
                    });
                    if !unchanged
                        || !initial_providers
                            .get_or_init(|| {
                                graph::reachable_snapshots_from(
                                    output,
                                    graph::section(output, "importers").into_iter().flatten(),
                                )
                            })
                            .contains(provider.as_str())
                    {
                        continue;
                    }
                }
                if hook_witness.is_some_and(|witness| {
                    let installed = witness.installed;
                    installed["snapshots"][&key][group][&name].as_str() != Some(reference.as_str())
                        || graph::snapshot_key(
                            &name,
                            reference,
                            graph::section(installed, "snapshots"),
                        ) != provider
                }) {
                    continue;
                }
                let Some((snapshots, packages)) = provider_closure(
                    &current,
                    inputs,
                    ClosureChoice {
                        name: &name,
                        reference,
                        provider: &provider,
                        native: choice.native,
                        edited: Some((&key, group, &name)),
                    },
                    &mut retained,
                    &mut cache,
                    &|side, key, graph| {
                        can_adopt(side, key, graph)
                            && hook_witness.is_none_or(|witness| {
                                witness.admits(inputs[side], key).unwrap_or(false)
                            })
                    },
                ) else {
                    continue;
                };
                // An already assembled native record can originate from a removed
                // path. Its other source record identifies which bindings this
                // particular slot can change, even if that donor cannot be adopted.
                let comparison = same_reference
                    .then(|| {
                        refs.iter()
                            .enumerate()
                            .find(|(_, r)| *r != reference)
                            .map(|(side, r)| (side, r.as_str()))
                    })
                    .flatten();
                if let Err(reason) = ranges.check(ranges::Trial {
                    comparison,
                    output: &current,
                    additions: (&snapshots, &packages),
                    source: choice.native,
                    slot: (&key, group, &name),
                    reference,
                    provider: &provider,
                }) {
                    range_detail.get_or_insert(reason);
                    continue;
                }
                // Assembly may already have selected the baseline on a later
                // convergence. Its accepted vote can still split the reader
                // from an independently supplied installed instance.
                if shared.is_some()
                    && (!same_reference || check_installed && choice.native == Some(0))
                {
                    let prior = if same_reference { &refs[1] } else { previous };
                    writes
                        .entry((key.clone(), group, name.clone()))
                        .or_insert_with(|| prior.to_owned());
                }
                if same_reference && snapshots.is_empty() && packages.is_empty() {
                    selected = true;
                    break;
                }
                if !changed {
                    // Repeated states mean the consumer/provider constraints have
                    // not reached a fixed point.
                    record_graph_state(&mut seen, &current)?;
                    changed = true;
                }
                if let Some(index) = &mut retained {
                    index.remove(&name, previous);
                    index.add(&name, reference);
                    index.add_snapshots(&snapshots);
                }
                // Body edits and new lookup candidates invalidate only affected
                // certificates and their reverse reachability.
                let adds_records = !snapshots.is_empty() || !packages.is_empty();
                cache.invalidate_edit(&key, &snapshots);
                live_providers.take();
                let graph = current.to_mut();
                if let Some(side) = choice.native {
                    ranges.record_source(&snapshots, side);
                }
                install_closure(graph, snapshots, packages);
                graph["snapshots"][&key][group][&name] = choice.reference.into();
                if adds_records && let Some(side) = choice.native {
                    cache.certify_installed(graph, inputs, side, &provider);
                }
                selected = true;
                break;
            }
            if !selected {
                let mut failure = missing_provider(&["snapshots", &key, group, &name]);
                failure.range_detail = range_detail;
                return Err(failure);
            }
        }
        if !changed {
            break;
        }
        // Recompute all disputed owners after the edits (and any new closure).
        // Never infer owner sets solely from the original graph.
    }
    if let Some(shared) = shared.as_mut() {
        shared.record(writes);
    }
    Ok(match current {
        Cow::Borrowed(_) => None,
        Cow::Owned(document) => Some(ReconciledProject {
            selections: if crate::model::schema::is_v13(&document) {
                ranges.into_peer_updates()
            } else {
                Vec::new()
            },
            document,
        }),
    })
}

fn record_graph_state(
    seen: &mut BTreeSet<[u8; 32]>,
    graph: &Value,
) -> Result<(), PeerReconcileFailure> {
    if seen.insert(crate::model::checksum::json_sha256(graph)) {
        Ok(())
    } else {
        Err(PeerReconcileFailure::new(
            &["snapshots"],
            "shared peer provider choices did not reach a stable graph",
        ))
    }
}

fn missing_provider(path: &[&str]) -> PeerReconcileFailure {
    PeerReconcileFailure::new(
        path,
        "selected concrete peer provider lacks a compatible witnessed dependency closure",
    )
}

type EditedEdge<'a> = (&'a str, &'static str, &'a str);

/// Group references by their two possible lookup keys, counting equal pairs
/// across all importers and snapshots. Only one occurrence of the edited edge
/// is exempt; another edge with the same pair must still keep its target.
type ReferenceCounts = HashMap<String, HashMap<String, usize>>;

#[derive(Default)]
struct RetainedReferences {
    by_raw: ReferenceCounts,
    by_named: ReferenceCounts,
}

impl RetainedReferences {
    fn from_graph(output: &Value) -> Self {
        let mut index = Self::default();
        let mut issues = Vec::new();
        for section in ["importers", "snapshots"] {
            for (key, body) in graph::section(output, section).into_iter().flatten() {
                issues.clear();
                graph::for_each_reference(
                    body,
                    crate::DocumentKind::Project,
                    section,
                    key,
                    true,
                    &mut issues,
                    |_, name, reference, _| index.add(name, reference),
                );
            }
        }
        index
    }

    fn add(&mut self, name: &str, reference: &str) {
        if reference.is_empty() || reference.starts_with("link:") {
            return;
        }
        let named = graph::snapshot_key(name, reference, None);
        *self
            .by_raw
            .entry(reference.to_owned())
            .or_default()
            .entry(named.clone())
            .or_default() += 1;
        *self
            .by_named
            .entry(named)
            .or_default()
            .entry(reference.to_owned())
            .or_default() += 1;
    }

    fn remove(&mut self, name: &str, reference: &str) {
        if reference.is_empty() || reference.starts_with("link:") {
            return;
        }
        let named = graph::snapshot_key(name, reference, None);
        let decrement = |index: &mut ReferenceCounts, key: &str, other: &str| {
            let bucket = index.get_mut(key).expect("indexed reference key");
            let count = bucket.get_mut(other).expect("indexed reference pair");
            *count -= 1;
            if *count == 0 {
                bucket.remove(other);
            }
            if bucket.is_empty() {
                index.remove(key);
            }
        };
        decrement(&mut self.by_raw, reference, &named);
        decrement(&mut self.by_named, &named, reference);
    }

    fn add_snapshots(&mut self, snapshots: &Records) {
        for body in snapshots.values() {
            for (_, name, value) in graph::dep_edges(body) {
                self.add(name, value.as_str().expect("witnessed reference"));
            }
        }
    }

    // A lookup's interpretation can change only when one of its two keys is
    // added. Disjoint additions therefore visit no unrelated retained pairs.
    fn affected<'a>(
        &'a self,
        additions: &'a Records,
    ) -> impl Iterator<Item = (&'a str, &'a str, usize)> + 'a {
        additions.keys().flat_map(|key| {
            self.by_raw
                .get(key)
                .into_iter()
                .flatten()
                .map(move |(named, count)| (key.as_str(), named.as_str(), *count))
                .chain(
                    self.by_named
                        .get(key)
                        .into_iter()
                        .flatten()
                        .map(move |(raw, count)| (raw.as_str(), key.as_str(), *count)),
                )
        })
    }

    fn preserves_targets(
        &self,
        output: &Value,
        additions: &Records,
        edited: Option<EditedEdge<'_>>,
    ) -> bool {
        let edited_pair = edited.and_then(|(key, group, name)| {
            let raw = output["snapshots"][key][group][name].as_str()?;
            Some((raw, graph::snapshot_key(name, raw, None)))
        });
        let existing = graph::section(output, "snapshots");
        let contains = |key: &str| existing.is_some_and(|m| m.contains_key(key));
        let combined = |key: &str| contains(key) || additions.contains_key(key);
        self.affected(additions).all(|(raw, named, count)| {
            // The exact edited snapshot edge is identified above from the
            // current graph. Its pair can be ignored only if no other edge
            // (including an importer) shares it.
            if count == 1
                && edited_pair
                    .as_ref()
                    .is_some_and(|(r, n)| *r == raw && n == named)
            {
                return true;
            }
            let original_fallback = contains(raw) && !contains(named);
            let staged_fallback = combined(raw) && !combined(named);
            original_fallback == staged_fallback
        })
    }
}

struct ClosureChoice<'a> {
    name: &'a str,
    reference: &'a str,
    provider: &'a str,
    native: Option<usize>,
    edited: Option<EditedEdge<'a>>,
}

/// A certificate for a retained node includes its traversed native child
/// edges. All children of a certified node are certified, including cycles.
/// Publish certificates only after a whole traversal succeeds without
/// additions; edited bodies and changed lookup candidates invalidate their
/// reverse reachable certificates.
#[derive(Default)]
struct NativeClosureSide {
    children: ClosureEdges,
    parents: HashMap<String, HashSet<String>>,
    by_lookup: HashMap<String, HashSet<String>>,
}

#[derive(Default)]
struct NodeWitness {
    children: Vec<String>,
    lookup_keys: HashSet<String>,
}

impl NodeWitness {
    fn observe_lookup(&mut self, name: &str, reference: &str) {
        let named = graph::snapshot_key(name, reference, None);
        self.lookup_keys.insert(named);
        self.lookup_keys.insert(reference.to_owned());
    }
}

impl NativeClosureSide {
    fn contains(&self, key: &str) -> bool {
        self.children.contains_key(key)
    }

    fn record(&mut self, checked: ClosureEdges) {
        for (key, witness) in checked {
            for child in &witness.children {
                self.parents
                    .entry(child.clone())
                    .or_default()
                    .insert(key.clone());
            }
            for lookup in &witness.lookup_keys {
                self.by_lookup
                    .entry(lookup.clone())
                    .or_default()
                    .insert(key.clone());
            }
            self.children.insert(key, witness);
        }
    }

    fn touches_additions(&self, snapshots: &Records) -> bool {
        snapshots.keys().any(|key| self.by_lookup.contains_key(key))
    }

    fn invalidate_additions(&mut self, snapshots: &Records) {
        let pending = snapshots
            .keys()
            .flat_map(|key| self.by_lookup.get(key).into_iter().flatten().cloned())
            .collect();
        self.invalidate(pending);
    }

    fn invalidate_body(&mut self, body: &str) {
        self.invalidate(vec![body.to_owned()]);
    }

    fn invalidate(&mut self, mut pending: Vec<String>) {
        while let Some(key) = pending.pop() {
            let Some(witness) = self.children.remove(&key) else {
                continue;
            };
            if let Some(parents) = self.parents.remove(&key) {
                pending.extend(parents);
            }
            for child in witness.children {
                remove_index_entry(&mut self.parents, &child, &key);
            }
            for lookup in witness.lookup_keys {
                remove_index_entry(&mut self.by_lookup, &lookup, &key);
            }
        }
    }
}

/// One certificate per retained (source side, snapshot), and one reverse
/// edge per dependency. Space is linear in the donor graphs, independent of
/// how many overlapping provider roots are queried. Additions invalidate
/// only potential alias lookup changes; certified package metadata already
/// exists and cannot be overwritten by an adoption.
#[derive(Default)]
struct NativeClosureCache([NativeClosureSide; 2]);

impl NativeClosureCache {
    fn invalidate_edit(&mut self, body: &str, snapshots: &Records) {
        for side in &mut self.0 {
            side.invalidate_body(body);
            side.invalidate_additions(snapshots);
        }
    }

    #[cfg(test)]
    fn invalidate_body(&mut self, body: &str) {
        self.invalidate_edit(body, &Records::new());
    }

    fn certify_installed(
        &mut self,
        output: &Value,
        inputs: [&Value; 2],
        side: usize,
        provider: &str,
    ) {
        #[cfg(feature = "bench-profile")]
        let _span = crate::profile::span("workspace_peer_provider_closure");
        // An installed plan may now contain previously missing providers.
        // Certify only the actual post-edit graph, without adopting anything.
        if let Some((snapshots, packages, checked)) = witnessed_closure(
            output,
            inputs,
            side,
            provider,
            Some(&self.0[side]),
            &|_, _, _| false,
        ) && snapshots.is_empty()
            && packages.is_empty()
        {
            self.0[side].record(checked);
        }
    }
}

fn remove_index_entry(index: &mut HashMap<String, HashSet<String>>, lookup: &str, key: &str) {
    if let Some(entries) = index.get_mut(lookup) {
        entries.remove(key);
        if entries.is_empty() {
            index.remove(lookup);
        }
    }
}

/// Plan a full, already witnessed dependency closure. Existing records retain
/// their selected bodies; new records come from one compatible input.
fn provider_closure(
    output: &Value,
    inputs: [&Value; 2],
    choice: ClosureChoice<'_>,
    retained: &mut Option<RetainedReferences>,
    cache: &mut NativeClosureCache,
    can_adopt: &dyn Fn(usize, &str, &Value) -> bool,
) -> Option<(Records, Records)> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("workspace_peer_provider_closure");

    let ClosureChoice {
        name,
        reference,
        provider,
        native,
        edited,
    } = choice;
    let key = graph::snapshot_key(name, reference, graph::section(output, "snapshots"));
    if output["snapshots"].get(&key).is_some() {
        if key != provider {
            return None;
        }
        if native.is_none() {
            return Some((Records::new(), Records::new()));
        }
    }
    inputs.into_iter().enumerate().find_map(|(side, input)| {
        if native.is_some_and(|source| source != side) {
            return None;
        }
        let key = graph::snapshot_key(name, reference, graph::section(input, "snapshots"));
        if key != provider {
            return None;
        }
        let cached = native.map(|_| &cache.0[side]);
        if cached.is_some_and(|certificates| certificates.contains(provider)) {
            return Some((Records::new(), Records::new()));
        }
        let (snapshots, packages, checked) =
            witnessed_closure(output, inputs, side, provider, cached, can_adopt)?;
        if snapshots.is_empty() {
            if packages.is_empty() && native.is_some() {
                cache.0[side].record(checked);
            }
            return Some((snapshots, packages));
        }
        // Only missing providers need the retained-reference index. Build it
        // once from the current graph and maintain it for all later edits.
        let index = retained.get_or_insert_with(|| RetainedReferences::from_graph(output));
        // The rewritten edge must still resolve to its witnessed provider
        // when the additions and existing index are considered together.
        (combined_snapshot_key(output, &snapshots, name, reference) == provider
            && index.preserves_targets(output, &snapshots, edited))
        .then_some((snapshots, packages))
    })
}

fn install_closure(output: &mut Value, snapshots: Records, packages: Records) {
    for (key, body) in snapshots {
        output["snapshots"][key] = body;
    }
    for (key, package) in packages {
        output["packages"][key] = package;
    }
}

type Records = BTreeMap<String, Value>;
type ClosureEdges = HashMap<String, NodeWitness>;
fn combined_snapshot_key(
    output: &Value,
    additions: &Records,
    name: &str,
    reference: &str,
) -> String {
    let contains =
        |key: &str| additions.contains_key(key) || output["snapshots"].get(key).is_some();
    let named = graph::snapshot_key(name, reference, None);
    if contains(reference) && !contains(&named) {
        reference.to_owned()
    } else {
        named
    }
}

/// A retained body must be the donor's actual record. The sole exception
/// is a concrete peer dispute between the two installed graphs, which the
/// ownership pass will reconsider after any new consumer reaches this key.
/// An ordinary child or a different edge group is never deferred this way.
fn retained_snapshot_witness(
    output: &Value,
    inputs: [&Value; 2],
    side: usize,
    key: &str,
    body: &Value,
    retained: &Value,
    package: &Value,
) -> Option<()> {
    if graph::same_snapshot(body, retained) {
        return Some(());
    }
    let other = inputs[1 - side];
    let other_body = other["snapshots"].get(key)?;
    if !graph::same_package(package, &other["packages"][pin::package_key(key)]) {
        return None;
    }
    let mut normalized = Cow::Borrowed(retained);
    for (group, name, edge) in graph::dep_edges(body) {
        let actual = retained[group].get(name)?;
        if actual == edge {
            continue;
        }
        if package["peerDependencies"].get(name).is_none()
            || other_body[group].get(name) != Some(actual)
        {
            return None;
        }
        let before = pin::SnapshotReference::from_record(edge)?;
        let after = pin::SnapshotReference::from_record(actual)?;
        let (_, witnessed) = graph::matching_child_instances(
            [inputs[side], other],
            name,
            before.as_str(),
            after.as_str(),
        )?;
        if graph::snapshot_key(name, after.as_str(), graph::section(output, "snapshots"))
            != witnessed
        {
            return None;
        }
        normalized.to_mut()[group][name] = edge.clone();
    }
    // After accounting for the exact deferred bindings, every field and
    // edge group must match. Only derived optionality may differ.
    graph::same_snapshot(body, normalized.as_ref()).then_some(())
}

fn witnessed_closure(
    output: &Value,
    inputs: [&Value; 2],
    side: usize,
    root: &str,
    cached: Option<&NativeClosureSide>,
    can_adopt: &dyn Fn(usize, &str, &Value) -> bool,
) -> Option<(Records, Records, ClosureEdges)> {
    let input = inputs[side];
    let mut snapshots = Records::new();
    let mut packages = Records::new();
    let mut checked = HashMap::new();
    let mut used_certificate = false;
    let mut pending = vec![root.to_owned()];
    while let Some(key) = pending.pop() {
        if cached.is_some_and(|side| side.contains(&key)) {
            used_certificate = true;
            continue;
        }
        if checked.contains_key(&key) {
            continue;
        }
        let locator = pin::package_key(&key);
        let package = input["packages"].get(locator)?;
        if output["packages"]
            .get(locator)
            .is_some_and(|p| !graph::same_package(p, package))
        {
            return None;
        }
        let body = input["snapshots"].get(&key)?;
        let retained = output["snapshots"].get(&key);
        if let Some(existing) = retained {
            retained_snapshot_witness(output, inputs, side, &key, body, existing, package)?;
        } else if !can_adopt(side, &key, output) {
            return None;
        }
        let mut witness = NodeWitness::default();
        for (group, name, value) in graph::dep_edges(body) {
            // A different retained peer edge has its own installed witness
            // and will be reconsidered by the subsequent ownership pass.
            // Its current alias lookup is still a part of the certificate.
            if let Some(actual) = retained.and_then(|existing| existing[group].get(name))
                && actual != value
            {
                witness.observe_lookup(name, actual.as_str()?);
                continue;
            }
            let reference = value.as_str()?;
            if !reference.starts_with("link:") {
                witness.observe_lookup(name, reference);
                let child =
                    graph::snapshot_key(name, reference, graph::section(input, "snapshots"));
                pending.push(child.clone());
                witness.children.push(child);
            }
        }
        checked.insert(key.clone(), witness);
        if output["packages"].get(locator).is_none() {
            packages.insert(locator.to_owned(), package.clone());
        }
        if retained.is_none() {
            snapshots.insert(key, body.clone());
        }
    }
    // Certificates apply to the current graph, not a hypothetical graph
    // containing additions. Revisit every edge if an adoption could change
    // the alias resolution of a skipped descendant (including the edited edge).
    if used_certificate && cached.is_some_and(|side| side.touches_additions(&snapshots)) {
        return witnessed_closure(output, inputs, side, root, None, can_adopt);
    }
    // A full alias key may resolve differently after the closure is added.
    // Check every witnessed unchanged edge, including retained descendants;
    // the retained index checks old edges outside the adopted closure too.
    let combined_key =
        |name: &str, reference: &str| combined_snapshot_key(output, &snapshots, name, reference);
    for key in checked.keys() {
        let body = &input["snapshots"][key];
        let retained = output["snapshots"].get(key);
        for (group, name, edge) in graph::dep_edges(body) {
            if retained.is_some_and(|existing| existing[group].get(name) != Some(edge)) {
                continue;
            }
            let reference = edge.as_str()?;
            if !reference.starts_with("link:")
                && graph::snapshot_key(name, reference, graph::section(input, "snapshots"))
                    != combined_key(name, reference)
            {
                return None;
            }
        }
    }
    Some((snapshots, packages, checked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ensure_provider(
        output: &mut Value,
        inputs: [&Value; 2],
        name: &str,
        reference: &str,
        provider: &str,
        can_adopt: &impl Fn(usize, &str, &Value) -> bool,
    ) -> Result<(), PeerReconcileFailure> {
        let (snapshots, packages) = provider_closure(
            output,
            inputs,
            ClosureChoice {
                name,
                reference,
                provider,
                native: None,
                edited: None,
            },
            &mut None,
            &mut NativeClosureCache::default(),
            can_adopt,
        )
        .ok_or_else(|| missing_provider(&["snapshots", provider]))?;
        install_closure(output, snapshots, packages);
        Ok(())
    }

    fn document(reference: &str, leaf: &str) -> Value {
        let peer = format!("1.0.0(host@{leaf})");
        let mut doc = json!({
            "importers": {".":{"dependencies": {
                "plugin":{"specifier":"1.0.0","version":"1.0.0(partner@1.0.0)"},
                "host":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages": {
                "plugin@1.0.0":{"peerDependencies":{"partner":"*"}},
                "partner@1.0.0":{"peerDependencies":{"host":"*"}},
                "host@1.0.0": {},
                "host@2.0.0": {}
            },
            "snapshots":{
                "plugin@1.0.0(partner@1.0.0)":{"dependencies":{"partner":reference}},
                "host@1.0.0": {},
                "host@2.0.0": {},
                (format!("partner@{peer}")):{"dependencies":{"host":leaf}}
            }
        });
        // An ordinary dependency below the provider must materialize too.
        doc["snapshots"][format!("partner@{peer}")]["dependencies"]["leaf"] = leaf.into();
        doc["packages"][format!("leaf@{leaf}")] = json!({});
        doc["snapshots"][format!("leaf@{leaf}")] = json!({});
        doc
    }

    #[test]
    fn workspace_aliases_supply_canonical_providers_without_overriding_explicit_names() {
        let consumer = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let aliased = |reference: &str, leaf: &str, alias: &str| {
            let mut doc = document(reference, leaf);
            let deps = doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap();
            deps.remove("host");
            deps.insert(
                "host-alias".into(),
                json!({
                    "specifier":format!("npm:host@{alias}"),
                    "version":format!("host@{alias}")
                }),
            );
            doc
        };
        let mut a = aliased(first, "1.0.0", "1.0.0");
        let mut b = aliased(second, "2.0.0", "1.0.0");

        let choose = |a: &Value, b: &Value| {
            reconcile_workspace_peers(b, [a, b], [false; 3], &|_, _, _| true).unwrap()
        };
        let scope = workspace_scope(&a["importers"], ".", false);
        assert_eq!(scope["host-alias"], "host@1.0.0");
        assert_eq!(scope["host"], "1.0.0");
        // The alias-only workspace participates in the shared peer choice.
        let preferred = choose(&a, &b).unwrap();
        assert_eq!(
            preferred["snapshots"][consumer]["dependencies"]["partner"],
            first
        );

        // A changed canonical provider is visible through the alias name.
        b["importers"]["."]["dependencies"]["host-alias"] =
            json!({"specifier":"npm:host@2.0.0","version":"host@2.0.0"});
        assert!(choose(&a, &b).is_none());

        // Explicit host wins regardless of the distinct alias versions.
        for doc in [&mut a, &mut b] {
            doc["importers"]["."]["dependencies"]["host"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
        }
        let scope = workspace_scope(&b["importers"], ".", false);
        assert_eq!(scope["host-alias"], "host@2.0.0");
        assert_eq!(scope["host"], "1.0.0");
        let preferred = choose(&a, &b).unwrap();
        assert_eq!(
            preferred["snapshots"][consumer]["dependencies"]["partner"],
            first
        );
    }

    #[test]
    fn retained_reference_index_visits_only_pairs_matching_added_keys() {
        let mut index = RetainedReferences::default();
        for i in 0..10_000 {
            index.add(&format!("leaf-{i}"), "1.0.0");
        }
        index.add("nested", "child@1.0.0");
        index.add("nested", "child@1.0.0");
        let mut additions: Records = (0..1_000)
            .map(|i| (format!("unrelated-{i}@2.0.0"), json!({})))
            .collect();
        // Increasing either retained graph size or disjoint adoptions does
        // not increase the number of retained pairs actually inspected.
        assert_eq!(index.affected(&additions).count(), 0);
        additions.insert("child@1.0.0".into(), json!({}));
        assert_eq!(
            index.affected(&additions).collect::<Vec<_>>(),
            [("child@1.0.0", "nested@child@1.0.0", 2)]
        );
        additions.remove("child@1.0.0");
        additions.insert("nested@child@1.0.0".into(), json!({}));
        assert_eq!(
            index.affected(&additions).collect::<Vec<_>>(),
            [("child@1.0.0", "nested@child@1.0.0", 2)]
        );
        index.remove("nested", "child@1.0.0");
        assert_eq!(
            index.affected(&additions).collect::<Vec<_>>(),
            [("child@1.0.0", "nested@child@1.0.0", 1)]
        );
        index.remove("nested", "child@1.0.0");
        assert_eq!(index.affected(&additions).count(), 0);
        assert!(!index.by_raw.contains_key("child@1.0.0"));
        assert!(!index.by_named.contains_key("nested@child@1.0.0"));
        for reference in ["", "link:../local"] {
            index.add("ignored", reference);
            index.remove("ignored", reference);
            assert!(!index.by_raw.contains_key(reference));
        }
    }

    #[test]
    fn retained_reference_index_matches_lookup_semantics_for_every_presence_case() {
        let raw = "child@1.0.0";
        let named = "nested@child@1.0.0";
        // For each candidate lookup key: absent, already present, or newly
        // added. Compare the indexed decision with actual before/after
        // snapshot lookup, including duplicate uses of the edited pair.
        for raw_state in 0..3 {
            for named_state in 0..3 {
                for duplicate in [false, true] {
                    let mut staged = json!({"snapshots":{
                        "consumer@1.0.0":{"dependencies":{"nested":raw}}
                    }});
                    if duplicate {
                        staged["importers"]["."]["devDependencies"]["nested"] =
                            json!({"specifier":"npm:child@1.0.0","version":raw});
                    }
                    let mut additions = Records::new();
                    for (key, state) in [(raw, raw_state), (named, named_state)] {
                        match state {
                            1 => staged["snapshots"][key] = json!({}),
                            2 => {
                                additions.insert(key.to_owned(), json!({}));
                            }
                            _ => {}
                        }
                    }
                    let previous =
                        graph::snapshot_key("nested", raw, graph::section(&staged, "snapshots"));
                    let mut combined = staged.clone();
                    install_closure(&mut combined, additions.clone(), Records::new());
                    let final_key =
                        graph::snapshot_key("nested", raw, graph::section(&combined, "snapshots"));
                    let index = RetainedReferences::from_graph(&staged);
                    for edit in [None, Some(("consumer@1.0.0", "dependencies", "nested"))] {
                        let expected = previous == final_key || (!duplicate && edit.is_some());
                        assert_eq!(
                            index.preserves_targets(&staged, &additions, edit),
                            expected,
                            "raw={raw_state}, named={named_state}, duplicate={duplicate}, edit={edit:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn adopted_records_and_edited_edges_participate_in_later_target_checks() {
        let mut staged = json!({
            "snapshots":{
                "consumer@1.0.0":{"dependencies":{"nested":"child@1.0.0"}},
                "child@1.0.0":{}
            }
        });
        let edit = Some(("consumer@1.0.0", "dependencies", "nested"));
        let mut index = RetainedReferences::from_graph(&staged);
        let collision = Records::from([("nested@child@1.0.0".into(), json!({}))]);
        assert!(index.preserves_targets(&staged, &collision, edit));
        assert!(!index.preserves_targets(&staged, &collision, None));

        // A prior edit removes the old reference and adds its new target.
        index.remove("nested", "child@1.0.0");
        index.add("nested", "2.0.0");
        staged["snapshots"]["consumer@1.0.0"]["dependencies"]["nested"] = "2.0.0".into();
        assert!(index.preserves_targets(&staged, &collision, None));
        assert_eq!(
            index
                .affected(&Records::from([("nested@2.0.0".to_owned(), json!({}))]))
                .collect::<Vec<_>>(),
            [("2.0.0", "nested@2.0.0", 1)]
        );

        // Once a closure containing the former fallback pair is adopted, it
        // must be protected against subsequent additions even though it was
        // absent from the initial staged graph.
        let closure = Records::from([(
            "nested@2.0.0".to_owned(),
            json!({"optionalDependencies":{"nested":"child@1.0.0","local":"link:../local"}}),
        )]);
        index.add_snapshots(&closure);
        install_closure(&mut staged, closure, Records::new());
        assert!(!index.preserves_targets(&staged, &collision, edit));
        assert!(!index.by_raw.contains_key("link:../local"));
    }

    #[test]
    fn immutable_ownership_includes_disputes_revealed_by_adoption() {
        let first = "plugin@1.0.0";
        let late = "late@1.0.0";
        let a = json!({
            "importers":{".":{"dependencies":{"plugin":{"version":"1.0.0"}}}},
            "snapshots":{
                (first):{"dependencies":{"late":"1.0.0"}},
                (late):{"dependencies":{"leaf":"1.0.0"}},
                "leaf@1.0.0":{}
            }
        });
        let b = json!({
            "importers":{
                ".":{"dependencies":{"plugin":{"version":"1.0.0"}}},
                "second":{"dependencies":{"late":{"version":"1.0.0"}}}
            },
            "snapshots":{
                (first):{"dependencies":{"leaf":"1.0.0"}},
                (late):{"dependencies":{"leaf":"2.0.0"}},
                "leaf@1.0.0":{},
                "leaf@2.0.0":{}
            }
        });
        let mut owners = BTreeMap::new();
        let mut indexes = None;
        source_ownership(
            [&a, &b],
            &BTreeSet::from([first]),
            &mut owners,
            &mut indexes,
        );
        assert_eq!(owners.len(), 1);
        source_ownership(
            [&a, &b],
            &BTreeSet::from([first, late]),
            &mut owners,
            &mut indexes,
        );
        assert_eq!(
            owners[first],
            [BTreeSet::from(["."]), BTreeSet::from(["."])]
        );
        assert_eq!(
            owners[late],
            [BTreeSet::from(["."]), BTreeSet::from(["second"])]
        );
        // Identical records and single-source keys can never be disputed.
        assert_eq!(owners.len(), 2);
    }

    #[test]
    fn closure_adoption_obeys_artifacts_alias_resolution_and_source_eligibility() {
        let source = json!({
            "packages":{
                "pkg@1.0.0":{"resolution":{"integrity":"pkg"}},
                "child@1.0.0":{"resolution":{"integrity":"child"}}
            },
            "snapshots":{
                "pkg@1.0.0":{"dependencies":{"nested":"child@1.0.0","local":"link:../local"}},
                "child@1.0.0":{"dependencies":{"pkg":"1.0.0"}}
            }
        });
        let empty = json!({"packages":{},"snapshots":{}});
        // Only the second source has the full alias and a compatible closure.
        let mut output = empty.clone();
        ensure_provider(
            &mut output,
            [&empty, &source],
            "alias",
            "pkg@1.0.0",
            "pkg@1.0.0",
            &|side, _, _| side == 1,
        )
        .unwrap();
        assert_eq!(output, source);
        ensure_provider(
            &mut output,
            [&empty, &source],
            "alias",
            "pkg@1.0.0",
            "pkg@1.0.0",
            &|_, _, _| false,
        )
        .unwrap();
        for (snapshots, packages) in [
            // An existing named alias could silently redirect the rewritten edge.
            (json!({"alias@pkg@1.0.0":{}}), json!({})),
            // The ordinary child is already present with a conflicting artifact.
            (
                json!({"child@1.0.0":{}}),
                json!({"child@1.0.0":{"resolution":{"integrity":"different"}}}),
            ),
            // The declared alias child resolves to the wrong instance when combined.
            (json!({"nested@child@1.0.0":{}}), json!({})),
        ] {
            let mut invalid = json!({"snapshots":snapshots,"packages":packages});
            let unchanged = invalid.clone();
            assert!(matches!(
                ensure_provider(
                    &mut invalid,
                    [&source, &empty],
                    "alias",
                    "pkg@1.0.0",
                    "pkg@1.0.0",
                    &|_, _, _| true
                ),
                Err(PeerReconcileFailure { .. })
            ));
            assert_eq!(invalid, unchanged);
        }
    }

    #[test]
    fn closure_must_preserve_unedited_snapshot_and_importer_targets() {
        let source = json!({
            "packages":{
                "nested@2.0.0":{},
                "nested@child@1.0.0":{}
            },
            "snapshots":{
                "nested@2.0.0":{"dependencies":{"nested":"child@1.0.0"}},
                "nested@child@1.0.0":{}
            }
        });
        let mut output = json!({
            "packages":{"child@1.0.0":{},"consumer@1.0.0":{}},
            "snapshots":{
                "child@1.0.0":{},
                "consumer@1.0.0":{"dependencies":{"nested":"child@1.0.0"}}
            }
        });
        let empty = json!({});
        let plan = |out: &Value, edit| {
            provider_closure(
                out,
                [&source, &empty],
                ClosureChoice {
                    name: "nested",
                    reference: "2.0.0",
                    provider: "nested@2.0.0",
                    native: None,
                    edited: edit,
                },
                &mut None,
                &mut NativeClosureCache::default(),
                &|_, _, _| true,
            )
        };

        // Adding the named key would change a retained ordinary fallback edge.
        assert!(plan(&output, None).is_none());
        assert!(
            plan(
                &output,
                Some(("consumer@1.0.0", "optionalDependencies", "nested"))
            )
            .is_none()
        );
        assert!(plan(&output, Some(("consumer@1.0.0", "dependencies", "other"))).is_none());
        // Precisely the old edge being replaced can be exempted, including
        // when it would otherwise collide in the enlarged snapshot index.
        assert!(plan(&output, Some(("consumer@1.0.0", "dependencies", "nested"))).is_some());
        output["importers"]["."]["optionalDependencies"]["nested"] =
            json!({"specifier":"npm:child@1.0.0","version":"child@1.0.0"});
        assert!(plan(&output, Some(("consumer@1.0.0", "dependencies", "nested"))).is_none());
        // Importer edges cannot be exempted by a snapshot edit tuple.
        assert!(plan(&output, Some((".", "optionalDependencies", "nested"))).is_none());
    }

    #[test]
    fn required_provider_cannot_change_an_ordinary_edge_via_its_closure() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        a["snapshots"][format!("partner@{first}")]["dependencies"]["nested"] = "child@1.0.0".into();
        a["packages"]["nested@child@1.0.0"] = json!({});
        a["snapshots"]["nested@child@1.0.0"] = json!({});
        b["packages"]["child@1.0.0"] = json!({});
        b["snapshots"]["child@1.0.0"] = json!({});
        b["snapshots"][format!("partner@{second}")]["dependencies"]["nested"] =
            "child@1.0.0".into();
        // Both scopes agree, so keeping the installed provider is permitted.
        assert!(
            reconcile_workspace_peers(&b, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
        // Now only the first witness observes the final workspace scope.
        b["importers"]["."]["dependencies"]["host"]["version"] = "2.0.0".into();
        let mut staged = b.clone();
        staged["importers"] = a["importers"].clone();
        let unchanged = staged.clone();
        assert!(matches!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true),
            Err(PeerReconcileFailure { .. })
        ));
        assert_eq!(staged, unchanged);
    }

    #[test]
    fn a_named_instance_cannot_substitute_for_the_preferred_alias_provider() {
        let consumer = "plugin@1.0.0(partner@1.0.0)";
        let first = "child@1.0.0(host@1.0.0)";
        let second = "child@1.0.0(host@2.0.0)";
        let aliased = |reference: &str, host: &str| {
            let mut doc = document(reference, host);
            let package = doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("partner@1.0.0")
                .unwrap();
            doc["packages"]["child@1.0.0"] = package;
            let body = doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("partner@1.0.0(host@{host})"))
                .unwrap();
            doc["snapshots"][reference] = body;
            doc
        };
        let a = aliased(first, "1.0.0");
        let b = aliased(second, "2.0.0");
        // Both scopes accept both providers; without an alias collision the
        // preferred concrete provider can be adopted.
        let preferred = reconcile_workspace_peers(&b, [&a, &b], [false; 3], &|_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            preferred["snapshots"][consumer]["dependencies"]["partner"],
            first
        );
        // The same reference now names a different package in the staged
        // index. Native witness evidence cannot justify selecting that key.
        let mut staged = b.clone();
        staged["snapshots"][format!("partner@{first}")] = json!({});
        staged["packages"]["partner@child@1.0.0"] = json!({});
        assert!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            staged["snapshots"][consumer]["dependencies"]["partner"],
            second
        );
    }

    #[test]
    fn provider_graph_state_must_make_progress() {
        let first = json!({"snapshots":{"a":{}}});
        let second = json!({"snapshots":{"b":{}}});
        let mut visited = BTreeSet::new();
        record_graph_state(&mut visited, &first).unwrap();
        record_graph_state(&mut visited, &second).unwrap();
        assert!(matches!(
            record_graph_state(&mut visited, &first),
            Err(PeerReconcileFailure { .. })
        ));
    }

    #[test]
    fn selected_second_input_is_materialized_under_its_own_scope() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        b["importers"]["."]["dependencies"]["host"]["version"] = "2.0.0".into();
        let mut out = a.clone();
        out["importers"] = b["importers"].clone();
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], &|side, _, _| side == 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            second
        );
        assert!(result["snapshots"].get("leaf@2.0.0").is_some());
        assert!(matches!(
            reconcile_workspace_peers(&out, [&a, &b], [false; 3], &|_, _, _| false),
            Err(PeerReconcileFailure { .. })
        ));
    }

    #[test]
    fn a_composed_importer_vote_cannot_change_the_peer_release() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for (doc, provider) in [(&mut a, first), (&mut b, second)] {
            doc["importers"]["."]["dependencies"]["partner"] =
                json!({"specifier":"1.0.0","version":provider});
        }
        // The source layouts agree on the importer's role, but the final
        // importer selected another release. This pass reconciles concrete
        // instances of one immutable release, never a new release binding.
        let mut staged = b.clone();
        staged["importers"]["."]["dependencies"]["partner"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        staged["packages"]["partner@2.0.0"] = json!({});
        staged["snapshots"]["partner@2.0.0"] = json!({});
        let original = staged.clone();
        assert!(matches!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true),
            Err(PeerReconcileFailure { path, .. }) if path == ["snapshots", "plugin@1.0.0(partner@1.0.0)", "dependencies", "partner"]
        ));
        assert_eq!(staged, original);
    }

    #[test]
    fn native_provider_vote_retains_the_source_of_its_ordinary_closure() {
        let consumer = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let key = format!("partner@{second}");
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        // Both inputs contain the same selected provider key, with different
        // ordinary leaf pins. Only the second input observes the final scope.
        a["snapshots"][&key] = json!({"dependencies":{"host":"2.0.0","leaf":"1.0.0"}});
        b["importers"]["."]["dependencies"]["host"]["version"] = "2.0.0".into();
        let mut staged = a.clone();
        staged["importers"] = b["importers"].clone();
        // The selected provider is missing, so it must come from the native
        // source that actually voted for it, not simply the first matching key.
        staged["snapshots"].as_object_mut().unwrap().remove(&key);
        let result = reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"][consumer]["dependencies"]["partner"],
            second
        );
        assert_eq!(result["snapshots"][&key], b["snapshots"][&key]);
        assert_eq!(result["snapshots"].get("leaf@2.0.0"), Some(&json!({})));
        // An already materialized provider with the wrong ordinary leaf
        // cannot be substituted for the native source, either.
        staged["snapshots"][&key] = a["snapshots"][&key].clone();
        let original = staged.clone();
        assert!(matches!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true),
            Err(PeerReconcileFailure { .. })
        ));
        assert_eq!(staged, original);

        // Equality of the selected reference does not witness its body.
        staged["snapshots"][consumer]["dependencies"]["partner"] = second.into();
        let original = staged.clone();
        assert!(matches!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true),
            Err(PeerReconcileFailure { .. })
        ));
        assert_eq!(staged, original);
        staged["snapshots"][&key] = b["snapshots"][&key].clone();
        staged["packages"]["leaf@2.0.0"] = b["packages"]["leaf@2.0.0"].clone();
        staged["snapshots"]["leaf@2.0.0"] = b["snapshots"]["leaf@2.0.0"].clone();
        assert!(
            reconcile_workspace_peers(&staged, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn native_closure_cache_tracks_retained_body_dependencies() {
        let donor = json!({
            "packages":{"provider@1.0.0":{},"helper@1.0.0":{},"leaf@1.0.0":{}},
            "snapshots":{
                "provider@1.0.0":{"dependencies":{"helper":"1.0.0"}},
                "helper@1.0.0":{"dependencies":{"leaf":"1.0.0"}},
                "leaf@1.0.0":{}
            }
        });
        let mut staged = donor.clone();
        let mut cache = NativeClosureCache::default();
        let witness = "provider@1.0.0";
        let check = |output: &Value, cache: &mut NativeClosureCache| {
            provider_closure(
                output,
                [&donor, &donor],
                ClosureChoice {
                    name: "provider",
                    reference: "1.0.0",
                    provider: "provider@1.0.0",
                    native: Some(0),
                    edited: None,
                },
                &mut None,
                cache,
                &|_, _, _| true,
            )
            .is_some()
        };
        assert!(check(&staged, &mut cache));
        assert!(cache.0[0].contains(witness));
        cache.invalidate_body("unrelated@1.0.0");
        assert!(cache.0[0].contains(witness));
        assert!(check(&staged, &mut cache));
        cache.invalidate_body("helper@1.0.0");
        assert!(!cache.0[0].contains(witness));
        assert!(cache.0[0].contains("leaf@1.0.0"));
        assert!(cache.0[0].parents.is_empty());
        staged["snapshots"]["helper@1.0.0"]["dependencies"]["leaf"] = "2.0.0".into();
        assert!(!check(&staged, &mut cache));

        // A body can be present before its package metadata has been
        // materialized. A closure requiring additions is not cached.
        cache = NativeClosureCache::default();
        staged = donor.clone();
        staged["packages"]
            .as_object_mut()
            .unwrap()
            .remove("leaf@1.0.0");
        assert!(check(&staged, &mut cache));
        assert!(!cache.0[0].contains(witness));
    }

    #[test]
    fn cyclic_certificates_require_complete_validation_and_invalidate_both_sides() {
        let donor = json!({
            "packages":{"a@1.0.0":{},"b@1.0.0":{},"leaf@1.0.0":{}},
            "snapshots":{
                "a@1.0.0":{"dependencies":{"b":"1.0.0"}},
                "b@1.0.0":{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},
                "leaf@1.0.0":{}
            }
        });
        let mut staged = donor.clone();
        let mut cache = NativeClosureCache::default();
        let check = |staged: &Value, side: usize, name: &str, cache: &mut NativeClosureCache| {
            let provider = format!("{name}@1.0.0");
            provider_closure(
                staged,
                [&donor, &donor],
                ClosureChoice {
                    name,
                    reference: "1.0.0",
                    provider: &provider,
                    native: Some(side),
                    edited: None,
                },
                &mut None,
                cache,
                &|_, _, _| false,
            )
            .is_some()
        };
        for side in 0..2 {
            assert!(check(&staged, side, "a", &mut cache));
            assert!(check(&staged, side, "b", &mut cache));
            assert_eq!(cache.0[side].children.len(), 3);
        }
        cache.invalidate_body("a@1.0.0");
        staged["snapshots"]["a@1.0.0"]["dependencies"]["b"] = "2.0.0".into();
        for side in 0..2 {
            assert!(!cache.0[side].contains("a@1.0.0"));
            assert!(!cache.0[side].contains("b@1.0.0"));
            assert!(cache.0[side].contains("leaf@1.0.0"));
            assert!(!check(&staged, side, "b", &mut cache));
            assert_eq!(cache.0[side].children.len(), 1);
            assert!(cache.0[side].parents.is_empty());
        }
    }

    #[test]
    fn installed_adoptions_reuse_shared_certificates_until_an_alias_lookup_changes() {
        let donor = json!({
            "packages":{
                "first@1.0.0":{},"second@1.0.0":{},"common@1.0.0":{},"child@1.0.0":{}
            },
            "snapshots":{
                "first@1.0.0":{"dependencies":{"common":"1.0.0"}},
                "second@1.0.0":{"dependencies":{"common":"1.0.0"}},
                "common@1.0.0":{"dependencies":{"nested":"child@1.0.0"}},
                "child@1.0.0":{}
            }
        });
        let inputs = [&donor, &donor];
        let mut staged = donor.clone();
        for key in ["first@1.0.0", "second@1.0.0"] {
            staged["snapshots"].as_object_mut().unwrap().remove(key);
            staged["packages"].as_object_mut().unwrap().remove(key);
        }
        let mut cache = NativeClosureCache::default();
        let allow = |_, _: &str, _: &Value| true;
        let mut retained = None;
        for name in ["first", "second"] {
            let provider = format!("{name}@1.0.0");
            let (snapshots, packages, checked) =
                witnessed_closure(&staged, inputs, 0, &provider, Some(&cache.0[0]), &allow)
                    .unwrap();
            assert_eq!(checked.len(), if name == "first" { 3 } else { 1 });
            let plan = provider_closure(
                &staged,
                inputs,
                ClosureChoice {
                    name,
                    reference: "1.0.0",
                    provider: &provider,
                    native: Some(0),
                    edited: None,
                },
                &mut retained,
                &mut cache,
                &allow,
            );
            assert_eq!(plan, Some((snapshots.clone(), packages.clone())));
            cache.invalidate_edit("unrelated@1.0.0", &snapshots);
            install_closure(&mut staged, snapshots, packages);
            cache.certify_installed(&staged, inputs, 0, &provider);
            assert!(cache.0[0].contains("common@1.0.0"));
            assert!(cache.0[0].contains(&provider));
        }
        assert_eq!(cache.0[0].children.len(), 4);
        // An insertion from the other source redirects the old alias edge.
        let additions = Records::from([("nested@child@1.0.0".to_owned(), json!({}))]);
        assert!(cache.0[0].touches_additions(&additions));
        cache.invalidate_edit("unrelated@1.0.0", &additions);
        install_closure(&mut staged, additions, Records::new());
        assert_eq!(cache.0[0].children.len(), 1);
        assert!(cache.0[0].contains("child@1.0.0"));
        for root in ["first@1.0.0", "second@1.0.0"] {
            cache.certify_installed(&staged, inputs, 0, root);
            assert!(!cache.0[0].contains(root));
            assert!(
                witnessed_closure(&staged, inputs, 0, root, Some(&cache.0[0]), &allow).is_none()
            );
            assert!(witnessed_closure(&staged, inputs, 0, root, None, &allow).is_none());
        }
    }

    #[test]
    fn cached_and_fresh_closures_agree_after_any_small_graph_body_edit() {
        let keys = ["a@1.0.0", "b@1.0.0", "c@1.0.0"];
        let names = ["a", "b", "c"];
        // Exhaust every directed graph on three nodes, including self-loops,
        // cycles, disconnected components, and shared descendants. The fresh
        // traversal is an independent oracle for reuse and invalidation.
        for mask in 0..(1 << (keys.len() * keys.len())) {
            let mut donor = json!({"packages":{},"snapshots":{}});
            for (from, key) in keys.iter().enumerate() {
                donor["packages"][key] = json!({});
                let mut dependencies = serde_json::Map::new();
                for (to, name) in names.iter().enumerate() {
                    if mask & (1 << (from * keys.len() + to)) != 0 {
                        dependencies.insert((*name).into(), "1.0.0".into());
                    }
                }
                donor["snapshots"][key] = json!({"dependencies":dependencies});
            }
            for edited in keys {
                let mut staged = donor.clone();
                let mut cache = NativeClosureSide::default();
                let inputs = [&donor, &donor];
                for root in keys {
                    let (_, _, checked) =
                        witnessed_closure(&staged, inputs, 0, root, Some(&cache), &|_, _, _| false)
                            .expect("unaltered native graph");
                    cache.record(checked);
                }
                cache.invalidate_body(edited);
                staged["snapshots"][edited]["dependencies"]["changed"] = "2.0.0".into();
                for root in keys {
                    let check = |cached| {
                        witnessed_closure(&staged, inputs, 0, root, cached, &|_, _, _| false)
                            .map(|(snapshots, packages, _)| (snapshots, packages))
                    };
                    assert_eq!(
                        check(Some(&cache)),
                        check(None),
                        "mask={mask}, edited={edited}, root={root}"
                    );
                }
            }
        }
    }

    #[test]
    fn overlapping_native_closures_share_certificates_and_reverse_edges() {
        let mut donor = json!({"packages": {}, "snapshots": {}});
        for index in 0..4 {
            let key = format!("shared-{index}@1.0.0");
            donor["packages"][&key] = json!({});
            donor["snapshots"][&key] = if index == 0 {
                json!({})
            } else {
                json!({"dependencies":{(format!("shared-{}", index - 1)):"1.0.0"}})
            };
            let key = format!("provider-{index}@1.0.0");
            donor["packages"][&key] = json!({});
            donor["snapshots"][&key] = json!({"dependencies":{"shared-3":"1.0.0"}});
        }
        let mut cache = NativeClosureCache::default();
        for index in 0..4 {
            let name = format!("provider-{index}");
            let provider = format!("{name}@1.0.0");
            assert!(
                provider_closure(
                    &donor,
                    [&donor, &donor],
                    ClosureChoice {
                        name: &name,
                        reference: "1.0.0",
                        provider: &provider,
                        native: Some(0),
                        edited: None
                    },
                    &mut None,
                    &mut cache,
                    &|_, _, _| true
                )
                .is_some()
            );
            assert_eq!(cache.0[0].children.len(), 5 + index);
            assert_eq!(
                cache.0[0].parents.values().map(HashSet::len).sum::<usize>(),
                4 + index
            );
        }
        // Shared descendants and all four roots are certified once.
        assert_eq!(cache.0[0].children.len(), 8);
        assert!(cache.0[0].contains("provider-0@1.0.0"));
        assert!(cache.0[0].contains("provider-3@1.0.0"));
        cache.invalidate_body("shared-0@1.0.0");
        assert!(cache.0[0].children.is_empty() && cache.0[0].parents.is_empty());
    }

    #[test]
    fn retained_ordinary_descendants_must_match_the_selected_closure_source() {
        let donor = |leaf: &str| {
            json!({
                "packages": {"provider@1.0.0":{}, "helper@1.0.0":{}, (format!("leaf@{leaf}")):{}, (format!("extra@{leaf}")):{}},
                "snapshots": {
                    "provider@1.0.0":{"dependencies":{"helper":"1.0.0","extra":leaf}},
                    "helper@1.0.0":{"dependencies":{"leaf":leaf}},
                    (format!("leaf@{leaf}")):{}, (format!("extra@{leaf}")):{}
                }
            })
        };
        let a = donor("1.0.0");
        let b = donor("2.0.0");
        let retained = json!({
            "packages":{"helper@1.0.0":{},"leaf@2.0.0":{}},
            "snapshots":{"helper@1.0.0":{"dependencies":{"leaf":"2.0.0"}},"leaf@2.0.0":{}},
            "importers":{".":{"dependencies":{"helper":{"specifier":"1.0.0","version":"1.0.0"}}}}
        });
        let mut out = retained.clone();
        assert!(matches!(
            ensure_provider(
                &mut out,
                [&a, &a],
                "provider",
                "1.0.0",
                "provider@1.0.0",
                &|_, _, _| true
            ),
            Err(PeerReconcileFailure { .. })
        ));
        assert_eq!(out, retained);
        ensure_provider(
            &mut out,
            [&a, &b],
            "provider",
            "1.0.0",
            "provider@1.0.0",
            &|_, _, _| true,
        )
        .unwrap();
        assert_eq!(out["snapshots"], b["snapshots"]);
        assert_eq!(out["packages"], b["packages"]);
        assert_eq!(out["importers"], retained["importers"]);
    }

    #[test]
    fn adoption_rechecks_certified_deferred_alias_lookups_before_installing() {
        let native = |host: &str| {
            let peer = format!("peer@1.0.0(host@{host})");
            json!({
                "packages":{
                    "provider@1.0.0":{"peerDependencies":{"alias":"*"}},
                    "peer@1.0.0":{"peerDependencies":{"host":"*"}},
                    (format!("host@{host}")):{}
                },
                "snapshots":{
                    "provider@1.0.0":{"dependencies":{"alias":peer}},
                    (peer):{"dependencies":{"host":host}},
                    (format!("host@{host}")):{}
                }
            })
        };
        let mut a = native("1.0.0");
        let staged = native("2.0.0");
        let reference = "peer@1.0.0(host@2.0.0)";
        let alias_key = graph::snapshot_key("alias", reference, None);
        a["packages"][pin::package_key(&alias_key)] = json!({});
        a["snapshots"][&alias_key] = json!({});
        a["packages"]["new@1.0.0"] = json!({});
        a["snapshots"]["new@1.0.0"] =
            json!({"dependencies":{"provider":"1.0.0","alias":reference}});
        let inputs = [&a, &staged];
        let mut cache = NativeClosureCache::default();
        cache.certify_installed(&staged, inputs, 0, "provider@1.0.0");
        assert!(cache.0[0].contains("provider@1.0.0"));
        let fresh =
            witnessed_closure(&staged, inputs, 0, "new@1.0.0", None, &|_, _, _| true).unwrap();
        assert!(fresh.0.contains_key(&alias_key));
        assert!(cache.0[0].touches_additions(&fresh.0));
        let reused = witnessed_closure(
            &staged,
            inputs,
            0,
            "new@1.0.0",
            Some(&cache.0[0]),
            &|_, _, _| true,
        )
        .unwrap();
        assert_eq!((reused.0, reused.1), (fresh.0, fresh.1));
        assert!(reused.2.contains_key("provider@1.0.0"));
        // The full reference would redirect an already installed deferred
        // binding; the retained index must still reject the adoption.
        assert!(
            provider_closure(
                &staged,
                inputs,
                ClosureChoice {
                    name: "new",
                    reference: "1.0.0",
                    provider: "new@1.0.0",
                    native: Some(0),
                    edited: None
                },
                &mut None,
                &mut cache,
                &|_, _, _| true
            )
            .is_none()
        );
    }

    #[test]
    fn retained_provider_defers_only_an_equivalent_installed_peer_dispute() {
        let provider = "provider@1.0.0";
        let native = |release: &str, host: &str| {
            let peer = format!("peer@{release}(host@{host})");
            json!({
                "packages": {
                    (provider):{"resolution":{"integrity":"provider"},"peerDependencies":{"alias":"*"}},
                    (format!("peer@{release}")):{"resolution":{"integrity":"peer"},"peerDependencies":{"host":"*"}},
                    (format!("host@{host}")):{}
                },
                "snapshots": {
                    (provider):{"dependencies":{"alias":peer}},
                    (peer):{"dependencies":{"host":host}},
                    (format!("host@{host}")):{}
                }
            })
        };
        let first = native("1.0.0", "1.0.0");
        let second = native("1.0.0", "2.0.0");
        let plan = |source: &Value, output: &Value| {
            provider_closure(
                output,
                [&first, source],
                ClosureChoice {
                    name: "provider",
                    reference: "1.0.0",
                    provider,
                    native: Some(0),
                    edited: None,
                },
                &mut None,
                &mut NativeClosureCache::default(),
                &|_, _, _| false,
            )
        };
        // Both side records witness a different context of the same peer
        // artifact. A later ownership pass can select its concrete binding.
        assert_eq!(
            plan(&second, &second),
            Some((Records::new(), Records::new()))
        );
        // Moving an edge to the optional group changes the ordinary shape.
        let mut moved = second.clone();
        let group = moved["snapshots"][provider]
            .as_object_mut()
            .unwrap()
            .remove("dependencies")
            .unwrap();
        moved["snapshots"][provider]["optionalDependencies"] = group;
        assert!(plan(&moved, &moved).is_none());
        // A different release is not a concrete dispute of one peer release.
        let other_release = native("2.0.0", "2.0.0");
        assert!(plan(&other_release, &other_release).is_none());
        // An absent source or another immutable provider cannot justify the
        // retained alternate binding, even when its snapshot text matches.
        let mut different_artifact = second.clone();
        different_artifact["packages"][provider]["resolution"]["integrity"] = "other".into();
        assert!(plan(&different_artifact, &second).is_none());
        let mut missing_witness = second.clone();
        missing_witness["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(provider);
        assert!(plan(&missing_witness, &second).is_none());
        // The exact alternate reference must also resolve to its witnessed
        // target; a staged named key cannot redirect its full alias.
        let mut redirected = second.clone();
        redirected["snapshots"]["alias@peer@1.0.0(host@2.0.0)"] = json!({});
        redirected["packages"]["alias@peer@1.0.0"] = json!({});
        assert!(plan(&second, &redirected).is_none());
    }

    #[test]
    fn selected_provider_materializes_the_witnessed_closure_or_requires_resolution() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let a = document(first, "1.0.0");
        let b = document(second, "2.0.0");
        let out = b.clone();
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], &|_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            first
        );
        assert_eq!(
            result["snapshots"][format!("partner@{first}")],
            a["snapshots"][format!("partner@{first}")]
        );
        assert_eq!(result["snapshots"].get("leaf@1.0.0"), Some(&json!({})));
        assert_eq!(result["packages"].get("leaf@1.0.0"), Some(&json!({})));
        assert!(
            reconcile_workspace_peers(&out, [&a, &b], [false; 3], &|_, _, _| false)
                .unwrap()
                .is_none()
        );
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
        // The input graph remains untouched even when the plan cannot be materialized.
        assert!(out["snapshots"].get(format!("partner@{first}")).is_none());
    }

    #[test]
    fn rewrites_recompute_owner_sets_before_committing_the_final_graph() {
        let plugin = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let inner = format!("partner@{first}");
        let left = "1.0.0(leaf@1.0.0)";
        let right = "1.0.0(leaf@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["packages"]["partner@1.0.0"]["peerDependencies"]["child"] = "*".into();
            doc["packages"]["child@1.0.0"] = json!({"peerDependencies":{"leaf":"*"}});
            for (reference, leaf) in [(left, "1.0.0"), (right, "2.0.0")] {
                doc["packages"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("child@{reference}")] =
                    json!({"dependencies":{"leaf":leaf}});
            }
            doc["importers"]["second"] = json!({"dependencies":{
                "partner":{"specifier":"1.0.0","version":first},
                "host":{"specifier":"1.0.0","version":"1.0.0"}
            }});
        }
        b["snapshots"][&inner] = a["snapshots"][&inner].clone();
        a["snapshots"][&inner]["dependencies"]["child"] = left.into();
        b["snapshots"][&inner]["dependencies"]["child"] = right.into();
        let result = reconcile_workspace_peers(&b, [&a, &b], [false; 3], &|_, _, _| true)
            .unwrap()
            .unwrap();
        // The first rewrite makes root reach the inner dispute. Initially
        // only 'second' reaches it and the original output favors right.
        // The final owner set matches the preferred witness instead.
        assert_eq!(
            result["snapshots"][plugin]["dependencies"]["partner"],
            first
        );
        assert_eq!(result["snapshots"][&inner]["dependencies"]["child"], left);
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn ownership_cache_covers_disputed_record_missing_from_initial_output() {
        let plugin = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let inner = format!("partner@{first}");
        let left = "1.0.0(leaf@1.0.0)";
        let right = "1.0.0(leaf@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["packages"]["partner@1.0.0"]["peerDependencies"]["child"] = "*".into();
            doc["packages"]["child@1.0.0"] = json!({"peerDependencies":{"leaf":"*"}});
            for (reference, leaf) in [(left, "1.0.0"), (right, "2.0.0")] {
                doc["packages"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("child@{reference}")] =
                    json!({"dependencies":{"leaf":leaf}});
            }
        }
        b["snapshots"][&inner] = a["snapshots"][&inner].clone();
        a["snapshots"][&inner]["dependencies"]["child"] = left.into();
        b["snapshots"][&inner]["dependencies"]["child"] = right.into();
        b["importers"]["second"] = json!({"dependencies":{
            "partner":{"specifier":"1.0.0","version":first},
            "host":{"specifier":"1.0.0","version":"1.0.0"}
        }});
        let mut out = b.clone();
        out["importers"].as_object_mut().unwrap().remove("second");
        out["snapshots"].as_object_mut().unwrap().remove(&inner);
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], &|_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"][plugin]["dependencies"]["partner"],
            first
        );
        assert_eq!(result["snapshots"][&inner]["dependencies"]["child"], left);
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], &|_, _, _| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_initial_consumer_without_a_native_vote_retains_its_assembled_binding() {
        let key = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["importers"]["new"] = doc["importers"]["."].clone();
        }
        let mut out = b.clone();
        out["importers"]["new"]["dependencies"]["host"]["version"] = "2.0.0".into();
        let docs = [&a, &b, &out];
        let edge = Dispute {
            key,
            group: "dependencies",
            name: "partner",
            refs: [first, second],
        };
        let workspaces = [".", "new"]
            .into_iter()
            .map(|id| {
                (
                    id,
                    std::array::from_fn(|i| {
                        crate::peer::importer_providers(&docs[i]["importers"], id, false)
                    }),
                )
            })
            .collect();
        let initial = BTreeSet::from([".".to_owned(), "new".to_owned()]);
        let owners = std::array::from_fn(|_| BTreeSet::from([".", "new"]));
        // '.' accepts either witness, but 'new' has a different scope from
        // both. Its already-assembled binding still constrains the choice.
        assert_eq!(
            edge.choices(docs, owners.each_ref(), &workspaces, &initial)
                .unwrap(),
            [ProviderChoice::new(second, Some(1))]
        );
    }

    #[test]
    fn consumers_of_a_newly_reached_dispute_participate_in_its_final_choice() {
        let key = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        // The new consumer's initial graph reaches another instance. A rewrite
        // can route it to a disputed key; this witness cannot then be ignored.
        // Verify the owner-sensitive resolution directly against both sets.
        a["importers"]["new"] = a["importers"]["."].clone();
        b["importers"]["new"] = b["importers"]["."].clone();
        let out = b.clone();
        let docs = [&a, &b, &out];
        let edge = Dispute {
            key,
            group: "dependencies",
            name: "partner",
            refs: [first, second],
        };
        let workspaces = [".", "new"]
            .into_iter()
            .map(|id| {
                (
                    id,
                    std::array::from_fn(|i| {
                        crate::peer::importer_providers(&docs[i]["importers"], id, false)
                    }),
                )
            })
            .collect();
        let initial = BTreeSet::from([".".to_owned()]);
        let owners = [
            BTreeSet::from(["."]),
            BTreeSet::from(["."]),
            BTreeSet::from([".", "new"]),
        ];
        assert!(matches!(
            edge.choices(docs, owners.each_ref(), &workspaces, &initial),
            Err(PeerReconcileFailure { .. })
        ));
    }
}
