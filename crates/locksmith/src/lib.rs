//! Merge pnpm lockfiles, repair a committed graph or converge an installed candidate.
//!
//! [`merge`] accepts the ancestor and both branch locks. Pass `None` for a three-way
//! comparison or `Some(&context)` to select records using the final workspace settings
//! and manifests. [`converge`] retains changes required by manifest and workspace edits and
//! restores unrelated baseline pins. [`repair`] fixes broken records against final workspace inputs.
//! Call [`Lockfile::validate`] (with [`ValidateOptions`]) to check graph references, orphan records,
//! and canonical formatting, [`Lockfile::to_yaml`] (with [`FormatOptions`]) to render YAML, and
//! [`inspect`] for peer bindings, workspace reachability and package instances.
//!
//! Supports pnpm lockfile formats 9.0 and 13.0. Each document declares
//! its own format, so a v9 bootstrap can precede a v13 workspace graph.
//! Both expose the same importer and snapshot model through [`Lockfile`].
//! The library performs no filesystem, network, Git, or package-manager operations.
//!
//! ```
//! use locksmith::{Lockfile, merge};
//!
//! let base = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {app: {}}\n")?;
//! let ours = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {app: {}, lib: {}}\n")?;
//! let merged = merge(&base, &ours, &base, None)?;
//! assert!(merged.project().unwrap()["importers"].get("lib").is_some());
//! # Ok::<(), locksmith::LockfileError>(())
//! ```

#![warn(missing_docs, missing_debug_implementations)]

#[cfg(feature = "bench-profile")]
#[doc(hidden)]
pub mod profile;

mod lockfile;
mod model;
mod ops;
mod peer;
mod resolve;
mod yaml;

pub use lockfile::{FormatOptions, Lockfile, MergeInput, ValidateOptions, WorkspaceValidation};
pub use model::config::{
    ExtensionChecksum, LinkedPeerEncoding, LockSettings, OptionalPeerScope, OverrideTieBreak,
    PatchEncoding, PeerOverridePolicy, PeerRules, PeerVersionMatching, RangeGrammar,
    ResolutionSettings, RunnerSemantics, WorkspaceConfig, WorkspaceGlobPolicy,
    WorkspaceSettingsPolicy, pnpmfile_paths, workspace_file_path,
};
pub use model::error::{Conflict, ConflictKind, LockfileError, PeerIssue, ValidationIssue};
pub use model::graph::{DependencyClosure, same_snapshot};
pub use model::manifest::root_override;
pub use model::merge_context::{MergeContext, MergeTarget};
pub use model::pin::package_key;
pub use model::registry::{DependencyRange, DependencyVersion, RegistryMetadata, RegistryRequest};
pub use model::schema::DocumentKind;
pub use model::workspace_links::FileRoots;
pub use node_semver::Version;
pub use ops::converge::{
    ConvergeDecision, ConvergeDelta, ConvergeGroup, ConvergeOptions, ConvergePlan, ConvergeReport,
    ConvergeStrategy, Convergence, DecisionKind, ManifestChange, converge, converge_in,
    converge_in_with_read_package,
};
pub use ops::inspect::{
    ExternalLink, Inspection, InspectionSummary, LinkSource, LockedRelease, PackageInstances,
    PeerBinding, PeerGroup, PeerRequirement, inspect, inspect_peers,
};
pub use ops::merge::{ContextualMerge, merge};
pub use ops::repair::{RepairContext, RepairInput, repair};
pub use peer::range::{Disposition, PeerStatus, UnknownReason};
pub use resolve::FoldPublicationCheck;
pub use serde_json::{Map, Value};
