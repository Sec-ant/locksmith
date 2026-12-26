//! Bounded join of witnessed alternatives. A partial search never elects a
//! winner: that would make the result depend on which peers were tried first.

use super::{ConvergeStrategy, Root, Selection, evidence::Variant};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

const MAX_ATTEMPTS: usize = 4096;
const BUDGET: &str = "The assignment search reached its budget. Kept the checked graph.";
const MISSING: &str = "The locked records do not establish another complete assignment for this provider and its consumers.";
const INSTALLED: &str = "Followed the installed choice among witnessed assignments.";

pub(super) type Domains<'a> = BTreeMap<usize, Option<Vec<Variant<'a>>>>;

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Cost<'a> {
    new_issues: usize,
    unedited_projects: usize,
    changed_edges: usize,
    new_instances: usize,
    versions: Vec<(bool, Reverse<&'a node_semver::Version>)>,
    keys: Vec<&'a str>,
}

impl<'a> Cost<'a> {
    fn new(assignment: &BTreeMap<usize, &'a Variant<'a>>, roots: &[Root<'_>]) -> Self {
        let mut unedited = BTreeSet::new();
        let mut changed_edges = 0;
        let mut added = BTreeSet::new();
        let mut versions = Vec::new();
        let mut keys = Vec::new();
        for (&i, &choice) in assignment {
            if roots[i].protect_project && choice.changes > 0 {
                unedited.insert(roots[i].importer);
            }
            changed_edges += choice.changes;
            added.extend(choice.added.iter().copied());
            versions.push((choice.version.is_prerelease(), Reverse(&choice.version)));
            keys.push(choice.key);
        }
        Self {
            new_issues: assignment.values().map(|v| v.new_issues).sum(),
            unedited_projects: unedited.len(),
            changed_edges,
            new_instances: added.len(),
            versions,
            keys,
        }
    }

    fn reason(&self, other: &Self) -> &'static str {
        if self.new_issues != other.new_issues {
            "Introduced fewer unmet peer requirements on the affected dependency paths."
        } else if self.unedited_projects != other.unedited_projects {
            "Preserved more unedited workspaces and their dependency bindings."
        } else if self.changed_edges != other.changed_edges {
            "Retained more baseline dependency targets and concrete peer bindings."
        } else if self.new_instances != other.new_instances {
            "Introduced fewer reachable snapshots relative to the baseline."
        } else if self.versions != other.versions {
            "The graph costs tied. Preferred stable releases, then higher compatible versions."
        } else {
            "The graph costs and versions tied. Selected the first canonical instance identifiers."
        }
    }
}

#[derive(Default)]
pub(super) struct Outcome<'a> {
    pub selected: BTreeMap<usize, &'a str>,
    feasible: BTreeMap<usize, BTreeMap<&'a str, Rc<Cost<'a>>>>,
    stopped: Option<&'static str>,
}

impl<'a> Outcome<'a> {
    fn stop(reason: &'static str) -> Self {
        Self {
            stopped: Some(reason),
            ..Self::default()
        }
    }

    pub(super) fn report(
        &self,
        id: usize,
        roots: &[Root<'_>],
        strategy: ConvergeStrategy,
    ) -> Selection {
        let root = roots[id];
        let Some(feasible) = self.feasible.get(&id) else {
            return root.selection(
                vec![root.key.to_owned()],
                self.stopped.unwrap_or(MISSING),
                true,
            );
        };
        let winner = self.selected[&id];
        let next = feasible
            .iter()
            .filter(|(key, _)| **key != winner)
            .map(|(_, rank)| rank)
            .min();
        let reason = match next {
            None => MISSING,
            Some(_)
                if strategy == ConvergeStrategy::Installed
                    && feasible.get(root.key).is_some_and(|current| {
                        current.new_issues > feasible[winner].new_issues
                    }) =>
            {
                "Followed the installed choice. Another witnessed assignment avoids new peer issues."
            }
            Some(_) if strategy == ConvergeStrategy::Installed => INSTALLED,
            Some(second) => feasible[winner].reason(second),
        };
        root.selection(
            feasible.keys().map(|&s| s.to_owned()).collect(),
            reason,
            next.is_none(),
        )
    }
}

/// Verify both directions of an equality when adding a slot to a partial
/// assignment. A provider outside this group stays at its checked target.
fn fits(index: usize, choice: &Variant<'_>, selected: &BTreeMap<usize, &Variant<'_>>) -> bool {
    choice.demands.iter().all(|(&provider, &expected)| {
        selected
            .get(&provider)
            .is_none_or(|assigned| assigned.key == expected)
    }) && selected
        .values()
        .all(|v| v.demands.get(&index).is_none_or(|&key| key == choice.key))
}

pub(super) fn solve<'a>(
    group: &[usize],
    roots: &[Root<'a>],
    domains: &'a Domains<'a>,
    forwarded: &[(Option<&str>, &str)],
) -> Outcome<'a> {
    let mut order = group.to_vec();
    for &id in group {
        if domains[&id].as_ref().is_none_or(|options| {
            !options.iter().any(|v| {
                v.key == roots[id].key && v.demands.iter().all(|(&i, &key)| roots[i].key == key)
            })
        }) {
            return Outcome::stop(MISSING);
        }
    }
    // Select the requested providers before their consumers. Each consumer
    // can then reject incompatible contexts without multiplying the domains.
    order.sort_by_key(|&i| !roots[i].edited_range);
    let mut indexes = vec![0; order.len()];
    let mut assignment = BTreeMap::new();
    let mut outcome = Outcome::default();
    let mut attempts = 0;
    let mut depth = 0;
    let mut best = None;
    loop {
        let i = order[depth];
        let options = domains[&i].as_ref().expect("checked domain");
        let Some(choice) = options.get(indexes[depth]) else {
            indexes[depth] = 0;
            if depth == 0 {
                return outcome;
            }
            depth -= 1;
            assignment.remove(&order[depth]);
            continue;
        };
        indexes[depth] += 1;
        attempts += 1;
        if attempts > MAX_ATTEMPTS {
            return Outcome::stop(BUDGET);
        }
        assignment.insert(i, choice);
        if !fits(i, choice, &assignment) {
            assignment.remove(&i);
            continue;
        }
        if depth + 1 < order.len() {
            depth += 1;
            continue;
        }
        let live = |target: &str| assignment.values().any(|v| v.forwarded.contains(target));
        if forwarded
            .iter()
            .any(|&(source, target)| source.is_none_or(live) && !live(target))
        {
            assignment.remove(&i);
            continue;
        }
        let cost = Rc::new(Cost::new(&assignment, roots));
        if best.as_ref().is_none_or(|prior| cost < *prior) {
            best = Some(Rc::clone(&cost));
            outcome.selected = assignment
                .iter()
                .map(|(&index, v)| (index, v.key))
                .collect();
        }
        for (&index, v) in &assignment {
            let rank = outcome
                .feasible
                .entry(index)
                .or_default()
                .entry(v.key)
                .or_insert_with(|| Rc::clone(&cost));
            if cost < *rank {
                *rank = Rc::clone(&cost);
            }
        }
        assignment.remove(&i);
    }
}
