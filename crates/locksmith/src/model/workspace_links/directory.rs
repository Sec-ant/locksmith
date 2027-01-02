//! Frozen local packages have a single manifest but can have several
//! installed snapshots with different children in different peer scopes.
use super::{FileRoots, FrozenWorkspace, LocalPathIdentity, local_path_identity, same_file_target};
use crate::{
    LockfileError, Value,
    model::{catalog, error::mismatch, graph, manifest, pin},
};
use std::{collections::BTreeMap, path::Path};

const GROUPS: [&str; 2] = ["dependencies", "optionalDependencies"];

pub(crate) struct Directory<'a> {
    pub(crate) document: &'a Value,
    pub(crate) manifest: &'a Value,
    pub(crate) effective_peers: &'a Value,
    pub(crate) id: &'a str,
    pub(crate) root: Option<&'a Path>,
    pub(crate) pins_only: bool,
}

impl FrozenWorkspace<'_> {
    pub(crate) fn check_directories(
        &self,
        document: &Value,
        overrides: &manifest::Overrides<'_>,
        lockfile_dir: Option<&Path>,
        bindings: Option<&graph::PeerSelections>,
    ) -> Result<(), LockfileError> {
        // Migrated directories without recorded inputs need no disk access.
        let mut directories: BTreeMap<_, _> = graph::section(document, "packages")
            .into_iter()
            .flatten()
            .filter(|(_, p)| {
                p["resolution"]["type"] == "directory" && p.get("specifiers").is_some()
            })
            .map(|(key, p)| (key.as_str(), (p, Vec::new())))
            .collect();
        if directories.is_empty() {
            return Ok(());
        }
        for key in graph::reachable(document).snapshots {
            if let Some((_, variants)) = directories.get_mut(pin::package_key(&key)) {
                variants.push(graph::SelectedPeers {
                    snapshot: &document["snapshots"][&key],
                    bindings: bindings.and_then(|table| table.get(&key)),
                });
            }
        }
        for (key, (package, variants)) in directories {
            if variants.is_empty() {
                continue;
            }
            let path = package["resolution"]["directory"].as_str().ok_or_else(|| {
                mismatch(".", "workspace", format!("missing directory for {key}"))
            })?;
            let id = self.directory_project(path);
            let disk;
            let manifest = if let Some(member) = self.links.manifests.get(&id) {
                member
            } else {
                disk = self
                    .read_linked
                    .map(|read| read(&id))
                    .transpose()?
                    .flatten()
                    .ok_or_else(|| mismatch(&id, "workspace", "missing directory package"))?;
                &disk
            };
            let config = self.links.config;
            let pins_only = config.runner_semantics().v13_directory_pins_only()
                || (config.pnpm_version.is_none()
                    && looks_like_early_directory(document, package, variants[0].snapshot));
            let directory = Directory {
                document,
                manifest,
                effective_peers: package,
                id: path,
                root: lockfile_dir,
                pins_only,
            };
            let declared = manifest::check_directory(
                path,
                manifest,
                package,
                overrides,
                lockfile_dir,
                pins_only,
            )?;
            for snapshot in variants {
                directory.check_targets(self, &declared, snapshot)?;
            }
        }
        Ok(())
    }
}

// Without a runner an early scalar can be either a declaration or a pin.
// Only use 12.19 compatibility for a pins-only record without newer settings.
fn looks_like_early_directory(document: &Value, package: &Value, snapshot: &Value) -> bool {
    document["settings"].get("autoDedupe").is_none()
        && package["specifiers"].as_object().is_some_and(|specs| {
            specs.iter().all(|(group, entries)| {
                GROUPS.contains(&group.as_str())
                    && entries.as_object().is_some_and(|map| {
                        map.iter().all(|(name, pin)| {
                            snapshot[group][name].as_str().map(pin::package_key) == pin.as_str()
                        })
                    })
            })
        })
}

fn bare_path(spec: &str) -> bool {
    spec.starts_with(['.', '/', '\\']) || spec.starts_with("~/") || spec.starts_with("~\\")
}

impl Directory<'_> {
    pub(crate) fn peer_replaces_child(
        &self,
        selected: graph::SelectedPeers<'_>,
        name: &str,
    ) -> bool {
        // pnpm's peer_shadowed_dependency_names also hides a required peer
        // supplied by auto-install before the snapshot has an edge.
        selected.direct(name).unwrap_or_else(|| {
            self.document["settings"]["autoInstallPeers"] == true
                && self.effective_peers["peerDependencies"].get(name).is_some()
                && self.effective_peers["peerDependenciesMeta"][name]["optional"] != true
        })
    }

    fn check_targets(
        &self,
        workspace: &FrozenWorkspace<'_>,
        declared: &Value,
        selected: graph::SelectedPeers<'_>,
    ) -> Result<(), LockfileError> {
        let snapshot = selected.snapshot;
        let error = |name: &str| {
            mismatch(
                self.id,
                "workspace",
                format!("{name}: directory snapshot differs from the manifest"),
            )
        };
        let is_peer = |name: &str| self.peer_replaces_child(selected, name);
        for group in GROUPS {
            if self.pins_only {
                for (name, _) in graph::section(snapshot, group).into_iter().flatten() {
                    if declared[group].get(name).is_none() && !is_peer(name) {
                        return Err(error(name));
                    }
                }
            }
            for (name, value) in graph::section(declared, group).into_iter().flatten() {
                if is_peer(name) {
                    continue;
                }
                let spec = value.as_str().expect("effective directory selector");
                let version = snapshot[group][name].as_str();
                if !self.pins_only
                    && !(spec.starts_with("workspace:")
                        || spec.starts_with("catalog:")
                        || catalog::is_tarball_url(spec)
                        || spec.starts_with("file:")
                        || spec.starts_with("link:")
                        || bare_path(spec)
                        || version.is_some_and(|pin| {
                            pin.starts_with("link:") || pin::file_pin(name, pin).is_some()
                        }))
                {
                    continue;
                }
                let fits = match version {
                    None => {
                        group == "optionalDependencies"
                            && snapshot["dependencies"].get(name).is_none()
                    }
                    Some(pin) => self.matches(workspace, name, spec, pin, Some(spec))?,
                };
                if !fits {
                    return Err(error(name));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn matches(
        &self,
        workspace: &FrozenWorkspace<'_>,
        name: &str,
        specifier: &str,
        version: &str,
        recorded: Option<&str>,
    ) -> Result<bool, LockfileError> {
        let config = workspace.links.config;
        let spec = workspace.links.catalog_specifier(name, specifier)?;
        // pnpm's directory_deps/children.rs combines the local flag and
        // the global setting with OR, even for an explicit local false.
        let injected = self.manifest["dependenciesMeta"][name]["injected"] == true;
        let workspace_file = super::injected(name, self.manifest, config);
        let check_mode = !self.pins_only && config.runner_semantics().checks_directory_injection();
        if let Some(request) = spec.strip_prefix("workspace:") {
            if check_mode && workspace_file == version.starts_with("link:") {
                return Ok(false);
            }
            let base = workspace.links.declaration_base(self.id, specifier);
            let request = super::LocalRequest::workspace(config, base, name, request.trim());
            return Ok(workspace.workspace_pin_matches(self.document, name, request, version, "."));
        }
        // Declarations start in the package; snapshot locators start at the lockfile.
        let link = version.strip_prefix("link:");
        let file = pin::file_pin(name, version);
        if let Some(path) = spec
            .strip_prefix("file:")
            .or_else(|| spec.strip_prefix("link:"))
            .or_else(|| bare_path(spec).then_some(spec))
        {
            if bare_path(spec) && !self.pins_only {
                let tarball = [".tgz", ".tar.gz", ".tar"].iter().any(|s| {
                    spec.get(spec.len().saturating_sub(s.len())..)
                        .is_some_and(|end| end.eq_ignore_ascii_case(s))
                });
                if (tarball && link.is_some())
                    || (!tarball && check_mode && injected == link.is_some())
                {
                    return Ok(false);
                }
            }
            let recorded = link.or_else(|| {
                if spec.starts_with("link:") {
                    None
                } else {
                    file.map(|(_, path)| path)
                }
            });
            let target = match local_path_identity(path) {
                LocalPathIdentity::Workspace(relative) => {
                    graph::linked_importer(self.id, &relative)
                }
                _ => path.to_owned(),
            };
            return Ok(recorded.is_some_and(|pin| {
                same_file_target(
                    &target,
                    pin,
                    self.root.map(|lockfile_dir| FileRoots {
                        lockfile_dir,
                        home_dir: None,
                    }),
                )
            }));
        }
        if catalog::is_tarball_url(spec) {
            // A registry can reduce its own archive URL to a release. Only
            // that representation needs the original declaration as evidence.
            if !self.pins_only
                && recorded == Some(specifier)
                && let Some(release) = pin::version_from_pin(name, name, pin::package_key(version))
                    .filter(|v| config.valid_version(v))
            {
                let resolution =
                    &self.document["packages"][format!("{name}@{release}")]["resolution"];
                return Ok(resolution.get("tarball").is_none_or(|url| {
                    url.as_str().is_some_and(|url| catalog::same_url(url, spec))
                }));
            }
            return Ok(catalog::snapshot_selector_matches(
                self.document,
                config,
                name,
                spec,
                version,
                None,
            ));
        }
        let (target, range) = config.registry_request(name, spec);
        let tag = !config.valid_registry_range(range) && pin::is_dist_tag(range);
        if let Some(path) = link.or_else(|| file.map(|(_, path)| path)) {
            if (check_mode && workspace_file == link.is_some())
                || (!check_mode && link.is_some())
                || file.is_some_and(|(n, _)| n != target)
            {
                return Ok(false);
            }
            let id = workspace.directory_project(path);
            let request = super::MemberRequest::new(config, target, if tag { "*" } else { range });
            return workspace.range_link_matches(&id, request);
        }
        if tag {
            return Ok((self.pins_only || recorded == Some(specifier))
                && pin::version_from_pin(name, target, pin::package_key(version))
                    .is_some_and(|v| config.valid_version(v)));
        }
        // An opaque selector needs the matching declaration as evidence.
        if !self.pins_only && specifier == spec {
            return Ok(pin::retains_declared_release(
                name, specifier, spec, version, recorded, config,
            ));
        }
        Ok(catalog::accepts_pin(
            name,
            spec,
            version,
            self.document,
            config,
        ))
    }
}
