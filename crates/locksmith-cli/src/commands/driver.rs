//! Non-interactive Git low-level merge driver and setup helper for pnpm lockfiles.
use std::{
    collections::BTreeSet,
    env,
    ffi::OsString,
    io::{self, Write},
    path::Path,
    process::Command,
};

use locksmith::{Lockfile, MergeContext};

use crate::{
    args::DriverSetupArgs,
    git,
    lockfiles::{Sources, write_atomic},
    status::{ExitStatus, Result},
    ui::Ui,
    workspace::{self, Members, Project},
};

fn project_conflicts(
    conflicts: &BTreeSet<Vec<u8>>,
    prefix: &str,
    projects: &[&Project],
) -> Result<BTreeSet<String>> {
    let mut inputs = BTreeSet::new();
    for name in workspace::CONFIG_FILES {
        inputs.insert(name.to_string());
    }
    let mut workspaces = Vec::new();
    for project in projects {
        workspaces
            .push(Members::new(project).map_err(|e| format!("{prefix}pnpm-workspace.yaml: {e}"))?);
        inputs.extend(workspace::file_inputs(&project.config)?);
    }
    workspace::check_conflicts(conflicts, |path| {
        let Some(path) = path.strip_prefix(prefix) else {
            return false;
        };
        inputs.contains(path)
            || path.rsplit_once('/').is_some_and(|(dir, name)| {
                workspace::MANIFEST_NAMES.contains(&name)
                    && workspaces.iter().any(|w| w.contains(dir))
            })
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

pub(super) fn setup(args: &DriverSetupArgs, ui: &Ui) -> Result<()> {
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
    let driver_cmd = format!("{escaped_bin} driver run{network} -- %O %A %B %P");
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

pub(super) fn run(files: [&OsString; 3], path: &str, allow_network: bool, ui: &Ui) -> Result<()> {
    let prefix = path
        .strip_suffix("pnpm-lock.yaml")
        .filter(|p| p.is_empty() || p.ends_with('/'))
        .ok_or("expected the Git path of pnpm-lock.yaml")?;
    let destination = Path::new(files[1]);
    match resolve(files, path, prefix, allow_network, ui) {
        Ok(yaml) => {
            write_atomic(destination, yaml.as_bytes())?;
            Ok(())
        }
        Err(reason) => {
            ui.print_error(&*reason);
            let [base, ours, theirs] = files;
            let result = Command::new("git")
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
                .args([ours, base, theirs])
                .output()?;
            let message = match result.status.code() {
                Some(0) => {
                    "text merged cleanly; review the unresolved dependency or configuration before staging"
                }
                Some(1..=127) => "resolve the conflict markers before staging",
                _ => {
                    return Err(format!(
                        "git merge-file failed: {}",
                        String::from_utf8_lossy(&result.stderr).trim()
                    )
                    .into());
                }
            };
            write_atomic(destination, &result.stdout)?;
            ui.hint(format!("{path}: {message}"));
            Err(Box::new(ExitStatus(1)))
        }
    }
}

/// A source can witness published records when its hook sees the same inputs.
/// Importers use the declarations produced by executing the target hook.
fn check_hook_declarations(
    result: &Lockfile,
    sources: &Sources,
    context: &MergeContext<'_>,
    revisions: &[String; 3],
    merged_tree: &str,
    lock_path: &str,
    hooks: &crate::hooks::Hooks,
) -> Result<()> {
    let Some(project) = result.project() else {
        return Ok(());
    };
    let hook = &context.configuration.resolution.pnpmfile_checksum;
    if !context.configuration.resolution.has_pnpmfile() {
        if project.get("pnpmfileChecksum").is_some() {
            return Err("source for the recorded pnpmfile is unavailable; merge with the effective workspace declarations".into());
        }
        return Ok(());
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
        return Ok(());
    }
    let parsed;
    let locks = match sources {
        Sources::Parsed(locks) => locks.each_ref().map(Some),
        Sources::Yaml(text) => {
            parsed = text.each_ref().map(|yaml| Lockfile::parse(yaml).ok());
            parsed.each_ref().map(Option::as_ref)
        }
    };
    let inputs = crate::hooks::ParentInputs::new(context.configuration);
    let mut witnesses = Vec::new();
    for ((lock, config), revision) in locks.into_iter().zip(context.configurations).zip(revisions) {
        let Some(source) = lock.and_then(Lockfile::project) else {
            continue;
        };
        if &config.resolution.pnpmfile_checksum != hook
            || source["pnpmfileChecksum"] != project["pnpmfileChecksum"]
        {
            continue;
        }
        if inputs
            .witness(
                source.get("pnpmfileChecksum"),
                revision,
                merged_tree,
                lock_path,
                || Ok(config),
            )?
            .is_some()
        {
            witnesses.push(source);
        }
    }
    // A readPackage hook can also rewrite a published package's children.
    // Records from a side with different inputs cannot witness those edges.
    if witnesses.len() < locks.len() {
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
                    return Err(format!(
                        "pnpmfile may transform {section} / {id}; merge with the effective workspace declarations and verified package records"
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

fn resolve(
    files: [&OsString; 3],
    path: &str,
    prefix: &str,
    allow_network: bool,
    ui: &Ui,
) -> Result<String> {
    let inputs = git::revisions(files, path)?;
    let revisions = &inputs.revisions;
    let (tree, conflicts) = git::merged_tree(&inputs)?;
    let mut blobs = git::Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
    let [base, ours, theirs] = revisions
        .each_ref()
        .map(|r| Project::read(&mut blobs, r, prefix, None));
    let mut sources = [base?, ours?, theirs?];
    let root_conflict = workspace::CONFIG_FILES
        .iter()
        .any(|p| conflicts.contains(format!("{prefix}{p}").as_bytes()));
    if root_conflict {
        project_conflicts(&conflicts, prefix, &sources.each_ref())?;
    }
    blobs.conflicts = conflicts
        .iter()
        .filter(|p| p.as_slice() != path.as_bytes())
        .cloned()
        .collect();
    let locks = Sources::read(files)?;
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
            &format!("{prefix}{path}"),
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
            let mut project = Project::from_manifest(root.clone(), version, &mut read)?;
            let hooks = crate::hooks::Hooks::git(&mut project, &tree, prefix, 0, &conflicts, ui)?;
            let config = crate::resolution::bootstrap_configuration(
                project.configuration()?,
                &project.config,
                lock.map(Into::into),
                || read(".npmrc", false),
            )?;
            Ok(((project, hooks), config))
        })?;
    let dependency_inputs = project_conflicts(&conflicts, prefix, &[&project])?;
    hooks.prepare()?;
    let mut manifests = workspace::manifests(&project, &mut blobs, &tree, prefix)?;
    hooks.manifests(&mut manifests)?;
    if !blobs.conflicts.is_empty() {
        blobs.check_linked_conflicts(
            &tree,
            dependency_inputs
                .iter()
                .filter(|p| {
                    p.as_str() == root_name || !workspace::MANIFEST_NAMES.contains(&p.as_str())
                })
                .map(|p| format!("{prefix}{p}")),
        )?;
    }
    for (source, revision) in sources.iter_mut().zip(revisions) {
        crate::hooks::Hooks::configure_git(source, revision, prefix, 0, &BTreeSet::new(), ui)?;
    }
    let [base, ours, theirs] = sources.each_ref().map(|p| p.configuration());
    let configurations = [base?, ours?, theirs?];
    let patches = workspace::patches(&config, prefix, |file| blobs.read(&tree, file))?;
    let mut settings = None;
    let mut credentials = None;
    if allow_network {
        let path = format!("{prefix}.npmrc");
        settings = blobs.read(&tree, &path)?;
        let side = match target {
            locksmith::MergeTarget::Ours => 1,
            locksmith::MergeTarget::Theirs => 2,
        };
        // Credentials come from the preferred commit, whose paths have no preview conflicts.
        blobs.conflicts.clear();
        credentials = blobs.read(&revisions[side], &path)?;
    }
    drop(blobs);
    let context = MergeContext {
        target,
        manifests: &manifests,
        configurations: configurations.each_ref(),
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let network = allow_network.then_some(crate::registry::Network::Project(
        crate::registry::ProjectRc::Git {
            settings: settings.as_deref(),
            credentials: credentials.as_deref(),
        },
    ));
    let result = crate::resolution::merge_with_context(
        &merge,
        &context,
        &project.config,
        &hooks,
        network,
        ui,
    )?;
    check_hook_declarations(&result, &locks, &context, revisions, &tree, path, &hooks)?;
    hooks.check_lock(&result)?;
    Ok(result.to_yaml(locksmith::FormatOptions::default())?)
}
