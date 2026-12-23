//! Frozen workspace checks with optional evidence for transitive overrides.
use crate::{
    Lockfile, LockfileError, ValidateOptions, Value, WorkspaceConfig, WorkspaceValidation, resolve,
};
use std::collections::{BTreeMap, BTreeSet};

impl Lockfile {
    /// Check the graph and compare its importers against the complete set of
    /// workspace manifests and configured patch files, keyed by declared path.
    /// External members are paths inside the workspace whose symlinks lead outside the root.
    /// If hooks apply, supply their effective manifests and the hook checksum
    /// or contents in `config`. For a linked range or a v13 directory package
    /// with recorded declarations outside the member set, `read_linked` supplies its manifest,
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
        let lock = self.for_workspace(Some(workspace.configuration))?;
        let document = lock.check_workspace_inputs(workspace, options, read_linked)?;
        resolve::metadata::check_transitive_file_overrides(
            document,
            workspace.configuration,
            workspace.registry,
            workspace.lockfile_dir,
            Some(workspace.patches),
        )
    }
}
