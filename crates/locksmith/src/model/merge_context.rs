//! Final workspace inputs and the tie break for compatible branch pins.
use crate::{LockfileError, Value};
use std::collections::BTreeMap;

pub(crate) enum ThreeWay<T> {
    Agreed(T),
    Conflict,
}

// For optional fields an agreed None is a deletion, distinct from conflict.
pub(crate) fn choose<T: PartialEq>(base: T, ours: T, theirs: T) -> ThreeWay<T> {
    if ours == theirs || theirs == base {
        ThreeWay::Agreed(ours)
    } else if ours == base {
        ThreeWay::Agreed(theirs)
    } else {
        ThreeWay::Conflict
    }
}

/// The preferred branch when several locked candidates are equally suitable.
///
/// Each dependency is selected separately. This preference applies to ties
/// throughout the merge, so a single result can contain pins from both branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeTarget {
    /// Prefer the first branch over the second for equally suitable pins.
    Ours,
    /// Prefer the second branch over the first for equally suitable pins.
    Theirs,
}

impl std::str::FromStr for MergeTarget {
    type Err = LockfileError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl MergeTarget {
    /// Canonical lowercase identifier (`"ours"` or `"theirs"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ours => "ours",
            Self::Theirs => "theirs",
        }
    }

    /// Parse a canonical merge target (`"ours"` or `"theirs"`).
    ///
    /// # Errors
    /// Returns [`LockfileError::InvalidDocument`] for unknown names.
    pub fn parse(target: &str) -> Result<Self, LockfileError> {
        match target {
            "ours" => Ok(Self::Ours),
            "theirs" => Ok(Self::Theirs),
            _ => Err(LockfileError::InvalidDocument(format!(
                "unknown merge target: {target}"
            ))),
        }
    }
}

/// Final workspace intent. Configurations are normalized workspace data
/// (base, ours, theirs); `configuration` is their resolved final value.
/// Manifests contain every final workspace importer, including the root `.`.
/// Patch contents are keyed by their workspace-relative configured paths.
/// Callers expand workspace globs and read files; the library performs no I/O.
#[derive(Clone, Copy, Debug)]
pub struct MergeContext<'a> {
    /// Branch with priority when compatible pins tie.
    pub target: MergeTarget,
    /// Effective workspace manifests after package extensions and readPackage,
    /// keyed by importer path, including `.`.
    pub manifests: &'a BTreeMap<String, Value>,
    /// Effective configurations for the common ancestor, first branch and second branch, in that order.
    pub configurations: [&'a crate::WorkspaceConfig; 3],
    /// Effective workspace configuration after merging the manifests and settings.
    pub configuration: &'a crate::WorkspaceConfig,
    /// Final patch contents keyed by their declared workspace-relative paths.
    pub patches: &'a BTreeMap<String, String>,
    /// Published release data supplied by the caller. Locked graphs take precedence.
    pub registry: Option<&'a crate::RegistryMetadata>,
}
