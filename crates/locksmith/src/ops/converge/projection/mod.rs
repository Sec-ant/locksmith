//! Project a workspace rule change onto the baseline, using installed instances
//! as witnesses. Only paths to releases matched by a changed rule are paired.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::model::error::missing;
use crate::{
    Lockfile, LockfileError, Value, WorkspaceConfig, model::catalog, model::config, model::graph,
    model::manifest, model::patch, model::pin, model::schema, peer,
};
use graph::{SNAPSHOT_GROUPS as EDGES, dep_edges as edges, dependency, transitive};

mod bindings;
mod rule_edges;
mod rules;
use rules::RootChoices;
pub(super) use rules::{RootChoice, checked_overrides};
pub(super) use rules::{check_installed_rules_with_patches, override_names};

/// Combining inputs may require incompatible identities even when each input is valid.
pub(super) enum ProjectionError {
    MixedPeers,
    PrunedPatches,
    Input(LockfileError),
}

impl From<LockfileError> for ProjectionError {
    fn from(value: LockfileError) -> Self {
        Self::Input(value)
    }
}

pub(super) struct Projection {
    pub(super) roots: RootChoices,
    bindings: Vec<bindings::Root>,
    pub(super) unprojected: BTreeSet<String>,
}

/// A publication processed by readPackage can witness declarations. A peer
/// context retained from the baseline also needs an installed instance.
/// Recover from the installation when all missing peer contexts belong to
/// complete historical subtrees that the projection retained.
pub(super) fn needs_installed_peer_contexts(
    hook: &crate::resolve::published::HookWitness<'_>,
    baseline: &Lockfile,
    projected: &Lockfile,
) -> bool {
    let doc = projected.project().expect("projected project");
    let mut verified = HashSet::new();
    let live = graph::reachable_snapshots_from(
        doc,
        graph::section(doc, "importers").into_iter().flatten(),
    );
    let mut missing = live
        .iter()
        .map(|key| key.as_str())
        .filter(|&key| {
            !hook.has_peer_identity(
                key,
                &doc["snapshots"][key],
                projected.project_peer_selection(key),
            )
        })
        .peekable();
    missing.peek().is_some()
        && missing.all(|key| {
            hook.installed["snapshots"].get(key).is_none()
                && crate::resolve::immutable_subtree(baseline, projected, key, &mut verified)
        })
}
use bindings::{Binding, Contributions, Edits};

#[derive(Clone)]
struct Instance {
    key: String,
    peers: Edits,
}

pub(super) fn checked_checksum(doc: &Value, cfg: &WorkspaceConfig) -> Result<(), LockfileError> {
    if crate::model::checksum::extensions_match(cfg, doc.get("packageExtensionsChecksum")) {
        Ok(())
    } else {
        Err(missing(
            &["packageExtensionsChecksum"],
            "lockfile does not match its workspace package extensions",
        ))
    }
}

/// An unknown runner may interpret an npm: catalog as either a legacy
/// package alias or an own-name shorthand; equal headers do not attest identity.
pub(super) fn ambiguous_catalog_identity(config: &WorkspaceConfig) -> bool {
    config.pnpm_version.is_none()
        && config
            .catalogs
            .values()
            .flat_map(|entries| entries.values())
            .any(|specifier| config.registry_specifier(specifier) != specifier)
}

pub(super) fn apply(
    baseline: &crate::lockfile::CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    after: &WorkspaceConfig,
    inputs: super::ChangeSet<'_>,
    registry: Option<&crate::RegistryMetadata>,
    patches: Option<&BTreeMap<String, String>>,
    inferred: bool,
) -> Result<Option<(Lockfile, Projection)>, ProjectionError> {
    fn rules(c: &WorkspaceConfig) -> Option<&serde_json::Map<String, Value>> {
        c.resolution
            .package_extensions
            .as_ref()
            .and_then(Value::as_object)
    }
    let checked = baseline.project();
    let base = checked.document();
    let before = checked
        .configuration()
        .expect("baseline checked against workspace configuration");
    let donor = candidate
        .project()
        .ok_or_else(|| missing(&[], "missing installed project lockfile"))?;
    let manifests = inputs.manifests;
    let root = manifests.iter().find(|m| m.importer == ".");
    let changes_overrides = before.overrides != after.overrides
        || override_reference_changed(after, root)
        || !schema::same_override_order(base, donor);
    let changes_extensions = !rules(before)
        .into_iter()
        .flatten()
        .eq(rules(after).into_iter().flatten());
    let docs = [base, donor];
    let configs = [before, after];
    let catalogs_changed =
        before.catalogs != after.catalogs || base.get("catalogs") != donor.get("catalogs");
    let catalog_evidence = if !catalogs_changed
        && configs
            .iter()
            .any(|config| ambiguous_catalog_identity(config))
    {
        Some(rules::CatalogEvidence::new(docs, configs)?)
    } else {
        None
    };
    if before.same_resolution_configuration(after)
        && !changes_overrides
        && !changes_extensions
        && !catalogs_changed
        && !catalog_evidence
            .as_ref()
            .is_some_and(rules::CatalogEvidence::identities_changed)
    {
        return Ok(None);
    }
    let mut expected = before.clone();
    expected
        .resolution
        .package_extensions
        .clone_from(&after.resolution.package_extensions);
    expected.catalogs.clone_from(&after.catalogs);
    expected.overrides.clone_from(&after.overrides);
    let pruned = patch::removed_unused(before, after, base, donor)
        && patch::matches_workspace(donor, after, patches.unwrap_or(&BTreeMap::new()))?;
    if pruned {
        expected.patches.clone_from(&after.patches);
        // Without a runner pin, deleting the last structured rule also
        // removes the encoding hint, even when flat paths remain. The
        // installed header was verified against the surviving files above.
        if after.pnpm_version.is_none() {
            expected.patch_encoding = after.patch_encoding;
        }
    }
    let same_settings = base["settings"] == donor["settings"]
        || inferred && after.equivalent_recorded_settings(base, donor)?;
    if !expected.same_resolution_configuration(after) || !same_settings {
        return Err(missing(
            &["configuration"],
            "other workspace resolution settings changed",
        )
        .into());
    }
    checked_checksum(base, before)?;
    checked_checksum(donor, after)?;
    let catalog_evidence = match catalog_evidence {
        Some(evidence) => evidence,
        None => rules::CatalogEvidence::new(docs, configs)?,
    };
    let header = override_header(docs, configs, root, changes_overrides)?;
    // A removed patch is unused in the installation, but the baseline
    // can still depend on it. Start with the checked installation and
    // restore only subgraphs that do not carry a patched instance.
    if pruned {
        return Err(ProjectionError::PrunedPatches);
    }
    let names = if changes_overrides {
        rules::override_names(docs)
    } else {
        BTreeSet::new()
    };
    let baseline_overrides = manifest::Overrides::new(base, before);
    let overrides = manifest::Overrides::new(donor, after);
    let override_edits = changed_override_edges(docs, &baseline_overrides, &names, &overrides);
    let policy = config::ResolutionCompatibility::for_documents(before, after, base, donor);
    let override_rules = &overrides;
    let before_rules = &baseline_overrides;
    let declaration_sensitive: HashSet<_> = override_edits
        .iter()
        .filter_map(|(&pkg, names)| {
            let [old, new] = parent_identities(docs, pkg);
            Some((pkg, names, old.or(new)?, old != new))
        })
        .flat_map(|(pkg, names, (parent, version), identity_changed)| {
            names
                .iter()
                .copied()
                .filter(move |name| {
                    identity_changed
                        || rule_edges::competing_override(override_rules, name, parent, version)
                        || override_rules.changed_group_rule(before_rules, name, parent, version)
                })
                .map(move |name| (pkg, name))
        })
        .collect();
    let affected = if changes_extensions || !override_edits.is_empty() {
        super::affected_by(base, |key| {
            let pkg = pin::package_key(key);
            !policy.unchanged(key)
                || override_edits.get(pkg).is_some_and(|names| {
                    donor["snapshots"].get(key).is_none()
                        || names.iter().any(|n| {
                            let retained = dependency(&base["snapshots"][key], n);
                            retained != dependency(&donor["snapshots"][key], n)
                                || declaration_sensitive.contains(&(pkg, *n))
                                || (retained.is_some() && registry.is_some())
                                || ["peerDependencies", "peerDependenciesMeta"]
                                    .iter()
                                    .any(|f| {
                                        base["packages"][pkg][*f].get(*n)
                                            != donor["packages"][pkg][*f].get(*n)
                                    })
                        })
                })
        })
    } else {
        BTreeSet::new()
    };
    let mut output = base.clone();
    let catalog_roots = if catalogs_changed || catalog_evidence.identities_changed() {
        rules::catalogs(
            &mut output,
            docs,
            configs,
            &affected,
            &catalog_evidence,
            inputs.keep_installed,
        )?
    } else {
        RootChoices::new()
    };
    match header {
        OverrideHeader::Keep => {}
        OverrideHeader::Replace(value) => output["overrides"] = value,
        OverrideHeader::Remove => {
            output
                .as_object_mut()
                .expect("project mapping")
                .remove("overrides");
        }
    }
    let roots = rules::importer_choices(
        docs,
        configs,
        &output,
        &names,
        catalog_roots,
        &catalog_evidence,
    )?;
    if let Some(checksum) = donor.get("packageExtensionsChecksum") {
        output["packageExtensionsChecksum"] = checksum.clone();
    } else {
        output
            .as_object_mut()
            .expect("project mapping")
            .remove("packageExtensionsChecksum");
    }
    let mut bindings = Vec::new();
    let mut unprojected = BTreeSet::new();
    if !affected.is_empty() {
        let mut walk = Projector {
            file_roots: inputs.file_roots,
            docs: [base, donor],
            policy,
            config: after,
            baseline_overrides,
            overrides,
            override_edits,
            registry,
            publications: std::array::from_fn(|side| {
                crate::resolve::published::PublicationProjectionCache::with_patches(
                    patch::ManifestNeutralPatches::from_recorded(
                        configs[side],
                        patches,
                        docs[side],
                    ),
                )
            }),
            packages: BTreeMap::new(),
            affected,
            peers: peer::Merger::from_locks(
                crate::DocumentKind::Project,
                [Some(baseline.lockfile()), Some(candidate), None],
            ),
            active: HashSet::new(),
            cycles: HashMap::new(),
            memo: HashMap::new(),
            records: BTreeMap::new(),
            new_children: BTreeSet::new(),
        };
        walk.peers.configure_context(
            [0, 1, 2, 3],
            after.resolution.lock.dedupe_peers,
            after.linked_peer_encoding,
        );
        bindings = walk.project_roots(&mut output, &roots, inputs)?;
        unprojected = walk.materialize(&mut output)?;
    }
    Ok(Some((
        baseline.lockfile().converged_project(output, candidate),
        Projection {
            roots,
            bindings,
            unprojected,
        },
    )))
}

fn override_reference_changed(
    after: &WorkspaceConfig,
    root: Option<&super::ManifestChange<'_>>,
) -> bool {
    after
        .overrides
        .iter()
        .flatten()
        .filter_map(|(_, v)| v.strip_prefix('$'))
        .any(|name| {
            root.is_some_and(|root| {
                schema::DEPENDENCY_GROUPS.iter().any(|g| {
                    root.before.and_then(|r| r.get(g)?.get(name))
                        != root.after.and_then(|r| r.get(g)?.get(name))
                })
            })
        })
}

enum OverrideHeader {
    Keep,
    Replace(Value),
    Remove,
}

fn override_header(
    [base, donor]: [&Value; 2],
    [before, after]: [&WorkspaceConfig; 2],
    root: Option<&super::ManifestChange<'_>>,
    changes_overrides: bool,
) -> Result<OverrideHeader, LockfileError> {
    if changes_overrides
        || before.catalogs != after.catalogs
            && after
                .overrides
                .iter()
                .flatten()
                .any(|(_, v)| v.starts_with("catalog:"))
    {
        rules::checked_overrides(base, before, root.and_then(|m| m.before))?;
        Ok(
            match rules::checked_overrides(donor, after, root.and_then(|m| m.after))? {
                Some(value) => OverrideHeader::Replace(value),
                None => OverrideHeader::Remove,
            },
        )
    } else {
        Ok(OverrideHeader::Keep)
    }
}

// File and URL locators can name different releases in the two locks.
fn parent_identities<'a>(docs: [&'a Value; 2], pkg: &'a str) -> [Option<(&'a str, &'a str)>; 2] {
    docs.map(|doc| pin::manifest_identity(pkg, doc["packages"].get(pkg)?))
}

fn changed_override_edges<'a>(
    docs: [&'a Value; 2],
    previous: &manifest::Overrides<'a>,
    names: &BTreeSet<&'a str>,
    overrides: &manifest::Overrides<'a>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut override_edits = BTreeMap::<&str, BTreeSet<&str>>::new();
    if !names.is_empty() {
        let mut group_releases = HashSet::new();
        for doc in docs {
            for (key, body) in graph::section(doc, "snapshots").into_iter().flatten() {
                let pkg = pin::package_key(key);
                let Some((parent, version)) = pin::manifest_identity(pkg, &doc["packages"][pkg])
                else {
                    continue;
                };
                let group_names = group_releases
                    .insert((pkg, version))
                    .then(|| {
                        overrides.changed_group_overrides(previous, parent, version, Some(names))
                    })
                    .into_iter()
                    .flatten();
                for name in edges(body)
                    .map(|(_, n, _)| n.as_str())
                    .chain(
                        graph::section(&doc["packages"][pkg], "peerDependencies")
                            .into_iter()
                            .flatten()
                            .map(|(n, _)| n.as_str()),
                    )
                    .chain(group_names)
                {
                    if names.contains(name) {
                        override_edits.entry(pkg).or_default().insert(name);
                    }
                }
            }
        }
        // One release can have many peer instances in both locks. Match each
        // parent/child selector once, independent of the number of instances.
        override_edits.retain(|pkg, children| {
            let [old, new] = parent_identities(docs, pkg);
            children.retain(|name| {
                old.into_iter()
                    .chain(new.filter(|_| old != new))
                    .any(|(parent, version)| {
                        !previous.same_applicable_rules(overrides, name, parent, version)
                    })
            });
            !children.is_empty()
        });
    }
    override_edits
}

struct SnapshotEdit {
    body: Value,
    touched: BTreeSet<String>,
    peers: Contributions,
    declared: Edits,
}

impl SnapshotEdit {
    fn peer_change(&mut self, child: &str, peer: &str, before: &Binding, after: &Binding) {
        if before != after {
            self.peers
                .entry(peer.into())
                .or_default()
                .insert(child.into(), after.clone());
        }
    }

    fn bind_child(&mut self, package: &Value, name: &str, old: &str, selected: Instance) {
        let (group, _) = dependency(&self.body, name).expect("retained dependency");
        let reference = pin::reference(name, &selected.key);
        if package["peerDependencies"].get(name).is_some() {
            // The consumer binds the peer instance. Its nested providers belong
            // to that instance and do not become transitive peers of the consumer.
            if old != selected.key {
                self.declared.insert(
                    name.into(),
                    (
                        Binding::Bound(pin::reference(name, old)),
                        Binding::Bound(reference.clone()),
                    ),
                );
            }
        } else {
            for (peer, (before, after)) in selected.peers {
                self.peer_change(name, &peer, &before, &after);
            }
        }
        self.body[group][name] = Value::String(reference);
    }
}

struct Projector<'a> {
    file_roots: Option<crate::FileRoots<'a>>,
    docs: [&'a Value; 2],
    policy: config::ResolutionCompatibility<'a>,
    config: &'a WorkspaceConfig,
    baseline_overrides: manifest::Overrides<'a>,
    overrides: manifest::Overrides<'a>,
    override_edits: BTreeMap<&'a str, BTreeSet<&'a str>>,
    registry: Option<&'a crate::RegistryMetadata>,
    publications: [crate::resolve::published::PublicationProjectionCache; 2],
    packages: BTreeMap<String, Value>,
    affected: BTreeSet<String>,
    peers: peer::Merger<'a>,
    active: HashSet<(String, String)>,
    cycles: HashMap<(String, String), Instance>,
    memo: HashMap<(String, String), Instance>,
    records: BTreeMap<String, Value>,
    new_children: BTreeSet<String>,
}

impl Projector<'_> {
    fn witness(&self, name: &str, old: &str, pin: Option<&Value>) -> Result<String, LockfileError> {
        let snapshots = graph::section(self.docs[1], "snapshots");
        if let Some(next) = pin
            .and_then(Value::as_str)
            .map(|v| graph::snapshot_key(name, v, snapshots))
            && pin::package_key(old) == pin::package_key(&next)
            && patch::hash_in_key(old) == patch::hash_in_key(&next)
            && snapshots.is_some_and(|m| m.contains_key(&next))
        {
            return Ok(next);
        }
        if snapshots.is_some_and(|m| m.contains_key(old)) {
            return Ok(old.into());
        }
        Err(missing(
            &["snapshots", old],
            "installed lock has no corresponding instance of the baseline release",
        ))
    }

    fn visit(&mut self, old: &str, next: &str) -> Result<Instance, ProjectionError> {
        let pair = (old.to_owned(), next.to_owned());
        if let Some(result) = self.memo.get(&pair) {
            return Ok(result.clone());
        }
        if !self.active.insert(pair.clone()) {
            // An edge back to an active frame can use the installed identity
            // provisionally. The owner must later reproduce its entire peer delta.
            let peers = if old == next
                && transitive(&self.docs[0]["snapshots"][old])
                    .eq(transitive(&self.docs[1]["snapshots"][next]))
                && self.docs[0]["packages"][pin::package_key(old)].get("peerDependencies")
                    == self.docs[1]["packages"][pin::package_key(next)].get("peerDependencies")
            {
                Edits::new()
            } else {
                let before = self.interface(0, old)?;
                let after = self.interface(1, next)?;
                before
                    .keys()
                    .chain(after.keys())
                    .filter_map(|n| {
                        let change = (
                            before.get(n).cloned().unwrap_or_default(),
                            after.get(n).cloned().unwrap_or_default(),
                        );
                        (change.0 != change.1).then(|| (n.clone(), change))
                    })
                    .collect()
            };
            let assumed = Instance {
                key: next.into(),
                peers,
            };
            self.cycles.insert(pair, assumed.clone());
            return Ok(assumed);
        }
        let [base, donor] = self.docs;
        let pkg = pin::package_key(old);
        let [original, installed] = parent_identities(self.docs, pkg);
        let verified_artifact = original == installed
            && base["packages"][pkg].get("resolution") == donor["packages"][pkg].get("resolution")
            && base["packages"][pkg]["resolution"]["integrity"].is_string();
        let artifact_error = || {
            missing(
                &["packages", pkg],
                "workspace edit requires the same verified package artifact",
            )
            .into()
        };
        // An unchanged package can witness a no-op declaration edit even
        // for a directory resolution without registry integrity. A different
        // unverified package cannot prove that its declaration is the same.
        if (!self.policy.unchanged(old) || self.override_edits.contains_key(pkg))
            && !verified_artifact
            && !graph::same_package(&base["packages"][pkg], &donor["packages"][pkg])
        {
            return Err(artifact_error());
        }
        let previous = &base["snapshots"][old];
        let installed = &donor["snapshots"][next];
        let mut edit = SnapshotEdit {
            body: previous.clone(),
            touched: BTreeSet::new(),
            peers: Contributions::new(),
            declared: Edits::new(),
        };
        self.apply_rules(old, next, &mut edit)?;
        for (group, name, pin) in edges(previous) {
            if edit.touched.contains(name) {
                continue;
            }
            let pin = pin.as_str().ok_or_else(|| {
                missing(&["snapshots", old, name], "invalid dependency reference")
            })?;
            let child = graph::snapshot_key(name, pin, graph::section(base, "snapshots"));
            if !self.affected.contains(&child) {
                continue;
            }
            let witness = self.witness(name, &child, installed[group].get(name))?;
            let projected = self.visit(&child, &witness)?;
            if projected.key != child || !projected.peers.is_empty() {
                edit.bind_child(&donor["packages"][pkg], name, &child, projected);
            }
        }
        self.verify_local_providers(old, next, &mut edit)?;
        let mut body = edit.body;
        let result = self.parent(old, next, &mut body, edit.peers, edit.declared)?;
        // Rule checking above must still complete successfully. Any direct
        // metadata change already required artifact evidence before applying
        // the rules; now require that evidence for graph/identity edits too.
        if !verified_artifact
            && (result.key != old || body != *previous || !result.peers.is_empty())
        {
            return Err(artifact_error());
        }
        if let Some(existing) = self.records.get(&result.key) {
            if existing != &body {
                return Err(ProjectionError::MixedPeers);
            }
        } else {
            self.records.insert(result.key.clone(), body);
        }
        if self
            .cycles
            .remove(&pair)
            .is_some_and(|assumed| assumed.key != result.key || assumed.peers != result.peers)
        {
            return Err(ProjectionError::MixedPeers);
        }
        self.active.remove(&pair);
        self.memo.insert(pair, result.clone());
        Ok(result)
    }

    fn project_roots(
        &mut self,
        output: &mut Value,
        roots: &RootChoices,
        inputs: super::ChangeSet<'_>,
    ) -> Result<Vec<bindings::Root>, ProjectionError> {
        let [base, donor] = self.docs;
        let mut bindings = Vec::new();
        let manifests = inputs.manifests;
        for (id, root) in graph::section(base, "importers").into_iter().flatten() {
            for group in schema::DEPENDENCY_GROUPS {
                for (name, dep) in graph::section(root, group).into_iter().flatten() {
                    let Some(pin) = dep["version"].as_str() else {
                        return Err(
                            missing(&["importers", id, name], "missing baseline pin").into()
                        );
                    };
                    let old = graph::snapshot_key(name, pin, graph::section(base, "snapshots"));
                    if roots
                        .get(id)
                        .and_then(|r| r.get(name))
                        .is_some_and(|r| *r != RootChoice::Baseline)
                        || !self.affected.contains(&old)
                    {
                        continue;
                    }
                    let current = &donor["importers"][id][group][name];
                    if current.is_null() {
                        let removed =
                            manifests
                                .iter()
                                .find(|m| m.importer == id)
                                .is_some_and(|m| {
                                    m.after.is_none_or(|v| {
                                        v.get(group).and_then(|deps| deps.get(name)).is_none()
                                            && v.get("peerDependencies")
                                                .and_then(|deps| deps.get(name))
                                                .is_none()
                                    })
                                });
                        if removed {
                            continue;
                        }
                        return Err(missing(
                            &["importers", id, group, name],
                            "installed lock is missing the affected dependency",
                        )
                        .into());
                    }
                    if current.get("specifier") != dep.get("specifier")
                        && (inputs.recorded.contains(id)
                            || manifests
                                .iter()
                                .any(|m| m.importer == id && m.before != m.after))
                    {
                        let fits = current["specifier"].as_str().is_some_and(|s| {
                            catalog::accepts_pin(name, s, pin, output, self.config)
                        });
                        if !fits {
                            continue;
                        }
                    }
                    let next = self.witness(name, &old, current.get("version"))?;
                    let selected = self.visit(&old, &next)?;
                    if selected.key != old {
                        output["importers"][id][group][name]["version"] =
                            pin::reference(name, &selected.key).into();
                    }
                    if !selected.peers.is_empty() {
                        bindings.push(bindings::Root {
                            id: id.clone(),
                            group,
                            name: name.clone(),
                            instance: selected,
                        });
                    }
                }
            }
        }
        Ok(bindings)
    }

    fn materialize(mut self, output: &mut Value) -> Result<BTreeSet<String>, ProjectionError> {
        let donor = self.docs[1];
        while let Some(key) = self.new_children.pop_first() {
            if self.records.contains_key(&key) {
                continue;
            }
            if output["snapshots"].get(&key).is_some() {
                if self.affected.contains(&key) {
                    self.visit(&key, &key)?;
                }
                continue;
            }
            let body = donor["snapshots"]
                .get(&key)
                .ok_or_else(|| missing(&["snapshots", &key], "missing installed dependency"))?;
            let release = pin::package_key(&key);
            let package = donor["packages"]
                .get(release)
                .ok_or_else(|| missing(&["packages", release], "missing installed package"))?;
            if let Some(old) = output["packages"].get(release) {
                if old.get("resolution") != package.get("resolution") {
                    return Err(missing(
                        &["packages", release],
                        "installed package artifact differs from baseline",
                    )
                    .into());
                }
            } else {
                output["packages"][release] = package.clone();
            }
            for (_, n, v) in edges(body) {
                let r = v.as_str().ok_or_else(|| {
                    missing(&["snapshots", &key, n], "invalid dependency reference")
                })?;
                if !r.starts_with("link:") {
                    self.new_children.insert(graph::snapshot_key(
                        n,
                        r,
                        graph::section(donor, "snapshots"),
                    ));
                }
            }
            output["snapshots"][key] = body.clone();
        }
        for (pkg, body) in self.packages {
            output["packages"][pkg] = body;
        }
        self.affected.retain(|key| !self.records.contains_key(key));
        for (k, v) in self.records {
            output["snapshots"][k] = v;
        }
        bindings::insert_rebound(output, self.peers.into_generated())?;
        Ok(self.affected)
    }
}
