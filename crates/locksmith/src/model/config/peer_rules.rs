//! Workspace rules and runner policy for peer dependencies.
use crate::{LockfileError, Value};
use node_semver::Version;
use serde::Serialize;

/// Package-manager policy for comparing a peer declaration with its provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Hash)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum PeerVersionMatching {
    /// Standard npm semver, including its prerelease filtering.
    #[default]
    Semver,
    /// Yarn-compatible peer comparison used by the pnpm 10 resolver.
    Pnpm10,
    /// pnpm 9 applies configured exceptions to displayed warnings only.
    Pnpm9,
    /// JS resolver with scheme ranges.
    Pnpm11,
    /// Native resolver and install-time peer check.
    Pnpm12,
    /// Native resolver before 12.4.1's workspace peer shorthand change.
    Pnpm12Initial,
    /// Native resolver from 12.4.1 through 12.6, before peer checks read local tarball versions.
    Pnpm12BeforeTarballVersions,
    /// Native resolver after the strict peer-range validation boundary.
    Pnpm12Strict,
    /// Native resolver with the updated wildcard comparator bounds.
    Pnpm12UpdatedWildcards,
    /// Native resolver with npm-compatible peer ranges and integer bounds.
    Pnpm12NpmRanges,
    /// Report a definite result when all supported resolvers agree.
    Unspecified,
}
impl PeerVersionMatching {
    /// Select the matching policy for a pnpm release, or compare across supported policies when unspecified.
    #[must_use]
    pub fn for_pnpm(version: Option<&Version>) -> Self {
        match version.map(|v| v.major()) {
            Some(9) => Self::Pnpm9,
            Some(10) => Self::Pnpm10,
            Some(11) => Self::Pnpm11,
            Some(12)
                if crate::model::config::RunnerSemantics::for_version(version)
                    .npm_compatible_ranges() =>
            {
                Self::Pnpm12NpmRanges
            }
            Some(12 | 13)
                if crate::model::config::RunnerSemantics::for_version(version)
                    .updated_native_wildcards() =>
            {
                Self::Pnpm12UpdatedWildcards
            }
            Some(12)
                if crate::model::config::RunnerSemantics::for_version(version)
                    .strict_native_semver_ranges() =>
            {
                Self::Pnpm12Strict
            }
            Some(12) if version.is_some_and(|v| v < &Version::from((12, 4, 1))) => {
                Self::Pnpm12Initial
            }
            Some(12) if version.is_some_and(|v| v < &Version::from((12, 7, 0))) => {
                Self::Pnpm12BeforeTarballVersions
            }
            Some(12) => Self::Pnpm12,
            _ => Self::Unspecified,
        }
    }
}

/// Version matching and workspace exceptions used to evaluate peer requirements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerRules {
    /// Package-manager behavior used for ranges and exceptions.
    pub version_matching: PeerVersionMatching,
    /// Peer name patterns allowed to have no provider.
    pub ignore_missing: Vec<String>,
    /// Peer name patterns allowed to use any installed version.
    pub allow_any: Vec<String>,
    /// Selector/range pairs in declaration order.
    pub allowed_versions: Vec<(String, String)>,
}
impl PeerRules {
    /// Decode pnpm peer exceptions with an explicitly chosen matching rule.
    /// This does not read `packageManager` or `strictPeerDependencies`.
    ///
    /// # Errors
    /// Returns an error when the peer rules or their pattern lists have an invalid shape.
    pub fn from_pnpm(
        configuration: &Value,
        version_matching: PeerVersionMatching,
    ) -> Result<Self, LockfileError> {
        let Some(rules) = configuration.get("peerDependencyRules") else {
            return Ok(Self {
                version_matching,
                ..Self::default()
            });
        };
        if !rules.is_object() {
            return Err(LockfileError::InvalidDocument(
                "peerDependencyRules must be an object".into(),
            ));
        }
        Ok(Self {
            version_matching,
            ignore_missing: crate::model::config::decode(rules, "ignoreMissing")?
                .unwrap_or_default(),
            allow_any: crate::model::config::decode(rules, "allowAny")?.unwrap_or_default(),
            allowed_versions: crate::model::config::string_rules(rules, "allowedVersions")?
                .unwrap_or_default(),
        })
    }
}
