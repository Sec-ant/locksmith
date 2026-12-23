//! Decode merge inputs and their bootstrap document.
use crate::{DocumentKind, Lockfile, LockfileError, Value};
use serde_json::Map;
use std::borrow::Cow;

/// A parsed lockfile or its original YAML text.
#[derive(Clone, Copy, Debug)]
pub enum MergeInput<'a> {
    /// Reuse an already parsed lockfile.
    Parsed(&'a Lockfile),
    /// Parse the supplied YAML as part of the merge.
    Yaml(&'a str),
}

impl<'a> MergeInput<'a> {
    pub(crate) fn bootstrap(self) -> (Option<Cow<'a, Lockfile>>, Vec<String>) {
        match self {
            Self::Parsed(lock) => (Some(Cow::Borrowed(lock)), Vec::new()),
            Self::Yaml(text) => Lockfile::bootstrap_document(text)
                .map(|(lock, duplicates)| (Some(Cow::Owned(lock)), duplicates))
                .unwrap_or_default(),
        }
    }

    /// Read the recorded runner from the bootstrap document, including recoverable YAML inputs.
    #[must_use]
    pub fn recorded_pnpm_version(self) -> Option<node_semver::Version> {
        self.bootstrap()
            .0
            .as_deref()
            .and_then(Lockfile::recorded_pnpm_version)
    }

    /// Return explicitly declared tarballs whose matching bootstrap release omits its URL.
    /// Adapters need registry settings only for these packages.
    #[must_use]
    pub fn implicit_config_tarballs(self, declarations: &Map<String, Value>) -> Vec<&str> {
        let (lock, _) = self.bootstrap();
        let Some(env) = lock.as_deref().and_then(Lockfile::environment) else {
            return Vec::new();
        };
        let Some(entries) = env["importers"]["."]["configDependencies"].as_object() else {
            return Vec::new();
        };
        if declarations.len() != entries.len() {
            return Vec::new();
        }
        declarations
            .iter()
            .filter_map(|(name, dep)| {
                dep.get("tarball")?.as_str()?;
                let (version, integrity) = dep.get("integrity")?.as_str()?.split_once('+')?;
                let resolution = crate::model::config::locked_config_resolution(
                    env,
                    name,
                    entries.get(name)?,
                    version,
                    integrity,
                )?;
                resolution.get("tarball").is_none().then_some(name.as_str())
            })
            .collect()
    }
}

impl<'a> From<&'a Lockfile> for MergeInput<'a> {
    fn from(lock: &'a Lockfile) -> Self {
        Self::Parsed(lock)
    }
}

impl<'a> From<&'a str> for MergeInput<'a> {
    fn from(text: &'a str) -> Self {
        Self::Yaml(text)
    }
}

use super::MAX_COMBINATIONS;

impl Lockfile {
    /// Read the bootstrap document even when snapshot keys repeat or the project document is invalid.
    pub(crate) fn bootstrap_document(text: &str) -> Option<(Lockfile, Vec<String>)> {
        // Ordinary project-only lockfiles need no preliminary parse. Quoted
        // keys can also spell a bootstrap field using escapes.
        if !text.contains("\n---")
            && !text.contains("configDependencies")
            && !text.contains("packageManagerDependencies")
            && !text.contains('\\')
        {
            return None;
        }
        let bootstrap = Lockfile::first_document_slice(text)?;
        let (lock, alternatives) = Self::parse_merge_candidate(bootstrap).ok()?;
        lock.environment().is_some().then_some((lock, alternatives))
    }

    // Snapshot alternatives are resolved during the merge. Other input errors are final.
    pub(crate) fn parse_merge_candidate(
        text: &str,
    ) -> Result<(Lockfile, Vec<String>), LockfileError> {
        let mut alternatives = Vec::new();
        let lock = match Lockfile::parse(text) {
            Err(LockfileError::Parse(_)) => {
                Lockfile::parse_with_alternatives(text, None, MAX_COMBINATIONS, |kind, key, _| {
                    if kind == DocumentKind::Environment {
                        alternatives.push(key);
                    }
                })
            }
            result => result,
        }?;
        Ok((lock, alternatives))
    }
}
