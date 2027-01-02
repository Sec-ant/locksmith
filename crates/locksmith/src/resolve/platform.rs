//! Compare Node engine and platform requirements across locked subtrees.
mod install_groups;
mod native_group;
pub(super) use install_groups::{InstallGroups, paired_engine_covers};
pub(crate) use native_group::{preserves_node_support, supplied_peer_change};
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::{
    Value,
    model::{graph, pin, schema},
};

const FIELDS: [&str; 3] = ["os", "cpu", "libc"];

#[derive(Default)]
struct Requirements<'a> {
    platforms: [Vec<&'a Value>; 3],
    node: HashSet<&'a str>,
}

impl Requirements<'_> {
    fn is_empty(&self) -> bool {
        self.platforms.iter().all(Vec::is_empty) && self.node.is_empty()
    }
}

/// Final workspace manifests and the Node ranges inherited by their projects.
pub(crate) struct WorkspaceProjects<'a> {
    manifests: HashMap<&'a str, &'a Value>,
    node_ranges: HashMap<&'a str, &'a str>,
}

impl<'a> WorkspaceProjects<'a> {
    pub(crate) fn new(members: impl Iterator<Item = (&'a str, &'a Value)> + Clone) -> Self {
        let root = members
            .clone()
            .find(|(id, _)| *id == ".")
            .and_then(|(_, manifest)| manifest["engines"]["node"].as_str());
        Self {
            manifests: members.clone().collect(),
            node_ranges: members
                .filter_map(|(id, manifest)| {
                    let range = match manifest["engines"].get("node") {
                        Some(own) => own.as_str(),
                        None => root,
                    }?;
                    Some((id, range))
                })
                .collect(),
        }
    }

    pub(crate) fn manifest(&self, id: &str) -> Option<&'a Value> {
        self.manifests.get(id).copied()
    }

    pub(crate) fn admits(
        &self,
        ownership: &mut graph::SourceOwnership<'_>,
        parent: &str,
        requirements: &HashSet<&str>,
    ) -> bool {
        self.admits_with_groups(ownership, parent, requirements, None)
    }

    pub(super) fn admits_with_groups(
        &self,
        ownership: &mut graph::SourceOwnership<'_>,
        parent: &str,
        requirements: &HashSet<&str>,
        groups: Option<&mut InstallGroups<'_, '_>>,
    ) -> bool {
        if self.node_ranges.is_empty() && groups.is_none() {
            return false;
        }
        let mut found = false;
        let mut compatible = true;
        ownership.visit(&BTreeSet::from([parent]), |_, id| {
            found = true;
            compatible = compatible
                && self.node_ranges.get(id).is_some_and(|range| {
                    requirements
                        .iter()
                        .all(|wanted| node_range_covers(wanted, range))
                });
        });
        found
            && (compatible
                || groups.is_some_and(|groups| groups.admits(self, parent, requirements)))
    }
}

/// A release reached through an optional dependency elsewhere in the lock can
/// be unusable on some platforms. Reusing it on a new path must preserve the
/// platforms admitted by that path, including its required descendants.
pub(super) fn accepts(from: (&Value, &str), to: (&Value, &str)) -> bool {
    accepts_with(from, to, |_| false)
}

pub(crate) fn accepts_with(
    from: (&Value, &str),
    to: (&Value, &str),
    owners_admit: impl FnOnce(&HashSet<&str>) -> bool,
) -> bool {
    let wanted = restrictions(to);
    if wanted.is_empty() {
        return true;
    }
    compare(&restrictions(from), &wanted, owners_admit)
}

/// Platform and engine declarations on a required subtree stay fixed while
/// selecting ordinary edges from the same two immutable documents.
pub(super) struct PlatformChecks<'a> {
    documents: [&'a Value; 2],
    roots: [HashMap<String, Requirements<'a>>; 2],
}

impl<'a> PlatformChecks<'a> {
    pub(super) fn new(documents: [&'a Value; 2]) -> Self {
        Self {
            documents,
            roots: Default::default(),
        }
    }

    fn include(&mut self, side: usize, key: &str) {
        if !self.roots[side].contains_key(key) {
            self.roots[side].insert(key.into(), restrictions((self.documents[side], key)));
        }
    }

    pub(super) fn accepts_with(
        &mut self,
        (from, child): (usize, &str),
        (to, replacement): (usize, &str),
        owners_admit: impl FnOnce(&HashSet<&str>) -> bool,
    ) -> bool {
        self.include(to, replacement);
        let wanted = &self.roots[to][replacement];
        if wanted.is_empty() {
            return true;
        }
        self.include(from, child);
        compare(
            &self.roots[from][child],
            &self.roots[to][replacement],
            owners_admit,
        )
    }
}

fn compare(
    previous: &Requirements<'_>,
    wanted: &Requirements<'_>,
    owners_admit: impl FnOnce(&HashSet<&str>) -> bool,
) -> bool {
    if !previous
        .platforms
        .iter()
        .zip(&wanted.platforms)
        .all(|(old, new)| {
            new.iter()
                .all(|rule| old.iter().any(|prior| covers(rule, prior)))
        })
    {
        return false;
    }
    let needed = wanted
        .node
        .iter()
        .copied()
        .filter(|range| {
            !previous.node.contains(range)
                && !previous
                    .node
                    .iter()
                    .any(|old| node_range_covers(range, old))
        })
        .collect::<HashSet<_>>();
    needed.is_empty() || owners_admit(&needed)
}

fn restrictions<'a>((doc, key): (&'a Value, &str)) -> Requirements<'a> {
    let mut constraints = Requirements::default();
    let snapshots = graph::section(doc, "snapshots");
    let mut seen = HashSet::new();
    let mut pending = vec![key];
    let mut scratch = String::new();
    while let Some(parent) = pending.pop() {
        if !seen.insert(parent) {
            continue;
        }
        let package = &doc["packages"][pin::package_key(parent)];
        for (field, rules) in FIELDS.iter().zip(&mut constraints.platforms) {
            if let Some(rule) = package.get(*field)
                && !unrestricted(rule)
                && !rules.contains(&rule)
            {
                rules.push(rule);
            }
        }
        if let Some(range) = package["engines"]["node"].as_str().map(str::trim)
            && !matches!(range, "" | "*")
        {
            constraints.node.insert(range);
        }
        for (name, raw) in graph::section(&doc["snapshots"][parent], "dependencies")
            .into_iter()
            .flatten()
        {
            if let Some(reference) = raw.as_str().and_then(pin::SnapshotLocator::from_raw)
                && let Some((key, _)) =
                    schema::resolve_snapshot_record(name, reference, snapshots, &mut scratch)
            {
                pending.push(key.into_str());
            }
        }
    }
    constraints
}

fn unrestricted(rule: &Value) -> bool {
    rule == "any"
        || rule
            .as_array()
            .is_some_and(|items| items.is_empty() || matches!(items.as_slice(), [s] if s == "any"))
}

// Identical rules preserve exclusions as well. For two positive lists, each
// platform admitted by the old rule must also be on the replacement's list.
fn covers(new: &Value, old: &Value) -> bool {
    if new == old {
        return true;
    }
    let values = |rule: &Value| rule.as_str().is_some_and(|s| !s.starts_with('!'));
    let new = new
        .as_array()
        .map_or(std::slice::from_ref(new), Vec::as_slice);
    let old = old
        .as_array()
        .map_or(std::slice::from_ref(old), Vec::as_slice);
    new.iter().all(values) && old.iter().all(|value| values(value) && new.contains(value))
}

// npm and native pnpm differ at prerelease boundaries. Identical alternatives
// (including equal normalized intervals) and a strictly lower numeric
// minimum are portable across both policies.
fn node_range_covers(new: &str, old: &str) -> bool {
    if new == old {
        return true;
    }
    if let Some(version) = crate::model::manifest::parse_npm_version(old)
        && version.pre_release.is_empty()
    {
        return js_semver::Range::parse(new).is_ok_and(|range| range.satisfies(&version))
            && node_semver::Range::parse(new)
                .ok()
                .zip(node_semver::Version::parse(old).ok())
                .is_some_and(|(range, version)| range.satisfies(&version));
    }
    // A stable numeric lower bound and a caret each describe a single
    // interval. Compare the intervals expanded by both parsers: in
    // particular, a caret on major zero can end at the next minor or patch.
    fn interval(
        arm: &str,
    ) -> Option<(node_semver::Version, node_semver::Range, node_semver::Range)> {
        let bound = arm
            .strip_prefix(">=")
            .or_else(|| arm.strip_prefix('^'))?
            .trim();
        if bound.is_empty() || !bound.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let npm = js_semver::Range::parse(arm).ok()?;
        let npm = node_semver::Range::parse(npm.to_string()).ok()?;
        let native = node_semver::Range::parse(arm).ok()?;
        Some((native.min_version()?, npm, native))
    }
    old.split("||").map(str::trim).all(|old| {
        let source = interval(old);
        new.split("||").map(str::trim).any(|new| {
            old == new
                || interval(new).zip(source.as_ref()).is_some_and(
                    |((lo, npm, native), (old_lo, old_npm, old_native))| {
                        (npm == *old_npm && native == *old_native)
                            || (lo < *old_lo
                                && npm.allows_all(old_npm)
                                && native.allows_all(old_native))
                    },
                )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::node_range_covers;

    #[test]
    fn equivalent_numeric_node_floors_cover_the_same_releases() {
        assert!(node_range_covers(
            "^20.19.0 || ^22.13.0 || >=24",
            ">=24.0.0"
        ));
        assert!(node_range_covers(">=24.0.0", ">=24"));
        assert!(!node_range_covers("^24", ">=24.0.0"));
        assert!(!node_range_covers(">=24.0.1", ">=24"));
    }

    #[test]
    fn stable_caret_engine_alternatives_are_covered_in_both_range_grammars() {
        let broad = "^18.0.0 || ^20.0.0 || >=22.0.0";
        let narrow = "^20.19.0 || >=22.12.0";
        assert!(node_range_covers(broad, narrow));
        assert!(!node_range_covers(narrow, broad));
        assert!(node_range_covers("^0.2.0", "^0.2.3"));
        assert!(!node_range_covers("^0.2.0", "^0.3.0"));
        assert!(!node_range_covers("^0.0.1", "^0.0.2"));
        assert!(!node_range_covers("^20.0.0", "^20.0.0-beta.1"));
        assert!(!node_range_covers("^20.0.0", "^20.19.0 || 21.0.0"));
    }
}
