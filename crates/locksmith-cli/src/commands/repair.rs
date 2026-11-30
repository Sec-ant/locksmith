use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    Result, git,
    hooks::Hooks,
    policy::Policy,
    registry,
    ui::Ui,
    workspace::{self, Project},
};
use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, RepairContext, RepairInput, Value,
    WorkspaceConfig,
};
use serde::Deserialize;

pub fn run(
    reference: &str,
    allow_network: bool,
    no_orphans: bool,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<(String, Lockfile, Option<u64>)> {
    #[cfg(feature = "bench-profile")]
    let revision_span = locksmith::profile::span("git_revision");
    let (commit, prefix) = git::revision_and_prefix(reference)?;
    let (commit, prefix) = (commit.as_str(), prefix.as_str());
    #[cfg(feature = "bench-profile")]
    drop(revision_span);
    let max_depth = workspace::parent_depth(&std::env::current_dir()?, workspace_root)?;
    let file = format!("{prefix}pnpm-lock.yaml");
    let mut blobs = git::Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
    let text = blobs
        .read(commit, &file)?
        .ok_or_else(|| format!("missing {reference}:{file}"))?;
    let version = RepairInput::recorded_pnpm_version(&text);
    let mut project = Project::read_with_depth(&mut blobs, commit, prefix, version, max_depth)?;
    let hooks =
        crate::hooks::Hooks::git(&mut project, commit, prefix, max_depth, &blobs.conflicts)?;
    hooks.prepare()?;
    let policy = Policy::from_project(&project);
    let config = project.bootstrap_configuration(Some(text.as_str().into()), || {
        blobs.read(commit, &format!("{prefix}.npmrc"))
    })?;
    let patches = workspace::repo_patches_with_depth(&config, prefix, max_depth, |file| {
        blobs.read(commit, file)
    })?;
    let mut manifests =
        workspace::manifests_with_depth(&project, &mut blobs, commit, prefix, max_depth)?;
    hooks.manifests(&mut manifests)?;
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &patches,
        parents: &[],
        registry: None,
        no_orphans,
    };
    let mut merge_parents = None;
    let input = match RepairInput::parse(&text) {
        Err(error)
            if matches!(&error, LockfileError::ResolutionRequired { path, .. }
                if matches!(path.as_slice(), [section, _] if section == "snapshots")) =>
        {
            let parents = parent_revisions(commit)?;
            let recovered = recover_merge_snapshots(
                &text, commit, prefix, max_depth, &context, &mut blobs, &parents,
            )?
            .ok_or(error)?;
            merge_parents = Some(recovered.parents);
            recovered.input
        }
        other => other?,
    };
    let input = if project.has_root_manifest {
        input
    } else {
        input.allow_rootless()
    };
    let result = match input.apply_effective(&context) {
        Err(LockfileError::ResolutionRequired { .. }) => {
            input.validate_bootstrap(&context)?;
            let evidence = match merge_parents {
                Some(parents) => parents.into_iter().flatten().collect(),
                None => {
                    git_parent_evidence(commit, prefix, max_depth, &text, &config, &mut blobs, ui)?
                }
            };
            let parents: Vec<_> = evidence.iter().map(|p| (&p.lock, &p.config)).collect();
            let rc = format!("{prefix}.npmrc");
            let network = if allow_network {
                Some((blobs.read(commit, &rc)?, blobs.read("HEAD", &rc)?))
            } else {
                None
            };
            drop(blobs);
            registry::resolve(
                registry::Lookup::Merge,
                &hooks,
                network
                    .as_ref()
                    .map(|(settings, credentials)| registry::ProjectRc::Git {
                        settings: settings.as_deref(),
                        credentials: credentials.as_deref(),
                    }),
                &project.config,
                project.pnpm_version.as_ref().map(|v| v.major()),
                ui,
                |registry| {
                    input
                        .apply_effective(&RepairContext {
                            parents: &parents,
                            registry,
                            ..context
                        })
                        .map_err(|e| vec![e])
                },
            )?
        }
        other => {
            drop(blobs);
            other?
        }
    };
    hooks.check_lock(&result)?;
    policy.check_peers(&project.config, &result, &manifests, ui)?;
    Ok((
        text,
        result,
        project.pnpm_version.as_ref().map(|v| v.major()),
    ))
}

#[derive(Deserialize)]
struct FileParent {
    yaml: String,
    #[serde(default = "empty_object")]
    configuration: Value,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

#[derive(Deserialize)]
struct FileContext {
    #[serde(default)]
    rootless: bool,
    manifests: BTreeMap<String, Value>,
    #[serde(default = "empty_object")]
    configuration: Value,
    #[serde(default)]
    patches: BTreeMap<String, String>,
    #[serde(default)]
    parents: Vec<FileParent>,
}

struct GitSource {
    commit: String,
    prefix: String,
    depth: usize,
    blobs: git::Blobs,
    pending_members: Option<Project>,
}

pub fn from_file(
    reference: &str,
    standalone: bool,
    context_path: &Path,
    allow_network: bool,
    no_orphans: bool,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<(String, Lockfile, Option<u64>)> {
    let FileContext {
        rootless,
        manifests,
        configuration: settings,
        patches,
        parents: file_parents,
    } = serde_json::from_slice(&fs::read(context_path)?)?;
    let root = manifests.get(".");
    let (text, mut git_source) = if standalone {
        (
            fs::read_to_string(reference).map_err(|e| format!("{reference}: {e}"))?,
            None,
        )
    } else {
        let (commit, prefix) = git::revision_and_prefix(reference)?;
        let max_depth = workspace::parent_depth(&std::env::current_dir()?, workspace_root)?;
        let file = format!("{prefix}pnpm-lock.yaml");
        let mut blobs = git::Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
        let text = blobs
            .read(&commit, &file)?
            .ok_or_else(|| format!("missing {reference}:{file}"))?;
        (
            text,
            Some(GitSource {
                commit,
                prefix,
                depth: max_depth,
                blobs,
                pending_members: None,
            }),
        )
    };
    let version = RepairInput::recorded_pnpm_version(&text);
    let config = WorkspaceConfig::from_pnpm_context(&settings, root, version.clone())?;
    let mut config =
        workspace::bootstrap_configuration(config, &settings, Some(text.as_str().into()), || {
            match &mut git_source {
                Some(git) => git
                    .blobs
                    .read(&git.commit, &format!("{}.npmrc", git.prefix)),
                None => registry::working_rc(),
            }
        })?;
    let explicit_parents: Vec<ParentEvidence> = file_parents
        .into_iter()
        .map(|parent| -> Result<_> {
            let lock = Lockfile::try_from(parent.yaml)?;
            let cfg = WorkspaceConfig::from_pnpm_source(
                &parent.configuration,
                root,
                lock.recorded_pnpm_version(),
            )?;
            Ok(ParentEvidence { lock, config: cfg })
        })
        .collect::<Result<_>>()?;
    let hooks = match &mut git_source {
        Some(git) if config.resolution.has_pnpmfile() => git.context_hooks(version, &mut config)?,
        _ => Some(Hooks::default()),
    };
    // A supplied effective manifest describes the importer. It does not attest
    // to the tracked files a hook read when resolving a parent's transitive graph.
    let independent: Vec<_> = explicit_parents
        .iter()
        .enumerate()
        .filter(|(_, p)| hook_is_independent(&config, &p.lock))
        .map(|(i, p)| (i, (&p.lock, &p.config)))
        .collect();
    let parent_refs: Vec<_> = independent.iter().map(|&(_, parent)| parent).collect();
    let has_explicit_parents = !explicit_parents.is_empty();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &patches,
        parents: &parent_refs,
        registry: None,
        no_orphans,
    };
    let mut merge_parents = None;
    let input = match RepairInput::parse(&text) {
        Err(error)
            if matches!(&error, LockfileError::ResolutionRequired { path, .. }
                if matches!(path.as_slice(), [section, _] if section == "snapshots")) =>
        {
            if let Some(GitSource {
                commit,
                prefix,
                depth: max_depth,
                blobs,
                ..
            }) = &mut git_source
            {
                let parents = parent_revisions(commit)?;
                let recovered = recover_merge_snapshots(
                    &text, commit, prefix, *max_depth, &context, blobs, &parents,
                )?
                .ok_or(error)?;
                merge_parents = Some(recovered.parents);
                recovered.input
            } else {
                return Err(error.into());
            }
        }
        other => other?,
    };
    let input = if rootless {
        input.allow_rootless()
    } else {
        input
    };
    let result = match input.apply_effective(&context) {
        Err(LockfileError::ResolutionRequired { .. }) => {
            input.validate_bootstrap(&context)?;
            let mut git_rc = None;
            let git_parents = if let Some(GitSource {
                commit,
                prefix,
                depth: max_depth,
                blobs,
                ..
            }) = &mut git_source
            {
                let explicit_inputs_complete = parent_refs.len() == explicit_parents.len()
                    && (!config.resolution.has_pnpmfile()
                        || parent_refs.iter().all(|(_, source)| *source == &config));
                let evidence = if has_explicit_parents && explicit_inputs_complete {
                    Vec::new()
                } else if let Some(parents) = merge_parents {
                    parents.into_iter().flatten().collect()
                } else {
                    git_parent_evidence(commit, prefix, *max_depth, &text, &config, blobs, ui)?
                };
                if allow_network {
                    let rc = format!("{prefix}.npmrc");
                    git_rc = Some((blobs.read(commit, &rc)?, blobs.read("HEAD", &rc)?));
                }
                evidence
            } else {
                Vec::new()
            };
            let all_parents: Vec<_> = if !has_explicit_parents {
                git_parents.iter().map(|p| (&p.lock, &p.config)).collect()
            } else {
                let mut matched = vec![Vec::new(); explicit_parents.len()];
                for git in &git_parents {
                    if let Some(i) = explicit_parents.iter().position(|p| {
                        p.lock.project() == git.lock.project()
                            && p.lock.environment() == git.lock.environment()
                            && hook_inputs_match(&p.config, &git.config)
                    }) {
                        matched[i].push((&git.lock, &git.config));
                    }
                }
                // A verified identity hook needs no parent tree, but a digest-only
                // parent configuration can still need its paths from Git.
                for &(i, parent) in &independent {
                    if matched[i].is_empty() {
                        matched[i].push(parent);
                    }
                }
                matched.into_iter().flatten().collect()
            };
            let network = if !allow_network {
                None
            } else if let Some((settings, credentials)) = &git_rc {
                Some(registry::ProjectRc::Git {
                    settings: settings.as_deref(),
                    credentials: credentials.as_deref(),
                })
            } else {
                Some(registry::ProjectRc::Working)
            };
            let with_parents = RepairContext {
                parents: &all_parents,
                ..context
            };
            match input.apply_effective(&with_parents) {
                Err(LockfileError::ResolutionRequired { .. }) if network.is_some() => {
                    let hooks = hooks.as_ref().ok_or(
                        "effective context does not match the revision's pnpmfile inputs for registry publications",
                    )?;
                    if let Some(git) = &mut git_source {
                        git.replay_members(hooks)?;
                    }
                    registry::resolve(
                        registry::Lookup::Merge,
                        hooks,
                        network,
                        &settings,
                        config.pnpm_version.as_ref().map(|v| v.major()),
                        ui,
                        |registry| {
                            input
                                .apply_effective(&RepairContext {
                                    registry,
                                    ..with_parents
                                })
                                .map_err(|e| vec![e])
                        },
                    )?
                }
                local => local?,
            }
        }
        other => other?,
    };
    if let Some(hooks) = hooks.filter(Hooks::checks_lock) {
        if let Some(git) = &mut git_source {
            git.replay_members(&hooks)?;
        }
        hooks.check_lock(&result)?;
    }
    Policy::from_configuration(&config).check_peers(&settings, &result, &manifests, ui)?;
    Ok((
        text,
        result,
        config.pnpm_version.as_ref().map(|v| v.major()),
    ))
}

impl GitSource {
    fn context_hooks(
        &mut self,
        version: Option<node_semver::Version>,
        config: &mut WorkspaceConfig,
    ) -> Result<Option<Hooks>> {
        let mut project = Project::read_for_context(
            &mut self.blobs,
            &self.commit,
            &self.prefix,
            version,
            self.depth,
        )?;
        let mut declared = project.configuration()?;
        let global = declared
            .resolution
            .parameters
            .contains_key("globalPnpmfile");
        if !hook_paths_match(config, &declared) {
            return Ok(None);
        }
        if !hook_checksum_matches(config, &declared) {
            if !global {
                return Ok(None);
            }
            crate::hooks::select_local_checksum(&mut project, &std::env::current_dir()?);
            if config.resolution.pnpmfile_checksum.is_some()
                && !hook_checksum_matches(config, &project.configuration()?)
            {
                return Ok(None);
            }
        }
        let mut project = project.require_workspace()?;
        let hooks = Hooks::git(
            &mut project,
            &self.commit,
            &self.prefix,
            self.depth,
            &self.blobs.conflicts,
        )?;
        let actual = project.configuration()?;
        // Source maps describe the files discovered at this revision. A pnpm
        // digest describes the local entries left after global hook registration.
        if global
            && !hook_checksum_matches(config, &actual)
            && !(config
                .resolution
                .pnpmfile_checksum
                .as_ref()
                .is_some_and(Value::is_object)
                && hook_checksum_matches(config, &declared))
        {
            return Ok(None);
        }
        if actual.pnpm_version != config.pnpm_version
            || !actual.matches_hook_extensions(config)
            || actual.resolution.parameters.get("globalPnpmfile")
                != config.resolution.parameters.get("globalPnpmfile")
        {
            return Err(
                "effective context does not match the revision's pnpmfile configuration".into(),
            );
        }
        if let Some(paths) = declared.resolution.parameters.remove("pnpmfile") {
            config
                .resolution
                .parameters
                .insert("pnpmfile".into(), paths);
        }
        for (selector, spec) in config.overrides.iter_mut().flatten() {
            if let Some(name) = spec.strip_prefix('$') {
                *spec = locksmith::root_override(Some(&project.root), selector, name)?.to_owned();
            }
        }
        config.resolution.pnpmfile_checksum = actual.resolution.pnpmfile_checksum;
        hooks.prepare()?;
        self.pending_members = hooks.reads_packages().then_some(project);
        Ok(Some(hooks))
    }

    // Only a fetched publication or a final lock hook can observe the state of
    // earlier readPackage calls. Replay the revision's raw members exactly once.
    fn replay_members(&mut self, hooks: &Hooks) -> Result<()> {
        if let Some(project) = self.pending_members.take() {
            let mut raw = workspace::manifests_with_depth(
                &project,
                &mut self.blobs,
                &self.commit,
                &self.prefix,
                self.depth,
            )?;
            hooks.manifests(&mut raw)?;
        }
        Ok(())
    }
}

/// A digest alone does not identify the directory used for relative imports.
fn hook_inputs_match(config: &WorkspaceConfig, revision: &WorkspaceConfig) -> bool {
    hook_paths_match(config, revision) && hook_checksum_matches(config, revision)
}

fn hook_paths_match(config: &WorkspaceConfig, revision: &WorkspaceConfig) -> bool {
    let expected = &config.resolution;
    let loaded = &revision.resolution;
    let paths = loaded.parameters.get("pnpmfile");
    let paths_match = match expected.parameters.get("pnpmfile") {
        Some(expected) => Some(expected) == paths,
        None => paths.and_then(Value::as_array).is_none_or(|p| p.len() <= 1),
    };
    paths_match
        && expected.parameters.get("globalPnpmfile") == loaded.parameters.get("globalPnpmfile")
}

fn hook_checksum_matches(config: &WorkspaceConfig, revision: &WorkspaceConfig) -> bool {
    match config.resolution.pnpmfile_checksum.as_ref() {
        Some(hash @ Value::String(_)) => revision.matches_pnpmfile(Some(hash)),
        value => value == revision.resolution.pnpmfile_checksum.as_ref(),
    }
}

struct ParentEvidence {
    lock: Lockfile,
    config: WorkspaceConfig,
}

struct RecoveredMerge {
    input: RepairInput,
    parents: [Option<ParentEvidence>; 2],
}

fn parent_revisions(commit: &str) -> Result<Vec<String>> {
    Ok(git::output(&["rev-list", "--parents", "-1", commit])?
        .split_whitespace()
        .skip(1)
        .map(str::to_owned)
        .collect())
}

fn hook_is_independent(target: &WorkspaceConfig, lock: &Lockfile) -> bool {
    !target.resolution.has_pnpmfile()
        || target.has_identity_pnpmfile(lock.project().and_then(|p| p.get("pnpmfileChecksum")))
}

fn git_parent_evidence(
    commit: &str,
    prefix: &str,
    max_depth: usize,
    text: &str,
    target: &WorkspaceConfig,
    blobs: &mut git::Blobs,
    ui: &Ui,
) -> Result<Vec<ParentEvidence>> {
    let mut evidence = Vec::new();
    let inputs = crate::hooks::ParentInputs::new(target);
    let file = format!("{prefix}pnpm-lock.yaml");
    for parent in parent_revisions(commit)? {
        let Some(source) = blobs.read(&parent, &file)? else {
            continue;
        };
        if source == text {
            continue;
        }
        let source = (|| -> Result<Option<ParentEvidence>> {
            let lock = Lockfile::try_from(source)?;
            let mut load = || parent_configuration(blobs, &parent, prefix, max_depth, &lock);
            let config = if hook_is_independent(target, &lock) {
                load()?
            } else if let Some(config) = inputs.witness(
                lock.project().and_then(|p| p.get("pnpmfileChecksum")),
                &parent,
                commit,
                &file,
                load,
            )? {
                config
            } else {
                return Ok(None);
            };
            Ok(Some(ParentEvidence { lock, config }))
        })();
        match source {
            Ok(Some(parent)) => evidence.push(parent),
            Ok(None) => (),
            Err(e) => ui.warning(format!("skipping unusable parent {parent}: {e}")),
        }
    }
    Ok(evidence)
}

fn parent_configuration(
    blobs: &mut git::Blobs,
    revision: &str,
    prefix: &str,
    max_depth: usize,
    lock: &Lockfile,
) -> Result<WorkspaceConfig> {
    let mut project = Project::read_with_depth(
        blobs,
        revision,
        prefix,
        lock.recorded_pnpm_version(),
        max_depth,
    )?;
    crate::hooks::Hooks::configure_git(
        &mut project,
        revision,
        prefix,
        max_depth,
        &blobs.conflicts,
    )?;
    project.configuration()
}

fn recover_merge_snapshots(
    text: &str,
    commit: &str,
    prefix: &str,
    max_depth: usize,
    context: &RepairContext<'_>,
    blobs: &mut git::Blobs,
    parents: &[String],
) -> Result<Option<RecoveredMerge>> {
    let [ours, theirs] = parents else {
        return Ok(None);
    };
    let base = git::merge_base(ours, theirs)?;
    let file = format!("{prefix}pnpm-lock.yaml");
    let revisions = [base.as_str(), ours, theirs];
    let [base, ours, theirs] = revisions.map(|revision| -> Result<_> {
        let source = blobs
            .read(revision, &file)?
            .ok_or_else(|| format!("missing {revision}:{file}"))?;
        let identical = source == text;
        let lock = Lockfile::try_from(source)?;
        let config = parent_configuration(blobs, revision, prefix, max_depth, &lock)?;
        Ok((ParentEvidence { lock, config }, identical))
    });
    let ((base, _), (ours, ours_identical), (theirs, theirs_identical)) = (base?, ours?, theirs?);
    let inputs = crate::hooks::ParentInputs::new(context.configuration);
    for (revision, source) in revisions.into_iter().zip([&base, &ours, &theirs]) {
        if !hook_is_independent(context.configuration, &source.lock)
            && inputs
                .witness(
                    source
                        .lock
                        .project()
                        .and_then(|p| p.get("pnpmfileChecksum")),
                    revision,
                    commit,
                    &file,
                    || Ok(&source.config),
                )?
                .is_none()
        {
            return Ok(None);
        }
    }
    // The first parent is the committed merge's target, independent of current refs.
    let input = RepairInput::parse_with_merge_witness(
        text,
        [&base.lock, &ours.lock, &theirs.lock],
        &MergeContext {
            target: MergeTarget::Ours,
            manifests: context.manifests,
            configurations: [&base.config, &ours.config, &theirs.config],
            configuration: context.configuration,
            patches: context.patches,
            registry: None,
        },
    )?;
    Ok(Some(RecoveredMerge {
        input,
        parents: [
            (!ours_identical).then_some(ours),
            (!theirs_identical).then_some(theirs),
        ],
    }))
}
