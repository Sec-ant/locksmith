//! Keep pnpm's complete peer assignments when mixing two otherwise usable
//! graphs would give one instance incompatible contents.
mod catalogs;
mod completion;
mod cycles;
pub(super) mod independent;
mod peer_groups;

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
};

use super::{ChangeSet, ConvergeOptions, ManifestChange, NativeEvidence, retained_graph};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig, model::catalog, model::config,
    model::graph, model::manifest, model::patch, model::pin, model::schema, peer, resolve,
};

pub(super) fn converge(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    evidence: Option<NativeEvidence>,
) -> Result<Lockfile, LockfileError> {
    select(baseline, candidate, inputs, after, options, evidence).map(|(result, _)| result)
}

/// Report whether the original installation passed validation intact.
/// A repaired candidate must be checked again against the assembled graph.
pub(super) fn select(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    evidence: Option<NativeEvidence>,
) -> Result<(Lockfile, bool), LockfileError> {
    with_candidate(baseline, candidate, inputs, after, options, evidence, None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Completion {
    ExactSnapshots,
    WitnessedReferences,
}

pub(super) fn from_assembled(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    assembled: &Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    completion: Completion,
) -> Result<Lockfile, LockfileError> {
    let recover = |lock: &Lockfile| {
        with_candidate(
            baseline,
            lock,
            inputs,
            after,
            options,
            None,
            Some((assembled, completion)),
        )
        .map(|(result, _)| result)
    };
    let recovered = match recover(candidate) {
        Err(
            error @ LockfileError::ManifestMismatch {
                side: "candidate", ..
            },
        ) => {
            let Some(corrected) = without_unclaimed_links(candidate, assembled, inputs, after)?
            else {
                return Err(error);
            };
            recover(&corrected)?
        }
        result => result?,
    };
    with_projected_overrides(
        assembled.project().expect("assembled project"),
        recovered,
        inputs,
        after,
    )
}

/// A mixed assignment can already have removed a workspace link that the
/// installation still lists. Use the final manifest and projected importer
/// together to preserve every other installed pin during peer recovery.
fn without_unclaimed_links(
    candidate: &Lockfile,
    assembled: &Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
) -> Result<Option<Lockfile>, LockfileError> {
    let donor = candidate.project().expect("installed project");
    let projected = assembled.project().expect("assembled project");
    let overrides = manifest::Overrides::new(donor, after);
    let mut corrected = None;
    for (id, final_manifest, selected) in inputs.manifests.iter().filter_map(|change| {
        let id = change.importer;
        Some((id, change.after?, projected["importers"].get(id)?))
    }) {
        let expected = manifest::declarations(final_manifest, &overrides, id)?;
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, pin) in graph::section(&donor["importers"][id], group)
                .into_iter()
                .flatten()
            {
                if pin["version"]
                    .as_str()
                    .is_some_and(|pin| pin.starts_with("link:"))
                    && !expected.contains_key(alias.as_str())
                    && schema::DEPENDENCY_GROUPS
                        .iter()
                        .all(|group| selected[*group].get(alias).is_none())
                {
                    let lock = corrected.get_or_insert_with(|| candidate.clone());
                    let importer = &mut lock
                        .document_mut(DocumentKind::Project)
                        .expect("installed project")["importers"][id];
                    graph::remove_from_section(importer, group, alias);
                }
            }
        }
    }
    Ok(corrected)
}

/// Keep the projected workspace's verified order of independent override
/// rules when the checked installation supplies the dependency graph.
pub(super) fn with_projected_overrides(
    staged: &Value,
    mut recovered: Lockfile,
    inputs: ChangeSet<'_>,
    config: &WorkspaceConfig,
) -> Result<Lockfile, LockfileError> {
    let installed = recovered.project().expect("checked installation");
    if config.overrides.is_some() && !schema::same_override_order(staged, installed) {
        let root = inputs.projects.manifest(".");
        if let Some(header) = super::projection::checked_overrides(installed, config, root)?
            && schema::same_ordered_mapping(staged.get("overrides"), Some(&header))
        {
            recovered
                .document_mut(DocumentKind::Project)
                .expect("checked installation")["overrides"] = header;
        }
    }
    Ok(recovered)
}

/// Planning follows reachable edges. Before copying their closures, check
/// the installation and protect records used by the baseline or selection.
pub(super) fn update_source<'a>(
    [baseline, candidate, selected]: [&'a Lockfile; 3],
    options: ConvergeOptions<'_>,
    after: &WorkspaceConfig,
) -> Result<Cow<'a, Lockfile>, LockfileError> {
    match candidate.checked_project_with_config(Some(after)) {
        Err(LockfileError::InvalidGraph(issues)) => {
            let baseline = baseline.checked_project_with_config(
                options.baseline_configuration.or(options.configuration),
            )?;
            let recovered =
                completion::discard_dangling_orphans(&baseline, candidate, Some(selected), &issues)
                    .ok_or(LockfileError::InvalidGraph(issues))?;
            recovered.checked_project_with_config(Some(after))?;
            Ok(Cow::Owned(recovered))
        }
        checked => Ok(Cow::Borrowed(checked?.lockfile())),
    }
}

fn with_candidate(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    evidence: Option<NativeEvidence>,
    assembled: Option<(&Lockfile, Completion)>,
) -> Result<(Lockfile, bool), LockfileError> {
    let recovered;
    let checked = match candidate.checked_project_with_config(Some(after)) {
        Err(LockfileError::InvalidGraph(issues)) => {
            recovered = if let Some(pruned) = completion::discard_dangling_orphans(
                baseline,
                candidate,
                assembled.map(|(lock, _)| lock),
                &issues,
            ) {
                pruned
            } else if let Some((assembled, completion)) = assembled {
                completion::complete(
                    baseline,
                    candidate,
                    assembled,
                    after,
                    inputs.hook,
                    issues,
                    completion,
                )?
            } else {
                return Err(LockfileError::InvalidGraph(issues));
            };
            recovered.checked_project_with_config(Some(after))?
        }
        checked => checked?,
    };
    let complete = std::ptr::eq(checked.lockfile(), candidate);
    let result = converge_checked(baseline, &checked, inputs, after, options, evidence)?;
    Ok((result, complete))
}

fn converge_checked(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    checked_candidate: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    inputs: ChangeSet<'_>,
    after: &WorkspaceConfig,
    options: ConvergeOptions<'_>,
    evidence: Option<NativeEvidence>,
) -> Result<Lockfile, LockfileError> {
    let no_orphans = options.no_orphans;
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("converge_installed");
    let candidate = checked_candidate.lockfile();
    let checked_base = baseline.project();
    let checked_donor = checked_candidate.project();
    let base = checked_base.document();
    let donor = checked_donor.document();
    let before = checked_base
        .configuration()
        .expect("baseline checked against workspace configuration");
    let baseline = baseline.lockfile();
    check_manifests([base, donor], inputs, before, after)?;
    let policy = config::ResolutionCompatibility::for_documents(before, after, base, donor);
    let overrides = super::projection::override_names([base, donor]);
    super::projection::check_installed_rules_with_patches(
        [base, donor],
        [before, after],
        &policy,
        &overrides,
        options.registry,
        patch::ManifestNeutralPatches::from_recorded(after, options.patches, donor),
        inputs.file_roots,
    )?;

    let mut output: Option<Value> = None;
    let mut seen = BTreeSet::new();
    // Each edit moves a retained edge to its unique baseline pin. That can
    // make a previously overlapping subtree portable on the next pass.
    let keep_native = matches!(
        evidence,
        Some(
            NativeEvidence::NodeSupport
                | NativeEvidence::LocalProvider
                | NativeEvidence::RetainedComponent
        )
    );
    loop {
        let current = output.as_ref().unwrap_or(donor);
        let mut plan = if keep_native {
            Restorations::default()
        } else {
            restorations(
                [baseline, candidate],
                current,
                inputs,
                [before, after],
                &policy,
                &overrides,
                no_orphans,
            )?
        };
        if plan.edges.is_empty() {
            plan = cycles::equivalent(base, donor, current, &policy, inputs.hook)?;
        }
        if plan.edges.is_empty() {
            break;
        }
        let current = output.get_or_insert_with(|| donor.clone());
        plan.apply(base, current);
        if no_orphans {
            graph::prune_orphans(current, DocumentKind::Project, Some(after))?;
        } else {
            graph::prune_scoped(current, DocumentKind::Project, donor, Some(after))?;
        }
        if !seen.insert(crate::model::checksum::json_sha256(current)) {
            return Err(crate::model::error::missing(
                &["snapshots"],
                "installed convergence did not reach a stable graph",
            ));
        }
    }
    if !no_orphans {
        // Preserve the same baseline-scoped records as the mixed solver.
        // Copy only if there is an actual difference from the installed graph.
        let mut project = output
            .take()
            .map_or(std::borrow::Cow::Borrowed(donor), std::borrow::Cow::Owned);
        let previous_rules = manifest::Overrides::new(base, before);
        let final_rules = manifest::Overrides::new(donor, after);
        graph::restore_baseline_orphans(&mut project, checked_base, Some(after), |key| {
            orphan_is_compatible(
                base,
                key,
                &policy,
                [&previous_rules, &final_rules],
                &overrides,
            )
        })?;
        if let std::borrow::Cow::Owned(project) = project {
            output = Some(project);
        }
    }
    match output {
        Some(project) => Ok(baseline.installed_project(project, candidate)),
        None if baseline.same_document(candidate, crate::DocumentKind::Environment) => {
            Ok(candidate.clone())
        }
        None => Ok(baseline.installed_project(donor.clone(), candidate)),
    }
}

/// Missing snapshots have only baseline evidence. An affected declaration
/// requires newly installed evidence, even when the package is unreachable.
fn orphan_is_compatible(
    base: &Value,
    key: &str,
    policy: &config::ResolutionCompatibility<'_>,
    [previous, current]: [&manifest::Overrides<'_>; 2],
    changed: &BTreeSet<&str>,
) -> bool {
    let release = pin::package_key(key);
    policy.unchanged(release)
        && pin::manifest_identity(release, &base["packages"][release]).is_some_and(
            |(parent, version)| {
                changed.iter().all(|name| {
                    current.same_applicable_rules(previous, name, parent, version)
                        || (!current.changed_group_rule(previous, name, parent, version)
                            && graph::dependency(&base["snapshots"][key], name).is_none()
                            && base["packages"][release]["peerDependencies"]
                                .get(name)
                                .is_none()
                            && base["packages"][release]["peerDependenciesMeta"]
                                .get(name)
                                .is_none()
                            && !previous
                                .relevant(name, parent, version)
                                .iter()
                                .any(|rule| rule.value == "-"))
                })
            },
        )
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod orphan_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn baseline_orphans_require_unchanged_applicable_rules() {
        let settings = json!({"packageExtensions":{"host":{"dependencies":{"leaf":"^2"}}}});
        let after =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"12.29.0".parse().unwrap()).unwrap();
        let base = json!({"packages":{"host@1.0.0":{},"other@1.0.0":{}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"other@1.0.0":{}}});
        let previous = manifest::Overrides::new(&base, &before);
        let current = manifest::Overrides::new(&base, &after);
        let policy = config::ResolutionCompatibility::new(&before, &after, &base);
        assert!(!orphan_is_compatible(
            &base,
            "host@1.0.0",
            &policy,
            [&previous, &current],
            &BTreeSet::new()
        ));
        assert!(orphan_is_compatible(
            &base,
            "other@1.0.0",
            &policy,
            [&previous, &current],
            &BTreeSet::new()
        ));
    }
    #[test]
    fn a_removed_peer_cannot_leave_metadata_in_a_baseline_orphan() {
        let base = json!({
            "packages": {
                "host@1.0.0": {"peerDependenciesMeta":{"leaf":{"optional":true}}},
                "other@1.0.0": {}
            },
            "snapshots":{"host@1.0.0":{},"other@1.0.0":{}}
        });
        let final_doc = json!({"overrides":{"host>leaf":"-"}});
        let pnpm = "12.29.0".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&base, &pnpm).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&final_doc, &pnpm).unwrap();
        let previous = manifest::Overrides::new(&base, &before);
        let current = manifest::Overrides::new(&final_doc, &after);
        let policy = config::ResolutionCompatibility::new(&before, &after, &base);
        let allows = |key| {
            orphan_is_compatible(
                &base,
                key,
                &policy,
                [&previous, &current],
                &BTreeSet::from(["leaf"]),
            )
        };
        assert!(!allows("host@1.0.0"));
        assert!(allows("other@1.0.0"));
    }
    #[test]
    fn a_baseline_pin_is_portable_only_if_the_conflicting_donor_reference_is_pruned() {
        let base = json!({
            "packages":{
                "ordinary@1.0.0":{"resolution":{"integrity":"sha512-ordinary"}},
                "nested@child@1.0.0":{"resolution":{"integrity":"sha512-child"}}
            },
            "snapshots":{
                "ordinary@1.0.0":{"dependencies":{"nested":"child@1.0.0"}},
                "nested@child@1.0.0":{}
            }
        });
        let mut donor = json!({
            "importers":{".":{}},
            "packages":{"child@1.0.0":{"resolution":{"integrity":"sha512-child"}}},
            "snapshots":{"child@1.0.0":{},"orphan@1.0.0":{"dependencies":{"nested":"child@1.0.0"}}}
        });
        let config = WorkspaceConfig::default();
        let policy = config::ResolutionCompatibility::new(&config, &config, &base);
        let blocked = |donor: &Value, no_orphans| {
            incompatible_subgraphs(
                &base,
                donor,
                &config,
                &policy,
                &BTreeSet::new(),
                no_orphans,
                |_| true,
            )
            .contains("ordinary@1.0.0")
        };
        assert!(blocked(&donor, false));
        assert!(!blocked(&donor, true));
        donor["importers"]["."]["dependencies"]["orphan"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        assert!(blocked(&donor, true));
    }
}

#[derive(Default)]
struct Restorations<'a> {
    // Only the baseline pin is borrowed. The candidate graph can be edited in place.
    edges: Vec<Edge<'a>>,
    missing: BTreeSet<String>,
    catalogs: Vec<(String, String)>,
}

type Edge<'a> = (&'static str, String, &'static str, String, &'a str);

fn restorations<'a>(
    [baseline, candidate]: [&'a Lockfile; 2],
    donor: &Value,
    inputs: ChangeSet<'_>,
    [before, after]: [&WorkspaceConfig; 2],
    policy: &config::ResolutionCompatibility<'_>,
    overrides: &BTreeSet<&str>,
    no_orphans: bool,
) -> Result<Restorations<'a>, LockfileError> {
    let base = baseline.project().expect("checked baseline project");
    let peers = peer_names([base, donor], inputs.manifests);
    let mut changed_providers: BTreeSet<String> =
        overrides.iter().map(|name| (*name).to_owned()).collect();
    for (catalog, entries) in before.catalogs.iter().chain(after.catalogs.iter()) {
        for name in entries.keys() {
            if before.catalogs.get(catalog).and_then(|m| m.get(name))
                != after.catalogs.get(catalog).and_then(|m| m.get(name))
            {
                changed_providers.insert(name.clone());
            }
        }
    }
    let mut hook_records = std::collections::HashMap::new();
    let mut plan = Restorations::default();
    let mut peer_groups = peer_groups::Groups::default();
    let mut blocked = None;
    let locks = [base, donor];
    let mut children =
        resolve::ordinary::shared::InstalledChildren::new([baseline, candidate], locks, after);
    let projects = inputs.projects;
    let mut peer_checks = resolve::required_peers::PeerChecks::new(
        candidate.project().expect("checked installation"),
        base,
        after,
        projects,
    );
    for (section, groups, shared_pass) in [
        ("importers", schema::DEPENDENCY_GROUPS.as_slice(), false),
        (
            "snapshots",
            ["dependencies", "optionalDependencies"].as_slice(),
            false,
        ),
        ("importers", schema::DEPENDENCY_GROUPS.as_slice(), true),
    ] {
        // Reconsider shared roots only after the ordinary edges have settled.
        if shared_pass {
            plan.select_catalog_releases(base, donor, after);
            if !plan.edges.is_empty() {
                return Ok(plan);
            }
        }
        for (key, new) in graph::section(donor, section).into_iter().flatten() {
            let Some(old) = base[section].get(key).filter(|old| *old != new) else {
                continue;
            };
            let root = section == "importers";
            let release = pin::package_key(key);
            if !root
                && (!base["packages"][release]["resolution"]["integrity"].is_string()
                    || !graph::same_package(
                        &base["packages"][release],
                        &donor["packages"][release],
                    )
                    || !policy.unchanged(release))
            {
                continue;
            }
            let mut providers = None;
            for &group in groups {
                for (name, entry) in graph::section(new, group).into_iter().flatten() {
                    let prev = &old[group][name];
                    let prior = if root { &prev["version"] } else { prev }.as_str();
                    let pin = if root { &entry["version"] } else { entry }.as_str();
                    let Some((prior, pin)) = prior.zip(pin).filter(|(a, b)| a != b) else {
                        continue;
                    };
                    let shared_root = root && peers.contains(name.as_str());
                    if shared_root != shared_pass
                        || overrides.contains(name.as_str())
                        || root
                            && !entry["specifier"].as_str().is_some_and(|s| {
                                if shared_root {
                                    // A peer component changes only its context. Every
                                    // member must fit the already settled catalog.
                                    catalog::accepts_pin(name, s, prior, donor, after)
                                } else {
                                    catalogs::root_pin_fits(base, donor, after, name, s, prior)
                                }
                            })
                    {
                        continue;
                    }
                    let targets = [prior, pin].map(|v| format!("{name}@{v}"));
                    if !locks.into_iter().zip(&targets).all(|(doc, k)| {
                        let release = pin::package_key(k);
                        release.rsplit_once('@').is_some_and(|(n, v)| {
                            n == name && v.parse::<node_semver::Version>().is_ok()
                        }) && doc["packages"][release]["resolution"]["integrity"].is_string()
                            && doc["snapshots"].get(k).is_some()
                            && patch::hash_in_key(k).is_none()
                    }) || !policy.unchanged(&targets[0])
                    {
                        continue;
                    }
                    let old_key = &targets[0];
                    // A catalog or override can move a reader's peer provider.
                    // Keep the installed peer context instead of restoring the
                    // baseline context of the same release.
                    if root
                        && !shared_root
                        && pin::package_key(old_key) == pin::package_key(&targets[1])
                        && resolve::peer_names(base, old_key)
                            .iter()
                            .any(|name| changed_providers.contains(name))
                    {
                        continue;
                    }
                    let pkg = pin::package_key(old_key);
                    if donor["packages"]
                        .get(pkg)
                        .is_some_and(|p| !graph::same_package(p, &base["packages"][pkg]))
                    {
                        continue;
                    }
                    if shared_root
                        && (entry["specifier"] != prev["specifier"]
                            || !peer_groups.improves(
                                [baseline, candidate],
                                donor,
                                [&targets[0], &targets[1]],
                                after,
                            ))
                    {
                        continue;
                    }
                    let ordinary = locks
                        .into_iter()
                        .zip(&targets)
                        .all(|(d, k)| retained_graph::ordinary(d, k));
                    let scoped_child = !root
                        && (!ordinary
                            || peers.contains(name.as_str())
                            || children.is_peer_alias_target(name));
                    if root && !ordinary {
                        let provider_is_installed = |side: usize, name: &str| {
                            graph::dependency(&locks[side]["snapshots"][&targets[side]], name)
                                .is_some()
                                || [baseline, candidate][side]
                                    .peer_selections(DocumentKind::Project)
                                    .and_then(|records| records.get(&targets[side]))
                                    .is_some_and(|record| record.contains_key(name))
                        };
                        if graph::section(&donor["packages"][pkg], "peerDependenciesMeta")
                            .into_iter()
                            .flatten()
                            .any(|(name, meta)| {
                                meta["optional"] == true
                                    && provider_is_installed(1, name)
                                    && !provider_is_installed(0, name)
                            })
                        {
                            continue;
                        }
                        // The prior consumer witnessed the complete old instance.
                        // Its external providers must still come from the same scope.
                        let scopes = providers.get_or_insert_with(|| {
                            locks.map(|d| {
                                let p = peer::importer_providers(
                                    &d["importers"],
                                    key,
                                    after.resolution.workspace_root_peers,
                                );
                                peer::canonical_providers(&p).into_owned()
                            })
                        });
                        let external = resolve::peer_names(base, old_key);
                        if external != resolve::peer_names(donor, &targets[1])
                            || external
                                .iter()
                                .any(|n| scopes[0].get(n) != scopes[1].get(n))
                        {
                            continue;
                        }
                    }
                    // Reject an unwitnessed child before indexing all incompatible subtrees.
                    if scoped_child
                        && !children.accepts(key, group, name, [&targets[0], &targets[1]])
                    {
                        continue;
                    }
                    let absent = donor["snapshots"].get(old_key).is_none();
                    if absent || !ordinary || scoped_child {
                        let incompatible = blocked.get_or_insert_with(|| {
                            incompatible_subgraphs(
                                base,
                                donor,
                                before,
                                policy,
                                overrides,
                                no_orphans,
                                |key| baseline.same_project_peers(candidate, key),
                            )
                        });
                        if incompatible.contains(old_key)
                            || (scoped_child
                                && !peer_checks.preserves(
                                    &targets[1],
                                    old_key,
                                    resolve::required_peers::Adopter::Parent(key),
                                ))
                        {
                            continue;
                        }
                        if root && !ordinary {
                            let compatible = if pkg == pin::package_key(&targets[1]) {
                                peer_checks.preserves(
                                    &targets[1],
                                    old_key,
                                    resolve::required_peers::Adopter::Importer(key),
                                )
                            } else {
                                resolve::compatible_peer_releases(
                                    [baseline, candidate],
                                    locks,
                                    [old_key, &targets[1]],
                                )
                            };
                            if !compatible {
                                continue;
                            }
                        }
                        // A scoped replacement recreates the baseline parent
                        // record. The target readPackage hook must also admit
                        // its ordinary declaration before the edge is committed.
                        if scoped_child
                            && let Some(hook) = inputs.hook
                            && !hook.admits(base, key)?
                        {
                            continue;
                        }
                        if absent {
                            if let Some(witness) = inputs.hook
                                && !hook_witnesses_missing_subtree(
                                    witness,
                                    base,
                                    before,
                                    donor,
                                    old_key,
                                    &mut hook_records,
                                )?
                            {
                                continue;
                            }
                            plan.missing.insert(old_key.clone());
                        }
                    } else if !retained_graph::ordinary(donor, old_key) {
                        continue;
                    }
                    let edge = (section, key.clone(), group, name.clone(), prior);
                    if shared_root {
                        peer_groups.propose(&targets, edge);
                    } else {
                        plan.edges.push(edge);
                    }
                }
            }
        }
    }
    peer_groups.finish([baseline, candidate], donor, after, inputs.hook, &mut plan)?;
    Ok(plan)
}

// Query only missing publications of a subtree already known to be portable.
fn hook_witnesses_missing_subtree<'a>(
    witness: &resolve::published::HookWitness<'_>,
    base: &'a Value,
    config: &WorkspaceConfig,
    installed: &Value,
    root: &str,
    cache: &mut std::collections::HashMap<&'a str, bool>,
) -> Result<bool, LockfileError> {
    let mut admits = |key: &'a str| -> Result<bool, LockfileError> {
        Ok(match cache.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) => *e.insert(witness.admits(base, key)?),
        })
    };
    let (root, _) = graph::section(base, "snapshots")
        .expect("baseline graph")
        .get_key_value(root)
        .expect("portable baseline subtree");
    if !admits(root)? {
        return Ok(false);
    }
    let (closure, _) = graph::closure_refs_from_edges(
        base,
        &serde_json::json!({}),
        None,
        &BTreeSet::from([root.clone()]),
        Some(config),
    )?;
    // The first lookup request is observable by the caller.
    let mut missing: Vec<_> = closure
        .into_iter()
        .map(|key| key.into_str())
        .filter(|key| *key != root && installed["snapshots"].get(*key).is_none())
        .collect();
    missing.sort_unstable();
    for key in missing {
        if !admits(key)? {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Restorations<'_> {
    fn apply(mut self, base: &Value, output: &mut Value) {
        for (section, key, group, name, pin) in self.edges {
            let dep = &mut output[section][&key][group][&name];
            if section == "importers" {
                dep["version"] = pin.into();
            } else {
                *dep = pin.into()
            }
        }
        while let Some(key) = self.missing.pop_first() {
            if output["snapshots"].get(&key).is_some() {
                continue;
            }
            let record = &base["snapshots"][&key];
            for (_, name, pin) in graph::dep_edges(record) {
                let target = graph::snapshot_key(
                    name,
                    pin.as_str().expect("validated edge"),
                    graph::section(base, "snapshots"),
                );
                if output["snapshots"].get(&target).is_none() {
                    self.missing.insert(target);
                }
            }
            let release = pin::package_key(&key);
            if output["packages"].get(release).is_none() {
                output["packages"][release] = base["packages"][release].clone();
            }
            output["snapshots"][&key] = record.clone();
        }
        for (slot, name) in self.catalogs {
            output["catalogs"][&slot][&name]["version"] =
                base["catalogs"][&slot][&name]["version"].clone();
        }
    }
}

fn check_manifests(
    [base, donor]: [&Value; 2],
    inputs: ChangeSet<'_>,
    before: &WorkspaceConfig,
    after: &WorkspaceConfig,
) -> Result<(), LockfileError> {
    let baseline_rules = manifest::Overrides::new(base, before);
    let candidate_rules = manifest::Overrides::new(donor, after);
    let mut supplied = HashSet::new();
    for change in inputs.manifests {
        if !supplied.insert(change.importer) {
            return Err(LockfileError::InvalidManifest(change.importer.into()));
        }
        super::check_baseline_manifest(&baseline_rules, change, Some(before), inputs)?;
        manifest::check(&candidate_rules, change.importer, change.after, "candidate")?;
    }
    // Importer pins can legitimately drift without a manifest change. A new
    // declaration or a different project needs the caller's manifest as evidence.
    for doc in [base, donor] {
        for id in graph::section(doc, "importers")
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
        {
            if supplied.contains(id.as_str()) {
                continue;
            }
            let [a, b] = [base, donor].map(|d| d["importers"].get(id));
            let unchanged = a.zip(b).is_some_and(|(a, b)| {
                a == b
                    || [a, b].into_iter().all(|r| {
                        r.as_object().unwrap().keys().all(|k| {
                            if schema::DEPENDENCY_GROUPS.contains(&k.as_str()) {
                                graph::section(r, k).into_iter().flatten().all(|(n, _)| {
                                    a[k][n].get("specifier") == b[k][n].get("specifier")
                                })
                            } else {
                                a.get(k) == b.get(k)
                            }
                        })
                    })
            });
            if !unchanged {
                return Err(manifest::mismatch(
                    id,
                    "candidate",
                    "include the manifest for this changed importer",
                ));
            }
        }
    }
    Ok(())
}

fn peer_names<'a>(docs: [&'a Value; 2], changes: &[ManifestChange<'a>]) -> HashSet<&'a str> {
    let mut peers = HashSet::new();
    for doc in docs {
        for (_, pkg) in graph::section(doc, "packages").into_iter().flatten() {
            peers.extend(
                graph::section(pkg, "peerDependencies")
                    .into_iter()
                    .flatten()
                    .map(|(n, _)| n.as_str()),
            );
        }
        for (_, body) in graph::section(doc, "snapshots").into_iter().flatten() {
            peers.extend(
                body["transitivePeerDependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        }
    }
    for manifest in changes.iter().flat_map(|c| [c.before, c.after]).flatten() {
        peers.extend(
            graph::section(manifest, "peerDependencies")
                .into_iter()
                .flatten()
                .map(|(n, _)| n.as_str()),
        );
    }
    peers
}

/// A baseline-only subtree can be copied intact if every reachable artifact and
/// rule still agrees. Shared snapshot keys must describe the same dependency edges.
fn incompatible_subgraphs(
    base: &Value,
    donor: &Value,
    before: &WorkspaceConfig,
    policy: &config::ResolutionCompatibility<'_>,
    changed: &BTreeSet<&str>,
    no_orphans: bool,
    same_peers: impl Fn(&str) -> bool,
) -> BTreeSet<String> {
    let removed: Vec<_> = graph::section(base, "overrides")
        .into_iter()
        .flatten()
        .filter_map(|(s, v)| {
            let (parent, child, _) = manifest::override_selector(s);
            (v == "-" && changed.contains(child))
                .then(|| parent.map(|p| manifest::OverrideParent::new(p, before)))
        })
        .collect();
    let live = no_orphans.then(|| {
        graph::reachable_snapshots_from(
            donor,
            graph::section(donor, "importers").into_iter().flatten(),
        )
    });
    let protected_names =
        graph::competing_named_targets(donor, |key| live.as_ref().is_none_or(|l| l.contains(key)));
    let snapshots = [base, donor].map(|doc| graph::section(doc, "snapshots"));
    super::affected_by(base, |key| {
        let release = pin::package_key(key);
        let body = &base["snapshots"][key];
        let package = &base["packages"][release];
        protected_names.contains(key)
            || !package["resolution"]["integrity"].is_string()
            || !policy.unchanged(release)
            || patch::hash_in_key(key).is_some()
            || donor["packages"]
                .get(release)
                .is_some_and(|p| !graph::same_package(p, package))
            || donor["snapshots"].get(key).is_some_and(|installed| {
                // Identical references can resolve differently in the two indexes.
                !same_peers(key)
                    || installed != body
                    || !super::snapshot_equivalence::same_record(
                        (body, 0),
                        (installed, 1),
                        snapshots,
                    )
            })
            || graph::dep_edges(body).any(|(_, name, p)| {
                changed.contains(name.as_str())
                    || p.as_str().is_some_and(|p| p.starts_with("link:"))
            })
            || graph::section(package, "peerDependencies")
                .into_iter()
                .flatten()
                .any(|(n, _)| changed.contains(n.as_str()))
            || pin::manifest_identity(release, package).is_some_and(|(n, v)| {
                removed
                    .iter()
                    .any(|parent| parent.as_ref().is_none_or(|p| p.matches(Some(n), Some(v))))
            })
    })
}
