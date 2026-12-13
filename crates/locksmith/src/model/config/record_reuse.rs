//! Determine whether settings changes allow locked package records to be reused.
use std::collections::BTreeMap;

use crate::{LockfileError, Value, model::pin};

use super::{INCLUDE_RESOLUTION_SETTINGS, ResolutionSettings, WorkspaceConfig};

impl WorkspaceConfig {
    pub(crate) fn ordinary_extension<'a>(
        &self,
        fields: &ExtensionFields<'a>,
        name: &str,
    ) -> Option<OrdinaryExtension<'a>> {
        let production = fields[0].get(name).map(|&value| ("dependencies", value));
        let optional = fields[1]
            .get(name)
            .map(|&value| ("optionalDependencies", value));
        let (authored_group, value) = if self.runner_semantics().native_resolver() {
            production.or(optional)
        } else {
            optional.or(production)
        }?;
        Some(OrdinaryExtension {
            authored_group,
            value,
            optional: optional.is_some(),
        })
    }

    pub(crate) fn ignored_optional_dependencies_match(
        &self,
        document: &Value,
    ) -> Result<bool, LockfileError> {
        Ok(
            optional_patterns(document.get("ignoredOptionalDependencies"), false)?
                == optional_patterns(self.optional_exclusions_for(document).as_ref(), false)?,
        )
    }
    pub(crate) fn matches_optional_header_for_repair(
        &self,
        document: &Value,
    ) -> Result<bool, LockfileError> {
        let recorded = optional_patterns(document.get("ignoredOptionalDependencies"), true)?;
        let rules = self.optional_exclusions_for(document).as_ref();
        let mut configured = optional_patterns(rules, true)?;
        if recorded == configured {
            return Ok(true);
        }
        // pnpm 9–11 also write sorted headers for mixed positive and negative rules.
        if self.runner_semantics().writes_sorted_optional_header() {
            configured.sort_unstable();
            return Ok(recorded == configured);
        }
        Ok(false)
    }
}

/// Order matters only for mixed positive and negative patterns. Serialized
/// pnpm headers can be sorted even when the configured matcher uses authored order.
pub(crate) fn optional_patterns(
    value: Option<&Value>,
    preserve_mixed_order: bool,
) -> Result<Vec<&str>, LockfileError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let invalid = || {
        LockfileError::InvalidDocument(
            "ignoredOptionalDependencies must be an array of strings".into(),
        )
    };
    let mut names: Vec<_> = value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|v| v.as_str().ok_or_else(invalid))
        .collect::<Result<_, _>>()?;
    if !preserve_mixed_order
        || names.iter().all(|n| n.starts_with('!'))
        || names.iter().all(|n| !n.starts_with('!'))
    {
        names.sort_unstable();
    }
    Ok(names)
}

impl ResolutionSettings {
    /// Whether pnpm may run a local or global hook while resolving dependencies.
    #[must_use]
    pub fn has_pnpmfile(&self) -> bool {
        self.pnpmfile_checksum.is_some() || self.parameters.contains_key("globalPnpmfile")
    }
}

// pnpm treats only `*` as a wildcard. The last matching rule wins;
// a list of only negative rules includes every name they do not match.
pub(crate) fn matches_patterns<'a>(
    patterns: impl DoubleEndedIterator<Item = &'a str>,
    name: &str,
) -> bool {
    let mut patterns = patterns.rev().peekable();
    let mut only_negative = patterns.peek().is_some();
    for pattern in patterns {
        let negative = pattern.strip_prefix('!');
        if wildcard(negative.unwrap_or(pattern), name) {
            return negative.is_none();
        }
        only_negative &= negative.is_some();
    }
    only_negative
}

fn wildcard(pattern: &str, value: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().expect("one split part");
    let Some(mut rest) = value.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        let Some(offset) = rest.find(part) else {
            return false;
        };
        rest = &rest[offset + part.len()..];
    }
    true
}

pub(crate) const EXTENSION_GROUPS: [&str; 4] = [
    "dependencies",
    "optionalDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
];
pub(crate) type ExtensionFields<'a> = [BTreeMap<&'a str, &'a Value>; 4];
/// The selector's authored role and the storage role of its snapshot edge.
#[derive(Clone, Copy)]
pub(crate) struct OrdinaryExtension<'a> {
    pub authored_group: &'static str,
    pub value: &'a Value,
    pub optional: bool,
}

type EffectiveExtensions<'a> = [ExtensionFields<'a>; 2];
type ExtensionRules<'a> = Vec<(&'a str, &'a Value)>;

pub(crate) fn extension_fields<'a>(
    rules: &[(&'a str, &'a Value)],
    name: &str,
    version: &str,
) -> Option<ExtensionFields<'a>> {
    let mut fields: ExtensionFields<'a> = Default::default();
    for (selector, extension) in rules {
        if crate::model::schema::parent_matches(selector, name, version) {
            for (i, group) in EXTENSION_GROUPS.iter().enumerate() {
                if let Some(values) = extension.get(*group) {
                    for (dep, value) in values.as_object()? {
                        fields[i].entry(dep).or_insert(value);
                    }
                }
            }
        }
    }
    Some(fields)
}

pub(crate) struct ExtensionAddition<'a> {
    pub group: &'static str,
    pub name: &'a str,
    pub specifier: &'a str,
}

/// Compare global settings once and index changed extensions by package name.
/// An extension for one package does not invalidate unrelated locked packages.
pub(crate) struct ResolutionCompatibility<'a> {
    document: &'a Value,
    global: bool,
    extensions: BTreeMap<&'a str, [ExtensionRules<'a>; 2]>,
    additions: BTreeMap<&'a str, Vec<ExtensionAddition<'a>>>,
}

impl<'a> ResolutionCompatibility<'a> {
    #[cfg(test)]
    pub(crate) fn new(
        source: &'a WorkspaceConfig,
        target: &'a WorkspaceConfig,
        document: &'a Value,
    ) -> Self {
        Self::for_documents(source, target, document, document)
    }

    pub(crate) fn for_documents(
        source: &'a WorkspaceConfig,
        target: &'a WorkspaceConfig,
        document: &'a Value,
        output: &Value,
    ) -> Self {
        // The same unpinned configuration can have different defaults across formats.
        let same_exclusions =
            source.optional_exclusions_for(document) == target.optional_exclusions_for(output);
        let recorded = document.get("pnpmfileChecksum");
        let source_hook_matches = source.matches_pnpmfile(recorded);
        let source = &source.resolution;
        let target = &target.resolution;
        let affects_resolution = |(key, value): &(&String, &Value)| {
            // Recording and post-resolution deduplication don't prevent record reuse.
            key.as_str() != "autoDedupe"
                && key.as_str() != super::LOCKFILE_FORMAT
                && key.as_str() != INCLUDE_RESOLUTION_SETTINGS
                && key.as_str() != "pnpmfile"
                && (key.as_str() != "linkWorkspacePackages" || *value == "deep")
        };
        // A one-file checksum covers the content, not its path. Moving the file
        // can change what its relative imports load.
        let hook_paths_match = match (
            source.parameters.get("pnpmfile"),
            target.parameters.get("pnpmfile"),
        ) {
            (Some(paths), None) | (None, Some(paths)) => {
                source.pnpmfile_checksum.is_none()
                    && target.pnpmfile_checksum.is_none()
                    && paths.as_array().is_some_and(|p| p.len() <= 1)
            }
            (source, target) => source == target,
        };
        let hook_contents_match = match (&source.pnpmfile_checksum, &target.pnpmfile_checksum) {
            (Some(Value::String(_)), Some(Value::Object(_)))
            | (Some(Value::Object(_)), Some(Value::String(_))) => {
                crate::model::checksum::hooks_match(target.pnpmfile_checksum.as_ref(), recorded)
            }
            (source, target) => source == target,
        };
        let global = source.lock == target.lock
            && source.dedupe_peer_dependents == target.dedupe_peer_dependents
            && source.optional_peer_scope == target.optional_peer_scope
            && source.workspace_root_peers == target.workspace_root_peers
            && source.inject_workspace_packages == target.inject_workspace_packages
            && same_exclusions
            && source_hook_matches
            && hook_paths_match
            && hook_contents_match
            && source
                .parameters
                .iter()
                .filter(affects_resolution)
                .eq(target.parameters.iter().filter(affects_resolution));
        let mut result = Self {
            document,
            global,
            extensions: BTreeMap::new(),
            additions: BTreeMap::new(),
        };
        for (side, extensions) in [&source.package_extensions, &target.package_extensions]
            .into_iter()
            .enumerate()
        {
            let Some(extensions) = extensions else {
                continue;
            };
            let Some(extensions) = extensions.as_object() else {
                result.global = false;
                continue;
            };
            for (selector, extension) in extensions {
                let (_, name, _) = crate::model::schema::override_selector(selector);
                result.extensions.entry(name).or_default()[side].push((selector, extension));
            }
        }
        result.extensions.retain(|_, rules| rules[0] != rules[1]);
        if result.global && !result.extensions.is_empty() {
            for (key, _) in crate::model::schema::section(document, "packages")
                .into_iter()
                .flatten()
            {
                if !result.unchanged(key)
                    && let Some(additions) = result.additional_dependencies(key)
                    && (additions.is_empty()
                        || (!source.has_pnpmfile() && document.get("pnpmfileChecksum").is_none()))
                {
                    result.additions.insert(key, additions);
                }
            }
        }
        result
    }

    pub(crate) fn accepts(&self, key: &str) -> bool {
        self.unchanged(key) || self.additions.contains_key(pin::package_key(key))
    }

    pub(crate) fn additions(&self, key: &str) -> &[ExtensionAddition<'a>] {
        self.additions
            .get(pin::package_key(key))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn effective_extensions(&self, key: &str) -> Option<EffectiveExtensions<'a>> {
        if !self.global {
            return None;
        }
        let (name, version) = pin::manifest_identity(
            pin::package_key(key),
            &self.document["packages"][pin::package_key(key)],
        )?;
        self.effective_extensions_at(name, version)
    }

    /// Check changed rules against the installed artifact's recorded identity.
    pub(crate) fn installed_extensions(
        &self,
        name: &str,
        version: &str,
    ) -> Option<EffectiveExtensions<'a>> {
        self.global.then_some(())?;
        if self.same_extensions_at(name, version) {
            return Some(Default::default());
        }
        self.effective_extensions_at(name, version)
    }

    fn effective_extensions_at(
        &self,
        name: &str,
        version: &str,
    ) -> Option<EffectiveExtensions<'a>> {
        let rules = self.extensions.get(name)?;
        Some([
            extension_fields(&rules[0], name, version)?,
            extension_fields(&rules[1], name, version)?,
        ])
    }

    fn additional_dependencies(&self, key: &str) -> Option<Vec<ExtensionAddition<'a>>> {
        let effective = self.effective_extensions(key)?;
        if effective[0][2..] != effective[1][2..] {
            return None;
        }
        let mut additions = Vec::new();
        for (field, group) in EXTENSION_GROUPS[..2].iter().enumerate() {
            let before = &effective[0][field];
            let after = &effective[1][field];
            if before
                .iter()
                .any(|(name, value)| after.get(name) != Some(value))
            {
                return None;
            }
            for (name, value) in after {
                if !before.contains_key(name) {
                    additions.push(ExtensionAddition {
                        group,
                        name,
                        specifier: value.as_str()?,
                    });
                }
            }
        }
        Some(additions)
    }

    pub(crate) fn unchanged(&self, key: &str) -> bool {
        if !self.global {
            return false;
        }
        if self.extensions.is_empty() || key.starts_with("link:") {
            return true;
        }
        let Some((name, version)) = pin::manifest_identity(
            pin::package_key(key),
            &self.document["packages"][pin::package_key(key)],
        ) else {
            return false;
        };
        self.same_extensions_at(name, version)
    }

    fn same_extensions_at(&self, name: &str, version: &str) -> bool {
        let Some(rules) = self.extensions.get(name) else {
            return true;
        };
        // Preserve declaration order: pnpm applies the first extension's field
        // values before later matching extensions fill in missing fields.
        let applicable =
            |rule: &&(&str, &Value)| crate::model::schema::parent_matches(rule.0, name, version);
        rules[0]
            .iter()
            .filter(applicable)
            .map(|(_, value)| value)
            .eq(rules[1].iter().filter(applicable).map(|(_, value)| value))
    }
}
