//! Evidence for reusing already-transformed publications across Git revisions.
use std::{borrow::Borrow, cell::OnceCell};

use locksmith::WorkspaceConfig;
use serde_json::Value;

use super::independence::{JsonInputs, publication_inputs};
use crate::{Result, git};

pub(crate) struct ParentInputs<'a> {
    target: &'a WorkspaceConfig,
    inputs: OnceCell<Option<JsonInputs>>,
}

impl<'a> ParentInputs<'a> {
    pub fn new(target: &'a WorkspaceConfig) -> Self {
        Self {
            target,
            inputs: OnceCell::new(),
        }
    }

    /// Load a parent configuration only when it can still witness the target.
    pub fn witness<T: Borrow<WorkspaceConfig>>(
        &self,
        recorded: Option<&Value>,
        revision: &str,
        target_tree: &str,
        lock_path: &str,
        load: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        // pnpm excludes global hooks from the recorded hash. For multiple
        // local hooks the hash does not attest to their execution order.
        let Some(target_hook) = &self.target.resolution.pnpmfile_checksum else {
            return Ok(None);
        };
        if self.target.pnpm_version.is_none()
            || self
                .target
                .resolution
                .parameters
                .contains_key("globalPnpmfile")
            || !self.target.matches_pnpmfile(recorded)
        {
            return Ok(None);
        }
        let source = load()?;
        let config = source.borrow();
        let Some(files) = config
            .resolution
            .pnpmfile_checksum
            .as_ref()
            .filter(|hook| hook.is_object())
        else {
            return Ok(None);
        };
        if config.pnpm_version != self.target.pnpm_version
            || config.resolution.parameters.contains_key("globalPnpmfile")
        {
            return Ok(None);
        }
        let matches = match target_hook {
            Value::Object(_) => target_hook == files,
            // An explicit effective context can carry just the digest. The Git
            // parent's local source must authenticate against that same digest.
            Value::String(_) => config.matches_pnpmfile(recorded),
            _ => false,
        };
        if !matches {
            return Ok(None);
        }
        let files = files.as_object().expect("source hook files");
        let Some((path, body)) = files.iter().next().filter(|_| files.len() == 1) else {
            return Ok(None);
        };
        let Some(body) = body.as_str().filter(|_| path.ends_with(".cjs")) else {
            return Ok(None);
        };
        let Some(inputs) = self.inputs.get_or_init(|| publication_inputs(body)) else {
            return Ok(None);
        };
        if inputs.is_empty() {
            return Ok(Some(source));
        }
        // Resolve literal JSON reads only when Git proves they are ordinary files.
        // A link or a missing file could load a different JS module instead.
        if !git::same_non_lock_files(revision, target_tree, lock_path)? {
            return Ok(None);
        }
        let prefix = lock_path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let hook = crate::workspace::repo_relative(prefix, path, prefix.split('/').count())?;
        let mut blobs = git::Blobs::open(&[], &[])?;
        if !plain_blob(&mut blobs, revision, &hook)? {
            return Ok(None);
        }
        let dir = hook.rsplit_once('/').map_or("", |(p, _)| p);
        for (file, key) in inputs {
            let path = if dir.is_empty() {
                file.clone()
            } else {
                format!("{dir}/{file}")
            };
            if !plain_blob(&mut blobs, revision, &path)? {
                return Ok(None);
            }
            let Some(body) = blobs.read_limit(revision, &path, super::MAX_HOOK_BYTES)? else {
                return Ok(None);
            };
            let data: Value = serde_json::from_str(&body)?;
            if !data
                .get(key)
                .is_some_and(|v| !v.is_array() && !v.is_object())
            {
                return Ok(None);
            }
        }
        Ok(Some(source))
    }
}

fn plain_blob(blobs: &mut git::Blobs, revision: &str, path: &str) -> Result<bool> {
    Ok(blobs
        .linked_object(revision, "", path)?
        .is_some_and(|e| e.kind == git::ObjectKind::Blob && e.links == 0))
}
