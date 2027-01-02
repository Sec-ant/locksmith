//! Central pnpm release-policy boundaries. The operation code consumes behaviors,
//! never compares release numbers to infer them. Unknown runners deliberately
//! retain the existing evidence-driven defaults instead of pretending to be latest.
use super::{ExtensionChecksum, LinkedPeerEncoding, OverrideTieBreak, PatchEncoding};
use node_semver::Version;

/// Grammar used for authored dependency and override ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeGrammar {
    /// npm's JavaScript semver behavior.
    Npm,
    /// The native resolver's range behavior (also the unversioned default).
    Native,
}

/// Range build normalization stages of the bundled JavaScript semver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NpmRangeSyntax {
    /// Build suffixes are part of complete versions.
    VersionBuild,
    /// One build suffix is removed per comparator after hyphen expansion.
    ComparatorBuild,
    /// Build suffixes are removed globally before comparator expansion.
    GlobalBuild,
    /// Global removal plus the newer bare x-range wildcard-order check.
    OrderedWildcards,
}

/// Behavior of a peer override with a non-range replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerOverridePolicy {
    /// Materialize an ordinary edge, without fallback peer metadata.
    Promote,
    /// Materialize an ordinary edge and preserve fallback peer metadata.
    PromoteWithMetadata,
    /// Keep the original peer declaration rather than creating an ordinary edge.
    KeepOriginalPeer,
}

/// Workspace YAML configuration source policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceSettingsPolicy {
    /// Read membership and catalogs only.
    MembershipAndCatalogs,
    /// Also read the old manifest settings allowlist.
    LegacySettings,
    /// Read general workspace configuration.
    GeneralSettings,
}

/// Workspace glob matching implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceGlobPolicy {
    /// JavaScript fast-glob.
    FastGlob,
    /// JavaScript tinyglobby.
    TinyGlobby,
    /// Native bounded walker.
    Native,
}

/// Version-derived behavior, kept separate from user-specified settings.
///
/// Explicit settings on WorkspaceConfig still win. This lightweight profile
/// borrows the selected release, so changing an API caller's version cannot
/// leave behind cached semantics from a previous release.
#[derive(Debug, Clone, Copy)]
pub struct RunnerSemantics<'a> {
    version: Option<&'a Version>,
}

impl<'a> RunnerSemantics<'a> {
    /// Select release semantics, preserving unversioned defaults if necessary.
    #[must_use]
    pub fn for_version(version: Option<&'a Version>) -> Self {
        Self { version }
    }

    fn at_least(self, boundary: (u64, u64, u64)) -> bool {
        self.version.is_some_and(|v| v >= &Version::from(boundary))
    }

    fn before(self, boundary: (u64, u64, u64)) -> bool {
        self.version.is_some_and(|v| v < &Version::from(boundary))
    }

    fn modern_or_unknown(self, boundary: (u64, u64, u64)) -> bool {
        !self.before(boundary)
    }

    fn major_at_least(self, major: u64) -> bool {
        self.version.is_some_and(|version| version.major() >= major)
    }

    fn major(self, major: u64) -> bool {
        self.version.is_some_and(|v| v.major() == major)
    }

    /// Some native behaviors were backported independently to pnpm 11.
    pub(crate) fn backported(self, pnpm11: (u64, u64, u64), pnpm12: (u64, u64, u64)) -> bool {
        self.version.is_some_and(|v| match v.major() {
            11 => v >= &pnpm11.into(),
            12 => v >= &pnpm12.into(),
            major => major > 12,
        })
    }

    // Dependency range and override semantics.
    // pnpm changed its resolver implementation at 12.0; npm semantics remain
    // relevant to the older lines, independently of lockfile format.
    /// Authored range grammar.
    pub fn range_grammar(self) -> RangeGrammar {
        if self.version.is_some_and(|v| matches!(v.major(), 9..=11)) {
            RangeGrammar::Npm
        } else {
            RangeGrammar::Native
        }
    }

    /// pnpm 12.30 accepts npm's full integer domain and normalizes authored
    /// ranges like npm. The earlier pnpm 13 alpha predates these changes.
    pub(crate) fn npm_compatible_ranges(self) -> bool {
        self.major(12) && self.at_least((12, 30, 0))
    }

    /// JavaScript syntax follows the resolver and hook dependencies in the
    /// tagged pnpm lockfiles, not the semver package shipped outside the bundle.
    pub(crate) fn npm_range_syntax(self) -> Option<NpmRangeSyntax> {
        if self.range_grammar() != RangeGrammar::Npm && !self.npm_compatible_ranges() {
            return None;
        }
        Some(if self.before((10, 29, 0)) {
            NpmRangeSyntax::VersionBuild
        } else if self.before((11, 3, 0)) {
            NpmRangeSyntax::ComparatorBuild
        } else if self.before((11, 7, 0)) {
            NpmRangeSyntax::GlobalBuild
        } else {
            NpmRangeSyntax::OrderedWildcards
        })
    }

    /// Native workspace, overrides and peer inspection began validating strict
    /// semver grammar in 12.22, separately from loose registry resolution.
    pub(crate) fn strict_native_semver_ranges(self) -> bool {
        self.major_at_least(12) && self.at_least((12, 22, 0))
    }

    /// pnpm 12.28 updates the native wildcard comparator bounds.
    pub(crate) fn updated_native_wildcards(self) -> bool {
        self.major_at_least(12) && self.at_least((12, 28, 0))
    }

    /// Default override tie-breaking rule; explicit API overrides may replace it.
    pub fn override_tie_break(self) -> OverrideTieBreak {
        if self.major_at_least(12) || self.subset_override_precedence() {
            OverrideTieBreak::First
        } else {
            OverrideTieBreak::Last
        }
    }

    /// Whether this runner uses pnpm's native resolution conventions.
    pub fn native_resolver(self) -> bool {
        self.major_at_least(12)
    }

    /// Whether the runner reads its bootstrap/configuration dependency lock document.
    pub fn bootstrap_environment(self) -> bool {
        self.major_at_least(11)
    }

    // Published dependency role semantics. Keep source/target migration
    // predicates independent even when release thresholds coincide.
    /// Peer replacement behavior, including fallback metadata.
    pub fn peer_override(self) -> PeerOverridePolicy {
        // pnpm v11.28.7 / v12.15: record supplied peers in package metadata.
        // pnpm v12.17 (#5391): non-range overrides stop promoting peers.
        // https://github.com/pnpm/pnpm/releases/tag/v12.17.0
        if self.at_least((12, 17, 0)) {
            PeerOverridePolicy::KeepOriginalPeer
        } else if self.version.is_none() || self.backported((11, 28, 7), (12, 15, 0)) {
            PeerOverridePolicy::PromoteWithMetadata
        } else {
            PeerOverridePolicy::Promote
        }
    }

    /// Earlier native releases promoted into an existing optional edge.
    pub fn promotes_over_optional(self) -> bool {
        self.major(12) && self.before((12, 17, 0))
    }

    /// Applies removal overrides to a metadata-only optional peer (pnpm #16681).
    pub fn removes_metadata_only_peers(self) -> bool {
        self.version.is_none() || self.backported((11, 28, 6), (12, 11, 0))
    }

    /// Whether promoted peers replace the importer's development declaration.
    pub fn promoted_peer_replaces_dev(self) -> bool {
        self.version.is_none() || (self.major_at_least(10) && self.before((12, 17, 0)))
    }

    /// Whether published manifests remove a peer that names the package itself.
    pub fn excludes_self_peer(self) -> bool {
        self.modern_or_unknown((9, 15, 1))
    }

    /// Whether optional exclusions apply during native resolution (v12.4.1).
    pub fn fresh_optional_exclusions(self) -> bool {
        !(self.major(12) && self.before((12, 4, 1)))
    }

    /// JavaScript-generation locks may serialize mixed optional patterns in sorted order.
    pub fn writes_sorted_optional_header(self) -> bool {
        self.version.is_some_and(|v| matches!(v.major(), 9..=11))
    }

    /// Whether frozen checks match sorted optional rules (pnpm 11.21+).
    pub fn sorted_frozen_optional_patterns(self) -> bool {
        self.major(11) && self.at_least((11, 21, 0))
    }

    /// Frozen installs began checking direct ranges in 10.15.0. The
    /// exception for a prerelease under `*` arrived in pnpm/pnpm#17595.
    /// Aliases and catalogs keep their own non-range specifiers.
    pub(crate) fn accepts_wildcard_prerelease(self, specifier: &str) -> bool {
        specifier != "*"
            || !self.at_least((10, 15, 0))
            || self.backported((11, 28, 11), (12, 18, 0))
    }

    /// npm range shorthand in npm: specifiers (11.1).
    pub fn npm_range_shorthand(self) -> bool {
        self.modern_or_unknown((11, 1, 0))
    }

    /// Whether native npm-exact releases can be omitted as unresolvable optional dependencies.
    pub fn native_optional_release_grammar(self) -> bool {
        self.major(12) && !self.npm_compatible_ranges()
    }

    /// Whether a nested provider alias can qualify by its published name alone.
    pub(crate) fn peer_alias_by_real_name(self) -> Option<bool> {
        self.version.map(|_| self.at_least((11, 8, 0)))
    }

    /// Whether the runner supports per-project optional peer scopes.
    pub fn project_scoped_optional_peers(self) -> bool {
        self.backported((11, 28, 12), (12, 19, 0))
    }

    /// Whether the project scope flag is recorded in the project's lock settings.
    pub fn records_project_scoped_optional_peers(self) -> bool {
        self.modern_or_unknown((12, 19, 0))
    }

    // Workspace-link and catalog semantics.
    /// Frozen installs compare each registry consumer with its catalog entry.
    /// pnpm 11 checks bare versions; the Rust implementation also reads aliases.
    pub(crate) fn checks_catalog_release(self, qualified: bool) -> bool {
        if qualified {
            self.at_least((12, 26, 0))
        } else {
            self.backported((11, 22, 0), (12, 26, 0))
        }
    }

    /// pnpm 12.26 compares a linked consumer's original declaration with
    /// the catalog version, even for aliases and workspace shorthands.
    pub(crate) fn checks_catalog_link(self) -> bool {
        self.at_least((12, 26, 0))
    }

    /// pnpm 12.30 expands a catalog wildcard to one override per package.
    pub(crate) fn catalog_wildcards(self) -> bool {
        self.major(12) && self.at_least((12, 30, 0))
    }

    /// Whether range overrides match catalog expansions.
    pub fn matches_catalog_ranges(self) -> bool {
        self.backported((11, 28, 12), (12, 20, 0))
    }

    /// Whether a workspace link may be implicit in a frozen lock.
    pub fn supports_omitted_workspace_link(self, catalog: bool) -> bool {
        self.backported((11, 28, 11), (12, if catalog { 18 } else { 6 }, 0))
    }

    /// Whether linked publication directories are recorded.
    pub fn records_link_directory(self) -> bool {
        self.backported((11, 26, 0), (12, 3, 2))
    }

    /// Supports explicit local links to non-SemVer package versions (pnpm #4567).
    pub fn nonsemver_workspace_links(self, frozen: bool) -> bool {
        self.version.is_none()
            || if frozen {
                self.backported((11, 28, 12), (12, 19, 0))
            } else {
                self.backported((11, 28, 0), (12, 7, 0))
            }
    }

    /// A known JavaScript resolver (as opposed to the unversioned policy).
    pub fn javascript_resolver(self) -> bool {
        self.version.is_some_and(|v| v.major() < 12)
    }

    /// The pnpm 11 fresh resolver also links a non-SemVer workspace
    /// package for a nonmatching valid range; frozen validation rejects it.
    pub fn nonmatching_nonsemver_workspace_range_in_fresh_resolution(self) -> bool {
        self.major(11) && self.at_least((11, 28, 0))
    }

    /// Whether frozen checking verifies semver on implicitly linked workspace packages.
    pub fn checks_implicit_workspace_link_range(self) -> bool {
        self.backported((11, 28, 0), (12, 19, 0))
    }

    /// Whether external members are excluded from explicit workspace range lookup.
    pub fn excludes_external_workspace_members(self) -> bool {
        self.at_least((12, 15, 0))
    }

    /// Whether an empty external importer can be omitted.
    pub fn omits_empty_external_importer(self) -> bool {
        !self.major(12) || self.at_least((12, 8, 0))
    }

    /// pnpm 11.29 and 12.23 check local transitive paths against workspace rules.
    pub(crate) fn verifies_transitive_file_paths(self) -> bool {
        self.backported((11, 29, 0), (12, 23, 0))
    }

    pub(crate) fn supports_transitive_home_files(self) -> bool {
        self.version.is_some() && !self.verifies_transitive_file_paths()
    }

    /// Relative catalog workspace links are rooted at the workspace as of 12.18.
    pub fn workspace_root_catalog_links(self) -> bool {
        self.modern_or_unknown((12, 18, 0))
    }

    // Lockfile metadata and attestation.
    pub(crate) fn defaults_to_v13(self) -> bool {
        self.major_at_least(13)
    }

    /// pnpm 12.30 records tool metadata inline in the v13 format.
    pub(crate) fn v13_tools(self) -> bool {
        self.version.is_none() || self.major(12) && self.at_least((12, 30, 0))
    }

    /// Project specifiers followed the package key spelling in 12.30.1.
    pub(crate) fn writes_tool_specifiers(self) -> bool {
        self.major(12) && self.at_least((12, 30, 1))
    }

    /// The first v13 writer only stored selected versions for directory children.
    pub(crate) fn v13_directory_pins_only(self) -> bool {
        self.at_least((12, 19, 0)) && self.before((12, 20, 0))
    }

    pub(crate) fn separate_v13_metadata(self) -> bool {
        self.major(12) && self.before((12, 22, 0))
    }

    // pnpm 12.23 started checking the injection mode of directory children
    // and accepting implicit range links in addition to file references.
    pub(crate) fn checks_directory_injection(self) -> bool {
        self.modern_or_unknown((12, 23, 0))
    }

    pub(crate) fn records_v13_settings(self) -> bool {
        self.modern_or_unknown((12, 23, 0))
    }

    /// Resolution targets can prune optional dependencies from 12.26.
    pub(crate) fn records_resolve_platforms(self) -> bool {
        self.modern_or_unknown((12, 26, 0))
    }

    /// Whether frozen checks include resolution settings (12.10).
    pub fn checks_resolution_settings(self) -> bool {
        self.modern_or_unknown((12, 10, 0))
    }

    /// Whether frozen checks verify integrityTarget (12.15).
    pub fn checks_integrity_target(self) -> bool {
        self.modern_or_unknown((12, 15, 0))
    }

    /// Whether merge checks all recorded settings rather than only peer suffix length.
    pub fn checks_all_merge_settings(self) -> bool {
        self.at_least((12, 15, 0))
    }

    /// Whether lock settings accept quoted boolean values.
    pub fn accepts_quoted_lock_booleans(self) -> bool {
        self.version.is_none() || self.major_at_least(12)
    }

    /// Whether pnpmfile checksum hashes a list of local hooks (10.13).
    pub fn combined_hook_checksum(self) -> Option<bool> {
        self.version.map(|_| self.at_least((10, 13, 0)))
    }

    /// Whether package-extension dependency ordering is normalized by the runner.
    pub fn sorts_extension_dependencies(self) -> bool {
        self.major_at_least(12)
    }

    /// pnpm's own compatibility extensions applied to workspace projects by this release.
    pub fn workspace_pnpm_compat_extensions(self) -> &'static [(String, crate::Value)] {
        use node_semver::Identifier::{AlphaNumeric, Numeric};
        use std::sync::LazyLock;

        // Upstream pnpm/crates/package-manager/src/pnpm_compat_package_extensions.json,
        // from v12.0.0 and v12.0.0-rc.7. The JS release uses the same stable rules.
        static STABLE: LazyLock<Vec<(String, crate::Value)>> = LazyLock::new(|| {
            serde_json::from_str(include_str!("pnpm_compat/stable.json"))
                .expect("bundled pnpm extensions")
        });
        static RC7: LazyLock<Vec<(String, crate::Value)>> = LazyLock::new(|| {
            serde_json::from_str(include_str!("pnpm_compat/rc7.json"))
                .expect("bundled pnpm prerelease extensions")
        });
        if self.major(12) && self.before((12, 0, 0)) {
            return match self.version.expect("known pnpm 12 runner").pre_release() {
                [AlphaNumeric(channel), Numeric(7..=9)] if channel == "rc" => &RC7,
                [AlphaNumeric(channel), Numeric(2..)] if channel == "rc" => &STABLE,
                _ => &[],
            };
        }
        if (self.major(11) && self.at_least((11, 21, 0)) && self.before((11, 28, 1)))
            || (self.major(12) && self.before((12, 8, 0)))
        {
            &STABLE
        } else {
            &[]
        }
    }

    /// Encoding of extension checksums.
    pub fn extension_checksum(self) -> ExtensionChecksum {
        if self.version.is_some() && !self.major_at_least(10) {
            ExtensionChecksum::Md5
        } else {
            ExtensionChecksum::Sha256
        }
    }

    /// Detailed patch entries and strict selector validation arrived in 12.30.
    pub(crate) fn structured_patches(self) -> bool {
        self.major(12) && self.at_least((12, 30, 0))
    }

    /// A grouped or per-patch unused policy can request removal from pnpm 12.31.
    /// An unpinned workspace can declare this policy explicitly.
    pub fn prunes_unused_rules(self) -> bool {
        self.version.is_none() || self.major(12) && self.at_least((12, 31, 0))
    }

    /// Encoding of patch records.
    pub fn patch_encoding(self) -> PatchEncoding {
        use node_semver::Identifier::{AlphaNumeric, Numeric};

        match self.version {
            Some(v) if v.major() < 10 => PatchEncoding::Md5Base32WithPath,
            // 11.0.0-alpha.14 dropped the path. The 11.0.0 dev builds
            // were published before that change, despite their semver ordering.
            Some(v)
                if (v.major(), v.minor(), v.patch()) == (11, 0, 0)
                    && matches!(v.pre_release(), [AlphaNumeric(channel), Numeric(n)]
                    if channel == "dev" || (channel == "alpha" && *n < 14)) =>
            {
                PatchEncoding::Sha256WithPath
            }
            Some(v) if v.major() >= 11 => PatchEncoding::Sha256,
            _ => PatchEncoding::Sha256WithPath,
        }
    }

    /// Encoding of linked peer identifiers.
    pub fn linked_peer_encoding(self) -> LinkedPeerEncoding {
        if self.major_at_least(11) {
            LinkedPeerEncoding::Path
        } else {
            LinkedPeerEncoding::Filename
        }
    }

    /// devEngines.packageManager is used by the modern runner; unknown input
    /// retains the legacy inference behavior.
    pub fn reads_dev_engines(self) -> bool {
        self.version.is_none() || self.major_at_least(11)
    }

    /// Exact recorded runner selection requires a separate executable pin in
    /// pnpm 6.17.1–11.x.
    pub fn requires_separate_executable(self) -> bool {
        self.version
            .is_some_and(|v| ((6, 17, 1)..(12, 0, 0)).contains(&(v.major(), v.minor(), v.patch())))
    }

    /// Whether lock settings record injected workspace packages.
    pub fn records_injected_workspace_packages(self) -> bool {
        self.version.is_none() || self.major_at_least(10)
    }

    /// pnpm #16457 fixed missing dependenciesMeta on link-only projects.
    pub(crate) fn may_omit_link_only_metadata(self) -> bool {
        self.before((11, 28, 4))
    }

    /// Whether lock settings record missing peer types.
    pub fn records_missing_peer_types(self) -> bool {
        self.version.is_none() || self.major_at_least(12)
    }

    // Configuration and rule families introduced independently of v9 format.
    /// Includes can delegate workspace configuration to other files (12.15).
    pub fn workspace_config_includes(self) -> bool {
        self.modern_or_unknown((12, 15, 0))
    }

    /// Dependency-group and package-name pattern selectors (12.17, #5391).
    pub fn extended_override_selectors(self) -> bool {
        self.modern_or_unknown((12, 17, 0))
    }

    /// An empty override selector range can require convergent pins (11.13).
    pub fn convergence_overrides(self) -> bool {
        self.at_least((11, 13, 0))
    }

    /// Newer runners use strict range-subset ranking (11.28.13 / 12.22).
    /// Upstream: <https://github.com/pnpm/pnpm/pull/18071>.
    pub fn subset_override_precedence(self) -> bool {
        self.backported((11, 28, 13), (12, 22, 0))
    }

    /// Whether workspace YAML uses the structured package-map form (12.24).
    /// Upstream: <https://github.com/pnpm/pnpm/pull/18438>.
    pub fn grouped_package_maps(self) -> bool {
        self.modern_or_unknown((12, 24, 0))
    }

    /// Default minimum publication age, in minutes.
    pub fn default_minimum_release_age(self) -> u64 {
        if self.major_at_least(11) { 1440 } else { 0 }
    }

    /// pnpm 12.8.2 ranks earlier releases in the target major (including
    /// prereleases) before moving a filtered `latest` to a lower major.
    pub fn prefers_same_major_tag_fallback(self) -> bool {
        self.major(12) && self.at_least((12, 8, 2))
    }

    /// Whether a fixed reference timestamp is available (12.23).
    /// Upstream: <https://github.com/pnpm/pnpm/releases/tag/v12.23.0>.
    pub fn reference_time(self) -> bool {
        self.modern_or_unknown((12, 23, 0))
    }

    // Configuration input source limits and workspace discovery.
    /// Whether legacy root manifest and project npmrc settings apply.
    pub fn legacy_settings(self) -> bool {
        self.version.is_none_or(|v| v.major() < 11)
    }

    /// Whether the project workspace YAML can supply the default registry.
    pub fn workspace_yaml_registry(self) -> bool {
        self.modern_or_unknown((11, 10, 0))
    }

    /// Workspace YAML input policy, with the narrow 10.5 transition.
    pub fn workspace_settings(self) -> WorkspaceSettingsPolicy {
        if self.before((10, 5, 0)) {
            WorkspaceSettingsPolicy::MembershipAndCatalogs
        } else if self.before((10, 6, 0)) {
            WorkspaceSettingsPolicy::LegacySettings
        } else {
            WorkspaceSettingsPolicy::GeneralSettings
        }
    }

    /// A nonempty workspace file requires an explicit packages key before 10.5.
    pub fn requires_workspace_packages_key(self) -> bool {
        self.before((10, 5, 0))
    }

    /// 10.5.0 briefly masked YAML overrides with an empty root map.
    pub fn masks_yaml_overrides(self) -> bool {
        self.version == Some(&Version::from((10, 5, 0)))
    }

    /// Root manifest keys that the legacy runner's settings extractor accepts.
    pub fn legacy_manifest_setting(self, name: &str) -> bool {
        match name {
            "allowedDeprecatedVersions"
            | "allowNonAppliedPatches"
            | "overrides"
            | "neverBuiltDependencies"
            | "onlyBuiltDependencies"
            | "onlyBuiltDependenciesFile"
            | "packageExtensions"
            | "ignoredOptionalDependencies"
            | "peerDependencyRules"
            | "supportedArchitectures" => true,
            // v10.6.0 briefly omitted manifest patches; v10.6.1 restored them.
            "patchedDependencies" => self.version != Some(&Version::from((10, 6, 0))),
            "configDependencies" | "ignoredBuiltDependencies" => self.at_least((10, 5, 0)),
            "allowUnusedPatches" | "ignorePatchFailures" => self.at_least((10, 7, 0)),
            "auditConfig" => self.at_least((10, 8, 0)),
            "executionEnv" | "updateConfig" => self.at_least((10, 11, 0)),
            "allowBuilds" => self.at_least((10, 26, 0)),
            "requiredScripts" => self.at_least((10, 28, 0)),
            _ => false,
        }
    }

    /// Legacy project npmrc resolver options supported at this release.
    pub fn legacy_npmrc_flag(self, flag: &str) -> bool {
        self.version.is_none()
            || match flag {
                "dedupe-peers" => self.at_least((10, 33, 0)),
                "inject-workspace-packages" => self.major_at_least(10),
                "project-scoped-optional-peers" => false,
                _ => true,
            }
    }

    /// Whether the old npmrc accepts a configured peer suffix limit.
    pub fn npmrc_peer_suffix_limit(self) -> bool {
        self.modern_or_unknown((9, 3, 0))
    }

    /// Glob and walker behavior with the tinyglobby boundary.
    pub fn workspace_glob(self) -> WorkspaceGlobPolicy {
        if self.before((10, 6, 0)) {
            WorkspaceGlobPolicy::FastGlob
        } else if self.version.is_some_and(|v| v.major() < 12) {
            WorkspaceGlobPolicy::TinyGlobby
        } else {
            WorkspaceGlobPolicy::Native
        }
    }

    /// Whether tinyglobby retraces literal path components (10.11.1).
    pub fn glob_retraces_paths(self) -> bool {
        self.at_least((10, 11, 1))
    }

    /// Whether native glob depth counting includes separators inside character classes.
    pub fn glob_counts_class_separators(self) -> bool {
        self.at_least((12, 15, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn prerelease_major_families_keep_their_minor_release_boundaries() {
        let native: Version = "12.0.0-rc.1".parse().unwrap();
        let profile = RunnerSemantics::for_version(Some(&native));
        assert!(profile.native_resolver());
        assert_eq!(profile.range_grammar(), RangeGrammar::Native);
        assert_eq!(profile.linked_peer_encoding(), LinkedPeerEncoding::Path);
        assert_eq!(profile.workspace_glob(), WorkspaceGlobPolicy::Native);
        let before: Version = "12.17.0-rc.1".parse().unwrap();
        let profile = RunnerSemantics::for_version(Some(&before));
        assert_eq!(
            profile.peer_override(),
            PeerOverridePolicy::PromoteWithMetadata
        );
        assert!(profile.promotes_over_optional());
        let backport: Version = "11.28.7-rc.1".parse().unwrap();
        let profile = RunnerSemantics::for_version(Some(&backport));
        assert_eq!(profile.peer_override(), PeerOverridePolicy::Promote);
    }

    #[test]
    fn release_boundaries_are_independent_and_keep_unversioned_defaults() {
        for (runner, workspace, glob, grammar) in [
            (
                "9.15.9",
                WorkspaceSettingsPolicy::MembershipAndCatalogs,
                WorkspaceGlobPolicy::FastGlob,
                RangeGrammar::Npm,
            ),
            (
                "10.4.0",
                WorkspaceSettingsPolicy::MembershipAndCatalogs,
                WorkspaceGlobPolicy::FastGlob,
                RangeGrammar::Npm,
            ),
            (
                "10.5.0",
                WorkspaceSettingsPolicy::LegacySettings,
                WorkspaceGlobPolicy::FastGlob,
                RangeGrammar::Npm,
            ),
            (
                "10.6.0",
                WorkspaceSettingsPolicy::GeneralSettings,
                WorkspaceGlobPolicy::TinyGlobby,
                RangeGrammar::Npm,
            ),
            (
                "11.28.12",
                WorkspaceSettingsPolicy::GeneralSettings,
                WorkspaceGlobPolicy::TinyGlobby,
                RangeGrammar::Npm,
            ),
            (
                "12.0.0",
                WorkspaceSettingsPolicy::GeneralSettings,
                WorkspaceGlobPolicy::Native,
                RangeGrammar::Native,
            ),
        ] {
            let version = Version::from_str(runner).unwrap();
            let policy = RunnerSemantics::for_version(Some(&version));
            assert_eq!(policy.workspace_settings(), workspace, "{runner}");
            assert_eq!(policy.workspace_glob(), glob, "{runner}");
            assert_eq!(policy.range_grammar(), grammar, "{runner}");
        }
        for (runner, peer, removes_metadata, project_scope) in [
            ("11.28.5", PeerOverridePolicy::Promote, false, false),
            ("11.28.6", PeerOverridePolicy::Promote, true, false),
            (
                "11.28.7",
                PeerOverridePolicy::PromoteWithMetadata,
                true,
                false,
            ),
            (
                "11.28.12",
                PeerOverridePolicy::PromoteWithMetadata,
                true,
                true,
            ),
            ("12.10.0", PeerOverridePolicy::Promote, false, false),
            ("12.11.0", PeerOverridePolicy::Promote, true, false),
            (
                "12.15.0",
                PeerOverridePolicy::PromoteWithMetadata,
                true,
                false,
            ),
            ("12.17.0", PeerOverridePolicy::KeepOriginalPeer, true, false),
            ("12.19.0", PeerOverridePolicy::KeepOriginalPeer, true, true),
        ] {
            let version = Version::from_str(runner).unwrap();
            let policy = RunnerSemantics::for_version(Some(&version));
            assert_eq!(policy.peer_override(), peer, "{runner}");
            assert_eq!(policy.removes_metadata_only_peers(), removes_metadata);
            assert_eq!(policy.project_scoped_optional_peers(), project_scope);
        }
        for (runner, subset, reference, grouped) in [
            ("11.28.12", false, false, false),
            ("11.28.13", true, false, false),
            ("12.21.0", false, false, false),
            ("12.22.0", true, false, false),
            ("12.23.0", true, true, false),
            ("12.24.0", true, true, true),
        ] {
            let version = Version::from_str(runner).unwrap();
            let policy = RunnerSemantics::for_version(Some(&version));
            assert_eq!(policy.subset_override_precedence(), subset);
            assert_eq!(policy.reference_time(), reference);
            assert_eq!(policy.grouped_package_maps(), grouped);
        }
        let unversioned = RunnerSemantics::for_version(None);
        assert_eq!(unversioned.range_grammar(), RangeGrammar::Native);
        assert_eq!(
            unversioned.peer_override(),
            PeerOverridePolicy::PromoteWithMetadata
        );
        assert_eq!(
            unversioned.workspace_settings(),
            WorkspaceSettingsPolicy::GeneralSettings
        );
        assert_eq!(unversioned.workspace_glob(), WorkspaceGlobPolicy::Native);
        assert!(!unversioned.native_resolver());
        assert!(!unversioned.subset_override_precedence());
        assert!(unversioned.reference_time());
    }
}
