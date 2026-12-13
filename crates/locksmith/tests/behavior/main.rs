mod graph_contracts;
mod lockfile_v13;
mod scoped_updates;
mod source_preservation;
mod three_way_conflicts;

use locksmith::{ConflictKind, DocumentKind, Lockfile, LockfileError, Value};
use serde_json::json;

fn lock(value: Value) -> Lockfile {
    Lockfile::parse(&serde_json::to_string(&value).unwrap()).unwrap()
}

fn graph(importers: Value, snapshots: Value) -> Value {
    let mut packages = serde_json::Map::new();
    for key in snapshots.as_object().unwrap().keys() {
        packages.insert(
            key.split('(').next().unwrap().into(),
            json!({"resolution": {"integrity": "sha512-test"}}),
        );
    }
    json!({"lockfileVersion":"9.0", "importers":importers, "packages": packages, "snapshots":snapshots})
}

fn dep(version: &str) -> Value {
    json!({"specifier":version.split('(').next().unwrap(),"version":version})
}

fn conflicts(error: LockfileError) -> Vec<locksmith::Conflict> {
    match error {
        LockfileError::Conflicts(conflicts) => conflicts,
        other => panic!("expected conflicts, got {other}"),
    }
}

#[test]
fn public_library_types_are_send_and_sync() {
    use locksmith::{
        Conflict, ContextualMerge, ConvergeOptions, DependencyClosure, Disposition,
        ExtensionChecksum, ExternalLink, FormatOptions, Inspection, InspectionSummary, LinkSource,
        LinkedPeerEncoding, LockSettings, LockedRelease, ManifestChange, MergeContext, MergeInput,
        MergeTarget, OptionalPeerScope, OverrideTieBreak, PackageInstances, PatchEncoding,
        PeerBinding, PeerGroup, PeerIssue, PeerRequirement, PeerRules, PeerStatus,
        PeerVersionMatching, RegistryMetadata, RegistryRequest, RepairContext, RepairInput,
        ResolutionSettings, UnknownReason, ValidateOptions, ValidationIssue, WorkspaceConfig,
    };

    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<(
        Lockfile,
        LockfileError,
        DocumentKind,
        Conflict,
        ConflictKind,
        ValidationIssue,
        ValidateOptions,
        FormatOptions,
    )>();
    assert_send_sync::<(
        MergeInput<'static>,
        ContextualMerge<'static>,
        MergeContext<'static>,
        MergeTarget,
        RepairInput,
        RepairContext<'static>,
        ConvergeOptions<'static>,
        ManifestChange<'static>,
    )>();
    assert_send_sync::<(
        WorkspaceConfig,
        LockSettings,
        ResolutionSettings,
        LinkedPeerEncoding,
        OverrideTieBreak,
        OptionalPeerScope,
        PatchEncoding,
        ExtensionChecksum,
        RegistryRequest,
        RegistryMetadata,
    )>();
    assert_send_sync::<(
        PeerRules,
        PeerIssue,
        PeerVersionMatching,
        PeerStatus,
        Disposition,
        UnknownReason,
        PeerRequirement,
        PeerBinding,
        PeerGroup,
    )>();
    assert_send_sync::<(
        Inspection,
        InspectionSummary,
        ExternalLink,
        LinkSource,
        PackageInstances,
        LockedRelease,
        DependencyClosure,
    )>();
    #[cfg(feature = "bench-profile")]
    assert_send_sync::<locksmith::profile::Span>();
}
