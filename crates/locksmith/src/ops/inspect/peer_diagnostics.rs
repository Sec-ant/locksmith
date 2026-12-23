//! Pure peer diagnostics, separate from graph construction and acceptance.

use crate::peer::range;
use crate::{Lockfile, PeerIssue, PeerRules, Value, model::graph, model::pin};
pub(super) use range::PeerRange;
use range::{Disposition, PeerStatus, PeerVersionMatching, UnknownReason};
use std::collections::BTreeMap;

/// Inspect peer requirements without changing the lockfile or accepting/rejecting
/// it. A lockfile containing only an environment document has no workspace peers.
/// Workspace manifests, keyed by importer path, supply versions for linked peers.
/// Without that data, linked peer versions remain unresolved diagnostics.
#[must_use]
pub fn inspect_peers(
    lockfile: &Lockfile,
    rules: &PeerRules,
    workspace_manifests: Option<&BTreeMap<String, Value>>,
) -> Vec<PeerIssue> {
    let mut issues: Vec<_> = scan(lockfile, rules, workspace_manifests)
        .into_iter()
        .filter(|record| record.disposition != Disposition::Accepted)
        .map(|record| record.issue)
        .collect();
    issues.sort();
    issues
}

pub(super) struct Record {
    pub(super) issue: PeerIssue,
    pub(super) status: PeerStatus,
    pub(super) reason: Option<UnknownReason>,
    pub(super) disposition: Disposition,
    pub(super) provider: String,
    pub(super) version: Option<String>,
    pub(super) exception: Option<String>,
}

pub(super) fn scan(
    lock: &Lockfile,
    rules: &PeerRules,
    manifests: Option<&BTreeMap<String, Value>>,
) -> Vec<Record> {
    let Some(doc) = lock.project() else {
        return Vec::new();
    };
    let manifest = |path: &str| manifests.and_then(|members| members.get(path));
    let packages = graph::section(doc, "packages");
    let snapshots = graph::section(doc, "snapshots");
    let mut ranges = BTreeMap::new();
    let mut records = Vec::new();
    for (key, body) in snapshots.into_iter().flatten() {
        let Some(package) = packages.and_then(|p| p.get(pin::package_key(key))) else {
            continue;
        };
        for (name, declaration) in graph::section(package, "peerDependencies")
            .into_iter()
            .flatten()
        {
            let Some(wanted) = declaration.as_str() else {
                continue;
            };
            let binding = graph::dependency(body, name).map(|(_, r)| r);
            if binding.is_none() && package["peerDependenciesMeta"][name]["optional"] == true {
                continue;
            }
            let provider = match binding {
                Some(pin) if pin.starts_with("link:") => {
                    let id = graph::linked_importer(".", &pin[5..]);
                    graph::PeerProvider::from_manifest(name, manifest(&id))
                }
                Some(pin) => {
                    let target = graph::snapshot_key(name, pin, snapshots);
                    packages
                        .and_then(|p| p.get_key_value(pin::package_key(&target)))
                        .map(|(id, record)| {
                            graph::PeerProvider::from_snapshot(name, id, record, manifest)
                        })
                        .unwrap_or_else(|| graph::PeerProvider::from_manifest(name, None))
                }
                None => graph::PeerProvider::from_manifest(name, None),
            };
            let parsed = provider.parsed().or_else(|| {
                (rules.version_matching == PeerVersionMatching::Pnpm12NpmRanges)
                    .then(|| pin::extended_version(provider.raw_version?))
                    .flatten()
            });
            let (mut status, mut disposition, mut reason) = if binding.is_none() {
                (PeerStatus::Missing, Disposition::Rejected, None)
            } else if let Some(v) = provider.version(parsed.as_ref()) {
                let range = ranges
                    .entry(wanted)
                    .or_insert_with(|| PeerRange::new(wanted, rules.version_matching));
                let Some(outcome) =
                    range.check_provider(wanted, v, parsed.as_ref(), provider.local_tarball)
                else {
                    continue;
                };
                outcome
            } else {
                (
                    PeerStatus::Unknown,
                    Disposition::Unknown,
                    Some(UnknownReason::ProviderVersion),
                )
            };
            let exception = rules.exception(
                pin::package_identity(pin::package_key(key), package),
                name,
                binding,
                parsed.as_ref(),
            );
            if exception.is_some() {
                status = PeerStatus::Allowed;
                disposition = match rules.version_matching {
                    PeerVersionMatching::Pnpm9 => disposition,
                    PeerVersionMatching::Unspecified if disposition != Disposition::Accepted => {
                        Disposition::Unknown
                    }
                    _ => Disposition::Accepted,
                };
                if disposition == Disposition::Accepted {
                    reason = None;
                } else if rules.version_matching == PeerVersionMatching::Unspecified {
                    reason.get_or_insert(UnknownReason::PackageManager);
                }
            }
            records.push(Record {
                issue: PeerIssue {
                    snapshot: key.clone(),
                    peer: name.clone(),
                    wanted: wanted.into(),
                    resolved: binding.map(str::to_owned),
                },
                status,
                disposition,
                reason,
                provider: provider.name.to_owned(),
                version: parsed.map(|v| v.to_string()),
                exception,
            });
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocumentKind;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn inspect_peers_skips_non_string_peer_declarations_without_panicking() {
        let doc = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {"dependencies": {"plugin": {"specifier": "1.0.0", "version": "1.0.0"}}}},
            "packages": {"plugin@1.0.0": {"resolution": {}, "peerDependencies": {"host": ["^1"]}}},
            "snapshots": {"plugin@1.0.0": {}}
        });
        let lock = Lockfile::with_documents(
            BTreeMap::from([(DocumentKind::Project, Arc::new(doc))]),
            &[],
        );
        assert!(inspect_peers(&lock, &PeerRules::default(), None).is_empty());
    }
}
