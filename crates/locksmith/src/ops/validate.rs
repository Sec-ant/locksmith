//! Frozen workspace checks with optional evidence for transitive overrides.
use crate::{
    Lockfile, LockfileError, RegistryMetadata, ValidateOptions, Value, WorkspaceConfig, resolve,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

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
    pub lockfile_dir: Option<&'a Path>,
    /// Published declarations for disambiguating range-specific file overrides.
    pub registry: Option<&'a RegistryMetadata>,
}

impl Lockfile {
    /// Check the graph and compare its importers against the complete set of
    /// workspace manifests and configured patch files, keyed by declared path.
    /// External members are paths inside the workspace whose symlinks lead outside the root.
    /// If hooks apply, supply their effective manifests and the hook checksum
    /// or contents in `config`. For a range pinned to a directory outside the
    /// member set, `read_linked` supplies its manifest,
    /// `None` for an absent directory, or an error for unreadable inputs.
    ///
    /// Use [`Self::validate_workspace_with`] when a local override requires
    /// the lockfile directory or an original publication.
    ///
    /// # Errors
    /// Invalid graph records, workspace declarations, settings and patches return errors. Errors from
    /// `read_linked` are propagated when validation needs a linked manifest.
    pub fn validate_workspace(
        &self,
        manifests: &BTreeMap<String, Value>,
        external_members: &BTreeSet<String>,
        config: &WorkspaceConfig,
        patches: &BTreeMap<String, String>,
        options: ValidateOptions,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<(), LockfileError> {
        self.validate_workspace_with(
            &WorkspaceValidation {
                manifests,
                external_members,
                configuration: config,
                patches,
                lockfile_dir: None,
                registry: None,
            },
            options,
            read_linked,
        )
    }

    /// Check the workspace using supplied path and publication evidence.
    /// Only competing local overrides can require a published declaration.
    ///
    /// # Errors
    /// Returns the errors from [`Self::validate_workspace`], or an invalid document
    /// error if the supplied lockfile directory is relative.
    pub fn validate_workspace_with(
        &self,
        workspace: &WorkspaceValidation<'_>,
        options: ValidateOptions,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<(), LockfileError> {
        let document = self.check_workspace_inputs(
            workspace.manifests,
            workspace.external_members,
            workspace.configuration,
            workspace.patches,
            options,
            read_linked,
        )?;
        resolve::metadata::check_transitive_file_overrides(
            document,
            workspace.configuration,
            workspace.registry,
            workspace.lockfile_dir,
            Some(workspace.patches),
        )
    }
}
