//! Evidence for reusing already-transformed publications across Git revisions.
use std::{borrow::Borrow, cell::OnceCell};

use locksmith::WorkspaceConfig;
use serde_json::Value;

use super::independence::repository_independent;
use crate::{Result, git};

pub(crate) struct ParentInputs<'a> {
    target: &'a WorkspaceConfig,
    independent: OnceCell<bool>,
}

impl<'a> ParentInputs<'a> {
    pub fn new(target: &'a WorkspaceConfig) -> Self {
        Self {
            target,
            independent: OnceCell::new(),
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
        if git::same_hook_inputs(revision, target_tree, lock_path)? {
            return load().map(Some);
        }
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
        if target_hook.is_object() && !self.proves(target_hook) {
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
            Value::String(_) => config.matches_pnpmfile(recorded) && self.proves(files),
            _ => false,
        };
        Ok(matches.then_some(source))
    }

    fn proves(&self, files: &Value) -> bool {
        let Some(files) = files.as_object().filter(|files| files.len() == 1) else {
            return false;
        };
        let (path, source) = files.iter().next().expect("one local pnpmfile");
        path.ends_with(".cjs")
            && source
                .as_str()
                .is_some_and(|s| *self.independent.get_or_init(|| repository_independent(s)))
    }
}
