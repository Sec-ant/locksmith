//! Parsed lockfile documents, preservation of source text and validation.
mod input;
pub use input::MergeInput;

/// Maximum number of candidate graphs examined for duplicate snapshots in a merge.
pub(crate) const MAX_COMBINATIONS: usize = 16;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{
    DocumentKind, LockfileError, Value, WorkspaceConfig,
    model::graph,
    model::manifest,
    model::patch,
    model::pin,
    model::schema,
    yaml::edit,
    yaml::source::{Source, SourceRole},
    yaml::v13,
};

/// Validation options for [`Lockfile::validate`] and [`Lockfile::validate_workspace`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ValidateOptions {
    /// Fail if any `snapshots` or `packages` records are unreachable from `importers`.
    pub no_orphans: bool,
    /// Fail if key ordering or YAML formatting diverges from the document format’s canonical output
    /// (preserving `overrides` internal key order).
    /// The exact two-document separator from older releases of `locksmith` is also accepted.
    pub canonical: bool,
    /// Optional target pnpm major version (e.g. `Some(9)` uses pnpm 9 importer
    /// key order; `None` uses the workspace/bootstrap version or defaults to pnpm 10–12).
    pub pnpm_major: Option<u64>,
}

/// Effective workspace inputs for [`Lockfile::validate_workspace_with`].
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceValidation<'a> {
    /// Final package manifests keyed by importer path.
    pub manifests: &'a BTreeMap<String, Value>,
    /// Workspace members whose symlinks lead outside the root.
    pub external_members: &'a BTreeSet<String>,
    /// Effective settings for the selected pnpm release.
    pub configuration: &'a WorkspaceConfig,
    /// Patch contents keyed by declared path.
    pub patches: &'a BTreeMap<String, String>,
    /// Absolute lockfile directory for comparing absolute and relative file overrides.
    pub lockfile_dir: Option<&'a std::path::Path>,
    /// Published declarations for disambiguating range-specific file overrides.
    pub registry: Option<&'a crate::RegistryMetadata>,
}

/// Output formatting options for [`Lockfile::to_yaml`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FormatOptions {
    /// Render in the document format’s canonical key order and YAML formatting
    /// (preserving `overrides` internal key order).
    pub canonical: bool,
    /// Optional target pnpm major version (e.g. `Some(9)` uses pnpm 9 importer
    /// key order; `None` defaults to pnpm 10–12 unless recorded in the bootstrap).
    pub pnpm_major: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct ReaderPolicy {
    patches: patch::RangePolicy,
    pnpm9: bool,
}

impl From<&node_semver::Version> for ReaderPolicy {
    fn from(version: &node_semver::Version) -> Self {
        Self {
            patches: patch::RangePolicy::for_version(Some(version)),
            pnpm9: version.major() == 9,
        }
    }
}

/// A snapshot without bound peers clears any previous selection at that key.
pub(crate) type PeerUpdates = Vec<(String, Option<graph::InstancePeers>)>;

/// An immutable, parsed lockfile. Unknown metadata fields are retained.
#[derive(Debug, Clone)]
pub struct Lockfile {
    documents: BTreeMap<DocumentKind, Arc<Value>>,
    sources: Vec<Arc<Source>>,
    bindings: v13::Bindings,
    preserve_baseline: bool,
    pnpm_override: Option<ReaderPolicy>,
    // A runner change can detach the project to rekey snapshots without
    // changing its source encoding. A project edit ends that association.
    rekeyed_from: Option<Arc<Value>>,
}

/// A checked lockfile with a required project graph. Configuration-dependent
/// project operations cannot accidentally consume only an environment document.
#[derive(Clone, Copy)]
pub(crate) struct CheckedProjectLockfile<'doc, 'cfg> {
    lockfile: &'doc Lockfile,
    project: graph::CheckedGraph<'doc, 'cfg>,
}

impl<'doc, 'cfg> CheckedProjectLockfile<'doc, 'cfg> {
    pub(crate) fn lockfile(&self) -> &'doc Lockfile {
        self.lockfile
    }

    pub(crate) fn project(&self) -> graph::CheckedGraph<'doc, 'cfg> {
        self.project
    }
}

/// Parse an owned YAML document, reusing its text buffer for source blocks.
impl TryFrom<String> for Lockfile {
    type Error = LockfileError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse_for_pnpm(text, None)
    }
}

impl std::str::FromStr for Lockfile {
    type Err = LockfileError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl Lockfile {
    /// Parse YAML, rejecting duplicate keys and unsupported format versions.
    ///
    /// Graph validation is separate: [`Self::validate`] checks all references.
    /// Scoped operations can ignore unrelated, stale records in a candidate.
    ///
    /// # Errors
    /// Returns an error for invalid YAML, duplicate keys, unsupported versions or malformed lockfile structures.
    pub fn parse(text: &str) -> Result<Self, LockfileError> {
        Self::parse_for_pnpm(text, None)
    }

    /// Decode using an exact pnpm release, or the bootstrap pin when omitted.
    /// Compact v13 documents need this choice before deriving snapshot keys.
    ///
    /// # Errors
    /// Returns the same input errors as [`Self::parse`], including conflicting
    /// patch rules under the selected pnpm release.
    pub fn parse_for_pnpm(
        text: impl Into<String>,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        Self::read(text.into(), version, SourceRole::Current)
    }

    /// Decode a convergence baseline that shares the candidate's runner.
    /// An older bootstrap pin can explain link-only v13 catalog shorthand,
    /// while patch bindings still use the selected runner. For an explicit
    /// baseline configuration use [`Self::parse_for_pnpm`] with its own version.
    ///
    /// # Errors
    /// Returns the same input errors as [`Self::parse_for_pnpm`] for unsupported
    /// or malformed records, including unresolved registry catalog entries.
    pub fn parse_convergence_baseline(
        text: impl Into<String>,
        version: &node_semver::Version,
    ) -> Result<Self, LockfileError> {
        Self::read(text.into(), Some(version), SourceRole::Baseline)
    }

    fn read(
        text: String,
        version: Option<&node_semver::Version>,
        role: SourceRole,
    ) -> Result<Self, LockfileError> {
        let pnpm_override = version.map(ReaderPolicy::from);
        let source = Arc::new(Source::parse(
            text,
            pnpm_override.map(|p| p.patches).unwrap_or_default(),
            role,
        )?);
        Ok(Self {
            documents: source.documents.clone(),
            bindings: v13::Bindings::from_sources(std::slice::from_ref(&source)),
            sources: vec![source],
            pnpm_override,
            rekeyed_from: None,
            preserve_baseline: false,
        })
    }

    /// Borrow the workspace graph, if the lock contains a project document.
    /// Both formats expose importers, packages and peer-qualified snapshots.
    /// Use [`Self::to_yaml`] to get the original on-disk format.
    #[must_use]
    pub fn project(&self) -> Option<&Value> {
        self.document(DocumentKind::Project)
    }

    /// Borrow the package-manager bootstrap graph when present.
    #[must_use]
    pub fn environment(&self) -> Option<&Value> {
        self.document(DocumentKind::Environment)
    }

    /// Borrow the parsed document of the requested kind.
    #[must_use]
    pub fn document(&self, kind: DocumentKind) -> Option<&Value> {
        self.documents.get(&kind).map(AsRef::as_ref)
    }

    pub(crate) fn raw_graph(&self, kind: DocumentKind) -> Option<graph::RawGraph<'_>> {
        self.document(kind)
            .map(|document| self.raw_graph_for(document, kind))
    }

    /// Check a changed document under the same reader policy as its source.
    pub(crate) fn raw_graph_for<'doc>(
        &self,
        document: &'doc Value,
        kind: DocumentKind,
    ) -> graph::RawGraph<'doc> {
        graph::RawGraph::new(document, kind).with_patch_policy(self.patch_policy())
    }

    pub(crate) fn checked_graph<'doc, 'cfg>(
        &'doc self,
        kind: DocumentKind,
        config: Option<&'cfg WorkspaceConfig>,
    ) -> Result<graph::CheckedGraph<'doc, 'cfg>, LockfileError> {
        self.raw_graph(kind)
            .ok_or_else(|| LockfileError::InvalidDocument(format!("missing {kind} document")))?
            .check(config)
            .map_err(LockfileError::InvalidGraph)
    }

    /// Package-manager version recorded in pnpm's bootstrap document, when present.
    #[must_use]
    pub fn recorded_pnpm_version(&self) -> Option<node_semver::Version> {
        self.environment()
            .and_then(crate::model::config::bootstrap_version)
    }

    /// Check the original v13 catalog encoding when reusing a parsed input.
    /// A migration can instead use [`Self::with_pnpm_version`] to render the
    /// normalized graph in the destination format.
    ///
    /// # Errors
    /// Returns an error when this runner requires an explicit catalog version.
    pub fn check_source_catalogs(
        &self,
        version: &node_semver::Version,
    ) -> Result<(), LockfileError> {
        let policy = patch::RangePolicy::for_version(Some(version));
        for (&kind, doc) in &self.documents {
            let original = match kind {
                DocumentKind::Project => self.rekeyed_from.as_ref().unwrap_or(doc),
                DocumentKind::Environment => doc,
            };
            for source in &self.sources {
                if let Some(path) = source.incompatible_catalog(kind, policy)
                    && source
                        .documents
                        .get(&kind)
                        .is_some_and(|raw| Arc::ptr_eq(raw, original))
                {
                    return Err(LockfileError::InvalidDocument(format!(
                        "lockfile 13.0: missing version for {path}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Apply the same catalog and patch rules as [`Self::parse_convergence_baseline`]
    /// to a parsed baseline. A prior reader override is not a bootstrap pin.
    ///
    /// # Errors
    /// Returns an error for unsupported catalog shorthand or invalid patch bindings.
    pub fn with_baseline_pnpm_version(
        self,
        version: &node_semver::Version,
    ) -> Result<Self, LockfileError> {
        if patch::RangePolicy::for_version(self.recorded_pnpm_version().as_ref())
            != patch::RangePolicy::Native
        {
            self.check_source_catalogs(version)?;
        }
        self.with_pnpm_version(version)
    }

    /// Select the runner for standalone graph checks, dependency closures and
    /// canonical ordering. The bootstrap document and its recorded pin are unchanged.
    /// Compact v13 references derive their patch binding from the selected runner.
    ///
    /// # Errors
    /// Returns an error if the selected patch policy produces invalid v13 references.
    pub fn with_pnpm_version(
        mut self,
        version: &node_semver::Version,
    ) -> Result<Self, LockfileError> {
        let policy = ReaderPolicy::from(version);
        if self.needs_patch_rekey(policy.patches) {
            let kind = DocumentKind::Project;
            let doc = self.documents.get_mut(&kind).expect("v13 project");
            if self.rekeyed_from.is_none() && doc.get("catalogs").is_some() {
                self.rekeyed_from = self
                    .sources
                    .iter()
                    .filter_map(|source| source.documents.get(&kind))
                    .find(|raw| Arc::ptr_eq(raw, doc))
                    .cloned();
            }
            self.bindings.rekey(
                kind,
                Arc::make_mut(doc),
                policy.patches,
                v13::duplicate_snapshot,
            )?;
        }
        self.pnpm_override = Some(policy);
        Ok(self)
    }

    pub(crate) fn has_versioned_selectors(&self) -> bool {
        self.project().is_some_and(|doc| {
            doc.get("patchedDependencies").is_some()
                || (doc.get("catalogs").is_some() && schema::is_v13(doc))
        })
    }

    /// The selected runner controls compact patch bindings and whether
    /// a linked catalog can reuse its original shorthand.
    pub(crate) fn for_workspace(
        &self,
        config: Option<&WorkspaceConfig>,
    ) -> Result<std::borrow::Cow<'_, Self>, LockfileError> {
        if let Some(version) = config.and_then(|c| c.pnpm_version.as_ref())
            && self.has_versioned_selectors()
            && self.patch_policy() != patch::RangePolicy::for_version(Some(version))
        {
            return self
                .clone()
                .with_pnpm_version(version)
                .map(std::borrow::Cow::Owned);
        }
        Ok(std::borrow::Cow::Borrowed(self))
    }

    fn needs_patch_rekey(&self, policy: patch::RangePolicy) -> bool {
        self.project()
            .is_some_and(|doc| schema::is_v13(doc) && doc.get("patchedDependencies").is_some())
            && self.patch_policy() != policy
    }

    pub(crate) fn graph_policy<'cfg>(
        &self,
        workspace: Option<&'cfg WorkspaceConfig>,
    ) -> graph::Policy<'cfg> {
        graph::Policy {
            workspace,
            patches: self.patch_policy().with_config(workspace),
        }
    }

    pub(crate) fn merged_patch_policy(&self, environment: Option<&Value>) -> patch::RangePolicy {
        match self.pnpm_override {
            Some(policy) => policy.patches,
            None => patch::RangePolicy::for_version(
                environment
                    .and_then(crate::model::config::bootstrap_version)
                    .as_ref(),
            ),
        }
    }

    fn patch_policy(&self) -> patch::RangePolicy {
        if self.has_versioned_selectors() {
            self.merged_patch_policy(self.environment())
        } else {
            patch::RangePolicy::Unspecified
        }
    }

    fn canonical_pnpm9(&self, major: Option<u64>) -> bool {
        if let Some(major) = major {
            return major == 9;
        }
        self.pnpm_override.map_or_else(
            || self.recorded_pnpm_version().is_some_and(|v| v.major() == 9),
            |policy| policy.pnpm9,
        )
    }

    /// An absent group means the lock does not manage the package manager itself.
    pub(crate) fn matches_pnpm_manager(
        &self,
        manager: &crate::model::manifest::PnpmManager<'_>,
    ) -> Option<bool> {
        let pins = self.environment()?["importers"]["."].get("packageManagerDependencies")?;
        Some(pins.as_object().is_some_and(|pins| {
            let Some(version) = pins.get("pnpm").and_then(|pin| pin["version"].as_str()) else {
                return false;
            };
            let Ok(resolved) = version.parse::<node_semver::Version>() else {
                return false;
            };
            // pnpm 6.17.1–11.x require the separate executable pin. pnpm 12 can retain it.
            if manager.requires_pin
                && crate::RunnerSemantics::for_version(Some(&resolved))
                    .requires_separate_executable()
                && !pins.contains_key("@pnpm/exe")
            {
                return false;
            }
            manager
                .specifier
                .parse::<node_semver::Range>()
                .is_ok_and(|range| resolved.satisfies_with_prerelease(&range, true))
                && pins.iter().all(|(name, pin)| {
                    matches!(name.as_str(), "pnpm" | "@pnpm/exe")
                        && pin["version"] == version
                        && pin["specifier"]
                            .as_str()
                            .and_then(|spec| spec.parse::<node_semver::Range>().ok())
                            .is_some_and(|range| resolved.satisfies_with_prerelease(&range, true))
                })
        }))
    }

    pub(crate) fn check_package_manager(
        &self,
        root: &Value,
        config: Option<&crate::WorkspaceConfig>,
    ) -> Result<(), LockfileError> {
        if let crate::model::manifest::ManagerPolicy::Declared(manager) =
            crate::model::manifest::ManagerPolicy::for_workspace(
                Some(root),
                config,
                self.recorded_pnpm_version().as_ref(),
            )
            && (!self
                .matches_pnpm_manager(&manager)
                .unwrap_or(!manager.requires_pin)
                || (manager.requires_pin
                    && config
                        .and_then(|cfg| cfg.pnpm_version.as_ref())
                        .zip(self.recorded_pnpm_version().as_ref())
                        .is_some_and(|(runner, recorded)| runner != recorded)))
        {
            return Err(crate::model::error::missing(
                &["importers", ".", "packageManagerDependencies", "pnpm"],
                format!(
                    "bootstrap graph does not match the declared pnpm@{}",
                    manager.specifier
                ),
            ));
        }
        Ok(())
    }

    /// Local manifest paths needed to determine peer versions for links and file directories.
    #[must_use]
    pub fn linked_peer_projects(&self) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        let Some(doc) = self.project() else {
            return ids;
        };
        let snapshots = graph::section(doc, "snapshots");
        for (key, snapshot) in snapshots.into_iter().flatten() {
            let package = &doc["packages"][pin::package_key(key)];
            for (name, _) in graph::section(package, "peerDependencies")
                .into_iter()
                .flatten()
            {
                let Some((_, raw)) = graph::dependency(snapshot, name) else {
                    continue;
                };
                if let Some(path) = raw.strip_prefix("link:") {
                    ids.insert(graph::linked_importer(".", path));
                } else if pin::file_pin(name, raw).is_some() {
                    let target = graph::snapshot_key(name, raw, snapshots);
                    if let Some(path) =
                        graph::unversioned_directory(&doc["packages"][pin::package_key(&target)])
                    {
                        ids.insert(graph::linked_importer(".", path));
                    }
                }
            }
        }
        ids
    }

    /// Inspect a project's full dependency closure, including distinct peer
    /// instances. Catalog policy is checked separately by [`Self::validate`].
    ///
    /// # Errors
    /// Returns an error if the project or importer is missing or a reachable dependency has an invalid reference.
    pub fn dependency_closure(
        &self,
        importer: &str,
    ) -> Result<crate::DependencyClosure, LockfileError> {
        let raw = self
            .raw_graph(DocumentKind::Project)
            .ok_or_else(|| LockfileError::InvalidDocument("missing project document".into()))?;
        raw.closure(&BTreeSet::from([importer.into()]))
    }

    /// Inspect dependencies reachable from all project importers in a single traversal.
    ///
    /// # Errors
    /// Returns an error if the project is missing or a reachable dependency has an invalid reference.
    pub fn workspace_closure(&self) -> Result<crate::DependencyClosure, LockfileError> {
        let raw = self
            .raw_graph(DocumentKind::Project)
            .ok_or_else(|| LockfileError::InvalidDocument("missing project document".into()))?;
        raw.closure(&graph::keys(raw.document(), "importers"))
    }

    /// Check all importer and snapshot edges, package records and catalog pins.
    /// Local `link:` references may refer to directories outside the workspace.
    ///
    /// # Examples
    /// ```
    /// use locksmith::{Lockfile, ValidateOptions};
    ///
    /// let lock = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}\n")?;
    /// lock.validate(ValidateOptions::default())?;
    /// # Ok::<(), locksmith::LockfileError>(())
    /// ```
    ///
    /// # Errors
    /// Returns [`LockfileError::InvalidGraph`] with the paths of invalid records or references.
    pub fn validate(&self, options: ValidateOptions) -> Result<(), LockfileError> {
        self.validate_with_options(None, options)
    }

    pub(crate) fn check_workspace_inputs(
        &self,
        inputs: &WorkspaceValidation<'_>,
        options: ValidateOptions,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<&Value, LockfileError> {
        let WorkspaceValidation {
            manifests,
            external_members,
            configuration: config,
            patches,
            lockfile_dir,
            ..
        } = *inputs;
        let checked = self.checked_project_with_options(Some(config), options)?;
        let document = checked.project().document();
        if !config.matches_config_dependencies(self.environment()) {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "configDependencies differ from the bootstrap lockfile",
            ));
        }
        if let Some(root) = manifests.get(".") {
            self.check_package_manager(root, Some(config))?;
        }
        let recorded = config.read_lock_settings(document)?;
        if recorded != config.recorded_settings() {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "dependency settings differ",
            ));
        }
        config.check_recorded_settings(document)?;
        if let Some(field) = config.frozen_settings_mismatch(document) {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                format!("settings/{field} differs"),
            ));
        }
        if let Some(catalogs) = document.get("catalogs") {
            for (catalog, entries) in catalogs.as_object().ok_or_else(|| {
                crate::model::manifest::mismatch(".", "workspace", "catalogs must be a mapping")
            })? {
                for (name, record) in entries.as_object().ok_or_else(|| {
                    crate::model::manifest::mismatch(
                        ".",
                        "workspace",
                        format!("catalogs/{catalog} must be a mapping"),
                    )
                })? {
                    let configured = config.catalogs.get(catalog).and_then(|c| c.get(name));
                    if !configured.is_some_and(|spec| record["specifier"] == spec.as_str()) {
                        return Err(crate::model::manifest::mismatch(
                            ".",
                            "workspace",
                            format!("catalogs/{catalog}/{name} specifier differs"),
                        ));
                    }
                }
            }
        }
        if !patch::matches_workspace(document, config, patches)? {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "patchedDependencies differs",
            ));
        }
        if !crate::model::checksum::extensions_match(
            config,
            document.get("packageExtensionsChecksum"),
        ) {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "packageExtensionsChecksum differs",
            ));
        }
        if !config.matches_pnpmfile(document.get("pnpmfileChecksum")) {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "pnpmfileChecksum differs",
            ));
        }
        if !config.ignored_optional_dependencies_match(document)? {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "ignoredOptionalDependencies differs",
            ));
        }
        let effective = manifest::effective_overrides(config, manifests.get("."))?;
        let recorded_overrides = schema::rule_map(document, "overrides");
        if !schema::same_ordered_mapping(effective.as_ref(), recorded_overrides) {
            return Err(crate::model::manifest::mismatch(
                ".",
                "workspace",
                "overrides differ",
            ));
        }
        let overrides = crate::model::manifest::Overrides::for_frozen_workspace(document, config);
        for id in graph::section(document, "importers")
            .into_iter()
            .flat_map(|m| m.keys())
        {
            if !manifests.contains_key(id) {
                crate::model::manifest::check(&overrides, id, None, "workspace")?;
            }
        }
        let workspace = crate::model::workspace_links::FrozenWorkspace::new(
            manifests,
            config,
            document,
            external_members,
            Some(&read_linked),
        );
        for (id, manifest) in manifests {
            crate::model::manifest::check_manifest(
                &overrides,
                id,
                Some(manifest),
                "workspace",
                crate::model::manifest::ManifestCheck::Frozen(&workspace),
            )?;
        }
        if schema::is_v13(document) {
            workspace.check_directories(
                document,
                &overrides,
                lockfile_dir,
                self.peer_selections(DocumentKind::Project),
            )?;
        }
        Ok(document)
    }

    pub(crate) fn validate_with_config(
        &self,
        config: Option<&crate::WorkspaceConfig>,
    ) -> Result<(), LockfileError> {
        self.validate_with_options(config, ValidateOptions::default())
    }

    pub(crate) fn checked_project_with_config<'doc, 'cfg>(
        &'doc self,
        config: Option<&'cfg WorkspaceConfig>,
    ) -> Result<CheckedProjectLockfile<'doc, 'cfg>, LockfileError> {
        self.checked_project_with_options(config, ValidateOptions::default())
    }

    fn checked_project_with_options<'doc, 'cfg>(
        &'doc self,
        config: Option<&'cfg WorkspaceConfig>,
        options: ValidateOptions,
    ) -> Result<CheckedProjectLockfile<'doc, 'cfg>, LockfileError> {
        let project = self
            .checked_with_options(config, options)?
            .ok_or_else(|| LockfileError::InvalidDocument("missing project document".into()))?;
        Ok(CheckedProjectLockfile {
            lockfile: self,
            project,
        })
    }

    fn validate_with_options(
        &self,
        config: Option<&crate::WorkspaceConfig>,
        options: ValidateOptions,
    ) -> Result<(), LockfileError> {
        self.checked_with_options(config, options).map(|_| ())
    }

    fn checked_with_options<'doc, 'cfg>(
        &'doc self,
        config: Option<&'cfg WorkspaceConfig>,
        options: ValidateOptions,
    ) -> Result<Option<graph::CheckedGraph<'doc, 'cfg>>, LockfileError> {
        let mut checked_project = None;
        let mut issues = Vec::new();
        for (&kind, document) in &self.documents {
            let raw = self.raw_graph_for(document, kind);
            match raw.check(config) {
                Ok(graph) => {
                    if options.no_orphans {
                        issues.extend(graph.orphan_issues());
                    }
                    if kind == DocumentKind::Project {
                        checked_project = Some(graph);
                    }
                }
                Err(invalid) => {
                    issues.extend(invalid);
                    if options.no_orphans {
                        // Preserve the aggregate diagnostics of raw validation.
                        issues.extend(raw.orphan_issues());
                    }
                }
            }
        }
        if options.canonical {
            let pnpm_major = options
                .pnpm_major
                .or_else(|| config.and_then(|cfg| cfg.pnpm_version.as_ref().map(|v| v.major())));
            let pnpm9 = self.canonical_pnpm9(pnpm_major);
            let mut order_issues = Vec::new();
            for (&kind, document) in &self.documents {
                if !schema::is_v13(document) {
                    order_issues.extend(crate::yaml::format::validate_order(document, kind, pnpm9));
                }
            }
            let has_order_issues = !order_issues.is_empty();
            let order_kinds: BTreeSet<_> = order_issues.iter().map(|i| i.document).collect();
            issues.extend(order_issues);
            let current = self.to_yaml(FormatOptions::default())?;
            let (canonical, separator) = self.render_canonical(pnpm9)?;
            // Older releases omitted this one presentation newline between documents.
            if current != canonical
                && !separator.is_some_and(|at| {
                    current.strip_prefix(&canonical[..at]) == Some(&canonical[at + 1..])
                })
            {
                let current_ranges = crate::yaml::document_ranges(&current);
                let canonical_ranges = crate::yaml::document_ranges(&canonical);
                let mut attributed = false;
                if current_ranges.len() == self.documents.len()
                    && canonical_ranges.len() == self.documents.len()
                {
                    for ((&kind, _), (cur_r, can_r)) in self
                        .documents
                        .iter()
                        .zip(current_ranges.iter().zip(canonical_ranges.iter()))
                    {
                        let cur_doc = &current[cur_r.clone()];
                        let can_doc = &canonical[can_r.clone()];
                        if cur_doc != can_doc {
                            if cur_doc.replace("\r\n", "\n") == can_doc {
                                issues.push(crate::model::error::issue(
                                    kind,
                                    &[],
                                    "non-canonical line endings (expected LF)",
                                ));
                                attributed = true;
                            } else if !order_kinds.contains(&kind) {
                                issues.push(crate::model::error::issue(
                                    kind,
                                    &[],
                                    "YAML formatting is not canonical",
                                ));
                                attributed = true;
                            }
                        }
                    }
                }
                if !attributed {
                    let first_kind = *self
                        .documents
                        .keys()
                        .next()
                        .unwrap_or(&DocumentKind::Project);
                    if current.replace("\r\n", "\n") == canonical {
                        issues.push(crate::model::error::issue(
                            first_kind,
                            &[],
                            "non-canonical line endings (expected LF)",
                        ));
                    } else if !has_order_issues {
                        issues.push(crate::model::error::issue(
                            first_kind,
                            &[],
                            "YAML formatting is not canonical",
                        ));
                    }
                }
            }
        }
        if issues.is_empty() {
            Ok(checked_project)
        } else {
            issues.sort_by(|a, b| {
                a.document
                    .cmp(&b.document)
                    .then_with(|| a.path.cmp(&b.path))
                    .then_with(|| a.message.cmp(&b.message))
            });
            issues.dedup();
            Err(LockfileError::InvalidGraph(issues))
        }
    }

    fn render_canonical(&self, pnpm9: bool) -> Result<(String, Option<usize>), LockfileError> {
        let mut output = String::with_capacity(self.sources.first().map_or(0, |s| s.text.len()));
        let mut separator = None;
        for (&kind, document) in &self.documents {
            if kind == DocumentKind::Environment || !output.is_empty() {
                output.push_str("---\n");
            }
            let start = output.len();
            if schema::is_v13(document) {
                v13::render(
                    document,
                    kind,
                    &self.sources,
                    &self.bindings,
                    self.patch_policy(),
                    &mut output,
                )?;
            } else {
                crate::yaml::format::render_document(document, &mut output, pnpm9);
            }
            if kind == DocumentKind::Environment
                && self.project().is_some()
                && !output.ends_with("\n\n")
            {
                separator = Some(output.len());
                output.push('\n');
            }
            // A trailing keep-chomp scalar owns its newlines at this boundary.
            crate::yaml::verify::verify_document(
                &output[start..],
                document,
                kind,
                &self.bindings,
                self.patch_policy(),
            )?;
        }
        Ok((output, separator))
    }

    /// Render YAML, reusing unchanged pnpm sections and individual entry blocks
    /// by default, or emitting the document format’s canonical output when
    /// [`FormatOptions::canonical`] is set.
    ///
    /// With default options, an unchanged input is returned byte for byte,
    /// including CRLF and comments. Output is verified with a streaming
    /// comparison against the existing data, without building another document tree.
    ///
    /// # Errors
    /// Serialization errors and discrepancies between emitted YAML and the intended graph are reported.
    pub fn to_yaml(&self, options: FormatOptions) -> Result<String, LockfileError> {
        if options.canonical {
            let pnpm9 = self.canonical_pnpm9(options.pnpm_major);
            return self.render_canonical(pnpm9).map(|(output, _)| output);
        }
        let policy = self.patch_policy();
        for (i, source) in self.sources.iter().enumerate() {
            // Both whole-source reuse paths require a compatible catalog encoding.
            if self
                .documents
                .keys()
                .any(|&kind| source.incompatible_catalog(kind, policy).is_some())
            {
                continue;
            }
            if source.documents.len() == self.documents.len()
                && self.documents.iter().all(|(kind, document)| {
                    self.bindings.matches(*kind, document, source)
                        && source.documents.get(kind).is_some_and(|orig| {
                            Arc::ptr_eq(document, orig)
                                || (document == orig
                                    && schema::same_override_order(document, orig)
                                    && {
                                        let keep_importer_order = self.preserve_baseline
                                            && crate::yaml::source::importer_order(
                                                &self.sources,
                                                *kind,
                                                document,
                                            )
                                            .is_some();
                                        crate::yaml::SECTIONS.into_iter().chain(["catalogs"]).all(
                                            |section| {
                                                source.reusable_field(
                                                    *kind,
                                                    section,
                                                    self.preserve_baseline && i == 0,
                                                    keep_importer_order,
                                                )
                                            },
                                        )
                                    })
                        })
                })
            {
                return Ok(source.text.to_string());
            }
            // v13 carries the patch rule, not the derived instance suffix.
            // A runner override can change the expanded keys alone.
            if self.pnpm_override.is_some()
                && self.project().is_some_and(|doc| {
                    schema::is_v13(doc) && doc.get("patchedDependencies").is_some()
                })
                && self.matches_rendered_documents(&source.text)
            {
                return Ok(source.text.to_string());
            }
        }
        self.render_verified_documents()
    }

    pub(crate) fn render_verified_documents(&self) -> Result<String, LockfileError> {
        let mut output = String::with_capacity(self.sources.first().map_or(0, |s| s.text.len()));
        for (&kind, document) in &self.documents {
            let rendered = crate::yaml::source::render(
                kind,
                document,
                &self.sources,
                &self.bindings,
                self.patch_policy(),
                self.preserve_baseline,
                &mut output,
            )?;
            crate::yaml::verify::verify_document(
                rendered,
                document,
                kind,
                &self.bindings,
                self.patch_policy(),
            )?;
        }
        Ok(output)
    }

    pub(crate) fn document_arc(&self, kind: DocumentKind) -> Option<Arc<Value>> {
        self.documents.get(&kind).map(Arc::clone)
    }

    pub(crate) fn document_mut(&mut self, kind: DocumentKind) -> Option<&mut Value> {
        if kind == DocumentKind::Project {
            self.rekeyed_from = None;
        }
        self.documents.get_mut(&kind).map(Arc::make_mut)
    }

    /// Compare parsed documents, including concrete v13 peer selections and
    /// the order of overrides, while ignoring YAML presentation.
    pub fn documents_equal(&self, other: &Self) -> bool {
        self.same_document(other, DocumentKind::Project)
            && self.same_document(other, DocumentKind::Environment)
    }

    pub(crate) fn same_document(&self, other: &Self, kind: DocumentKind) -> bool {
        match (self.document(kind), other.document(kind)) {
            (Some(a), Some(b)) => {
                // A stable recovery can return a borrowed graph. Its v13
                // bindings are stored separately and still need comparison.
                (std::ptr::eq(a, b) || (a == b && schema::same_override_order(a, b)))
                    && (!schema::is_v13(a) || self.bindings.same_document(&other.bindings, kind, a))
            }
            (None, None) => true,
            _ => false,
        }
    }

    pub(crate) fn peer_selections(&self, kind: DocumentKind) -> Option<&graph::PeerSelections> {
        self.bindings.table(kind)
    }

    pub(crate) fn project_peer_selection(&self, key: &str) -> Option<&graph::InstancePeers> {
        self.peer_selections(DocumentKind::Project)?.get(key)
    }

    pub(crate) fn restore_project_peer_selections(&mut self, restored: graph::PeerSelections) {
        self.bindings.restore(DocumentKind::Project, restored);
    }

    pub(crate) fn apply_project_peer_updates(&mut self, updates: PeerUpdates) {
        self.bindings.apply(DocumentKind::Project, updates);
    }

    pub(crate) fn reconcile_forwarded_peers(&mut self, sources: [&Self; 2]) {
        let kind = DocumentKind::Project;
        let document = &self.documents[&kind];
        if schema::is_v13(document) && document["settings"]["dedupePeers"] == true {
            self.bindings.reconcile_forwarded(
                kind,
                document,
                sources.map(|source| (source.project().expect("source project"), &source.bindings)),
            );
        }
    }

    pub(crate) fn projected_peer_selections(
        &self,
        keys: &[String],
    ) -> Result<graph::PeerSelections, LockfileError> {
        v13::projected_selections(self.project().expect("assembled project"), keys.iter())
    }

    pub(crate) fn record_projected_peers(&mut self, keys: &[String]) -> Result<(), LockfileError> {
        let restored = self.projected_peer_selections(keys)?;
        self.restore_project_peer_selections(restored);
        Ok(())
    }

    pub(crate) fn adopt_project_peers<'a>(
        &mut self,
        source: &Self,
        keys: impl IntoIterator<Item = &'a String>,
    ) {
        self.bindings
            .adopt(DocumentKind::Project, &source.bindings, keys);
    }

    pub(crate) fn same_project_peers(&self, other: &Self, key: &str) -> bool {
        self.bindings
            .same_snapshot(&other.bindings, DocumentKind::Project, key)
    }

    pub(crate) fn same_adopted_path_peers(&self, other: &Self, key: &str) -> bool {
        self.same_project_peers(other, key)
            || self.bindings.same_forwarded_roles(
                &other.bindings,
                DocumentKind::Project,
                key,
                [
                    self.project().expect("assembled project"),
                    other.project().expect("source project"),
                ],
            )
    }

    pub(crate) fn into_converged<'a>(
        self,
        donor: &Self,
        selected: impl IntoIterator<Item = &'a String>,
    ) -> Self {
        let mut result = Self::with_documents(self.documents.clone(), &[&self, donor]);
        result
            .bindings
            .adopt(DocumentKind::Project, &donor.bindings, selected);
        result.preserve_baseline = true;
        result
    }

    pub(crate) fn set_preserve_baseline(&mut self, preserve: bool) {
        self.preserve_baseline = preserve;
    }

    pub(crate) fn with_environment(&self, environment: Option<Arc<Value>>, donor: &Self) -> Self {
        let mut documents = self.documents.clone();
        match environment {
            Some(env) => {
                documents.insert(DocumentKind::Environment, env);
            }
            None => {
                documents.remove(&DocumentKind::Environment);
            }
        }
        Self::with_documents(documents, &[self, donor])
    }

    pub(crate) fn parse_with_alternatives(
        text: &str,
        version: Option<&node_semver::Version>,
        max_alternatives: usize,
        alternative: impl FnMut(DocumentKind, String, Vec<Value>),
    ) -> Result<Self, LockfileError> {
        let (documents, sources) = crate::yaml::parse_with_alternatives(
            text,
            patch::RangePolicy::for_version(version),
            max_alternatives,
            alternative,
        )?;
        Ok(Self {
            preserve_baseline: false,
            pnpm_override: version.map(ReaderPolicy::from),
            rekeyed_from: None,
            documents,
            bindings: v13::Bindings::from_sources(&sources),
            sources,
        })
    }

    fn first_document_slice(text: &str) -> Option<&str> {
        let text = text.trim_start_matches('\u{feff}');
        let ranges = crate::yaml::document_ranges(text);
        ranges.first().map(|range| &text[range.clone()])
    }

    pub(crate) fn matches_rendered_documents(&self, text: &str) -> bool {
        let ranges = crate::yaml::document_ranges(text);
        self.documents.len() == ranges.len()
            && self
                .documents
                .iter()
                .zip(ranges)
                .all(|((&kind, document), range)| {
                    crate::yaml::verify::verify_document(
                        &text[range],
                        document,
                        kind,
                        &self.bindings,
                        self.patch_policy(),
                    )
                    .is_ok()
                })
    }

    pub(crate) fn set_snapshot_alternative(&mut self, kind: DocumentKind, key: &str, value: Value) {
        let document = Arc::get_mut(self.documents.get_mut(&kind).expect("candidate document"))
            .expect("recovery owns candidate documents");
        document["snapshots"][key] = value;
    }

    pub(crate) fn converged_project(&self, project: Value, candidate: &Self) -> Self {
        let mut documents = self.documents.clone();
        documents.insert(DocumentKind::Project, Arc::new(project));
        let mut result = Self::with_documents(documents, &[self, candidate]);
        result.preserve_baseline = true;
        result
    }

    pub(crate) fn installed_project(&self, project: Value, candidate: &Self) -> Self {
        let mut result = self.converged_project(project, candidate);
        let installed = candidate.project().expect("checked installed project");
        let keys = graph::section(installed, "snapshots")
            .into_iter()
            .flat_map(|entries| entries.keys());
        result
            .bindings
            .adopt(DocumentKind::Project, &candidate.bindings, keys);
        result
    }

    pub(crate) fn merge_peer_bindings(
        &mut self,
        kind: DocumentKind,
        inputs: [&Self; 3],
        assembled: bool,
    ) -> Result<bool, LockfileError> {
        if let Some(doc) = self.documents.get(&kind).filter(|doc| schema::is_v13(doc)) {
            return self.bindings.merge(
                kind,
                doc,
                inputs.map(|lock| (lock.document(kind), &lock.bindings)),
                assembled,
            );
        }
        Ok(false)
    }

    pub(crate) fn merge_assembled_peer_bindings(
        &mut self,
        inputs: [&Self; 3],
    ) -> Result<(), LockfileError> {
        let kind = DocumentKind::Project;
        if self.merge_peer_bindings(kind, inputs, true)? {
            // A three-way Below selection may change the identity of a borrowed
            // snapshot. Settle the keys before any fold uses the assembled graph.
            let policy = self.patch_policy();
            let doc = self.documents.get_mut(&kind).expect("assembled project");
            self.bindings
                .rekey(kind, Arc::make_mut(doc), policy, |key| {
                    crate::model::error::missing(
                        &["snapshots", key],
                        "merged peer bindings assign the same instance to different snapshots",
                    )
                })?;
        }
        Ok(())
    }

    pub(crate) fn rekey_merged_v13(&mut self) -> Result<(), LockfileError> {
        let policy = self.patch_policy();
        for (&kind, doc) in &mut self.documents {
            if schema::is_v13(doc) && doc.get("snapshots").is_some() {
                self.bindings
                    .rekey(kind, Arc::make_mut(doc), policy, v13::duplicate_snapshot)?;
            }
        }
        Ok(())
    }

    pub(crate) fn with_documents(
        documents: BTreeMap<DocumentKind, Arc<Value>>,
        inputs: &[&Self],
    ) -> Self {
        let mut sources = Vec::new();
        for input in inputs {
            for source in &input.sources {
                if !sources.iter().any(|existing| Arc::ptr_eq(existing, source)) {
                    sources.push(Arc::clone(source));
                }
            }
        }
        let mut bindings = v13::Bindings::default();
        let mut rekeyed_from = None;
        for (&kind, doc) in &documents {
            if !schema::is_v13(doc) {
                continue;
            }
            // The bootstrap resolver can select a complete document from a
            // different side than the one supplying the project baseline.
            if let Some(source) = inputs.iter().find(|input| {
                input
                    .documents
                    .get(&kind)
                    .is_some_and(|original| Arc::ptr_eq(original, doc))
            }) {
                bindings.inherit(kind, &source.bindings);
                if kind == DocumentKind::Project {
                    rekeyed_from = source.rekeyed_from.clone();
                }
            } else {
                for input in inputs {
                    bindings.inherit(kind, &input.bindings);
                }
            }
        }
        Self {
            documents,
            bindings,
            sources,
            preserve_baseline: false,
            pnpm_override: inputs.first().and_then(|input| input.pnpm_override),
            rekeyed_from,
        }
    }

    pub(crate) fn restore_compact_project(&mut self) -> Result<(), LockfileError> {
        let policy = self.patch_policy();
        let doc = self
            .documents
            .get_mut(&DocumentKind::Project)
            .expect("repaired project");
        self.bindings
            .repair_project(Arc::make_mut(doc), &self.sources[0], policy)
    }

    pub(crate) fn unresolved_project_edges(&self) -> &[graph::CompactReference] {
        self.sources[0].unresolved_project_edges()
    }

    pub(crate) fn parse_for_repair(
        text: &str,
        reference: Option<&Value>,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        let error = match Self::read(text.into(), version, SourceRole::Repair) {
            Err(error @ LockfileError::Parse(_)) => error,
            result => return result,
        };
        let Some(output) = edit::strip_duplicates(text, reference)? else {
            return Err(error);
        };
        Self::read(output, version, SourceRole::Repair)
    }

    pub(crate) fn edit_project(&self, after: &Value) -> Result<Self, LockfileError> {
        let source = self.sources.first().ok_or_else(|| {
            LockfileError::InvalidDocument("missing source text for project edit".into())
        })?;
        let before = self
            .project()
            .ok_or_else(|| LockfileError::InvalidDocument("missing project document".into()))?;
        if schema::is_v13(before) {
            return Ok(self.converged_project(after.clone(), self));
        }
        let output = edit::rewrite_project_text(&source.text, before, after)?;
        let mut result = Self::try_from(output)?;
        result.pnpm_override = self.pnpm_override;
        if result.project() != Some(after)
            || result.document(DocumentKind::Environment) != self.environment()
            || !schema::same_override_order(after, result.project().expect("verified project"))
        {
            return Err(LockfileError::OutputMismatch);
        }
        Ok(result)
    }
}

impl WorkspaceConfig {
    /// Whether convergence needs to reconcile the installed bootstrap graph and patch records.
    #[must_use]
    pub fn requires_bootstrap_reconciliation(
        &self,
        after: &Self,
        baseline: &Lockfile,
        candidate: &Lockfile,
    ) -> bool {
        self.changes_pnpm_version(after)
            || baseline.project().map(schema::is_v13) != candidate.project().map(schema::is_v13)
            || self.patches != after.patches
                && self.runner_semantics().prunes_unused_rules()
                && baseline
                    .project()
                    .zip(candidate.project())
                    .is_some_and(|(base, installed)| {
                        patch::removed_unused(self, after, base, installed)
                    })
            || self.config_dependencies != after.config_dependencies
            || baseline.recorded_pnpm_version() != candidate.recorded_pnpm_version()
            || !after.matches_config_dependencies(baseline.environment())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checked_lockfile_preserves_source_and_configuration_provenance() {
        let text = "# original comment\r\nlockfileVersion: '9.0'\r\nimporters: {.: {}}\r\n";
        let lock = Lockfile::parse(text).unwrap();
        let config = WorkspaceConfig::default();
        let checked = lock.checked_project_with_config(Some(&config)).unwrap();
        assert!(std::ptr::eq(checked.lockfile(), &lock));
        assert!(
            lock.checked_graph(DocumentKind::Environment, Some(&config))
                .is_err()
        );
        let project = checked.project();
        assert!(std::ptr::eq(project.document(), lock.project().unwrap()));
        assert!(std::ptr::eq(project.configuration().unwrap(), &config));
        assert!(std::ptr::eq(
            lock.checked_graph(DocumentKind::Project, Some(&config))
                .unwrap()
                .document(),
            project.document()
        ));
        assert_eq!(
            checked
                .lockfile()
                .to_yaml(FormatOptions::default())
                .unwrap(),
            text
        );
    }

    #[test]
    fn a_checked_environment_only_lock_cannot_produce_a_checked_project() {
        let lock =
            Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\n")
                .unwrap();
        lock.validate(ValidateOptions::default()).unwrap();
        let config = WorkspaceConfig::default();
        assert!(matches!(lock.checked_project_with_config(Some(&config)),
            Err(LockfileError::InvalidDocument(message)) if message == "missing project document"));
    }

    #[test]
    fn parse_for_repair_does_not_treat_environment_only_lockfile_as_project() {
        let env_only = "\
lockfileVersion: '9.0'
importers:
  .:
    configDependencies:
      cfg: 1.0.0
snapshots:
  cfg@1.0.0:
    dependencies:
      dep: 1.0.0
  cfg@1.0.0:
    dependencies:
      dep: 2.0.0
";
        let witness = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {}},
            "snapshots": {"cfg@1.0.0": {"dependencies": {"dep": "1.0.0"}}}
        });
        assert!(matches!(
            Lockfile::parse_for_repair(env_only, Some(&witness), None),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }

    #[test]
    fn edit_project_rejects_lockfile_without_source_text() {
        let doc = Arc::new(json!({"lockfileVersion": "9.0", "importers": {".": {}}}));
        let lock = Lockfile::with_documents(BTreeMap::from([(DocumentKind::Project, doc)]), &[]);
        let after = json!({"lockfileVersion": "9.0", "importers": {".": {"extra": true}}});
        assert!(matches!(
            lock.edit_project(&after),
            Err(LockfileError::InvalidDocument(_))
        ));
    }
}
