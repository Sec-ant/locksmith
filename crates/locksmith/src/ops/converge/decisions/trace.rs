//! Compare aligned edges. The comparison unit is a pair of concrete owner
//! instances, not every possible path through a shared or cyclic subgraph.
use std::collections::{BTreeSet, HashSet};

use super::{
    ConvergeDecision, ConvergeDelta, DecisionKind,
    edges::{self, Edge, Edges, Keys, Source, site_path},
    evidence::Evidence,
};
use crate::{
    Value,
    model::graph::impact::Site,
    model::{graph, pin},
};

pub(super) struct Trace<'a> {
    pub(super) site: Site<'a>,
    pub(super) cause: Vec<String>,
    pub(super) decisions: Vec<ConvergeDecision>,
    pub(super) changed: [bool; 2],
    pub(super) runtime: [bool; 3],
    pub(super) witness: Option<(bool, usize, Vec<String>)>,
    pub(super) references: Vec<(&'a str, &'a str)>,
}

struct Step<'a> {
    keys: Keys<'a>,
    parent: Option<usize>,
    decision: usize,
    follow: [Follow; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Follow {
    Stop,
    Replacement,
    PeerContext,
}

impl Follow {
    fn changed(self, before: Option<&Edge<'_>>, after: Option<&Edge<'_>>) -> bool {
        if before == after {
            return false;
        }
        match self {
            Self::Stop => false,
            Self::Replacement => true,
            Self::PeerContext => {
                before.is_some_and(|edge| edge.peer)
                    || after.is_some_and(|edge| edge.peer)
                    || matches!(
                        (before.and_then(Edge::snapshot), after.and_then(Edge::snapshot)),
                        (Some(old), Some(new)) if old != new && pin::package_key(old) == pin::package_key(new)
                    )
            }
        }
    }
}

pub(super) struct Comparison<'a> {
    pub(super) sources: [Source<'a>; 3],
    pub(super) bindings: edges::Roles<'a>,
    pub(super) selected: crate::resolve::DirectBindings<'a>,
    pub(super) evidence: Evidence<'a>,
    pub(super) deltas: [ConvergeDelta; 2],
    pub(super) traces: Vec<Trace<'a>>,
    pub(super) seen: [HashSet<(&'a str, &'a str)>; 2],
}

fn changed<T: PartialEq>([old, installed, result]: [&T; 3]) -> [bool; 2] {
    [old != installed, old != result]
}

fn edge_path(site: Site<'_>, name: &str, entries: &Edges<'_>) -> Vec<String> {
    let mut path = site_path(site);
    let row = entries.iter().rev().flatten().next().expect("paired edge");
    path.push(row.group.into());
    path.push(name.into());
    path
}

impl<'a> Comparison<'a> {
    pub(super) fn compare(&mut self) {
        let [base, installed, result] = self.sources;
        let importers: BTreeSet<_> = self
            .sources
            .into_iter()
            .flat_map(|s| {
                graph::section(s.doc, "importers")
                    .into_iter()
                    .flat_map(|entries| entries.keys().map(String::as_str))
            })
            .collect();
        for id in importers {
            let records = self.sources.map(|s| s.doc["importers"].get(id));
            let present = records.map(|r| r.is_some());
            let site = Site::Importer(id);
            let mut modified = changed(records.each_ref());
            let keys = present.map(|exists| exists.then_some(id));
            for (name, entries) in
                edges::aligned(self.sources, &mut self.bindings, "importers", keys)
            {
                let changes = changed(entries.each_ref());
                for i in 0..2 {
                    modified[i] |= changes[i];
                }
                if changes.contains(&true) {
                    self.trace(site, name, entries, changes);
                }
            }
            self.metadata(site, records, modified);
            for (i, delta) in self.deltas.iter_mut().enumerate() {
                if modified[i] {
                    delta.changed_importers.push(id.into());
                }
            }
        }
        for trace in &mut self.traces {
            // A provider constraint belongs to the importer edge even when
            // its selection is grouped under a shared catalog rule.
            for decision in &mut trace.decisions {
                if decision.kind == DecisionKind::Unresolved
                    && let Some((field, edge)) = decision.path.split_last()
                    && field == "version"
                    && let Some((_, reason)) = self.evidence.required.get(edge)
                {
                    decision.kind = DecisionKind::Required;
                    decision.reason.clone_from(reason);
                }
            }
            if let Some((cause, _)) = self.evidence.required.get(&trace.cause) {
                trace.cause.clone_from(cause);
            }
        }
        for (key, record) in graph::section(base.doc, "snapshots").into_iter().flatten() {
            let keys = self
                .sources
                .map(|s| s.doc["snapshots"].get(key).map(|_| key.as_str()));
            let compare = [installed, result].map(|other| {
                other.doc["snapshots"].get(key).is_some() && base.may_differ(other, key)
            });
            if !compare.contains(&true) {
                continue;
            }
            let mut rebound = [false; 2];
            let site = Site::Snapshot(key);
            for (name, entries) in
                edges::aligned(self.sources, &mut self.bindings, "snapshots", keys)
            {
                let changes = [0, 1].map(|i| compare[i] && entries[i + 1] != entries[0]);
                for i in 0..2 {
                    rebound[i] |= changes[i];
                }
                if changes.contains(&true) {
                    self.trace(site, name, entries, changes);
                }
            }
            let [installed, result] = [installed, result].map(|s| s.doc["snapshots"].get(key));
            let metadata = self.metadata(site, [Some(record), installed, result], compare);
            for (i, delta) in self.deltas.iter_mut().enumerate() {
                delta.snapshot_changes += usize::from(rebound[i] || metadata[i]);
            }
        }
    }

    fn metadata(
        &mut self,
        site: Site<'a>,
        records: [Option<&'a Value>; 3],
        active: [bool; 2],
    ) -> [bool; 2] {
        if !active.contains(&true) {
            return active;
        }
        let mut modifications = [false; 2];
        let fields: &[&str] = match site {
            Site::Importer(_) => &["publishDirectory", "linkDirectory", "dependenciesMeta"],
            Site::Snapshot(_) => &["optional", "transitivePeerDependencies"],
        };
        let runtime = records.map(|r| r.is_some());
        for &field in fields {
            let values = records.map(|r| r.and_then(|r| r.get(field)));
            let changed = [0, 1].map(|i| active[i] && values[0] != values[i + 1]);
            if !changed.contains(&true) {
                continue;
            }
            for i in 0..2 {
                modifications[i] |= changed[i];
            }
            let (kind, reason) = if values[0] == values[2] {
                (DecisionKind::Restored, "Reused the baseline metadata.")
            } else if let Site::Importer(id) = site
                && field == "publishDirectory"
                && self
                    .evidence
                    .projects
                    .manifest(id)
                    .is_some_and(|m| m["publishConfig"].get("directory") == values[2])
            {
                (
                    DecisionKind::Required,
                    "The workspace publish directory changed.",
                )
            } else if field == "optional" {
                (
                    DecisionKind::Required,
                    "A snapshot is optional only if every path to it crosses an optional dependency.",
                )
            } else {
                (
                    DecisionKind::Unresolved,
                    "Recorded metadata changed. Dependency versions alone do not explain this field.",
                )
            };
            let mut cause = site_path(site);
            cause.push(field.to_owned());
            let values = values.map(|v| {
                v.map(|value| match value {
                    Value::String(text) => text.clone(),
                    Value::Object(_) => super::records::source_label(&values, value).to_string(),
                    _ => value.to_string(),
                })
            });
            let decision = ConvergeDecision::new(
                cause.clone(),
                values.each_ref().map(|v| v.as_deref()),
                kind,
                reason,
            );
            self.traces.push(Trace {
                site,
                cause,
                decisions: vec![decision],
                changed,
                runtime,
                witness: None,
                references: Vec::new(),
            });
        }
        modifications
    }

    fn trace(&mut self, site: Site<'a>, name: &'a str, entries: Edges<'a>, changed: [bool; 2]) {
        let cause = edge_path(site, name, &entries);
        let mut trace = Trace {
            site,
            cause,
            decisions: Vec::new(),
            changed,
            runtime: entries
                .each_ref()
                .map(|e| e.as_ref().is_some_and(|e| e.group != "devDependencies")),
            witness: None,
            references: Vec::new(),
        };
        let mut steps = Vec::new();
        self.visit(&mut trace, site, name, entries, &mut steps, None);
        let mut index = 0;
        while index < steps.len() {
            let keys = steps[index].keys;
            let key = keys
                .into_iter()
                .rev()
                .flatten()
                .next()
                .expect("visited snapshot");
            for (child, children) in
                edges::aligned(self.sources, &mut self.bindings, "snapshots", keys)
            {
                self.visit(
                    &mut trace,
                    Site::Snapshot(key),
                    child,
                    children,
                    &mut steps,
                    Some(index),
                );
            }
            index += 1;
        }
        self.traces.push(trace);
    }

    fn visit(
        &mut self,
        trace: &mut Trace<'a>,
        site: Site<'a>,
        name: &'a str,
        entries: Edges<'a>,
        steps: &mut Vec<Step<'a>>,
        parent: Option<usize>,
    ) {
        let rows = entries.each_ref().map(Option::as_ref);
        let active = parent.map_or(trace.changed, |index| {
            [0, 1].map(|i| steps[index].follow[i].changed(rows[0], rows[i + 1]))
        });
        if !active.contains(&true) {
            return;
        }
        let path = edge_path(site, name, &entries);
        let targets = rows.map(|r| r.map(|edge| edge.target.as_ref()));
        let roles = rows.map(|r| r.map(Edge::role));
        let keys = rows.map(|r| r.and_then(Edge::snapshot));
        let peer = rows.iter().flatten().any(|r| r.peer);
        if let (Some(before), Some(after)) = (keys[0], keys[2])
            && (before != after || roles[0] != roles[2])
            && (parent.is_none() || peer)
        {
            trace.references.push((before, after));
        }
        let mut follow = [Follow::Stop; 2];
        for (i, delta) in self.deltas.iter_mut().enumerate() {
            if !active[i] {
                continue;
            }
            let j = i + 1;
            if let (Some(old), Some(new)) = (rows[0], rows[j]) {
                delta.role_changes += usize::from((old.group, old.peer) != (new.group, new.peer));
            }
            if targets[0] == targets[j] {
                continue;
            }
            let provider = rows[0].is_some_and(|e| e.peer) || rows[j].is_some_and(|e| e.peer);
            delta.peer_rebindings += usize::from(provider);
            if let (Some(before), Some(after)) = (keys[0], keys[j]) {
                let same_release = pin::package_key(before) == pin::package_key(after);
                delta.version_changes += usize::from(!provider && !same_release);
                // A switch between two existing subtrees does not rewrite all
                // their internal edges. Follow replacements, and retain only
                // the peer trail of a redirected importer in a shared context.
                let replaced = self.sources[0].doc["snapshots"].get(after).is_none()
                    || self.sources[j].doc["snapshots"].get(before).is_none();
                let contextual = matches!(trace.site, Site::Importer(_)) && same_release;
                if (replaced || contextual) && self.seen[i].insert((before, after)) {
                    follow[i] = if replaced {
                        Follow::Replacement
                    } else {
                        Follow::PeerContext
                    };
                }
            }
        }
        let first = trace.decisions.len();
        if (1..=2).any(|i| roles[0].is_some() && roles[i].is_some() && roles[0] != roles[i]) {
            let mut field = path.clone();
            field.push("role".into());
            let (kind, reason) = if roles[0] == roles[2] {
                (
                    DecisionKind::Restored,
                    "Recovered the dependency's baseline role.",
                )
            } else if matches!(site, Site::Importer(_)) {
                (
                    DecisionKind::Required,
                    "The final workspace declares this dependency in a different group.",
                )
            } else {
                (
                    DecisionKind::Unresolved,
                    "The recorded dependency group or peer role changed.",
                )
            };
            trace
                .decisions
                .push(ConvergeDecision::new(field, roles, kind, reason));
        }
        match site {
            Site::Importer(id) => {
                if let Some(rule) =
                    self.evidence
                        .importer(id, name, &path, rows, &mut trace.decisions)
                {
                    trace.cause = rule;
                }
                // An in-range update can adopt a stricter peer requirement,
                // even through a different instance of the same forwarder.
                if let Some(root) = keys[2]
                    && (targets[0] != targets[2]
                        || rows[0].and_then(|r| r.specifier) != rows[2].and_then(|r| r.specifier))
                    && let Some(witness) =
                        self.evidence
                            .required_providers(id, root, &trace.cause, &mut self.selected)
                {
                    trace.witness = Some((true, 2, witness));
                }
            }
            Site::Snapshot(key) if targets[0] != targets[1] || targets[0] != targets[2] => {
                let supplier = if let Site::Importer(id) = trace.site
                    && peer
                    && !shadowed(self.sources[2].doc, steps, parent, name)
                {
                    self.evidence.supplying_root(id, name, rows)
                } else {
                    None
                };
                let mut decision = self.evidence.snapshot(key, path, rows, supplier.is_some());
                if !peer && let Some(rule) = self.evidence.override_change(key, name, rows) {
                    decision.kind = DecisionKind::Required;
                    decision.reason = format!(
                        "The override {} excludes the baseline target.",
                        super::shown(&rule[1])
                    );
                    trace.cause = rule;
                }
                trace.decisions.push(decision);
                if let Some(supplier) = supplier
                    && !trace
                        .decisions
                        .iter()
                        .any(|d| d.path.last().is_some_and(|p| p == "specifier"))
                {
                    trace.cause = supplier;
                    let mut cursor = parent;
                    while let Some(index) = cursor {
                        let step = &steps[index];
                        let decision = &mut trace.decisions[step.decision];
                        if decision.kind == DecisionKind::Unresolved
                            && decision
                                .baseline
                                .as_deref()
                                .zip(decision.converged.as_deref())
                                .is_some_and(|(old, new)| {
                                    pin::package_key(old) == pin::package_key(new)
                                })
                        {
                            decision.kind = DecisionKind::Required;
                            decision.reason =
                                "This instance carries the selected provider to its peer consumer."
                                    .into();
                        }
                        cursor = step.parent;
                    }
                }
            }
            _ => {}
        }
        if let Some(index) = parent {
            for decision in &mut trace.decisions[first..] {
                decision.parent_decision = Some(steps[index].decision);
            }
        }
        if let Some(rule) = self.evidence.patch_rule(keys) {
            trace.cause = rule;
            let decision = trace.decisions.last_mut().expect("changed artifact");
            decision.kind = DecisionKind::Required;
            decision.reason = "The final patch selection excludes the baseline artifact.".into();
        }
        if trace.witness.is_none() || peer && !trace.witness.as_ref().unwrap().0 {
            let side = if targets[2] != targets[0] && targets[2].is_some() {
                2
            } else if targets[1].is_some() {
                1
            } else {
                0
            };
            let mut witness = vec![targets[side].expect("changed edge").to_owned()];
            let mut cursor = parent;
            while let Some(i) = cursor {
                let step = &steps[i];
                witness.push(step.keys[side].expect("owner of this edge").into());
                cursor = step.parent;
            }
            witness.reverse();
            trace.witness = Some((peer, side, witness));
        }
        if follow != [Follow::Stop; 2] {
            steps.push(Step {
                keys,
                parent,
                decision: trace.decisions.len() - 1,
                follow,
            });
        }
    }
}

fn shadowed(doc: &Value, steps: &[Step<'_>], parent: Option<usize>, name: &str) -> bool {
    let mut ancestor = parent.and_then(|i| steps[i].parent);
    while let Some(i) = ancestor {
        if let Some(key) = steps[i].keys[2]
            && graph::dependency(&doc["snapshots"][key], name).is_some()
        {
            return true;
        }
        ancestor = steps[i].parent;
    }
    false
}
