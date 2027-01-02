//! Interpret pnpm patch records, selection rules, and snapshot hash markers.
use crate::{
    LockfileError, Value, model::checksum, model::error::missing, model::pin, model::schema,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Proof that the recorded patch bytes leave package.json untouched. Unknown
/// patch forms or unavailable bytes never authorize publication-based roles.
#[derive(Default, Clone)]
pub(crate) struct ManifestNeutralPatches(HashSet<String>);

impl ManifestNeutralPatches {
    pub(crate) fn from_recorded(
        config: &crate::WorkspaceConfig,
        contents: Option<&BTreeMap<String, String>>,
        document: &Value,
    ) -> Self {
        let mut result = Self::default();
        let Some(contents) = contents else {
            return result;
        };
        for (selector, path) in config.patches.iter().flatten() {
            let Some(text) = contents.get(path) else {
                continue;
            };
            let recorded = &document["patchedDependencies"][selector];
            let hash = checksum::patch_hash(text, config.patch_encoding);
            if recorded.as_str().or_else(|| recorded["hash"].as_str()) == Some(hash.as_str())
                && manifest_neutral_diff(text)
            {
                result.0.insert(hash);
            }
        }
        result
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub(crate) fn publication_key<'a>(&self, instance: &'a str) -> Option<&'a str> {
        checked_hash_in_key(instance)
            .ok()?
            .is_none_or(|hash| self.0.contains(hash))
            .then(|| pin::package_key(instance))
    }
}

fn manifest_neutral_diff(text: &str) -> bool {
    let valid_path = |path: &str| {
        let path = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/"));
        path.is_some_and(|path| {
            !path.is_empty()
                && !path.contains(['\\', '\"'])
                && !path.chars().any(char::is_whitespace)
                && path.split('/').all(|part| {
                    // Neutrality must hold on every supported filesystem,
                    // not only a case-sensitive checkout.
                    !matches!(part, "" | "." | "..")
                        && part.is_ascii()
                        && !part.eq_ignore_ascii_case("package.json")
                        && !part.ends_with('.')
                        && !part.contains(':')
                        && !part.chars().any(char::is_control)
                })
        })
    };
    let mut files = 0usize;
    let mut edited = false;
    let mut headers = [false; 2];
    let mut current = [None; 2];
    let mut previous_end: Option<[usize; 2]> = None;
    let mut hunk = [0usize; 2];
    let mut hunk_edited = false;
    let mut marker_allowed = false;
    let parse_range = |range: &str, sign: char| {
        let range = range.strip_prefix(sign)?;
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        let start: usize = start.parse().ok()?;
        let count: usize = count.parse().ok()?;
        // Empty ranges start between lines. The remaining ranges are one-based.
        let start = start.checked_sub(usize::from(count != 0))?;
        Some((start, count, start.checked_add(count)?))
    };
    for line in text.lines() {
        if line == "\\ No newline at end of file" {
            if !marker_allowed {
                return false;
            }
            marker_allowed = false;
            continue;
        }
        marker_allowed = false;
        if hunk != [0; 2] {
            let used = match line.as_bytes().first() {
                Some(b' ') => [1, 1],
                Some(b'-') => [1, 0],
                Some(b'+') => [0, 1],
                _ => return false,
            };
            let (Some(left), Some(right)) =
                (hunk[0].checked_sub(used[0]), hunk[1].checked_sub(used[1]))
            else {
                return false;
            };
            hunk_edited |= used[0] != used[1];
            hunk = [left, right];
            if hunk == [0; 2] {
                if !hunk_edited {
                    return false;
                }
                edited = true;
            }
            marker_allowed = true;
            continue;
        }
        if let Some(paths) = line.strip_prefix("diff --git ") {
            if files > 0 && (headers != [true; 2] || !edited) {
                return false;
            }
            let paths: Vec<_> = paths.split_ascii_whitespace().collect();
            if paths.len() != 2 || !paths.iter().all(|path| valid_path(path)) {
                return false;
            }
            files += 1;
            edited = false;
            headers = [false; 2];
            previous_end = None;
            current = [Some(paths[0]), Some(paths[1])];
        } else if let Some(path) = line.strip_prefix("--- ") {
            if files == 0 || headers[0] || (path != "/dev/null" && Some(path) != current[0]) {
                return false;
            }
            headers[0] = true;
            if path == "/dev/null" {
                current[0] = None;
            }
        } else if let Some(path) = line.strip_prefix("+++ ") {
            if files == 0 || headers[1] || (path != "/dev/null" && Some(path) != current[1]) {
                return false;
            }
            headers[1] = true;
            if path == "/dev/null" {
                current[1] = None;
            }
        } else if let Some(header) = line.strip_prefix("@@ ") {
            if headers != [true; 2] {
                return false;
            }
            let mut words = header.split_ascii_whitespace();
            let (
                Some((left_start, left_count, left_end)),
                Some((right_start, right_count, right_end)),
                Some("@@"),
            ) = (
                words.next().and_then(|range| parse_range(range, '-')),
                words.next().and_then(|range| parse_range(range, '+')),
                words.next(),
            )
            else {
                return false;
            };
            if (current[0].is_none() && left_count != 0)
                || (current[1].is_none() && right_count != 0)
                || previous_end.is_some_and(|[left, right]| {
                    current.contains(&None) || left_start < left || right_start < right
                })
            {
                return false;
            }
            previous_end = Some([left_end, right_end]);
            hunk = [left_count, right_count];
            if hunk == [0; 2] {
                return false;
            }
            hunk_edited = false;
        } else if line.starts_with(['+', '-', ' '])
            || line.starts_with("rename ")
            || line.starts_with("copy ")
            || line.starts_with("GIT binary patch")
            || line.starts_with("Binary files ")
            || line.starts_with("old mode ")
            || line.starts_with("new mode ")
            || line.starts_with("new file mode ") && !line.ends_with("100644")
            || line.starts_with("index ") && line.ends_with("120000")
        {
            return false;
        }
    }
    files > 0 && headers == [true; 2] && hunk == [0; 2] && edited
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod manifest_evidence_tests {
    use super::*;
    #[test]
    fn neutral_diff_distinguishes_headers_and_document_content() {
        let patch = "diff --git a/docs.txt b/docs.txt\n--- a/docs.txt\n+++ b/docs.txt\n@@ -1 +1 @@\n-old heading\n+++ new heading\n@@ -5,2 +5,2 @@\n unchanged\n-old end\n+new end\n";
        assert!(manifest_neutral_diff(patch));
        for ranges in ["@@ -1,2 +5,2 @@", "@@ -5,2 +1,2 @@"] {
            assert!(!manifest_neutral_diff(
                &patch.replace("@@ -5,2 +5,2 @@", ranges)
            ));
        }
        let single = "diff --git a/docs.txt b/docs.txt\n--- a/docs.txt\n+++ b/docs.txt\n@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n";
        assert!(manifest_neutral_diff(single));
        assert!(!manifest_neutral_diff(
            &single.replace("--- a/docs.txt", "--- /dev/null")
        ));
        assert!(!manifest_neutral_diff(
            &single.replace("+++ b/docs.txt", "+++ /dev/null")
        ));
        assert!(manifest_neutral_diff(
            "diff --git a/docs.txt b/docs.txt\ndeleted file mode 100644\n--- a/docs.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n"
        ));
        for extra in ["@@ -3 +3 @@\n context\n", "@@ -3,0 +3,0 @@\n"] {
            assert!(!manifest_neutral_diff(&format!("{single}{extra}")));
        }
        // Truncated or damaged ordinary patch text cannot prove a complete edit.
        for incomplete in [
            single.replace("+new", "new"),
            single.replace("+new", "-new"),
            single.replace("+++ b/docs.txt\n", ""),
            single.replace("@@ -1 +1 @@", "@@ unknown @@"),
        ] {
            assert!(!manifest_neutral_diff(&incomplete));
        }
    }

    #[test]
    fn a_recorded_patch_with_extra_hunk_lines_cannot_supply_publication_evidence() {
        let marker = "diff --git a/marker b/marker\nnew file mode 100644\n--- /dev/null\n+++ b/marker\n@@ -0,0 +1 @@\n+marker\n";
        let cfg = crate::WorkspaceConfig::from_pnpm_version(
            &json!({"patchedDependencies":{"host@1.0.0":"host.patch"}}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        for (tail, neutral) in [
            ("\\ No newline at end of file\n", true),
            ("@@ -0,0 +2 @@\n+more\n", false),
            ("@@ -4 +4 @@\n context\n", false),
            ("@@ -0,0 +0,0 @@\n", false),
            (
                "\\ No newline at end of file\n\\ No newline at end of file\n",
                false,
            ),
            (
                "@@ -0,0 +2 @@\n\\ No newline at end of file\n+more\n",
                false,
            ),
            ("+extra\n", false),
            ("-extra\n", false),
            (" context\n", false),
            ("+++ b/marker\n", false),
            ("--- /dev/null\n", false),
        ] {
            let text = format!("{marker}{tail}");
            let hash = checksum::patch_hash(&text, cfg.patch_encoding);
            let contents = BTreeMap::from([("host.patch".to_owned(), text)]);
            let doc = json!({"patchedDependencies":{"host@1.0.0":hash}});
            let proof = ManifestNeutralPatches::from_recorded(&cfg, Some(&contents), &doc);
            let instance = format!("host@1.0.0(patch_hash={hash})");
            assert_eq!(
                proof.publication_key(&instance).is_some(),
                neutral,
                "{tail}"
            );
        }
    }

    #[test]
    fn neutral_publication_requires_exact_recorded_patch_bytes() {
        let marker = "diff --git a/marker b/marker\nnew file mode 100644\n--- /dev/null\n+++ b/marker\n@@ -0,0 +1 @@\n+marker\n";
        let cfg = crate::WorkspaceConfig::from_pnpm_version(
            &json!({"patchedDependencies":{"host@1.0.0":"host.patch"}}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let contents = BTreeMap::from([("host.patch".to_owned(), marker.to_owned())]);
        let hash = checksum::patch_hash(marker, cfg.patch_encoding);
        let doc = json!({"patchedDependencies":{"host@1.0.0":hash}});
        let instance = format!("host@1.0.0(patch_hash={hash})");
        let proof = ManifestNeutralPatches::from_recorded(&cfg, Some(&contents), &doc);
        for (files, recorded) in [
            (BTreeMap::new(), doc.clone()),
            (
                contents.clone(),
                json!({"patchedDependencies":{"host@1.0.0":"different"}}),
            ),
        ] {
            assert!(
                ManifestNeutralPatches::from_recorded(&cfg, Some(&files), &recorded)
                    .publication_key(&instance)
                    .is_none()
            );
        }
        assert_eq!(proof.publication_key(&instance), Some("host@1.0.0"));
        assert_eq!(proof.publication_key("host@1.0.0"), Some("host@1.0.0"));
        assert!(proof.publication_key("host@1.0.0(patch_hash=)").is_none());
        assert!(
            ManifestNeutralPatches::from_recorded(&cfg, None, &doc)
                .publication_key(&instance)
                .is_none()
        );
        assert!(
            proof
                .publication_key("host@1.0.0(patch_hash=another)")
                .is_none()
        );
        for patch in [
            marker.replace("marker", "package.json"),
            "unknown patch format".into(),
            marker.replace("100644", "120000"),
            format!("diff --git a/marker b/marker\n{marker}"),
            marker.replace("--- /dev/null", "--- unknown"),
            marker.replace("+++ b/marker", "+++ unknown"),
        ] {
            assert!(!manifest_neutral_diff(&patch));
        }
    }
}

pub(crate) fn hash_in_key(key: &str) -> Option<&str> {
    checked_hash_in_key(key).ok().flatten()
}

pub(crate) fn checked_hash_in_key(key: &str) -> Result<Option<&str>, &'static str> {
    Ok(split_suffix(&key[pin::package_key(key).len()..])?.patch_hash)
}

/// Only the leading `(patch_hash=...)` group is patch metadata.
/// A peer named `patch_hash` uses the ordinary `name@version` syntax.
pub(crate) struct SnapshotSuffix<'a> {
    pub(crate) patch_hash: Option<&'a str>,
    pub(crate) peers: &'a str,
}

pub(crate) fn split_suffix(suffix: &str) -> Result<SnapshotSuffix<'_>, &'static str> {
    let mut parts = SnapshotSuffix {
        patch_hash: None,
        peers: suffix,
    };
    if !suffix.contains("(patch_hash=") {
        return Ok(parts);
    }
    let mut depth = 0_usize;
    for (offset, byte) in suffix.bytes().enumerate() {
        match byte {
            b'(' => {
                if depth == 0
                    && let Some(rest) = suffix[offset..].strip_prefix("(patch_hash=")
                {
                    if offset != 0 {
                        return Err("snapshot patch hash must occur once before peer suffixes");
                    }
                    let (value, peers) = rest
                        .split_once(')')
                        .filter(|(v, _)| !v.is_empty() && !v.contains('('))
                        .ok_or("expected a nonempty patch hash followed by ')'")?;
                    parts = SnapshotSuffix {
                        patch_hash: Some(value),
                        peers,
                    };
                }
                depth += 1;
            }
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(parts)
}

pub(super) fn check_selectors<'a>(
    selectors: impl Iterator<Item = &'a String>,
) -> Result<(), LockfileError> {
    let mut exact = HashSet::new();
    for key in selectors {
        let (name, Some(spec)) = pin::selector(key) else {
            continue;
        };
        if super::manifest::npm_version_valid(spec) {
            if !exact.insert((name, spec.strip_prefix('v').unwrap_or(spec))) {
                return Err(LockfileError::InvalidDocument(format!(
                    "duplicate patch version for {key}"
                )));
            }
        } else if super::manifest::NpmRange::parse(spec).is_none() {
            return Err(LockfileError::InvalidDocument(format!(
                "invalid patch version range for {key}"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CompetingPatches;
pub(crate) fn desired_hash<'a>(
    key: &str,
    metadata: &'a Value,
    docs: [&Value; 4],
    config: &crate::WorkspaceConfig,
) -> Result<Option<&'a str>, CompetingPatches> {
    select_hash(
        key,
        metadata,
        docs,
        None,
        RangePolicy::for_version(config.pnpm_version.as_ref()),
    )
}

/// The same lockfile format can use native or npm-compatible patch selectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RangePolicy {
    #[default]
    Unspecified,
    Native,
    Npm,
}

impl RangePolicy {
    pub(crate) fn for_version(version: Option<&node_semver::Version>) -> Self {
        let runner = crate::RunnerSemantics::for_version(version);
        if version.is_none() {
            Self::Unspecified
        } else if runner.native_resolver() && !runner.npm_compatible_ranges() {
            Self::Native
        } else {
            Self::Npm
        }
    }

    pub(crate) fn with_config(self, config: Option<&crate::WorkspaceConfig>) -> Self {
        match config.and_then(|c| c.pnpm_version.as_ref()) {
            Some(version) => Self::for_version(Some(version)),
            None => self,
        }
    }
}

type PatchRule<'a> = (Option<&'a str>, &'a Value);

pub(crate) struct PatchIndex<'a> {
    by_name: HashMap<&'a str, Vec<PatchRule<'a>>>,
    policy: RangePolicy,
}

pub(crate) fn index<'a>(
    document: &'a Value,
    config: Option<&crate::WorkspaceConfig>,
) -> PatchIndex<'a> {
    index_with_policy(document, RangePolicy::Unspecified.with_config(config))
}

pub(crate) fn index_with_policy(document: &Value, policy: RangePolicy) -> PatchIndex<'_> {
    let mut index = PatchIndex {
        policy,
        by_name: HashMap::new(),
    };
    for (selector, patch) in document
        .get("patchedDependencies")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let (name, range) = pin::selector(selector);
        index.by_name.entry(name).or_default().push((range, patch));
    }
    index
}

pub(crate) fn desired_hash_with_index<'a>(
    key: &str,
    metadata: &'a Value,
    docs: [&Value; 4],
    index: &PatchIndex<'a>,
) -> Result<Option<&'a str>, CompetingPatches> {
    select_hash(key, metadata, docs, Some(index), index.policy)
}

fn select_hash<'a>(
    key: &str,
    metadata: &'a Value,
    docs: [&Value; 4],
    index: Option<&PatchIndex<'a>>,
    policy: RangePolicy,
) -> Result<Option<&'a str>, CompetingPatches> {
    let package = pin::package_key(key);
    let Some(patches) = metadata
        .get("patchedDependencies")
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };
    if patches.is_empty() {
        return Ok(None);
    }
    // Git, file and tarball locators identify the artifact. pnpm matches patch
    // selectors against its recorded release version, just as for a registry pin.
    let recorded;
    let package = if let Some(separator) = package
        .char_indices()
        .skip(1)
        .find_map(|(i, c)| (c == '@').then_some(i))
        && let (name, locator) = (&package[..separator], &package[separator + 1..])
        && locator.contains(':')
        && let Some(version) = docs
            .iter()
            .find_map(|doc| doc.get("packages")?.get(package)?.get("version")?.as_str())
    {
        recorded = format!("{name}@{version}");
        &recorded
    } else {
        package
    };
    let mut declared = patches.get(package);
    if declared.is_none()
        && let Some((name, version)) = package.rsplit_once('@')
    {
        declared = match index {
            Some(index) => {
                let Some(rules) = index.by_name.get(name) else {
                    return Ok(None);
                };
                select_release(
                    version,
                    policy,
                    schema::is_v13(metadata),
                    rules.iter().copied(),
                )?
            }
            None => select_release(
                version,
                policy,
                schema::is_v13(metadata),
                patches.iter().filter_map(|(selector, patch)| {
                    let (package, range) = pin::selector(selector);
                    (package == name).then_some((range, patch))
                }),
            )?,
        };
    }
    Ok(declared.and_then(|v| v.as_str().or_else(|| v.get("hash")?.as_str())))
}

/// Frozen pnpm prefers an exact version, a single matching range, then
/// an explicit star over a bare package name, regardless of YAML order.
fn select_release<'a>(
    version: &str,
    policy: RangePolicy,
    compact: bool,
    rules: impl Iterator<Item = PatchRule<'a>>,
) -> Result<Option<&'a Value>, CompetingPatches> {
    let npm = (policy != RangePolicy::Native)
        .then(|| super::manifest::parse_npm_version(version))
        .flatten();
    let native = (policy != RangePolicy::Npm)
        .then(|| version.parse::<node_semver::Version>().ok())
        .flatten();
    let mut bare = None;
    let mut wildcard = None;
    let mut matched = None;
    let mut conflict = false;
    let mut inferred = None;
    let mut inferred_count = 0;
    for (range, patch) in rules {
        let Some(range) = range else {
            bare = Some(patch);
            continue;
        };
        if range.trim() == "*" {
            wildcard = Some(patch);
            continue;
        }
        if super::manifest::npm_version_valid(range) {
            // Before 12.30 the native resolver looked up the original
            // spelling of the exact version, including a leading v.
            if npm.is_some()
                && range.strip_prefix('v').unwrap_or(range)
                    == version.strip_prefix('v').unwrap_or(version)
            {
                return Ok(Some(patch));
            }
            continue;
        }
        let matches_npm = npm.as_ref().is_some_and(|v| {
            super::manifest::NpmRange::parse(range).is_some_and(|r| r.satisfies(v))
        });
        if !matches_npm {
            let Some(v) = native.as_ref() else { continue };
            if !range
                .parse::<node_semver::Range>()
                .is_ok_and(|r| v.satisfies(&r))
            {
                continue;
            }
            // A pre-12.30 runner can drop a large comparator. Only a unique
            // native match can imply a binding when the runner is unknown.
            if policy == RangePolicy::Unspecified {
                inferred_count += 1;
                inferred = Some(patch);
                continue;
            }
        }
        conflict |= matched.replace(patch).is_some();
    }
    // v9 explicitly records the binding. Ambiguous native evidence cannot
    // validate its absence. Compact v13 only records the rules and derives
    // the binding when the caller chooses a runner.
    if conflict || (!compact && matched.is_none() && inferred_count > 1) {
        return Err(CompetingPatches);
    }
    Ok(matched
        .or(inferred.filter(|_| inferred_count == 1))
        .or(wildcard)
        .or(bare))
}

pub(crate) fn records(
    config: &crate::WorkspaceConfig,
    contents: &std::collections::BTreeMap<String, String>,
    encoding: crate::PatchEncoding,
) -> Result<Option<Value>, LockfileError> {
    let Some(patches) = config
        .patches
        .as_ref()
        .filter(|patches| !patches.is_empty())
    else {
        return Ok(None);
    };
    let records = patches
        .iter()
        .map(|(name, path)| {
            let contents = contents.get(path).ok_or_else(|| {
                missing(
                    &["patchedDependencies", name],
                    format!("missing patch contents: {path}"),
                )
            })?;
            let hash = checksum::patch_hash(contents, encoding);
            let record = match encoding {
                crate::PatchEncoding::Sha256 => Value::String(hash),
                crate::PatchEncoding::Sha256WithPath | crate::PatchEncoding::Md5Base32WithPath => {
                    json!({"hash": hash, "path": path})
                }
            };
            Ok((name.clone(), record))
        })
        .collect::<Result<_, LockfileError>>()?;
    Ok(Some(Value::Object(records)))
}

pub(crate) fn records_match(document: &Value, expected: Option<&Value>) -> bool {
    let recorded = schema::rule_map(document, "patchedDependencies");
    if recorded == expected {
        return true;
    }
    let (Some(recorded), Some(expected)) = (
        recorded.and_then(Value::as_object),
        expected.and_then(Value::as_object),
    ) else {
        return false;
    };
    recorded.len() == expected.len()
        && expected.iter().all(|(name, patch)| {
            let Some(old) = recorded.get(name) else {
                return false;
            };
            if old == patch {
                return true;
            }
            let paths = old["path"].as_str().zip(patch["path"].as_str());
            old.as_object().is_some_and(|entry| entry.len() == 2)
                && old["hash"] == patch["hash"]
                && paths.is_some_and(|(old, new)| {
                    use std::path::{Component, Path};
                    Path::new(old)
                        .components()
                        .filter(|c| *c != Component::CurDir)
                        .eq(Path::new(new)
                            .components()
                            .filter(|c| *c != Component::CurDir))
                })
        })
}

pub(crate) fn matches_workspace(
    document: &Value,
    config: &crate::WorkspaceConfig,
    contents: &std::collections::BTreeMap<String, String>,
) -> Result<bool, LockfileError> {
    let matches = |encoding| {
        let expected = records(config, contents, encoding)?;
        Ok::<_, LockfileError>(records_match(document, expected.as_ref()))
    };
    Ok(matches(config.patch_encoding)?
        || config.pnpm_version.is_none()
            && (matches(crate::PatchEncoding::Md5Base32WithPath)?
                || matches(crate::PatchEncoding::Sha256)?))
}

/// Pruning can drop selectors only when every installed package still
/// selects the same patch under both sets of rules.
pub(crate) fn removed_unused(
    before: &crate::WorkspaceConfig,
    after: &crate::WorkspaceConfig,
    base: &Value,
    installed: &Value,
) -> bool {
    let Some(old) = before.patches.as_ref() else {
        return false;
    };
    let kept = after.patches.as_ref();
    if !after.runner_semantics().prunes_unused_rules()
        || old.len() <= kept.map_or(0, BTreeMap::len)
        || !kept
            .into_iter()
            .flatten()
            .all(|(key, path)| old.get(key) == Some(path))
    {
        return false;
    }
    let previous = index(base, Some(before));
    let current = index(installed, Some(after));
    schema::section(installed, "packages")
        .into_iter()
        .flatten()
        .all(|(key, _)| {
            matches!(
                (desired_hash_with_index(key, base, [installed; 4], &previous),
                 desired_hash_with_index(key, installed, [installed; 4], &current)),
                (Ok(a), Ok(b)) if a == b
            )
        })
}
