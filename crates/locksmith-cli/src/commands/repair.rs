use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    git,
    hooks::Hooks,
    policy::Policy,
    registry,
    status::Result,
    ui::Ui,
    workspace::{self, Project},
};
use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, RepairContext, RepairInput, Value,
    WorkspaceConfig,
};
use serde::Deserialize;

pub(super) fn run(
    reference: &str,
    allow_network: bool,
    no_orphans: bool,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<(String, Lockfile, Option<u64>)> {
    let (text, mut git) = GitSource::open(reference, workspace_root)?;
    let version = RepairInput::recorded_pnpm_version(&text);
    let mut project =
        Project::read_with_depth(&mut git.blobs, &git.commit, &git.prefix, version, git.depth)?;
    let hooks = Hooks::git(
        &mut project,
        &git.commit,
        &git.prefix,
        git.depth,
        &git.blobs.conflicts,
        ui,
    )?;
    hooks.prepare()?;
    let config = crate::resolution::bootstrap_configuration(
        project.configuration()?,
        &project.config,
        Some(text.as_str().into()),
        || git.npmrc(),
    )?;
    let patches = workspace::repo_patches_with_depth(&config, &git.prefix, git.depth, |file| {
        git.blobs.read(&git.commit, file)
    })?;
    let mut manifests = workspace::manifests_with_depth(
        &project,
        &mut git.blobs,
        &git.commit,
        &git.prefix,
        git.depth,
    )?;
    hooks.manifests(&mut manifests)?;
    EffectiveWorkspace {
        linked: Default::default(),
        lockfile_dir: std::env::current_dir()?,
        manifests,
        config,
        settings: project.config,
        explicit_settings: false,
        patches,
        rootless: !project.has_root_manifest,
        hooks: Some(hooks),
        parents: Vec::new(),
    }
    .repair(text, Some(git), allow_network, no_orphans, ui)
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

pub(super) fn from_file(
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
        let (text, git) = GitSource::open(reference, workspace_root)?;
        (text, Some(git))
    };
    let version = RepairInput::recorded_pnpm_version(&text);
    let config = WorkspaceConfig::from_pnpm_context(&settings, root, version.clone())?;
    let mut config = crate::resolution::bootstrap_configuration(
        config,
        &settings,
        Some(text.as_str().into()),
        || match &mut git_source {
            Some(git) => git.npmrc(),
            None => registry::working_rc(),
        },
    )?;
    let explicit_parents: Vec<ParentEvidence> = file_parents
        .into_iter()
        .map(|parent| -> Result<_> {
            let config = WorkspaceConfig::from_pnpm_source(
                &parent.configuration,
                root,
                RepairInput::recorded_pnpm_version(&parent.yaml),
            )?;
            let lock = Lockfile::parse_for_pnpm(parent.yaml, config.pnpm_version.as_ref())?;
            Ok(ParentEvidence { lock, config })
        })
        .collect::<Result<_>>()?;
    let hooks = match &mut git_source {
        Some(git) if config.resolution.has_pnpmfile() => {
            git.context_hooks(version, &mut config, ui)?
        }
        _ => Some(Hooks::default()),
    };
    EffectiveWorkspace {
        linked: Default::default(),
        lockfile_dir: if standalone {
            super::lockfile_parent(Path::new(reference)).canonicalize()?
        } else {
            std::env::current_dir()?
        },
        manifests,
        config,
        settings,
        explicit_settings: true,
        patches,
        rootless,
        hooks,
        parents: explicit_parents,
    }
    .repair(text, git_source, allow_network, no_orphans, ui)
}

/// Both adapters supply effective workspace declarations. Only a matching hook
/// session can process registry publications or check the final lock.
struct EffectiveWorkspace {
    linked: crate::resolution::LinkedManifests,
    lockfile_dir: std::path::PathBuf,
    manifests: BTreeMap<String, Value>,
    config: WorkspaceConfig,
    settings: Value,
    explicit_settings: bool,
    patches: BTreeMap<String, String>,
    rootless: bool,
    hooks: Option<Hooks>,
    parents: Vec<ParentEvidence>,
}

impl EffectiveWorkspace {
    fn apply(
        &self,
        input: &RepairInput,
        context: &RepairContext<'_, Option<ParentRef<'_>>>,
        git: Option<&mut GitSource>,
    ) -> std::result::Result<Lockfile, LockfileError> {
        let Some(hooks) = self.hooks.as_ref() else {
            return input.apply_effective_with_parent_slots(context);
        };
        let mut git = git;
        let read = self.linked.reader(hooks, |id| match git.as_deref_mut() {
            Some(source) => {
                let manifest = workspace::linked::tracked(
                    &mut source.blobs,
                    &source.commit,
                    &source.prefix,
                    source.depth,
                    id,
                )?;
                source
                    .replay_members(hooks)
                    .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))?;
                Ok(manifest)
            }
            None => {
                workspace::linked::working(&self.lockfile_dir, &self.lockfile_dir, &self.config, id)
            }
        });
        input.apply_with_linked_manifests(context, read)
    }

    fn repair(
        self,
        text: String,
        mut git: Option<GitSource>,
        allow_network: bool,
        no_orphans: bool,
        ui: &Ui,
    ) -> Result<(String, Lockfile, Option<u64>)> {
        let pnpm_major = self.config.pnpm_version.as_ref().map(|v| v.major());
        let independent: Vec<_> = self
            .parents
            .iter()
            .map(|p| hook_is_independent(&self.config, &p.lock).then_some((&p.lock, &p.config)))
            .collect();
        let workspace = RepairContext {
            manifests: &self.manifests,
            configuration: &self.config,
            patches: &self.patches,
            parents: &[],
            registry: None,
            no_orphans,
        };
        let (input, recovered) =
            match RepairInput::parse_for_pnpm(&text, self.config.pnpm_version.as_ref()) {
                Err(error)
                    if matches!(&error, LockfileError::ResolutionRequired { path, .. }
                if matches!(path.as_slice(), [section, _] if section == "snapshots")) =>
                {
                    let Some(git) = git.as_mut() else {
                        return Err(error.into());
                    };
                    let merge =
                        recover_merge_snapshots(git, &text, &workspace, ui)?.ok_or(error)?;
                    (merge.input, Some(merge.parents))
                }
                parsed => (parsed?, None),
            };
        let input = input.with_lockfile_dir(self.lockfile_dir.clone());
        let input = if self.rootless {
            input.allow_rootless()
        } else {
            input
        };
        let context = workspace.with_parents(&independent);
        let result = match self.apply(&input, &context, git.as_mut()) {
            Err(unresolved @ LockfileError::ResolutionRequired { .. }) => {
                input.validate_bootstrap(&workspace)?;
                let complete = !self.parents.is_empty()
                    && independent.iter().all(Option::is_some)
                    && (!self.config.resolution.has_pnpmfile()
                        || independent
                            .iter()
                            .flatten()
                            .all(|(_, cfg)| *cfg == &self.config));
                let from_git = match git.as_mut() {
                    Some(git) if !complete => match recovered {
                        Some(parents) => Vec::from(parents),
                        None => git_parent_evidence(git, &text, &self.config, ui)?,
                    },
                    _ => Vec::new(),
                };
                let selected;
                let mut with_parents = context;
                let local = if from_git.iter().all(Option::is_none) {
                    Err(unresolved)
                } else {
                    selected = select_parents(&self.parents, &independent, &from_git)?;
                    with_parents.parents = &selected;
                    self.apply(&input, &with_parents, git.as_mut())
                };
                match local {
                    Err(LockfileError::ResolutionRequired { .. }) if allow_network => {
                        self.resolve_with_registry(&input, with_parents, git.take(), ui)?
                    }
                    local => local?,
                }
            }
            result => result?,
        };
        if let Some(hooks) = self.hooks.as_ref().filter(|h| h.checks_lock()) {
            if let Some(git) = &mut git {
                git.replay_members(hooks)?;
            }
            hooks.check_lock(&result)?;
        }
        Policy::from_configuration(&self.config).check_peers(
            &self.settings,
            &result,
            &self.manifests,
            ui,
        )?;
        Ok((text, result, pnpm_major))
    }

    fn resolve_with_registry(
        &self,
        input: &RepairInput,
        context: RepairContext<'_, Option<ParentRef<'_>>>,
        mut git: Option<GitSource>,
        ui: &Ui,
    ) -> Result<Lockfile> {
        let hooks = self.hooks.as_ref().ok_or(
            "effective context does not match the revision's pnpmfile inputs for registry publications",
        )?;
        let revision = if let Some(git) = &mut git {
            git.replay_members(hooks)?;
            Some((git.commit.clone(), format!("{}.npmrc", git.prefix)))
        } else {
            None
        };
        let rc = match &revision {
            Some((tree, path)) => registry::ProjectRc::Revision { tree, path },
            None => registry::ProjectRc::Working(Path::new(".")),
        };
        registry::resolve(
            registry::Lookup::Required,
            hooks,
            Some(if self.explicit_settings {
                registry::Network::Effective(rc)
            } else {
                registry::Network::Project(rc)
            }),
            &self.settings,
            self.config.pnpm_version.as_ref(),
            ui,
            |registry| {
                self.apply(
                    input,
                    &RepairContext {
                        registry,
                        ..context
                    },
                    git.as_mut(),
                )
                .map_err(|e| vec![e])
            },
        )
    }
}

type ParentRef<'a> = (&'a Lockfile, &'a WorkspaceConfig);

fn select_parents<'a>(
    explicit: &[ParentEvidence],
    independent: &[Option<ParentRef<'a>>],
    from_git: &'a [Option<ParentEvidence>],
) -> Result<Vec<Option<ParentRef<'a>>>> {
    if explicit.is_empty() {
        return Ok(from_git
            .iter()
            .map(|p| p.as_ref().map(|p| (&p.lock, &p.config)))
            .collect());
    }
    let mut selected = Vec::new();
    for (i, parent) in explicit.iter().enumerate() {
        let mut matches = from_git.iter().flatten().filter(|git| {
            git.lock.documents_equal(&parent.lock) && hook_inputs_match(&parent.config, &git.config)
        });
        let Some(first) = matches.next() else {
            selected.push(independent[i]);
            continue;
        };
        let chosen = if matches
            .clone()
            .all(|p| p.config == first.config && first.config.matches_hook_extensions(&p.config))
        {
            first
        } else {
            let mut exact = std::iter::once(first)
                .chain(matches)
                .filter(|p| parent.matches_configuration(p));
            let error = || {
                format!(
                    "explicit parent {} matches different Git configurations",
                    i + 1
                )
            };
            let chosen = exact.next().ok_or_else(error)?;
            if !exact.all(|p| {
                p.config == chosen.config && chosen.config.matches_hook_extensions(&p.config)
            }) {
                return Err(error().into());
            }
            chosen
        };
        selected.push(Some((&chosen.lock, &chosen.config)));
    }
    Ok(selected)
}

impl GitSource {
    fn open(reference: &str, workspace_root: Option<&Path>) -> Result<(String, Self)> {
        #[cfg(feature = "bench-profile")]
        let revision_span = locksmith::profile::span("git_revision");
        let (commit, prefix, mut blobs) = git::Blobs::open_revision(
            reference,
            workspace::CONFIG_FILES,
            &workspace::DEFAULT_HOOK_FILES,
        )?;
        #[cfg(feature = "bench-profile")]
        drop(revision_span);
        let depth = workspace::parent_depth(&std::env::current_dir()?, workspace_root)?;
        let file = format!("{prefix}pnpm-lock.yaml");
        let text = blobs
            .read(&commit, &file)?
            .ok_or_else(|| format!("missing {reference}:{file}"))?;
        Ok((
            text,
            Self {
                commit,
                prefix,
                depth,
                blobs,
                pending_members: None,
            },
        ))
    }

    fn npmrc(&mut self) -> Result<Option<String>> {
        self.blobs
            .read(&self.commit, &format!("{}.npmrc", self.prefix))
    }

    fn context_hooks(
        &mut self,
        version: Option<node_semver::Version>,
        config: &mut WorkspaceConfig,
        ui: &Ui,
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
            ui,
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

    // Linked packages, registry publications and the final lock hook observe
    // the state left by one pass over the revision's raw workspace members.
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

impl ParentEvidence {
    // Hook identity was already verified. Compare the caller's other effective
    // settings while allowing Git to supply source text and an omitted path.
    fn matches_configuration(&self, git: &Self) -> bool {
        let mut actual = git.config.clone();
        actual
            .resolution
            .pnpmfile_checksum
            .clone_from(&self.config.resolution.pnpmfile_checksum);
        if !self.config.resolution.parameters.contains_key("pnpmfile") {
            actual.resolution.parameters.remove("pnpmfile");
        }
        actual == self.config && actual.matches_hook_extensions(&self.config)
    }
}

struct RecoveredMerge {
    input: RepairInput,
    parents: [Option<ParentEvidence>; 2],
}

fn hook_is_independent(target: &WorkspaceConfig, lock: &Lockfile) -> bool {
    !target.resolution.has_pnpmfile()
        || target.has_identity_pnpmfile(lock.project().and_then(|p| p.get("pnpmfileChecksum")))
}

fn git_parent_evidence(
    git: &mut GitSource,
    text: &str,
    target: &WorkspaceConfig,
    ui: &Ui,
) -> Result<Vec<Option<ParentEvidence>>> {
    let mut evidence = Vec::new();
    let inputs = crate::hooks::ParentInputs::new(target);
    let file = format!("{}pnpm-lock.yaml", git.prefix);
    for parent in git.blobs.parents(&git.commit)? {
        let bytes = git.blobs.read_bytes(&parent, &file, usize::MAX)?;
        let source = (|| -> Result<Option<ParentEvidence>> {
            let Some(bytes) = bytes.filter(|b| b != text.as_bytes()) else {
                return Ok(None);
            };
            let (lock, project) = read_parent(git, &parent, String::from_utf8(bytes)?)?;
            let load = || parent_configuration(git, &parent, project, ui);
            let config = if hook_is_independent(target, &lock) {
                load()?
            } else if let Some(config) = inputs.witness(
                lock.project().and_then(|p| p.get("pnpmfileChecksum")),
                &parent,
                &git.commit,
                &file,
                load,
            )? {
                config
            } else {
                return Ok(None);
            };
            Ok(Some(ParentEvidence { lock, config }))
        })();
        evidence.push(match source {
            Ok(parent) => parent,
            Err(e) => {
                ui.warning(format!("skipping unusable parent {parent}: {e}"));
                None
            }
        });
    }
    Ok(evidence)
}

fn read_parent(git: &mut GitSource, revision: &str, source: String) -> Result<(Lockfile, Project)> {
    let project = Project::read_with_depth(
        &mut git.blobs,
        revision,
        &git.prefix,
        RepairInput::recorded_pnpm_version(&source),
        git.depth,
    )?;
    let lock = Lockfile::parse_for_pnpm(source, project.pnpm_version.as_ref())?;
    Ok((lock, project))
}

fn parent_configuration(
    git: &GitSource,
    revision: &str,
    mut project: Project,
    ui: &Ui,
) -> Result<WorkspaceConfig> {
    Hooks::configure_git(
        &mut project,
        revision,
        &git.prefix,
        git.depth,
        &git.blobs.conflicts,
        ui,
    )?;
    project.configuration()
}

fn recover_merge_snapshots(
    git: &mut GitSource,
    text: &str,
    context: &RepairContext<'_>,
    ui: &Ui,
) -> Result<Option<RecoveredMerge>> {
    let parents = git.blobs.parents(&git.commit)?;
    let [ours, theirs] = parents.as_slice() else {
        return Ok(None);
    };
    let base = git::merge_base(ours, theirs)?;
    let file = format!("{}pnpm-lock.yaml", git.prefix);
    let revisions = [base.as_str(), ours, theirs];
    let [base, ours, theirs] = revisions.map(|revision| -> Result<_> {
        let source = git
            .blobs
            .read(revision, &file)?
            .ok_or_else(|| format!("missing {revision}:{file}"))?;
        let identical = source == text;
        let (lock, project) = read_parent(git, revision, source)?;
        let config = parent_configuration(git, revision, project, ui)?;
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
                    &git.commit,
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
