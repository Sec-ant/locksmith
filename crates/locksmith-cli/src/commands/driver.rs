//! Non-interactive Git low-level merge driver and setup helper for pnpm lockfiles.
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::BTreeSet,
    env,
    io::{self, Write},
    path::Path,
    process::Command,
};

use locksmith::{Lockfile, LockfileError, MergeContext};

use crate::{
    args::{DriverRunArgs, DriverSetupArgs},
    git,
    lockfiles::{Sources, write_atomic},
    policy::Policy,
    status::{ExitStatus, Result},
    ui::Ui,
    workspace::{self, Members, Project},
};

fn project_conflicts(
    conflicts: &BTreeSet<Vec<u8>>,
    prefix: &str,
    depth: usize,
    projects: &[&Project],
) -> Result<BTreeSet<String>> {
    let mut inputs = BTreeSet::new();
    for name in workspace::CONFIG_FILES {
        inputs.insert(format!("{prefix}{name}"));
    }
    let mut workspaces = Vec::new();
    for project in projects {
        workspaces.push(
            Members::new_with_depth(project, depth, Path::new(prefix))
                .map_err(|e| format!("{prefix}pnpm-workspace.yaml: {e}"))?,
        );
        for file in workspace::file_inputs_with_depth(project, depth)? {
            inputs.insert(workspace::repo_relative(prefix, &file, depth)?);
        }
    }
    workspace::check_conflicts(conflicts, |path| {
        inputs.contains(path) || workspaces.iter().any(|w| w.contains_repo_manifest(path))
    })?;
    Ok(inputs)
}

/// Quote a string as a single POSIX shell token, leaving plain safe words unquoted.
fn shell_quote_token(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+'))
    {
        return value.to_string();
    }
    shell_quote_single(value)
}

/// Always quote a string using POSIX single-quote escaping (`'` -> `'\''`).
fn shell_quote_single(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Escape a leading `!` at the pattern layer and apply Git's C-style quoting when needed.
fn quote_gitattributes_pattern(pattern: &str) -> String {
    let needs_quoting = pattern.starts_with('#')
        || pattern
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\'));
    let escaped = if let Some(rest) = pattern.strip_prefix('!') {
        format!("\\!{rest}")
    } else {
        pattern.to_string()
    };
    if !needs_quoting {
        return escaped;
    }
    let mut out = String::with_capacity(escaped.len() + 2);
    out.push('"');
    for ch in escaped.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn detect_local_driver_bin() -> Option<String> {
    let local = Path::new("node_modules/.bin/locksmith");
    let cwd = env::current_dir().ok()?.canonicalize().ok()?;
    let mut full = cwd.join(local);
    let installed_here = full.exists();
    if !installed_here {
        // pnpm exposes the workspace binary to members. An independent nested
        // project or Git checkout has its own installation boundary.
        let project = cwd.ancestors().find(|dir| {
            dir.join("pnpm-workspace.yaml").is_file()
                || dir.join("pnpm-lock.yaml").is_file()
                || dir.join(".git").exists()
        })?;
        full = project.join(local);
        if !full.is_file() {
            return None;
        }
    }
    if let Ok(top) = git::output(&["rev-parse", "--show-toplevel"])
        && let Ok(top_canon) = Path::new(top.trim()).canonicalize()
        && let Ok(rel) = full.strip_prefix(&top_canon)
    {
        let rel = rel.to_string_lossy().replace('\\', "/");
        return Some(format!("./{rel}"));
    }
    installed_here.then(|| full.to_string_lossy().into_owned())
}

/// Git runs a low-level driver at the worktree root, even when setup ran in
/// a subdirectory. Keep the configured path portable across worktrees.
fn relative_root(root: &Path) -> Result<String> {
    let top = git::output(&["rev-parse", "--show-toplevel"])?;
    let top = Path::new(top.strip_suffix('\n').unwrap_or(&top)).canonicalize()?;
    let relative = root
        .strip_prefix(top)
        .map_err(|_| "--workspace-root must be inside the Git worktree")?;
    Ok(relative
        .to_str()
        .ok_or("expected a UTF-8 workspace root")?
        .replace(std::path::MAIN_SEPARATOR, "/"))
}

pub(super) fn setup(args: &DriverSetupArgs, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    let bin = match &args.bin {
        Some(bin) => bin.clone(),
        None if !args.global => detect_local_driver_bin().unwrap_or_else(|| "locksmith".into()),
        None => "locksmith".to_string(),
    };
    let escaped_bin = shell_quote_token(&bin.replace('%', "%%"));
    let network = if args.allow_network {
        " --allow-network"
    } else {
        ""
    };
    let mut driver_cmd = format!("{escaped_bin} driver run{network}");
    if let Some(root) = workspace_root {
        let relative = relative_root(root)?.replace('%', "%%");
        driver_cmd.push_str(" --workspace-root=");
        driver_cmd.push_str(&shell_quote_token(if relative.is_empty() {
            "."
        } else {
            &relative
        }));
    }
    driver_cmd.push_str(" -- %O %A %B %P");
    let quoted_pattern = quote_gitattributes_pattern(&args.lockfile);
    let gitattributes_line = format!("{quoted_pattern} merge=locksmith");
    let scope_flag = if args.global { "--global" } else { "--local" };

    if args.apply {
        let name_status = Command::new("git")
            .args([
                "config",
                scope_flag,
                "merge.locksmith.name",
                "locksmith pnpm lockfile merge driver",
            ])
            .status()?;
        if !name_status.success() {
            return Err("failed to write merge.locksmith.name to git config".into());
        }
        let driver_status = Command::new("git")
            .args([
                "config",
                scope_flag,
                "--",
                "merge.locksmith.driver",
                &driver_cmd,
            ])
            .status()?;
        if !driver_status.success() {
            return Err("failed to write merge.locksmith.driver to git config".into());
        }
        let mut out = io::stdout().lock();
        writeln!(out, "Configured git ({scope_flag}):")?;
        writeln!(out, "  merge.locksmith.driver = {driver_cmd}")?;
        writeln!(out, "\nEnsure .gitattributes contains:")?;
        writeln!(out, "  {gitattributes_line}")?;
        return Ok(());
    }

    let mut out = io::stdout().lock();
    writeln!(out, "# 1. Add to .gitattributes:")?;
    writeln!(out, "{gitattributes_line}")?;
    writeln!(out)?;
    writeln!(out, "# 2. Register the Git merge driver:")?;
    writeln!(
        out,
        "git config {scope_flag} merge.locksmith.name 'locksmith pnpm lockfile merge driver'"
    )?;
    writeln!(
        out,
        "git config {scope_flag} merge.locksmith.driver {}",
        shell_quote_single(&driver_cmd)
    )?;
    ui.hint("pass --apply to write the git config entries automatically");
    Ok(())
}

pub(super) fn run(args: &DriverRunArgs, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    let path = &args.path;
    let prefix = path
        .strip_suffix("pnpm-lock.yaml")
        .filter(|p| p.is_empty() || p.ends_with('/'))
        .ok_or("expected the Git path of pnpm-lock.yaml")?;
    let destination = Path::new(&args.ours);
    // Keep Git's three inputs intact for revision checks and for the resolver.
    // On failure the same output is also what the user will see in the worktree.
    let text = Command::new("git")
        .args([
            "merge-file",
            "-p",
            "-L",
            "ours",
            "-L",
            "base",
            "-L",
            "theirs",
            "--",
        ])
        .args([&args.ours, &args.base, &args.theirs])
        .output()?;
    let candidate = if text.status.success() {
        std::str::from_utf8(&text.stdout).ok()
    } else {
        None
    };
    match resolve(args, prefix, candidate, workspace_root, ui) {
        Ok(yaml) => {
            write_atomic(destination, yaml.as_bytes())?;
            Ok(())
        }
        Err(reason) => {
            ui.print_error(&*reason);
            let message = match text.status.code() {
                Some(0) => {
                    "text merged cleanly; review the unresolved dependency or configuration before staging"
                }
                Some(1..=127) => "resolve the conflict markers before staging",
                _ => {
                    return Err(format!(
                        "git merge-file failed: {}",
                        String::from_utf8_lossy(&text.stderr).trim()
                    )
                    .into());
                }
            };
            write_atomic(destination, &text.stdout)?;
            ui.hint(format!("{path}: {message}"));
            Err(Box::new(ExitStatus(1)))
        }
    }
}

/// A source can witness published records when its hook sees the same inputs.
/// Importers use the declarations produced by executing the target hook.
fn missing_hook_record<'a>(
    result: &Lockfile,
    context: &MergeContext<'_>,
    hooks: &crate::hooks::Hooks,
    witnesses: impl FnOnce(&serde_json::Value) -> Result<Vec<&'a serde_json::Value>>,
) -> Result<Option<String>> {
    let project = result
        .project()
        .expect("contextual merge produced a project");
    if !context.configuration.resolution.has_pnpmfile() {
        if project.get("pnpmfileChecksum").is_some() {
            return Err("source for the recorded pnpmfile is unavailable; merge with the effective workspace declarations".into());
        }
        return Ok(None);
    };
    if !context
        .configuration
        .matches_pnpmfile(project.get("pnpmfileChecksum"))
    {
        return Err(
            "pnpmfileChecksum differs; merge with the effective workspace declarations".into(),
        );
    }
    if !hooks.reads_packages()
        || context
            .configuration
            .has_identity_pnpmfile(project.get("pnpmfileChecksum"))
    {
        return Ok(None);
    }
    let witnesses = witnesses(&project["pnpmfileChecksum"])?;
    // A readPackage hook can also rewrite a published package's children.
    // Records from a side with different inputs cannot witness those edges.
    if witnesses.len() < 3 {
        for section in ["packages", "snapshots"] {
            for (id, record) in project[section].as_object().into_iter().flatten() {
                if !witnesses.iter().any(|w| {
                    w[section].get(id).is_some_and(|source| {
                        if section == "snapshots" {
                            locksmith::same_snapshot(source, record)
                        } else {
                            source == record
                        }
                    })
                }) {
                    return Ok(Some(format!(
                        "pnpmfile may transform {section} / {id}; merge with the effective workspace declarations and verified package records"
                    )));
                }
            }
        }
    }
    Ok(None)
}

struct HookWitnesses<'a> {
    locks: [Option<Cow<'a, Lockfile>>; 3],
    inputs: crate::hooks::ParentInputs<'a>,
    eligible: [OnceCell<Result<bool>>; 3],
}

impl<'a> HookWitnesses<'a> {
    fn new(sources: &'a Sources, context: &MergeContext<'a>) -> Self {
        let locks = match sources {
            Sources::Parsed(locks) => locks.each_ref().map(|lock| Some(Cow::Borrowed(lock))),
            // Recovery can leave one input ambiguous. The other sources
            // must use the same patch identities as contextual resolution.
            Sources::Yaml(text) => [0, 1, 2].map(|side| {
                Lockfile::parse_for_pnpm(
                    &text[side],
                    context.configurations[side].pnpm_version.as_ref(),
                )
                .ok()
                .map(Cow::Owned)
            }),
        };
        Self {
            locks,
            inputs: crate::hooks::ParentInputs::new(context.configuration),
            eligible: Default::default(),
        }
    }

    fn matching(
        &self,
        checksum: &serde_json::Value,
        context: &MergeContext<'_>,
        revisions: &[String; 3],
        merged_tree: &str,
        lock_path: &str,
    ) -> Result<Vec<&serde_json::Value>> {
        let mut witnesses = Vec::new();
        for (side, ((lock, config), revision)) in self
            .locks
            .iter()
            .zip(context.configurations)
            .zip(revisions)
            .enumerate()
        {
            let Some(source) = lock.as_deref().and_then(Lockfile::project) else {
                continue;
            };
            if config.resolution.pnpmfile_checksum
                != context.configuration.resolution.pnpmfile_checksum
                || source["pnpmfileChecksum"] != *checksum
            {
                continue;
            }
            let eligible = self.eligible[side].get_or_init(|| {
                self.inputs
                    .witness(
                        source.get("pnpmfileChecksum"),
                        revision,
                        merged_tree,
                        lock_path,
                        || Ok(config),
                    )
                    .map(|config| config.is_some())
            });
            if *eligible.as_ref().map_err(|error| error.to_string())? {
                witnesses.push(source);
            }
        }
        Ok(witnesses)
    }
}

fn verified_text<'a>(
    (yaml, lock): (&'a str, Lockfile),
    parents: &[Lockfile; 3],
    context: &MergeContext<'_>,
    project: &Project,
    read_linked: impl Fn(&str) -> std::result::Result<Option<serde_json::Value>, LockfileError>,
    ui: &Ui,
) -> Result<Option<Cow<'a, str>>> {
    let resolved = match context.resolve_candidate(&lock, parents.each_ref(), read_linked) {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return Ok(None),
        Err(reason) => {
            ui.verbose(format!("Git's text merge needs resolution: {reason}"));
            return Ok(None);
        }
    };
    if Policy::from_configuration(context.configuration)
        .check_peers(&project.config, &resolved, context.manifests, ui)
        .is_err()
    {
        return Ok(None);
    }
    match resolved {
        Cow::Borrowed(_) => {
            ui.verbose("using Git's text merge after workspace validation");
            Ok(Some(Cow::Borrowed(yaml)))
        }
        Cow::Owned(folded) => {
            ui.verbose("reused target subtrees in Git's validated text merge");
            Ok(Some(Cow::Owned(folded.to_yaml(Default::default())?)))
        }
    }
}

fn resolve<'a>(
    args: &DriverRunArgs,
    prefix: &str,
    candidate: Option<&'a str>,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<Cow<'a, str>> {
    let path = args.path.as_str();
    let files = [&args.base, &args.ours, &args.theirs];
    let root = workspace_root.map(relative_root).transpose()?;
    let boundary = root.as_deref().unwrap_or(prefix);
    let subdir = Path::new(prefix)
        .strip_prefix(boundary)
        .map_err(|_| format!("{path} is outside --workspace-root {boundary}"))?;
    let depth = subdir.components().count();
    let inputs = git::revisions(files, path)?;
    let revisions = &inputs.revisions;
    let (tree, conflicts) = git::merged_tree(&inputs)?;
    let mut blobs = git::Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
    let [base, ours, theirs] = revisions
        .each_ref()
        .map(|r| Project::read_with_depth(&mut blobs, r, prefix, None, depth));
    let mut sources = [base?, ours?, theirs?];
    let root_conflict = workspace::CONFIG_FILES
        .iter()
        .any(|p| conflicts.contains(format!("{prefix}{p}").as_bytes()));
    if root_conflict {
        project_conflicts(&conflicts, prefix, depth, &sources.each_ref())?;
    }
    blobs.conflicts = conflicts
        .iter()
        .filter(|p| p.as_slice() != path.as_bytes())
        .cloned()
        .collect();
    // Parse the clean merge alongside the three inputs. It is an independent
    // candidate and a parse error only disqualifies this candidate.
    let (locks, candidate) = std::thread::scope(|scope| -> Result<_> {
        let worker = candidate
            .map(|yaml| scope.spawn(move || Lockfile::parse(yaml).ok().map(|lock| (yaml, lock))));
        let locks = Sources::read(
            files,
            sources
                .each_ref()
                .map(|source| source.pnpm_version.as_ref()),
            None,
        )?;
        let parsed = worker.and_then(|job| job.join().expect("lockfile parser panicked"));
        Ok((locks, parsed))
    })?;
    let target = git::preferred_target(&inputs)?;
    ui.verbose(format!(
        "git merge driver resolving {path} (preferred target: {})",
        match target {
            locksmith::MergeTarget::Ours => "ours",
            locksmith::MergeTarget::Theirs => "theirs",
        }
    ));
    let mut read = |path: &str, hook: bool| {
        blobs.read_limit(
            &tree,
            &workspace::repo_relative(prefix, path, depth)?,
            if hook {
                workspace::MAX_HOOK_BYTES
            } else {
                usize::MAX
            },
        )
    };
    let (root_name, root) = workspace::read_named_manifest(".", |p| read(p, false))?
        .ok_or("missing root package manifest")?;
    let ((project, hooks), config, merge) =
        target.workspace_for_candidate(Some(&root), locks.inputs(), |lock| -> Result<_> {
            let version = lock.and_then(locksmith::Lockfile::recorded_pnpm_version);
            let mut project =
                Project::from_manifest_with_depth(root.clone(), version, depth, &mut read)?;
            let hooks =
                crate::hooks::Hooks::git(&mut project, &tree, prefix, depth, &conflicts, ui)?;
            let config = crate::resolution::bootstrap_configuration(
                project.configuration()?,
                &project.config,
                lock.map(Into::into),
                || read(".npmrc", false),
            )?;
            Ok(((project, hooks), config))
        })?;
    let dependency_inputs = project_conflicts(&conflicts, prefix, depth, &[&project])?;
    hooks.prepare()?;
    let mut manifests =
        workspace::manifests_with_depth(&project, &mut blobs, &tree, prefix, depth)?;
    hooks.manifests(&mut manifests)?;
    if !blobs.conflicts.is_empty() {
        blobs.check_linked_conflicts(
            &tree,
            dependency_inputs.into_iter().filter(|p| {
                p.strip_prefix(prefix).is_none_or(|name| {
                    name == root_name || !workspace::MANIFEST_NAMES.contains(&name)
                })
            }),
        )?;
    }
    for (source, revision) in sources.iter_mut().zip(revisions) {
        crate::hooks::Hooks::configure_git(source, revision, prefix, depth, &BTreeSet::new(), ui)?;
    }
    let [base, ours, theirs] = sources.each_ref().map(|p| p.configuration());
    let configurations = [base?, ours?, theirs?];
    let patches =
        workspace::repo_patches_with_depth(&config, prefix, depth, |file| blobs.read(&tree, file))?;
    let context = MergeContext {
        target,
        manifests: &manifests,
        configurations: configurations.each_ref(),
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    // A range can point at a tracked link outside the workspace member list.
    // Resolve it against the preview tree, within the same boundary as the globs.
    let blobs = std::cell::RefCell::new(blobs);
    let linked = crate::resolution::LinkedManifests::default();
    let read_linked = linked.reader(&hooks, |id| {
        workspace::linked::tracked(&mut blobs.borrow_mut(), &tree, prefix, depth, id)
    });
    if let (Some(text), Sources::Parsed(parents)) = (candidate, &locks)
        && let Some(yaml) = verified_text(text, parents, &context, &project, &read_linked, ui)?
    {
        return Ok(yaml);
    }
    let mut settings = None;
    let mut credentials = None;
    if args.allow_network {
        let path = format!("{prefix}.npmrc");
        let mut blobs = blobs.borrow_mut();
        settings = blobs.read(&tree, &path)?;
        let side = match target {
            locksmith::MergeTarget::Ours => 1,
            locksmith::MergeTarget::Theirs => 2,
        };
        // Credentials come from the preferred commit, whose paths have no preview conflicts.
        let conflicts = std::mem::take(&mut blobs.conflicts);
        credentials = blobs.read(&revisions[side], &path)?;
        blobs.conflicts = conflicts;
    }
    let network = args
        .allow_network
        .then_some(crate::registry::Network::Project(
            crate::registry::ProjectRc::Git {
                settings: settings.as_deref(),
                credentials: credentials.as_deref(),
            },
        ));
    let parents = OnceCell::new();
    let check_publications = |result: &Lockfile| {
        missing_hook_record(result, &context, &hooks, |checksum| {
            parents
                .get_or_init(|| HookWitnesses::new(&locks, &context))
                .matching(checksum, &context, revisions, &tree, path)
        })
    };
    let accepts_fold = |result: &Lockfile| {
        check_publications(result)
            .map(|missing| missing.is_none())
            .map_err(|error| LockfileError::WorkspaceInput(error.to_string()))
    };
    let accepts_fold = hooks
        .reads_packages()
        .then_some(&accepts_fold as &locksmith::FoldPublicationCheck<'_>);
    let root = env::current_dir()?.join(prefix);
    let result = crate::resolution::merge_with_context(
        &context,
        &project.config,
        &hooks,
        network,
        ui,
        |context| merge.merge_with_verified_subtrees(context, &root, &read_linked, accepts_fold),
    )?;
    if let Some(missing) = check_publications(&result)? {
        return Err(missing.into());
    }
    hooks.check_lock(&result)?;
    Ok(Cow::Owned(
        result.to_yaml(locksmith::FormatOptions::default())?,
    ))
}
