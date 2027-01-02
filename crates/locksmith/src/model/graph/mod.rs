//! Validate and traverse the package graph of a pnpm lockfile.
mod condensed;
pub(crate) use condensed::CondensedReachability;
pub(crate) mod impact;
mod ownership;
mod peer_cycles;
pub(crate) use peer_cycles::{
    InstancePeers, PeerBinding, PeerCycles, PeerSelections, declares_peer, direct_peer_names,
    peer_names,
};
mod phases;
pub(crate) use ownership::{ReverseOwners, SourceOwnership, for_each_snapshot_owner};
mod pruning;
pub(crate) use phases::{CheckedGraph, RawGraph, RepairableGraph, ScopedGraph};
pub(crate) use pruning::{
    complete, optional_flags_match, prune, prune_orphans, prune_scoped, refresh_merged_optional,
    refresh_optional, refresh_optional_in, restore_baseline_orphans,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde_json::Map;

use crate::{
    DocumentKind, LockfileError, ValidationIssue, Value, model::catalog, model::error::issue,
    model::patch, model::pin, model::schema, model::schema::check_package_peers,
};

/// A standalone lock can select patch rules from its bootstrap pin without
/// implying any workspace catalog or manifest settings.
#[derive(Clone, Copy)]
pub(crate) struct Policy<'cfg> {
    pub(crate) workspace: Option<&'cfg crate::WorkspaceConfig>,
    pub(crate) patches: patch::RangePolicy,
}

impl<'cfg> From<Option<&'cfg crate::WorkspaceConfig>> for Policy<'cfg> {
    fn from(workspace: Option<&'cfg crate::WorkspaceConfig>) -> Self {
        Self {
            workspace,
            patches: patch::RangePolicy::Unspecified.with_config(workspace),
        }
    }
}

/// A compact pin can still have a target after a variant is lost. Keep the
/// original request when the reader had to fall back to a different binding.
#[derive(Debug)]
pub(crate) struct CompactReference {
    pub(crate) section: &'static str,
    pub(crate) id: String,
    pub(crate) group: &'static str,
    pub(crate) name: String,
    pub(crate) selector: Option<Value>,
    pub(crate) sole_variant: bool,
    pub(crate) inherited_from: Option<(&'static str, String)>,
    pub(crate) rank: Option<(std::cmp::Reverse<usize>, usize)>,
}

// A v13 declaration can coexist with an ordinary fallback of the same name.
// The role belongs to the selected instance, even when it has no bindings.
#[derive(Clone, Copy)]
pub(crate) struct SelectedPeers<'a> {
    pub(crate) snapshot: &'a Value,
    pub(crate) bindings: Option<&'a InstancePeers>,
}

impl SelectedPeers<'_> {
    pub(crate) fn direct(self, name: &str) -> Option<bool> {
        if let Some(peers) = self.bindings
            && let Some(binding) = peers.get(name)
        {
            return Some(matches!(binding, PeerBinding::Direct));
        }
        dependency(self.snapshot, name).map(|_| false)
    }
}

pub(crate) const DEPENDENCIES: [&str; 5] = [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "configDependencies",
    "packageManagerDependencies",
];

/// Records reachable from one or more importers. Snapshot identities retain
/// complete peer and patch suffixes; linked workspace projects are included.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DependencyClosure {
    /// Reachable workspace project paths, including the starting importers.
    pub importers: BTreeSet<String>,
    /// Reachable installed instance IDs, including peer and patch suffixes.
    pub snapshots: BTreeSet<String>,
    /// Package metadata keys used by the reachable snapshots.
    pub packages: BTreeSet<String>,
}

impl DependencyClosure {
    /// Packages installed as multiple distinct peer/patch instances in this
    /// closure. Multiple instances can be legitimate; this is inspection data,
    /// not an automatic error or permission to collapse them.
    #[must_use]
    pub fn variants(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut variants: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for snapshot in &self.snapshots {
            variants
                .entry(pin::SnapshotKey::from_record(snapshot).package().into_str())
                .or_default()
                .push(snapshot);
        }
        variants.retain(|_, entries| entries.len() > 1);
        variants
    }
}

pub(crate) use schema::{linked_importer, section, snapshot_key};

/// A surviving package record can attest a full alias even when the
/// snapshot is missing. Existing snapshot spellings always take precedence.
pub(crate) fn repair_snapshot_key(
    name: &str,
    reference: pin::SnapshotLocator<'_>,
    doc: &Value,
) -> pin::SnapshotKey<String> {
    let snapshots = section(doc, "snapshots");
    let key = schema::typed_snapshot_key(name, reference, snapshots);
    if snapshots.is_some_and(|m| m.contains_key(key.as_str())) {
        return key;
    }
    let full = pin::SnapshotKey::from_record(reference.as_str());
    if crate::RegistryRequest::manifest(reference.as_str()).is_some()
        || (doc["packages"].get(full.package().as_str()).is_some()
            && doc["packages"].get(key.package().as_str()).is_none())
    {
        full.to_owned()
    } else {
        key
    }
}

/// Resolve both forms of an edge in their own snapshots and compare the package and patch.
pub(crate) fn matching_child_instances(
    [doc, other]: [&Value; 2],
    name: &str,
    left: &str,
    right: &str,
) -> Option<(String, String)> {
    let (Some(left_locator), Some(right_locator)) = (
        pin::SnapshotLocator::from_raw(left),
        pin::SnapshotLocator::from_raw(right),
    ) else {
        return (left == right).then(|| (left.into(), right.into()));
    };
    let a = schema::typed_snapshot_key(name, left_locator, section(doc, "snapshots"));
    let b = schema::typed_snapshot_key(name, right_locator, section(other, "snapshots"));
    (a.package() == b.package() && patch::hash_in_key(a.as_str()) == patch::hash_in_key(b.as_str()))
        .then(|| (a.into_string(), b.into_string()))
}

// A registry can update its deprecation notice after publishing the immutable artifact.
pub(crate) fn same_package(a: &Value, b: &Value) -> bool {
    a == b || a["resolution"]["integrity"].is_string() && differs_only_in(a, b, "deprecated")
}

/// A peer can get its version from a manifest or a registry release key.
/// Some pnpm versions compare a local tarball by its locator.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) struct PeerProvider<'a> {
    pub(crate) name: &'a str,
    pub(crate) raw_version: Option<&'a str>,
    pub(crate) local_tarball: Option<&'a str>,
    from_key: bool,
}

impl<'a> PeerProvider<'a> {
    pub(crate) fn from_manifest(name: &'a str, manifest: Option<&'a Value>) -> Self {
        Self {
            name: manifest.and_then(|m| m["name"].as_str()).unwrap_or(name),
            raw_version: manifest.and_then(|m| m["version"].as_str()),
            local_tarball: None,
            from_key: false,
        }
    }

    pub(crate) fn from_snapshot(
        name: &'a str,
        release: &'a str,
        package: &'a Value,
        manifest: impl FnOnce(&str) -> Option<&'a Value>,
    ) -> Self {
        if let Some(dir) = unversioned_directory(package) {
            return Self::from_manifest(name, manifest(&linked_importer(".", dir)));
        }
        let (name, raw_version) = pin::package_identity(release, package);
        let local_tarball = pin::package_parts(release)
            .map(|(_, locator)| locator)
            .filter(|locator| {
                locator.starts_with("file:") && package["resolution"]["tarball"].is_string()
            });
        Self {
            name,
            raw_version,
            local_tarball,
            from_key: !package["version"].is_string(),
        }
    }

    pub(crate) fn parsed(&self) -> Option<node_semver::Version> {
        self.raw_version.and_then(|v| v.parse().ok())
    }

    /// A non-semver manifest value is evidence. An opaque lockfile key alone
    /// does not establish which version the package actually supplied.
    pub(crate) fn version(&self, parsed: Option<&node_semver::Version>) -> Option<&'a str> {
        self.raw_version
            .filter(|_| !self.from_key || parsed.is_some())
    }
}

/// pnpm may record a local directory without its manifest version.
pub(crate) fn unversioned_directory(package: &Value) -> Option<&str> {
    if package["resolution"]["type"] == "directory" && !package["version"].is_string() {
        return package["resolution"]["directory"].as_str();
    }
    None
}

/// Compare snapshot records, ignoring optionality derived from the paths that reach them.
pub fn same_snapshot(a: &Value, b: &Value) -> bool {
    a == b
        || (a.get("optional").is_none_or(Value::is_boolean)
            && b.get("optional").is_none_or(Value::is_boolean)
            && differs_only_in(a, b, "optional"))
}

/// Compare snapshot metadata and dependency groups using each caller's
/// source-local edge resolution. Reachability determines optionality.
pub(crate) fn matching_snapshot_edges<'a>(
    left: &'a Value,
    right: &Value,
    mut edge_matches: impl FnMut(&'a str, &'a str, &'a str, &str) -> bool,
) -> bool {
    let mut same_group = |field: &'a str, value: &'a Value, other: &Value| {
        value
            .as_object()
            .zip(other.as_object())
            .is_some_and(|(a, b)| {
                a.len() == b.len()
                    && a.iter().all(|(name, reference)| {
                        reference
                            .as_str()
                            .zip(b.get(name).and_then(Value::as_str))
                            .is_some_and(|(a, b)| edge_matches(field, name, a, b))
                    })
            })
    };
    left.as_object()
        .zip(right.as_object())
        .is_some_and(|(a, b)| {
            a.len() - usize::from(a.contains_key("optional"))
                == b.len() - usize::from(b.contains_key("optional"))
                && a.iter()
                    .filter(|(key, _)| *key != "optional")
                    .all(|(field, value)| {
                        b.get(field).is_some_and(|other| match field.as_str() {
                            "dependencies" | "optionalDependencies" => {
                                same_group(field, value, other)
                            }
                            _ => value == other,
                        })
                    })
        })
}

fn differs_only_in(a: &Value, b: &Value, field: &str) -> bool {
    a.get(field) != b.get(field)
        && [a, b].into_iter().all(|doc| {
            doc.as_object()
                .is_some_and(|m| m.keys().all(|k| k == field || a.get(k) == b.get(k)))
        })
}

pub(crate) const SNAPSHOT_GROUPS: [&str; 2] = ["dependencies", "optionalDependencies"];

/// Repair can reuse an importer pin after a dependency moves between groups.
pub(crate) fn prior_importer_pin<'a>(
    importer: &'a Value,
    group: &str,
    name: &str,
) -> Option<&'a Value> {
    importer[group].get(name).or_else(|| {
        schema::DEPENDENCY_GROUPS
            .into_iter()
            .find_map(|g| importer[g].get(name))
    })
}

pub(crate) fn dependency<'a>(body: &'a Value, name: &str) -> Option<(&'static str, &'a str)> {
    SNAPSHOT_GROUPS
        .into_iter()
        .find_map(|group| Some((group, body[group].get(name)?.as_str()?)))
}

pub(crate) fn dep_edges(body: &Value) -> impl Iterator<Item = (&'static str, &String, &Value)> {
    SNAPSHOT_GROUPS.into_iter().flat_map(move |group| {
        section(body, group)
            .into_iter()
            .flatten()
            .map(move |(name, value)| (group, name, value))
    })
}

/// Remove `key` from `record[section]`, removing `section` itself if it becomes empty.
pub(crate) fn remove_from_section(record: &mut Value, section: &str, key: &str) -> bool {
    let Some(map) = record.get_mut(section).and_then(Value::as_object_mut) else {
        return false;
    };
    let removed = map.remove(key).is_some();
    if map.is_empty()
        && let Some(obj) = record.as_object_mut()
    {
        obj.remove(section);
    }
    removed
}

pub(crate) fn transitive(body: &Value) -> impl Iterator<Item = &str> {
    body["transitivePeerDependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) fn keys(document: &Value, key: &str) -> BTreeSet<String> {
    section(document, key)
        .into_iter()
        .flatten()
        .map(|(key, _)| key.clone())
        .collect()
}

fn reference_groups(source: &str, include_dev: bool) -> &'static [&'static str] {
    if source == "snapshots" {
        &SNAPSHOT_GROUPS
    } else if include_dev {
        &DEPENDENCIES
    } else {
        &[
            "dependencies",
            "optionalDependencies",
            "configDependencies",
            "packageManagerDependencies",
        ]
    }
}

pub(crate) fn for_each_checked_reference<'a>(
    value: &'a Value,
    source: &str,
    include_dev: bool,
    mut visit: impl FnMut(&'static str, &'a str, &'a str),
) {
    for &group in reference_groups(source, include_dev) {
        let Some(dependencies) = value.get(group) else {
            continue;
        };
        for (name, dependency) in dependencies
            .as_object()
            .expect("checked dependency mapping")
        {
            let reference = if source == "importers" {
                pin::ImporterReference::from_record(dependency).map(pin::ImporterReference::as_str)
            } else {
                pin::SnapshotReference::from_record(dependency).map(pin::SnapshotReference::as_str)
            }
            .expect("checked dependency reference");
            visit(group, name, reference);
        }
    }
}

pub(crate) fn for_each_reference<'a>(
    value: &'a Value,
    kind: DocumentKind,
    section: &str,
    key: &str,
    include_dev: bool,
    issues: &mut Vec<ValidationIssue>,
    mut visit: impl FnMut(&'static str, &'a str, &'a str, &mut Vec<ValidationIssue>),
) {
    if !value.is_object() {
        issues.push(issue(kind, &[section, key], "expected a mapping"));
        return;
    }
    let groups = reference_groups(section, include_dev);
    let is_importer = section == "importers";
    for &group in groups {
        let Some(dependencies) = value.get(group) else {
            continue;
        };
        let Some(dependencies) = dependencies.as_object() else {
            issues.push(issue(
                kind,
                &[section, key, group],
                "expected a dependency mapping",
            ));
            continue;
        };
        for (name, dependency) in dependencies {
            let reference = if is_importer {
                if dependency
                    .get("specifier")
                    .and_then(Value::as_str)
                    .is_none()
                {
                    issues.push(issue(
                        kind,
                        &[section, key, group, name, "specifier"],
                        "expected a string",
                    ));
                }
                pin::ImporterReference::from_record(dependency).map(pin::ImporterReference::as_str)
            } else {
                pin::SnapshotReference::from_record(dependency).map(pin::SnapshotReference::as_str)
            };
            match reference {
                Some(reference) if !reference.is_empty() => {
                    visit(group, name.as_str(), reference, issues)
                }
                _ => issues.push(issue(
                    kind,
                    &[section, key, group, name],
                    "expected a nonempty resolved version",
                )),
            }
        }
    }
}

pub(crate) fn references<'a>(
    value: &'a Value,
    kind: DocumentKind,
    section: &str,
    key: &str,
    include_dev: bool,
    issues: &mut Vec<ValidationIssue>,
) -> Vec<(&'static str, &'a str, &'a str)> {
    let mut result = Vec::new();
    for_each_reference(
        value,
        kind,
        section,
        key,
        include_dev,
        issues,
        |group, name, reference, _| result.push((group, name, reference)),
    );
    result
}

/// Resolve importer IDs and publish directories against one fixed workspace graph.
pub(crate) struct LinkedProjects<'a> {
    importers: Option<&'a Map<String, Value>>,
    owners: std::cell::OnceCell<std::collections::HashMap<String, Option<&'a str>>>,
}

pub(crate) fn importer_publish_directory(id: &str, record: &Value) -> Option<String> {
    record["publishDirectory"]
        .as_str()
        .filter(|_| record["linkDirectory"] != false)
        .map(|directory| linked_importer(id, directory))
}

impl<'a> LinkedProjects<'a> {
    pub(crate) fn new(importers: Option<&'a Value>) -> Self {
        Self {
            importers: importers.and_then(Value::as_object),
            owners: Default::default(),
        }
    }

    pub(crate) fn contains_target(&self, from: &str, path: &str) -> bool {
        self.importers
            .is_some_and(|members| members.contains_key(&self.resolve(from, path)))
    }

    pub(crate) fn resolve(&self, from: &str, path: &str) -> String {
        let target = linked_importer(from, path);
        let Some(importers) = self.importers else {
            return target;
        };
        if importers.contains_key(&target) {
            return target;
        }
        let owners = self.owners.get_or_init(|| {
            let mut owners = std::collections::HashMap::new();
            for (id, record) in importers {
                if let Some(directory) = importer_publish_directory(id, record) {
                    owners
                        .entry(directory)
                        .and_modify(|owner| *owner = None)
                        .or_insert(Some(id.as_str()));
                }
            }
            owners
        });
        if owners.is_empty() {
            return target;
        }
        // An enclosing project owns its publish directory even when another
        // project publishes to the same path from elsewhere.
        let mut ancestor = target.as_str();
        while ancestor != "." {
            ancestor = ancestor.rsplit_once('/').map_or(".", |(parent, _)| parent);
            if importers
                .get(ancestor)
                .and_then(|record| importer_publish_directory(ancestor, record))
                .as_deref()
                == Some(&target)
            {
                return ancestor.to_owned();
            }
        }
        owners
            .get(&target)
            .copied()
            .flatten()
            .map_or(target, str::to_owned)
    }
}

fn closure(
    document: &Value,
    kind: DocumentKind,
    roots: &BTreeSet<String>,
    policy: patch::RangePolicy,
) -> Result<DependencyClosure, LockfileError> {
    closure_with_snapshots(
        document,
        document.get("importers"),
        kind,
        roots,
        &BTreeSet::new(),
        policy,
    )
}

type SnapshotSet<'a> = HashSet<pin::SnapshotKey<&'a str>>;
type PackageSet<'a> = HashSet<pin::PackageKey<&'a str>>;

/// Zero-allocation traversal from caller-selected importer edges, returning
/// borrowed `(snapshots, packages)` keys from `document`.
pub(crate) fn closure_refs_from_edges<'a, 'cfg>(
    document: &'a Value,
    importers: &Value,
    inherited: Option<(&'a Map<String, Value>, &HashSet<String>)>,
    snapshots: &BTreeSet<String>,
    policy: impl Into<Policy<'cfg>>,
) -> Result<(SnapshotSet<'a>, PackageSet<'a>), LockfileError> {
    let mut issues = Vec::new();
    let patches = patch::index_with_policy(document, policy.into().patches);
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Traversal::default()
    };
    for key in snapshots {
        traversal.push_key(
            pin::SnapshotKey::from_record(key),
            DocumentKind::Project,
            &mut issues,
        );
    }
    let map = importers.as_object().expect("importer mapping");
    let mut visit_importer = |id: &str, record: &Value| {
        for_each_reference(
            record,
            DocumentKind::Project,
            "importers",
            id,
            true,
            &mut issues,
            |_, name, reference, issues| {
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.push(
                        name,
                        locator,
                        DocumentKind::Project,
                        "importers",
                        id,
                        issues,
                    );
                }
            },
        );
    };
    for (id, record) in map {
        visit_importer(id, record);
    }
    if let Some((base_importers, keep)) = inherited {
        for id in keep {
            let record = base_importers.get(id).expect("retained importer exists");
            visit_importer(id, record);
        }
    }
    let mut packages = HashSet::with_capacity(traversal.visited.len());
    traversal.drain_snapshots(
        document,
        DocumentKind::Project,
        &patches,
        &mut packages,
        &mut issues,
    );
    if issues.is_empty() {
        Ok((traversal.visited, packages))
    } else {
        Err(LockfileError::InvalidGraph(issues))
    }
}

/// Traverse references from a caller-selected set of importer edges while
/// borrowing the package graph. Used to combine baseline and candidate edges.
pub(crate) fn closure_from_edges<'cfg>(
    document: &Value,
    importers: &Value,
    inherited: Option<(&Map<String, Value>, &HashSet<String>)>,
    snapshots: &BTreeSet<String>,
    policy: impl Into<Policy<'cfg>>,
) -> Result<DependencyClosure, LockfileError> {
    let (snaps, pkgs) = closure_refs_from_edges(document, importers, inherited, snapshots, policy)?;
    Ok(DependencyClosure {
        importers: BTreeSet::new(),
        snapshots: snaps
            .into_iter()
            .map(|key| key.into_str().to_owned())
            .collect(),
        packages: pkgs
            .into_iter()
            .map(|key| key.into_str().to_owned())
            .collect(),
    })
}

/// Zero-allocation reachability over all importers in `document`, returning
/// borrowed `(reachable_snapshots, reachable_packages, saw_optional_edge)`.
pub(super) fn closure_all_refs<'a>(
    document: &'a Value,
    kind: DocumentKind,
    policy: patch::RangePolicy,
) -> Result<(SnapshotSet<'a>, PackageSet<'a>, bool), LockfileError> {
    let mut issues = Vec::new();
    let patches = patch::index_with_policy(document, policy);
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Traversal::default()
    };
    let mut saw_optional = false;
    for (id, record) in section(document, "importers").into_iter().flatten() {
        for_each_reference(
            record,
            kind,
            "importers",
            id,
            true,
            &mut issues,
            |group, name, reference, issues| {
                if group == "optionalDependencies" {
                    saw_optional = true;
                }
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.push(name, locator, kind, "importers", id, issues);
                }
            },
        );
    }
    let mut packages = HashSet::with_capacity(traversal.visited.len());
    while let Some((key, snapshot)) = traversal.pending.pop() {
        packages.insert(key.package());
        check_snapshot(document, kind, key, &patches, true, &mut issues);
        let key = key.into_str();
        for_each_reference(
            snapshot,
            kind,
            "snapshots",
            key,
            false,
            &mut issues,
            |group, name, reference, issues| {
                if group == "optionalDependencies" {
                    saw_optional = true;
                }
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.push(name, locator, kind, "snapshots", key, issues);
                }
            },
        );
    }
    if issues.is_empty() {
        Ok((traversal.visited, packages, saw_optional))
    } else {
        Err(LockfileError::InvalidGraph(issues))
    }
}

fn closure_with_snapshots(
    document: &Value,
    importer_records: Option<&Value>,
    kind: DocumentKind,
    roots: &BTreeSet<String>,
    snapshot_roots: &BTreeSet<String>,
    policy: patch::RangePolicy,
) -> Result<DependencyClosure, LockfileError> {
    let mut reached = DependencyClosure::default();
    let mut issues = Vec::new();
    let mut importers: VecDeque<_> = roots.iter().cloned().collect();
    let mut queued_importers = roots.clone();
    let links = LinkedProjects::new(importer_records);
    let patches = patch::index_with_policy(document, policy);
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Traversal::default()
    };
    for key in snapshot_roots {
        traversal.push_key(pin::SnapshotKey::from_record(key), kind, &mut issues);
    }
    loop {
        let importer_id = importers.pop_front();
        let (source, key, record, include_dev, link_base) = if let Some(key) = &importer_id {
            reached.importers.insert(key.clone());
            let Some(record) = importer_records.and_then(|map| map.get(key)) else {
                issues.push(issue(kind, &["importers", key], "missing importer"));
                continue;
            };
            (
                "importers",
                key.as_str(),
                record,
                roots.contains(key),
                key.as_str(),
            )
        } else if let Some((key, snapshot)) = traversal.pending.pop() {
            reached.packages.insert(key.package().into_str().to_owned());
            check_snapshot(document, kind, key, &patches, true, &mut issues);
            ("snapshots", key.into_str(), snapshot, false, ".")
        } else {
            break;
        };
        for_each_reference(
            record,
            kind,
            source,
            key,
            include_dev,
            &mut issues,
            |_, name, reference, issues| {
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.push(name, locator, kind, source, key, issues);
                } else if let Some(target) = reference.strip_prefix("link:") {
                    let target = links.resolve(link_base, target);
                    if importer_records.and_then(|map| map.get(&target)).is_some()
                        && queued_importers.insert(target.clone())
                    {
                        importers.push_back(target);
                    }
                }
            },
        );
    }
    reached.snapshots = traversal
        .visited
        .into_iter()
        .map(|key| key.into_str().to_owned())
        .collect();
    if issues.is_empty() {
        Ok(reached)
    } else {
        Err(LockfileError::InvalidGraph(issues))
    }
}

/// Use the lock's existing key index. Only reachable entries need traversal state.
#[derive(Default)]
pub(crate) struct Traversal<'a> {
    snapshots: Option<&'a Map<String, Value>>,
    visited: SnapshotSet<'a>,
    pending: Vec<(pin::SnapshotKey<&'a str>, &'a Value)>,
    named: String,
}

impl<'a> Traversal<'a> {
    fn drain_snapshots(
        &mut self,
        document: &'a Value,
        kind: DocumentKind,
        patches: &patch::PatchIndex<'_>,
        packages: &mut PackageSet<'a>,
        issues: &mut Vec<ValidationIssue>,
    ) {
        while let Some((key, snapshot)) = self.pending.pop() {
            packages.insert(key.package());
            check_snapshot(document, kind, key, patches, true, issues);
            let key = key.into_str();
            for_each_reference(
                snapshot,
                kind,
                "snapshots",
                key,
                false,
                issues,
                |_, name, reference, issues| {
                    if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                        self.push(name, locator, kind, "snapshots", key, issues);
                    }
                },
            );
        }
    }

    fn push(
        &mut self,
        name: &str,
        reference: pin::SnapshotLocator<'_>,
        kind: DocumentKind,
        section: &str,
        from: &str,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if !self.follow(name, reference) {
            issues.push(ValidationIssue::missing_snapshot_reference(
                kind,
                [section, from, name],
                &self.named,
            ));
        }
    }

    /// A direct traversal root is already a record identity, not a dependency
    /// locator. Even opaque keys beginning with link: must remain exact.
    fn push_key(
        &mut self,
        key: pin::SnapshotKey<&str>,
        kind: DocumentKind,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if let Some((record_key, record)) = self
            .snapshots
            .and_then(|entries| entries.get_key_value(key.as_str()))
        {
            self.queue(pin::SnapshotKey::from_record(record_key), record);
        } else {
            issues.push(issue(
                kind,
                &["snapshots", key.as_str(), ""],
                format!("missing snapshot @{}", key.as_str()),
            ));
        }
    }

    fn queue(&mut self, key: pin::SnapshotKey<&'a str>, record: &'a Value) {
        if self.visited.insert(key) {
            self.pending.push((key, record));
        }
    }

    /// Queue an existing snapshot on its first visit, returning false for a missing target.
    fn follow(&mut self, name: &str, reference: pin::SnapshotLocator<'_>) -> bool {
        let Some((key, record)) =
            schema::resolve_snapshot_record(name, reference, self.snapshots, &mut self.named)
        else {
            return false;
        };
        self.queue(key, record);
        true
    }
}

fn check_package_record(
    package: &Value,
    kind: DocumentKind,
    key: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    if !package.get("resolution").is_some_and(Value::is_object) {
        issues.push(issue(
            kind,
            &["packages", key, "resolution"],
            "expected a resolution mapping",
        ));
    }
}

fn check_snapshot(
    document: &Value,
    kind: DocumentKind,
    key: pin::SnapshotKey<&str>,
    patches: &patch::PatchIndex<'_>,
    check_package_resolution: bool,
    issues: &mut Vec<ValidationIssue>,
) {
    let package_key = key.package().into_str();
    let key = key.into_str();
    match document["packages"].get(package_key) {
        Some(package) if check_package_resolution => {
            check_package_record(package, kind, package_key, issues);
        }
        Some(_) => {} // The graph scan checks each package record only once.
        None => issues.push(issue(
            kind,
            &["snapshots", key],
            format!("missing package {package_key}"),
        )),
    }
    let message = match patch::checked_hash_in_key(key) {
        Err(message) => message,
        Ok(actual)
            if (actual.is_some() || document.get("patchedDependencies").is_some())
                && patch::desired_hash_with_index(key, document, [document; 4], patches)
                    != Ok(actual) =>
        {
            "snapshot patch hash differs from the applicable patchedDependencies selector"
        }
        Ok(_) => return,
    };
    issues.push(issue(kind, &["snapshots", key], message));
}

fn check_catalogs(
    document: &Value,
    links: &LinkedProjects,
    importer: &Value,
    kind: DocumentKind,
    key: &str,
    config: Option<&crate::WorkspaceConfig>,
    issues: &mut Vec<ValidationIssue>,
) {
    for group in DEPENDENCIES {
        for (name, dependency) in importer
            .get(group)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let Some(catalog) = dependency
                .get("specifier")
                .and_then(Value::as_str)
                .and_then(|s| s.strip_prefix("catalog:"))
            else {
                continue;
            };
            let catalog = if catalog.is_empty() {
                "default"
            } else {
                catalog
            };
            let entry = document
                .get("catalogs")
                .and_then(|v| v.get(catalog))
                .and_then(|v| v.get(name));
            let spec = match config {
                Some(c) => c
                    .catalogs
                    .get(catalog)
                    .and_then(|m| m.get(name))
                    .map(String::as_str),
                None => entry.and_then(|v| v["specifier"].as_str()),
            };
            let pin = dependency["version"].as_str();
            let interpreted = spec
                .zip(pin)
                .map(|(s, v)| catalog::CatalogSpecifier::with_pin(s, v, config));
            let fits = if let Some(local) =
                pin.and_then(|v| catalog::local_consumer(document, key, name, v, interpreted))
            {
                links.contains_target(local.base, local.path)
                    && match (interpreted, entry) {
                        (Some(spec), Some(entry)) => local.fits(spec, entry),
                        (Some(_), None) => true,
                        // pnpm 12.0–12.5 omitted catalog records used only by local links.
                        (None, None) => config.is_none(),
                        (None, Some(_)) => false,
                    }
            } else {
                spec.zip(pin).is_some_and(|(spec, pin)| {
                    catalog::consumer_fits(document, name, spec, pin, entry, config)
                })
            };
            if !fits {
                issues.push(issue(
                    kind,
                    &["importers", key, group, name],
                    format!("resolved version does not match catalogs/{catalog}/{name}"),
                ));
            }
        }
    }
}

fn check_overrides(
    overrides: &BTreeMap<(&str, &str), &str>,
    importer: &Value,
    kind: DocumentKind,
    key: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    if overrides.is_empty() {
        return;
    }
    for group in schema::DEPENDENCY_GROUPS {
        for (name, dependency) in section(importer, group).into_iter().flatten() {
            if let Some(expected) = overrides.get(&(group, name.as_str()))
                && dependency.get("specifier").and_then(Value::as_str) != Some(*expected)
            {
                issues.push(issue(
                    kind,
                    &["importers", key, group, name],
                    format!("specifier does not match overrides/{name}"),
                ));
            }
        }
    }
}

// A shared catalog header cannot describe two different registry identities
// in the same installation. With a known runner the per-consumer check
// already enforces its interpretation; infer a single one for unknown runners.
fn check_shared_catalog_evidence(
    document: &Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
    issues: &mut Vec<ValidationIssue>,
) {
    if config.is_some_and(|cfg| cfg.pnpm_version.is_some())
        || (document.get("catalogs").is_none() && config.is_none_or(|cfg| cfg.catalogs.is_empty()))
    {
        return;
    }
    let default = crate::WorkspaceConfig::default();
    let interpreted = config.unwrap_or(&default);
    for ((catalog, name), consumers) in catalog::consumers(document) {
        let specifier = if let Some(config) = config {
            config
                .catalogs
                .get(catalog)
                .and_then(|entries| entries.get(name))
                .map(String::as_str)
        } else {
            document["catalogs"][catalog][name]["specifier"].as_str()
        };
        if let Some(specifier) = specifier
            && catalog::CatalogSpecifier::from_pins(
                specifier,
                consumers
                    .iter()
                    .filter_map(|(_, _, dep)| dep["version"].as_str()),
                interpreted,
            )
            .is_none()
        {
            issues.push(issue(
                kind,
                &["catalogs", catalog, name],
                "inconsistent catalog alias interpretations",
            ));
        }
    }
}

pub(super) fn check_importer_rules(
    document: &Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Err(error) = crate::LockSettings::from_document(
        document,
        config.and_then(|cfg| cfg.pnpm_version.as_ref()),
    ) {
        issues.push(issue(kind, &["settings"], error.to_string()));
    }
    check_shared_catalog_evidence(document, kind, config, issues);
    let overrides = schema::unconditional_overrides(document);
    let links = LinkedProjects::new(document.get("importers"));
    for (key, importer) in section(document, "importers").into_iter().flatten() {
        check_catalogs(document, &links, importer, kind, key, config, issues);
        check_overrides(&overrides, importer, kind, key, issues);
    }
}

fn validate_with_unresolved_snapshots(
    document: &Value,
    kind: DocumentKind,
    policy: Policy<'_>,
    unresolved: &[String],
) -> Vec<ValidationIssue> {
    if !document.is_object() {
        return vec![issue(kind, &[], "expected a mapping")];
    }
    let patches = patch::index_with_policy(document, policy.patches);
    let mut issues = Vec::new();
    let unresolved_set: Option<HashSet<&str>> =
        (unresolved.len() > 8).then(|| unresolved.iter().map(String::as_str).collect());
    check_importer_rules(document, kind, policy.workspace, &mut issues);
    for (key, importer) in section(document, "importers").into_iter().flatten() {
        check_references(document, importer, kind, "importers", key, &mut issues);
    }
    // Validation scans all edges once, including unreachable records. It does
    // not need a reachability walk or a per-edge diagnostic allocation on success.
    for (key, snapshot) in section(document, "snapshots").into_iter().flatten() {
        check_snapshot(
            document,
            kind,
            pin::SnapshotKey::from_record(key),
            &patches,
            false,
            &mut issues,
        );
        schema::check_snapshot_transitive_peers(kind, key, snapshot, &mut issues);
        let skip = match &unresolved_set {
            Some(set) => set.contains(key.as_str()),
            None => unresolved.contains(key),
        };
        if !skip {
            check_references(document, snapshot, kind, "snapshots", key, &mut issues);
        }
    }
    for name in ["importers", "snapshots", "packages"] {
        if document.get(name).is_some_and(|value| !value.is_object()) {
            issues.push(issue(kind, &[name], "expected a mapping"));
        }
    }
    for (key, package) in section(document, "packages").into_iter().flatten() {
        check_package_record(package, kind, key, &mut issues);
        check_package_peers(kind, key, package, &mut issues);
    }
    issues.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.message.cmp(&b.message)));
    issues.dedup();
    issues
}

fn check_references(
    document: &Value,
    record: &Value,
    kind: DocumentKind,
    source: &str,
    key: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    let snapshots = section(document, "snapshots");
    let mut named = String::new();
    for_each_reference(
        record,
        kind,
        source,
        key,
        true,
        issues,
        |_, name, reference, issues| {
            let Some(locator) = pin::SnapshotLocator::from_raw(reference) else {
                return;
            };
            if schema::resolve_snapshot_record(name, locator, snapshots, &mut named).is_none() {
                issues.push(ValidationIssue::missing_snapshot_reference(
                    kind,
                    [source, key, name],
                    &named,
                ));
            }
        },
    );
}

/// Names that are absent from a source graph but whose insertion would change
/// how an existing checked reference resolves. Retained references are stable
/// across graph restoration only if these names remain absent.
pub(crate) fn competing_named_targets(
    document: &Value,
    retained: impl Fn(&str) -> bool,
) -> HashSet<String> {
    let mut competing = HashSet::new();
    let mut scratch = String::new();
    let snapshots = section(document, "snapshots");
    for source in ["importers", "snapshots"] {
        for (key, body) in section(document, source).into_iter().flatten() {
            if source == "snapshots" && !retained(key) {
                continue;
            }
            for_each_checked_reference(
                body,
                source,
                source == "importers",
                |_, name, reference| {
                    if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                        let raw = locator.as_str();
                        schema::write_snapshot_key(&mut scratch, name, raw);
                        if scratch != raw
                            && snapshots.is_some_and(|records| {
                                !records.contains_key(&scratch) && records.contains_key(raw)
                            })
                        {
                            competing.insert(scratch.clone());
                        }
                    }
                },
            );
        }
    }
    competing
}

pub(crate) fn affected_by(document: &Value, seed: impl Fn(&str) -> bool) -> BTreeSet<String> {
    let records: Vec<_> = section(document, "snapshots")
        .into_iter()
        .flatten()
        .collect();
    let mut visited = vec![false; records.len()];
    let mut pending = Vec::new();
    for (id, (key, _)) in records.iter().enumerate() {
        if seed(key) {
            visited[id] = true;
            pending.push(id);
        }
    }
    if pending.is_empty() {
        return BTreeSet::new();
    }
    // Borrow identities and store reverse edges as dense IDs. Long peer suffixes
    // are not copied for each incoming edge or queue entry.
    let index: HashMap<_, _> = records
        .iter()
        .enumerate()
        .map(|(id, (key, _))| (key.as_str(), id))
        .collect();
    let mut reverse = vec![Vec::new(); records.len()];
    let mut scratch = String::new();
    for (id, (_, record)) in records.iter().enumerate() {
        for (_, name, reference) in dep_edges(record) {
            if let Some(locator) = reference.as_str().and_then(pin::SnapshotLocator::from_raw) {
                let reference = locator.as_str();
                schema::write_snapshot_key(&mut scratch, name, reference);
                if let Some(target) = index.get(scratch.as_str()).or_else(|| index.get(reference)) {
                    reverse[*target].push(id);
                }
            }
        }
    }
    while let Some(id) = pending.pop() {
        for &parent in &reverse[id] {
            if !visited[parent] {
                visited[parent] = true;
                pending.push(parent);
            }
        }
    }
    records
        .into_iter()
        .zip(visited)
        .filter(|(_, visited)| *visited)
        .map(|((key, _), _)| key.clone())
        .collect()
}

/// Zero-allocation non-failing reachability from all `importers` keys.
fn reachable_refs(document: &Value, checked: bool) -> (SnapshotSet<'_>, PackageSet<'_>) {
    let snapshots = reachable_snapshots_from_impl(
        document,
        section(document, "importers").into_iter().flatten(),
        checked,
    );
    let packages = snapshots.iter().map(|key| key.package()).collect();
    (snapshots, packages)
}

pub(crate) fn reachable_snapshots_from<'a, 'b>(
    document: &'a Value,
    importers: impl IntoIterator<Item = (&'b String, &'b Value)>,
) -> SnapshotSet<'a> {
    reachable_snapshots_from_impl(document, importers, false)
}

fn reachable_snapshots_from_impl<'a, 'b>(
    document: &'a Value,
    importers: impl IntoIterator<Item = (&'b String, &'b Value)>,
    checked: bool,
) -> SnapshotSet<'a> {
    Traversal::from_importers(document, importers, checked).reachable(checked)
}

/// Follow selected importer references without copying their importer records.
pub(crate) fn reachable_from_references<'a, 'b>(
    document: &'a Value,
    roots: impl IntoIterator<Item = (&'b str, pin::SnapshotLocator<'b>)>,
    selections: Option<&PeerSelections>,
) -> HashSet<pin::SnapshotKey<&'a str>> {
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Default::default()
    };
    for (name, reference) in roots {
        traversal.follow(name, reference);
    }
    while let Some((key, snapshot)) = traversal.pop() {
        traversal.follow_snapshot(key, snapshot, false);
        for (name, binding) in selections
            .and_then(|roles| roles.get(key))
            .into_iter()
            .flatten()
        {
            if let Some(raw) = binding.below().and_then(pin::SnapshotLocator::from_raw) {
                traversal.follow(name, raw);
            }
        }
    }
    traversal.visited
}

impl<'a> Traversal<'a> {
    fn reachable(mut self, checked: bool) -> SnapshotSet<'a> {
        while let Some((key, snapshot)) = self.pop() {
            self.follow_snapshot(key, snapshot, checked);
        }
        self.visited
    }

    pub(crate) fn from_importers<'b>(
        document: &'a Value,
        importers: impl IntoIterator<Item = (&'b String, &'b Value)>,
        checked: bool,
    ) -> Self {
        let mut traversal = Traversal {
            snapshots: section(document, "snapshots"),
            ..Traversal::default()
        };
        let mut ignored = Vec::new();
        for (key, importer) in importers {
            let mut visit = |_: &'static str, name: &str, reference: &str| {
                if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                    traversal.follow(name, locator);
                }
            };
            if checked {
                for_each_checked_reference(importer, "importers", true, visit);
            } else {
                for_each_reference(
                    importer,
                    DocumentKind::Project,
                    "importers",
                    key,
                    true,
                    &mut ignored,
                    |group, name, reference, _| visit(group, name, reference),
                );
            }
        }
        traversal
    }

    pub(crate) fn pop(&mut self) -> Option<(&'a str, &'a Value)> {
        self.pending.pop().map(|(key, body)| (key.into_str(), body))
    }

    pub(crate) fn follow_snapshot(&mut self, key: &str, snapshot: &Value, checked: bool) {
        let mut visit = |_: &'static str, name: &str, reference: &str| {
            if let Some(locator) = pin::SnapshotLocator::from_raw(reference) {
                self.follow(name, locator);
            }
        };
        if checked {
            for_each_checked_reference(snapshot, "snapshots", false, visit);
        } else {
            for_each_reference(
                snapshot,
                DocumentKind::Project,
                "snapshots",
                key,
                false,
                &mut Vec::new(),
                |group, name, reference, _| visit(group, name, reference),
            );
        }
    }
}

/// Non-failing reachability walk from all `importers` keys for orphan checks.
pub(crate) fn reachable(document: &Value) -> DependencyClosure {
    let (snapshots, packages) = reachable_refs(document, false);
    DependencyClosure {
        importers: keys(document, "importers"),
        snapshots: snapshots
            .into_iter()
            .map(|key| key.into_str().to_owned())
            .collect(),
        packages: packages
            .into_iter()
            .map(|key| key.into_str().to_owned())
            .collect(),
    }
}

fn orphan_issues(document: &Value, kind: DocumentKind) -> Vec<ValidationIssue> {
    orphan_issues_impl(document, kind, false)
}

fn orphan_issues_checked(document: &Value, kind: DocumentKind) -> Vec<ValidationIssue> {
    orphan_issues_impl(document, kind, true)
}

fn orphan_issues_impl(document: &Value, kind: DocumentKind, checked: bool) -> Vec<ValidationIssue> {
    let (snapshots, packages) = reachable_refs(document, checked);
    let mut issues = Vec::new();
    fn check<K: Eq + std::hash::Hash + std::borrow::Borrow<str>>(
        document: &Value,
        kind: DocumentKind,
        section_name: &str,
        keep: &HashSet<K>,
        message: &str,
        issues: &mut Vec<ValidationIssue>,
    ) {
        for key in section(document, section_name)
            .into_iter()
            .flat_map(|m| m.keys())
        {
            if !keep.contains(key.as_str()) {
                issues.push(issue(kind, &[section_name, key], message));
            }
        }
    }
    check(
        document,
        kind,
        "snapshots",
        &snapshots,
        "unreachable snapshot",
        &mut issues,
    );
    check(
        document,
        kind,
        "packages",
        &packages,
        "unreachable package",
        &mut issues,
    );
    issues
}
