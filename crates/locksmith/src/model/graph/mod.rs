//! Validate and traverse the package graph of a pnpm lockfile.
mod pruning;
pub(crate) use pruning::{
    complete, prune, prune_orphans, prune_scoped, refresh_merged_optional, refresh_optional,
};

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use serde_json::Map;

use crate::{
    DocumentKind, LockfileError, ValidationIssue, Value, model::catalog, model::error::issue,
    model::patch, model::pin, model::schema, model::schema::check_package_peers,
};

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
                .entry(pin::package_key(snapshot))
                .or_default()
                .push(snapshot);
        }
        variants.retain(|_, entries| entries.len() > 1);
        variants
    }
}

pub(crate) use schema::{linked_importer, section, snapshot_key};

/// A missing snapshot has no index entry to disambiguate a full registry alias.
pub(crate) fn repair_snapshot_key(
    name: &str,
    reference: &str,
    snapshots: Option<&Map<String, Value>>,
) -> String {
    let key = snapshot_key(name, reference, snapshots);
    if !snapshots.is_some_and(|m| m.contains_key(&key))
        && crate::RegistryRequest::manifest(reference).is_some()
    {
        reference.to_owned()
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
    if left.starts_with("link:") || right.starts_with("link:") {
        return (left == right).then(|| (left.into(), right.into()));
    }
    let a = snapshot_key(name, left, section(doc, "snapshots"));
    let b = snapshot_key(name, right, section(other, "snapshots"));
    (pin::package_key(&a) == pin::package_key(&b)
        && patch::hash_in_key(&a) == patch::hash_in_key(&b))
    .then_some((a, b))
}

// A registry can update its deprecation notice after publishing the immutable artifact.
pub(crate) fn same_package(a: &Value, b: &Value) -> bool {
    a == b || a["resolution"]["integrity"].is_string() && differs_only_in(a, b, "deprecated")
}

/// Compare snapshot records, ignoring optionality derived from the paths that reach them.
pub fn same_snapshot(a: &Value, b: &Value) -> bool {
    a == b || differs_only_in(a, b, "optional")
}

fn differs_only_in(a: &Value, b: &Value, field: &str) -> bool {
    a.get(field) != b.get(field)
        && [a, b].into_iter().all(|doc| {
            doc.as_object()
                .is_some_and(|m| m.keys().all(|k| k == field || a.get(k) == b.get(k)))
        })
}

pub(crate) fn dependency<'a>(body: &'a Value, name: &str) -> Option<(&'static str, &'a str)> {
    ["dependencies", "optionalDependencies"]
        .into_iter()
        .find_map(|group| Some((group, body[group].get(name)?.as_str()?)))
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

pub(crate) fn references<'a>(
    value: &'a Value,
    kind: DocumentKind,
    section: &str,
    key: &str,
    include_dev: bool,
    issues: &mut Vec<ValidationIssue>,
) -> Vec<(&'static str, &'a str, &'a str)> {
    let mut result = Vec::new();
    if !value.is_object() {
        issues.push(issue(kind, &[section, key], "expected a mapping"));
        return result;
    }
    for group in DEPENDENCIES {
        if (!include_dev && group == "devDependencies")
            || (section == "snapshots"
                && !["dependencies", "optionalDependencies"].contains(&group))
        {
            continue;
        }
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
            let reference = if section == "importers" {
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
                dependency.get("version").and_then(Value::as_str)
            } else {
                dependency.as_str()
            };
            match reference {
                Some(reference) if !reference.is_empty() => {
                    result.push((group, name.as_str(), reference))
                }
                _ => issues.push(issue(
                    kind,
                    &[section, key, group, name],
                    "expected a nonempty resolved version",
                )),
            }
        }
    }
    result
}

/// Resolve importer IDs and publish directories against one fixed workspace graph.
pub(crate) struct LinkedProjects<'a> {
    importers: Option<&'a Map<String, Value>>,
    owners: std::cell::OnceCell<std::collections::HashMap<String, Option<&'a str>>>,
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
        let publish_directory = |id: &str, record: &Value| {
            record["publishDirectory"]
                .as_str()
                .filter(|_| record["linkDirectory"] != false)
                .map(|directory| linked_importer(id, directory))
        };
        // An enclosing project owns its publish directory even when another
        // project publishes to the same path from elsewhere.
        let mut ancestor = target.as_str();
        while ancestor != "." {
            ancestor = ancestor.rsplit_once('/').map_or(".", |(parent, _)| parent);
            if importers
                .get(ancestor)
                .and_then(|record| publish_directory(ancestor, record))
                .as_deref()
                == Some(&target)
            {
                return ancestor.to_owned();
            }
        }
        let owners = self.owners.get_or_init(|| {
            let mut owners = std::collections::HashMap::new();
            for (id, record) in importers {
                if let Some(directory) = publish_directory(id, record) {
                    owners
                        .entry(directory)
                        .and_modify(|owner| *owner = None)
                        .or_insert(Some(id.as_str()));
                }
            }
            owners
        });
        owners
            .get(&target)
            .copied()
            .flatten()
            .map_or(target, str::to_owned)
    }
}

pub(crate) fn closure(
    document: &Value,
    kind: DocumentKind,
    roots: &BTreeSet<String>,
) -> Result<DependencyClosure, LockfileError> {
    closure_with_snapshots(
        document,
        document.get("importers"),
        kind,
        roots,
        &BTreeSet::new(),
    )
}

/// Traverse references from a caller-selected set of importer edges while
/// borrowing the package graph. Used to combine baseline and candidate edges.
pub(crate) fn closure_from_edges(
    document: &Value,
    importers: &Value,
    snapshots: &BTreeSet<String>,
) -> Result<DependencyClosure, LockfileError> {
    let roots = importers
        .as_object()
        .expect("importer mapping")
        .keys()
        .cloned()
        .collect();
    closure_with_snapshots(
        document,
        Some(importers),
        DocumentKind::Project,
        &roots,
        snapshots,
    )
}

fn closure_with_snapshots(
    document: &Value,
    importer_records: Option<&Value>,
    kind: DocumentKind,
    roots: &BTreeSet<String>,
    snapshot_roots: &BTreeSet<String>,
) -> Result<DependencyClosure, LockfileError> {
    let mut reached = DependencyClosure::default();
    let mut issues = Vec::new();
    let mut importers: VecDeque<_> = roots.iter().cloned().collect();
    let mut queued_importers = roots.clone();
    let links = LinkedProjects::new(importer_records);
    let patches = patch::index(document);
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Traversal::default()
    };
    for key in snapshot_roots {
        traversal.push("", key, kind, "snapshots", key, &mut issues);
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
            reached.packages.insert(pin::package_key(key).to_owned());
            check_snapshot(document, kind, key, &patches, &mut issues);
            ("snapshots", key, snapshot, false, ".")
        } else {
            break;
        };
        for (_, name, reference) in references(record, kind, source, key, include_dev, &mut issues)
        {
            if let Some(target) = reference.strip_prefix("link:") {
                let target = links.resolve(link_base, target);
                if importer_records.and_then(|map| map.get(&target)).is_some()
                    && queued_importers.insert(target.clone())
                {
                    importers.push_back(target);
                }
            } else {
                traversal.push(name, reference, kind, source, key, &mut issues);
            }
        }
    }
    reached.snapshots = traversal.visited.into_iter().map(str::to_owned).collect();
    if issues.is_empty() {
        Ok(reached)
    } else {
        Err(LockfileError::InvalidGraph(issues))
    }
}

/// Use the lock's existing key index. Only reachable entries need traversal state.
#[derive(Default)]
struct Traversal<'a> {
    snapshots: Option<&'a Map<String, Value>>,
    visited: HashSet<&'a str>,
    pending: Vec<(&'a str, &'a Value)>,
    named: String,
}

impl Traversal<'_> {
    fn push(
        &mut self,
        name: &str,
        reference: &str,
        kind: DocumentKind,
        section: &str,
        from: &str,
        issues: &mut Vec<ValidationIssue>,
    ) {
        if !self.follow(name, reference) {
            issues.push(issue(
                kind,
                &[section, from, name],
                format!("missing snapshot {}", self.named),
            ));
        }
    }

    /// Queue an existing snapshot on its first visit, returning false for a missing target.
    fn follow(&mut self, name: &str, reference: &str) -> bool {
        schema::write_snapshot_key(&mut self.named, name, reference);
        let Some((key, record)) = self.snapshots.and_then(|entries| {
            entries
                .get_key_value(&self.named)
                .or_else(|| entries.get_key_value(reference))
        }) else {
            return false;
        };
        if self.visited.insert(key) {
            self.pending.push((key, record));
        }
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
    key: &str,
    patches: &patch::PatchIndex<'_>,
    issues: &mut Vec<ValidationIssue>,
) {
    let package_key = pin::package_key(key);
    if let Some(package) = document["packages"].get(package_key) {
        check_package_record(package, kind, package_key, issues);
    } else {
        issues.push(issue(
            kind,
            &["snapshots", key],
            format!("missing package {package_key}"),
        ));
    }
    let message = match patch::checked_hash_in_key(key) {
        Err(message) => message,
        Ok(actual)
            if (actual.is_some() || document.get("patchedDependencies").is_some())
                && patch::desired_hash_with_index(key, document, [document; 4], Some(patches))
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
            let fits = if let Some(path) = pin.and_then(|v| v.strip_prefix("link:")) {
                links.contains_target(key, path)
                    && match (spec, entry) {
                        (Some(spec), Some(entry)) => catalog::link_entry_fits(spec, entry),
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
    overrides: &BTreeMap<&str, &str>,
    importer: &Value,
    kind: DocumentKind,
    key: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    for group in schema::DEPENDENCY_GROUPS {
        for (name, dependency) in section(importer, group).into_iter().flatten() {
            if let Some(expected) = overrides.get(name.as_str())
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

pub(crate) fn validate_with_config(
    document: &Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
) -> Vec<ValidationIssue> {
    validate_with_unresolved_snapshots(document, kind, config, &[])
}

pub(crate) fn validate_with_unresolved_snapshots(
    document: &Value,
    kind: DocumentKind,
    config: Option<&crate::WorkspaceConfig>,
    unresolved: &[String],
) -> Vec<ValidationIssue> {
    let patches = patch::index(document);
    let mut issues = Vec::new();
    if let Err(error) = crate::LockSettings::from_document(
        document,
        config.and_then(|cfg| cfg.pnpm_version.as_ref()),
    ) {
        issues.push(issue(kind, &["settings"], error.to_string()));
    }
    let overrides = schema::unconditional_overrides(document);
    let links = LinkedProjects::new(document.get("importers"));
    for (key, importer) in section(document, "importers").into_iter().flatten() {
        check_references(document, importer, kind, "importers", key, &mut issues);
        check_catalogs(document, &links, importer, kind, key, config, &mut issues);
        check_overrides(&overrides, importer, kind, key, &mut issues);
    }
    // Validation scans all edges once, including unreachable records. It does
    // not need a reachability walk or a per-edge diagnostic allocation on success.
    for (key, snapshot) in section(document, "snapshots").into_iter().flatten() {
        check_snapshot(document, kind, key, &patches, &mut issues);
        schema::check_snapshot_transitive_peers(kind, key, snapshot, &mut issues);
        if !unresolved.contains(key) {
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
    for (_, name, reference) in references(record, kind, source, key, true, issues) {
        if reference.starts_with("link:") {
            continue;
        }
        schema::write_snapshot_key(&mut named, name, reference);
        if !snapshots.is_some_and(|map| map.contains_key(&named) || map.contains_key(reference)) {
            issues.push(issue(
                kind,
                &[source, key, name],
                format!("missing snapshot {named}"),
            ));
        }
    }
}

/// Non-failing reachability walk from all `importers` keys for orphan checks.
pub(crate) fn reachable(document: &Value) -> DependencyClosure {
    let mut reached = DependencyClosure::default();
    let mut importers = section(document, "importers").into_iter().flatten();
    let mut traversal = Traversal {
        snapshots: section(document, "snapshots"),
        ..Traversal::default()
    };
    let mut ignored_issues = Vec::new();
    loop {
        let (source, key, record) = if let Some((key, importer)) = importers.next() {
            reached.importers.insert(key.clone());
            ("importers", key.as_str(), importer)
        } else if let Some((key, snapshot)) = traversal.pending.pop() {
            reached.packages.insert(pin::package_key(key).to_owned());
            ("snapshots", key, snapshot)
        } else {
            break;
        };
        for (_, name, reference) in references(
            record,
            DocumentKind::Project,
            source,
            key,
            true,
            &mut ignored_issues,
        ) {
            // All importers are roots here. Following a local link cannot add a project.
            if !reference.starts_with("link:") {
                traversal.follow(name, reference);
            }
        }
    }
    reached.snapshots = traversal.visited.into_iter().map(str::to_owned).collect();
    reached
}

pub(crate) fn orphan_issues(document: &Value, kind: DocumentKind) -> Vec<ValidationIssue> {
    let reached = reachable(document);
    let mut issues = Vec::new();
    for key in section(document, "snapshots")
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if !reached.snapshots.contains(key) {
            issues.push(issue(kind, &["snapshots", key], "unreachable snapshot"));
        }
    }
    for key in section(document, "packages")
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if !reached.packages.contains(key) {
            issues.push(issue(kind, &["packages", key], "unreachable package"));
        }
    }
    issues
}
