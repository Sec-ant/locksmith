//! Structural checks for lockfile records shared by parsing and graph validation.
mod workspace_paths;

pub(crate) use workspace_paths::{linked_importer, relative_path};

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde_json::Map;

use crate::{LockfileError, ValidationIssue, Value, model::error::issue, model::pin};

/// The project dependency graph or pnpm's package-manager bootstrap graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum DocumentKind {
    /// Bootstrap dependencies for the package manager itself.
    Environment,
    /// Workspace importers and their package graph.
    Project,
}

impl std::str::FromStr for DocumentKind {
    type Err = LockfileError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl DocumentKind {
    /// Canonical lowercase identifier for machine-readable diagnostics and bindings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Project => "project",
        }
    }

    /// Parse a canonical document kind string (`"project"` or `"environment"`).
    ///
    /// # Errors
    /// Returns [`LockfileError::InvalidDocument`] for unknown names.
    pub fn parse(kind: &str) -> Result<Self, LockfileError> {
        match kind {
            "project" => Ok(Self::Project),
            "environment" => Ok(Self::Environment),
            _ => Err(LockfileError::InvalidDocument(format!(
                "unknown document kind: {kind}"
            ))),
        }
    }
}

impl fmt::Display for DocumentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parse an ECMA-262 array index key (`0` through `2^32 - 2`, canonical decimal).
pub(crate) fn array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = key.parse::<u32>().ok()?;
    (value < u32::MAX).then_some(value)
}

/// Compare two keys matching JavaScript `Object.keys` enumeration after UTF-16
/// code-unit sorting: array-index keys first in numeric order, then UTF-16 order.
pub(crate) fn code_unit_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    match (array_index(left), array_index(right)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => {
            if left.is_ascii() && right.is_ascii() {
                left.cmp(right)
            } else {
                left.encode_utf16().cmp(right.encode_utf16())
            }
        }
    }
}

/// Validate `transitivePeerDependencies` on a single snapshot record.
pub(crate) fn check_snapshot_transitive_peers(
    kind: DocumentKind,
    key: &str,
    snapshot: &Value,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(value) = snapshot.get("transitivePeerDependencies") else {
        return;
    };
    let Some(entries) = value.as_array() else {
        issues.push(issue(
            kind,
            &["snapshots", key, "transitivePeerDependencies"],
            "expected an array of strings",
        ));
        return;
    };
    for (index, item) in entries.iter().enumerate() {
        if !item.is_string() {
            issues.push(issue(
                kind,
                &[
                    "snapshots",
                    key,
                    "transitivePeerDependencies",
                    &index.to_string(),
                ],
                "expected a peer dependency name string",
            ));
        }
    }
}

/// Validate peer declarations in `packages` and `transitivePeerDependencies` in `snapshots`.
pub(crate) fn check_document_declarations(
    kind: DocumentKind,
    document: &Map<String, Value>,
) -> Result<(), LockfileError> {
    let mut issues = Vec::new();
    if let Some(packages) = document.get("packages").and_then(Value::as_object) {
        for (key, package) in packages {
            check_package_peers(kind, key, package, &mut issues);
        }
    }
    if let Some(snapshots) = document.get("snapshots").and_then(Value::as_object) {
        for (key, snapshot) in snapshots {
            check_snapshot_transitive_peers(kind, key, snapshot, &mut issues);
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(LockfileError::InvalidGraph(issues))
    }
}

pub(crate) fn check_package_peers(
    kind: DocumentKind,
    key: &str,
    package: &Value,
    issues: &mut Vec<ValidationIssue>,
) {
    for field in ["peerDependencies", "peerDependenciesMeta"] {
        let Some(value) = package.get(field) else {
            continue;
        };
        let Some(entries) = value.as_object() else {
            issues.push(issue(kind, &["packages", key, field], "expected a mapping"));
            continue;
        };
        for (name, value) in entries {
            if field == "peerDependencies" && !value.is_string() {
                issues.push(issue(
                    kind,
                    &["packages", key, field, name],
                    "expected a version range string",
                ));
            } else if field == "peerDependenciesMeta" {
                if !value.is_object() {
                    issues.push(issue(
                        kind,
                        &["packages", key, field, name],
                        "expected a mapping",
                    ));
                } else if value.get("optional").is_some_and(|v| !v.is_boolean()) {
                    issues.push(issue(
                        kind,
                        &["packages", key, field, name, "optional"],
                        "expected a boolean",
                    ));
                }
            }
        }
    }
}

pub(crate) fn is_v13(document: &Value) -> bool {
    document["lockfileVersion"] == "13.0"
}

pub(crate) const DEPENDENCY_GROUPS: [&str; 3] =
    ["dependencies", "devDependencies", "optionalDependencies"];

pub(crate) const PROJECT_FLAGS: [&str; 3] = ["injected", "optional", "tool"];

/// In v13 only true flags on present dependency pins can be inlined.
/// Early writers could also store a separate, unrestricted metadata map.
pub(crate) fn can_inline_meta(project: &Value) -> bool {
    section(project, "dependenciesMeta").is_none_or(|meta| {
        !meta.is_empty()
            && meta.iter().all(|(name, value)| {
                DEPENDENCY_GROUPS
                    .iter()
                    .any(|&group| project[group].get(name).is_some())
                    && value.as_object().is_some_and(|flags| {
                        !flags.is_empty()
                            && flags.iter().all(|(key, flag)| {
                                PROJECT_FLAGS.contains(&key.as_str()) && flag == true
                            })
                    })
            })
    })
}

/// pnpm omits rule maps with no entries when writing the lockfile.
pub(crate) fn rule_map<'a>(document: &'a Value, field: &str) -> Option<&'a Value> {
    document
        .get(field)
        .filter(|value| !value.as_object().is_some_and(|rules| rules.is_empty()))
}

pub(crate) fn same_override_order(left: &Value, right: &Value) -> bool {
    same_ordered_mapping(left.get("overrides"), right.get("overrides"))
}

pub(crate) fn same_ordered_mapping(left: Option<&Value>, right: Option<&Value>) -> bool {
    left == right
        && left
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .eq(right.and_then(Value::as_object).into_iter().flatten())
}

pub(crate) fn section<'a>(document: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    document.get(key).and_then(Value::as_object)
}

/// pnpm writes npm aliases and remote/file references as either a full key or
/// a version relative to the dependency name. Peer and patch suffixes stay intact.
pub(crate) fn snapshot_key(
    name: &str,
    reference: &str,
    snapshots: Option<&Map<String, Value>>,
) -> String {
    // The historical helper accepts arbitrary raw text. New graph callers
    // should resolve a typed non-link locator instead.
    pin::SnapshotKey::resolve(name, reference, |key| {
        snapshots.is_some_and(|map| map.contains_key(key))
    })
    .into_string()
}

pub(crate) fn typed_snapshot_key(
    name: &str,
    reference: pin::SnapshotLocator<'_>,
    snapshots: Option<&Map<String, Value>>,
) -> pin::SnapshotKey<String> {
    pin::SnapshotKey::resolve(name, reference.as_str(), |key| {
        snapshots.is_some_and(|map| map.contains_key(key))
    })
}

/// Resolve an existing snapshot without allocating a new key. The scratch
/// buffer retains the expected named spelling on a miss for diagnostics.
pub(crate) fn resolve_snapshot_record<'doc>(
    name: &str,
    reference: pin::SnapshotLocator<'_>,
    snapshots: Option<&'doc Map<String, Value>>,
    scratch: &mut String,
) -> Option<(pin::SnapshotKey<&'doc str>, &'doc Value)> {
    let raw = reference.as_str();
    write_snapshot_key(scratch, name, raw);
    let entries = snapshots?;
    let (_, (key, record)) =
        pin::find_snapshot(scratch.as_str(), raw, |key| entries.get_key_value(key))?;
    Some((pin::SnapshotKey::from_record(key), record))
}

/// Write the ordinary snapshot key into a reusable lookup buffer.
pub(crate) use pin::write_snapshot_key;

pub(crate) struct PnpmManager<'a> {
    pub specifier: &'a str,
    pub requires_pin: bool,
    pub(crate) on_fail: Option<&'a str>,
}

impl<'a> PnpmManager<'a> {
    pub fn declared(manifest: &'a Value, runner: Option<&node_semver::Version>) -> Option<Self> {
        let legacy = legacy_pnpm(manifest);
        // pnpm 9 and 10 ignore devEngines, including npm's own engine declaration.
        let runner = runner.or_else(|| legacy.as_ref().map(|(_, version)| version));
        let engines = &manifest["devEngines"]["packageManager"];
        let (engine, default_policy) = match engines.as_array() {
            Some(engines) => {
                let index = engines
                    .iter()
                    .position(|e| e["name"] == "pnpm")
                    .unwrap_or(0);
                (
                    engines.get(index),
                    (index + 1 < engines.len()).then_some("ignore"),
                )
            }
            None => (Some(engines), None),
        };
        if crate::RunnerSemantics::for_version(runner).reads_dev_engines()
            && let Some(engine) =
                engine.filter(|e| e["name"].as_str().is_some_and(|s| !s.is_empty()))
        {
            let specifier = engine["version"].as_str()?;
            if engine["name"] != "pnpm" || specifier.parse::<node_semver::Range>().is_err() {
                return None;
            }
            return Some(Self {
                specifier,
                requires_pin: true,
                on_fail: engine["onFail"].as_str().or(default_policy),
            });
        }
        let (specifier, version) = legacy?;
        Some(Self {
            specifier,
            requires_pin: crate::RunnerSemantics::for_version(Some(&version)).native_resolver(),
            on_fail: None,
        })
    }
}

fn legacy_pnpm(manifest: &Value) -> Option<(&str, node_semver::Version)> {
    let declared = manifest["packageManager"].as_str()?.strip_prefix("pnpm@")?;
    let specifier = declared.split('+').next()?;
    let version = specifier.parse::<node_semver::Version>().ok()?;
    (version.to_string() == specifier).then_some((specifier, version))
}

/// Authored dependency group of a pnpm extended override selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverrideGroup {
    Production,
    Optional,
    Peer,
}

impl OverrideGroup {
    pub(crate) fn split(rule: &str) -> (&str, Option<Self>) {
        let rule = rule.trim();
        for (suffix, group) in [
            (":prod", Self::Production),
            (":optional", Self::Optional),
            (":peer", Self::Peer),
        ] {
            if let Some(selector) = rule.strip_suffix(suffix) {
                return (selector, Some(group));
            }
        }
        (rule, None)
    }

    pub(crate) fn matches(self, field: &str) -> bool {
        matches!(
            (self, field),
            (Self::Production, "dependencies")
                | (Self::Optional, "optionalDependencies")
                | (Self::Peer, "peerDependencies")
        )
    }
}

pub(crate) fn override_selector(rule: &str) -> (Option<&str>, &str, Option<&str>) {
    pin::split_override(rule, |after| {
        let mut probe = String::with_capacity(after.len() + 1);
        probe.push('>');
        probe.push_str(after);
        probe.parse::<node_semver::Range>().is_ok()
    })
}

pub(crate) fn override_scope(rule: &str) -> (&str, Option<&str>) {
    let (parent, name, _) = override_selector(OverrideGroup::split(rule).0);
    (name, parent.map(|parent| pin::selector(parent).0))
}

pub(crate) fn parent_matches(selector: &str, name: &str, version: &str) -> bool {
    selector == name
        || selector
            .strip_prefix(name)
            .and_then(|s| s.strip_prefix('@'))
            .is_some_and(|r| {
                matches!(
                    (r.parse::<node_semver::Range>(), version.parse::<node_semver::Version>()),
                    (Ok(range), Ok(version)) if version.satisfies(&range)
                )
            })
}

/// Registry overrides whose effective direct specifier is known without a
/// manifest. Qualified rules require the original declaration or parent identity,
/// neither of which is fully represented in an importer.
pub(crate) fn unconditional_overrides(document: &Value) -> BTreeMap<(&str, &str), &str> {
    let mut candidates = BTreeMap::new();
    let mut generic_names = BTreeSet::new();
    let mut ambiguous_names = BTreeSet::new();
    let rules = section(document, "overrides");
    for (rule, value) in rules.into_iter().flatten() {
        let (rule, group) = OverrideGroup::split(rule);
        let (parent, name, range) = override_selector(rule);
        if group.is_none() && parent.is_none() && range.is_none() && !generic_names.insert(name) {
            ambiguous_names.insert(name);
        }
        if group.is_none()
            && parent.is_none()
            && range.is_none()
            && let Some(value) = value.as_str()
            && value.parse::<node_semver::Range>().is_ok()
        {
            for group in DEPENDENCY_GROUPS {
                candidates.insert((group, name), value);
            }
        }
    }
    for (rule, _) in rules.into_iter().flatten() {
        let (rule, group) = OverrideGroup::split(rule);
        let (parent, name, range) = override_selector(rule);
        if group.is_some() || parent.is_some() || range.is_some() {
            for recorded in DEPENDENCY_GROUPS {
                // Peer declarations may be stored in either ordinary group,
                // while optional declarations can be promoted to production.
                if group.is_none_or(|g| {
                    g.matches(recorded)
                        || recorded == "dependencies"
                        || (g == OverrideGroup::Peer && recorded == "optionalDependencies")
                }) {
                    candidates.remove(&(recorded, name));
                }
            }
        }
    }
    candidates.retain(|(_, name), _| !ambiguous_names.contains(name));
    candidates
}

/// Extract the catalog name from a `catalog:` specifier (`"default"` for `"catalog:"`).
pub(crate) fn catalog_name(specifier: &str) -> Option<&str> {
    specifier
        .strip_prefix("catalog:")
        .map(|name| if name.is_empty() { "default" } else { name })
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn named_and_full_snapshot_forms_use_the_same_precedence() {
        let reference = "real@file:vendor/pkg(host@2.0.0)";
        let named = format!("alias@{reference}");
        let mut entries = json!({(&named):{"named":true},(reference):{"full":true}})
            .as_object()
            .unwrap()
            .clone();
        let locator = pin::SnapshotLocator::from_raw(reference).unwrap();
        let mut scratch = String::new();
        for (expected, present) in [
            (named.as_str(), true),
            (reference, true),
            (named.as_str(), false),
        ] {
            let key = typed_snapshot_key("alias", locator, Some(&entries));
            assert_eq!(key.as_str(), expected);
            assert_eq!(snapshot_key("alias", reference, Some(&entries)), expected);
            let found = resolve_snapshot_record("alias", locator, Some(&entries), &mut scratch);
            assert_eq!(
                found.map(|(k, _)| k.into_str()),
                present.then_some(expected)
            );
            assert_eq!(scratch, named);
            if present {
                assert!(entries.remove(expected).is_some());
            }
        }
        assert_eq!(
            typed_snapshot_key("alias", locator, None).into_string(),
            named
        );
        assert!(resolve_snapshot_record("alias", locator, None, &mut scratch).is_none());
    }
}
