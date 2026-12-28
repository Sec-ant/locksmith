//! Converge the installed candidate in the current workspace against a Git ref.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::Path,
};

use locksmith::{ConvergeReport, ConvergeStrategy, Convergence, Lockfile, ManifestChange};
use serde_json::Value;

mod explain;
mod pruning;

use crate::{
    args::{ConvergeArgs, Selection},
    git::Blobs,
    policy::Policy,
    status::Result,
    ui::Ui,
    workspace::{self, Members, Project},
};

fn working_file(path: &str) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}").into()),
    }
}

fn working_manifest_file(path: &str) -> Result<Option<String>> {
    workspace::read_disk_manifest(Path::new(path))
}

pub(super) fn run(args: &ConvergeArgs, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    let strategy = match args.strategy {
        Selection::Installed => ConvergeStrategy::Installed,
        Selection::Stable => ConvergeStrategy::Stable,
    };
    let output = prepare(args, strategy, workspace_root, ui);
    let (original, yaml, report) = match output {
        Ok(run) => run,
        Err(err) => {
            if let Some(path) = &args.report
                && let Err(failure) = explain::failure(
                    path,
                    args.output_mode.output.as_deref(),
                    strategy,
                    err.as_ref(),
                )
            {
                ui.error(format!(
                    "cannot write convergence report {}: {failure}",
                    path.display()
                ));
            }
            return Err(err);
        }
    };
    let mut target = None;
    if let Some(report) = report {
        if let Some(path) = &args.report {
            target = Some(explain::save(
                path,
                args.output_mode.output.as_deref(),
                &report,
            )?);
        }
        if args.explain {
            explain::summary(&report);
        }
        if args.json {
            #[derive(serde::Serialize)]
            struct Plan {
                yaml: String,
                report: ConvergeReport,
            }
            serde_json::to_writer(std::io::stdout().lock(), &Plan { yaml, report })?;
            return Ok(());
        }
    }
    super::emit_transformed(
        &original,
        &yaml,
        "a/pnpm-lock.yaml",
        "b/pnpm-lock.yaml",
        Path::new("pnpm-lock.yaml"),
        &args.output_mode,
        target,
        "pnpm-lock.yaml would change after converge (re-run with --diff to inspect or --write to apply)",
        None,
        ui,
    )
}

fn prepare(
    args: &ConvergeArgs,
    strategy: ConvergeStrategy,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<(String, String, Option<ConvergeReport>)> {
    let reference = &args.reference;
    let allow_network = args.allow_network;
    let no_orphans = args.no_orphans;
    #[cfg(feature = "bench-profile")]
    let revision_span = locksmith::profile::span("git_revision");
    let (tree, prefix, mut blobs) = Blobs::open_revision(
        reference,
        workspace::CONFIG_FILES,
        &workspace::DEFAULT_HOOK_FILES,
    )?;
    let (tree, prefix) = (tree.as_str(), prefix.as_str());
    #[cfg(feature = "bench-profile")]
    drop(revision_span);
    let lockfile_dir = std::env::current_dir()?;
    let max_depth = workspace::parent_depth(&lockfile_dir, workspace_root)?;
    let mut project = Project::read_with_depth(&mut blobs, tree, prefix, None, max_depth)?;
    let mut working = Project::from_files_with_depth(None, max_depth, |p, hook| {
        if hook {
            crate::hooks::working_source(Path::new("."), workspace_root, p)
        } else {
            working_file(p)
        }
    })?
    .require_workspace()?;
    let base_hooks =
        crate::hooks::Hooks::git(&mut project, tree, prefix, max_depth, &blobs.conflicts, ui)?;
    let work_hooks =
        crate::hooks::Hooks::working(&mut working, Path::new("."), workspace_root, max_depth, ui)?;
    base_hooks.prepare()?;
    work_hooks.prepare()?;
    let policy = Policy::from_project(&working);
    let path = format!("{prefix}pnpm-lock.yaml");
    let baseline_text = blobs
        .read(tree, &path)?
        .ok_or_else(|| format!("missing {reference}:{path}"))?;
    let working_text = fs::read_to_string("pnpm-lock.yaml")?;
    let mut base_config = project.configuration()?;
    workspace::apply_manager_policy(&mut base_config);
    let config = crate::resolution::bootstrap_configuration(
        working.configuration()?,
        &working.config,
        Some(working_text.as_str().into()),
        || working_file(".npmrc"),
    )?;
    let upgrade = base_config.changes_pnpm_version(&config);
    let mut removed_permissions = BTreeSet::new();
    for key in project
        .config
        .as_object()
        .unwrap()
        .keys()
        .chain(working.config.as_object().unwrap().keys())
    {
        let a = project.config.get(key);
        let b = working.config.get(key);
        if a == b {
            continue;
        }
        let supported = match key.as_str() {
            "registry"
                if upgrade
                    && base_config.runner_semantics().workspace_yaml_registry()
                        != config.runner_semantics().workspace_yaml_registry() =>
            {
                crate::registry::same_default_registry(
                    [
                        (&project.config, project.pnpm_version.as_ref()),
                        (&working.config, working.pnpm_version.as_ref()),
                    ],
                    working_file(".npmrc")?.as_deref(),
                )?
            }
            "catalog" | "catalogs" | "overrides" | "packageExtensions" | "configDependencies" => {
                true
            }
            "lockfile" => {
                let other_settings = |value: Option<&Value>| {
                    let mut settings = value
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    settings.remove("format");
                    settings
                };
                [a, b].into_iter().flatten().all(Value::is_object)
                    && other_settings(a) == other_settings(b)
            }
            "permissions" | "allowBuilds" | "patchedDependencies"
                if config.runner_semantics().prunes_unused_rules()
                    && let Some(removed) =
                        pruning::removed(&project.config, &working.config, key) =>
            {
                if key != "patchedDependencies" {
                    removed_permissions.extend(removed);
                }
                true
            }
            "patchedDependencies"
            | "onlyBuiltDependencies"
            | "allowBuilds"
            | "ignoredBuiltDependencies"
            | "trustLockfile"
            | "verifyDepsBeforeRun"
            | "pmOnFail"
            | "ignorePnpmfile"
            | "minimumReleaseAgeExclude"
            | "pnpmfileChecksum" => upgrade,
            _ => false,
        };
        if !supported {
            return Err(format!("changed workspace setting {key} in pnpm-workspace.yaml or package.json requires resolution").into());
        }
    }
    if project.workspace != working.workspace {
        return Err("workspace membership changed in pnpm-workspace.yaml".into());
    }
    let mut files = if upgrade {
        let mut hooks = workspace::hook_paths_with_depth(&project.config, max_depth)?;
        hooks.extend(workspace::hook_paths_with_depth(
            &working.config,
            max_depth,
        )?);
        hooks.sort_unstable();
        hooks.dedup();
        hooks
    } else {
        // Only files still referenced by the working settings must remain
        // unchanged. pnpm removes the patch file with its pruned selector.
        workspace::file_inputs_with_depth(&working, max_depth)?
    };
    files.push(".npmrc".into());
    for path in files {
        let committed_path = workspace::repo_relative(prefix, &path, max_depth)?;
        if blobs.read(tree, &committed_path)? != working_file(&path)? {
            return Err(
                format!("converge requires unchanged workspace configuration: {path}").into(),
            );
        }
    }
    // Both sides share the registry settings checked above. The resolved routes
    // are evidence for checking omitted bootstrap tarball URLs.
    base_config
        .config_registries
        .clone_from(&config.config_registries);
    let original_working = working_text.clone();
    let candidate_text = (baseline_text != working_text).then_some(working_text);

    #[cfg(feature = "bench-profile")]
    let inputs_span = locksmith::profile::span("converge_input_collection");
    let (baseline, candidate, [mut before, mut after]) =
        std::thread::scope(|scope| -> Result<_> {
            let parallel = candidate_text
                .as_ref()
                .is_some_and(|text| crate::lockfiles::parallel_parse(text.len() as u64));
            let base_runner = base_config.pnpm_version.as_ref();
            let baseline =
                scope.spawn(move || Lockfile::parse_for_pnpm(baseline_text, base_runner));
            let manifests =
                || workspace_manifests(&project, &working, blobs, tree, prefix, max_depth);
            let candidate = || {
                candidate_text
                    .map(|text| Lockfile::parse_for_pnpm(text, config.pnpm_version.as_ref()))
                    .transpose()
            };
            let (manifests, candidate) = if parallel {
                let worker = scope.spawn(candidate);
                (
                    manifests()?,
                    worker.join().expect("lockfile parser panicked"),
                )
            } else {
                (manifests()?, candidate())
            };
            let baseline = baseline.join().expect("lockfile parser panicked")?;
            let candidate = candidate?.unwrap_or_else(|| baseline.clone());
            Ok((baseline, candidate, manifests))
        })?;
    #[cfg(feature = "bench-profile")]
    drop(inputs_span);
    let read_link = |id: &str| {
        workspace::linked::working_target(
            &lockfile_dir,
            workspace_root.unwrap_or(&lockfile_dir),
            &config,
            id,
        )
    };
    pruning::check_permissions(&removed_permissions, &candidate, &after, read_link)?;
    let patches = if base_config.requires_bootstrap_reconciliation(&config, &baseline, &candidate)
        || config
            .patches
            .as_ref()
            .is_some_and(|rules| !rules.is_empty())
    {
        workspace::patches_with_depth(&config, max_depth, working_file)?
    } else {
        BTreeMap::new()
    };
    base_hooks.manifests(&mut before)?;
    let recorded = include_generated_members(
        &working, &baseline, &candidate, max_depth, &before, &mut after,
    )?;
    work_hooks.manifests(&mut after)?;
    for id in &recorded {
        let record = &baseline.project().expect("recorded importer")["importers"][id];
        let installed = candidate.project().and_then(|p| p["importers"].get(id));
        before.insert(
            id.clone(),
            locked_manifest(id, record, installed, after.get(id))?,
        );
    }
    let importers: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let changes: Vec<_> = importers
        .into_iter()
        .map(|id| ManifestChange {
            importer: id,
            before: before.get(id),
            after: after.get(id),
        })
        .collect();
    let home = std::env::home_dir().filter(|path| path.is_absolute());
    let (result, report) = crate::registry::resolve(
        crate::registry::Lookup::Converge,
        &work_hooks,
        allow_network.then_some(crate::registry::Network::Project(
            crate::registry::ProjectRc::Working(&lockfile_dir),
        )),
        &working.config,
        working.pnpm_version.as_ref(),
        ui,
        |registry| {
            let mut request = Convergence::new(
                &baseline,
                &candidate,
                &changes,
                locksmith::ConvergeOptions {
                    baseline_configuration: Some(&base_config),
                    configuration: Some(&config),
                    patches: Some(&patches),
                    recorded_baselines: Some(&recorded),
                    registry,
                    no_orphans,
                },
            )
            .strategy(strategy)
            .in_workspace(
                locksmith::FileRoots {
                    lockfile_dir: &lockfile_dir,
                    home_dir: home.as_deref(),
                },
                work_hooks.reads_packages(),
            );
            for (id, name) in &args.keep_installed {
                request = request.keep_installed(id, name);
            }
            let (result, report) = if args.json || args.explain || args.report.is_some() {
                request.plan().map(|p| (p.lockfile, Some(p.report)))
            } else {
                request.resolve().map(|l| (l, None))
            }
            .map_err(|e| vec![e])?;
            if work_hooks.reads_packages() {
                config.verify_converged_publications(&result, &baseline, &candidate, registry)?;
            }
            Ok((result, report))
        },
    )?;
    pruning::check_permissions(&removed_permissions, &result, &after, read_link)?;
    work_hooks.check_lock(&result)?;
    policy.check_peers(&working.config, &result, &after, ui)?;
    if ui.verbose && !ui.quiet {
        let base = baseline.project().expect("checked baseline project");
        let [
            (raw, raw_existing, raw_packages),
            (kept, kept_existing, kept_packages),
        ] = [&candidate, &result].map(|lock| {
            let project = lock.project().expect("checked project");
            let added = |section: &'static str| {
                project[section]
                    .as_object()
                    .into_iter()
                    .flat_map(|rows| rows.keys())
                    .filter(move |key| base[section].get(*key).is_none())
            };
            let mut snapshots = 0;
            let mut existing = 0;
            for key in added("snapshots") {
                snapshots += 1;
                existing +=
                    usize::from(base["packages"].get(locksmith::package_key(key)).is_some());
            }
            (snapshots, existing, added("packages").count())
        });
        ui.verbose(format!(
            "convergence relative to baseline: snapshots added {raw} -> {kept}, of existing releases {raw_existing} -> {kept_existing}, packages added {raw_packages} -> {kept_packages}"
        ));
    }
    let format = locksmith::FormatOptions {
        canonical: args.canonical,
        pnpm_major: working.pnpm_version.as_ref().map(|v| v.major()),
    };
    let yaml = result.to_yaml(format)?;
    Ok((original_working, yaml, report))
}

fn read_worktree_manifests(dirs: &[String], after: &mut BTreeMap<String, Value>) -> Result<()> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("worktree_manifests");
    for part in crate::status::parallel_chunks(dirs, 32, 16, 16, |slice| {
        let mut out = Vec::with_capacity(slice.len());
        for id in slice {
            let Some(manifest) = workspace::read_manifest(id, working_manifest_file)
                .map_err(|error| error.to_string())?
            else {
                continue;
            };
            out.push((id.clone(), manifest));
        }
        Ok::<_, String>(out)
    }) {
        for (id, manifest) in part? {
            after.insert(id, manifest);
        }
    }
    Ok(())
}

fn workspace_manifests(
    project: &Project,
    working: &Project,
    mut blobs: Blobs,
    tree: &str,
    prefix: &str,
    max_depth: usize,
) -> Result<[BTreeMap<String, Value>; 2]> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("converge_manifest_collection");
    let mut after = if working.has_root_manifest {
        BTreeMap::from([(".".into(), working.root.clone())])
    } else {
        BTreeMap::new()
    };
    if !working.workspace {
        return Ok([
            workspace::manifests_with_depth(project, &mut blobs, tree, prefix, max_depth)?,
            after,
        ]);
    }
    let (before, worktree_result) = std::thread::scope(|scope| {
        let before = scope.spawn(move || {
            workspace::manifests_with_depth(project, &mut blobs, tree, prefix, max_depth)
                .map_err(|error| error.to_string())
        });
        let worktree_result = (|| -> Result<()> {
            let dirs: Vec<_> = Members::new_with_depth(working, max_depth, Path::new(prefix))?
                .working_directories(prefix)?
                .into_iter()
                .collect();
            read_worktree_manifests(&dirs, &mut after)
        })();
        (
            before.join().expect("committed manifest reader panicked"),
            worktree_result,
        )
    });
    let before = before?;
    worktree_result?;
    Ok([before, after])
}

/// Installed importers can name generated projects whose manifests Git ignores.
fn include_generated_members(
    project: &Project,
    baseline: &Lockfile,
    candidate: &Lockfile,
    max_depth: usize,
    before: &BTreeMap<String, Value>,
    after: &mut BTreeMap<String, Value>,
) -> Result<BTreeSet<String>> {
    let mut recorded = BTreeSet::new();
    if !project.workspace {
        return Ok(recorded);
    }
    let [base, installed] =
        [baseline, candidate].map(|lock| lock.project().and_then(|d| d["importers"].as_object()));
    let unknown: BTreeSet<_> = base
        .into_iter()
        .flatten()
        .filter(|(id, _)| !before.contains_key(*id))
        .chain(
            installed
                .into_iter()
                .flatten()
                .filter(|(id, _)| !after.contains_key(*id)),
        )
        .map(|(id, _)| id)
        .collect();
    if unknown.is_empty() {
        return Ok(recorded);
    }
    let directories = Members::directories_on_disk(
        project,
        &std::env::current_dir()?.canonicalize()?,
        max_depth,
    )?;
    let patterns = Members::new_with_depth(project, max_depth, &std::env::current_dir()?)?;
    for id in unknown {
        if !directories.contains_key(id) && !patterns.contains(id) {
            continue;
        }
        if !after.contains_key(id)
            && directories.contains_key(id)
            && let Some(manifest) = workspace::read_manifest(id, working_manifest_file)?
        {
            after.insert(id.clone(), manifest);
        }
        if !before.contains_key(id) && base.is_some_and(|base| base.contains_key(id)) {
            recorded.insert(id.clone());
        }
    }
    Ok(recorded)
}

fn locked_manifest(
    id: &str,
    record: &Value,
    installed: Option<&Value>,
    current: Option<&Value>,
) -> Result<Value> {
    // An unchanged importer can supply the current peer and package context.
    // Its locked specifiers can still differ from the authored declarations.
    let groups = ["dependencies", "devDependencies", "optionalDependencies"];
    let same_importer = installed == Some(record);
    let mut manifest = serde_json::json!({});
    if let Some(current) = current {
        for (field, value) in current.as_object().expect("parsed workspace manifest") {
            if matches!(field.as_str(), "devEngines" | "pnpm")
                || same_importer && !groups.contains(&field.as_str())
            {
                manifest[field] = value.clone();
            }
        }
        // pnpm records an auto-installed peer in dependencies. Its pin may
        // drift even when both lockfiles record the same effective range.
        if !same_importer && let Some(peers) = current["peerDependencies"].as_object() {
            for (name, specifier) in peers {
                let before = record["dependencies"]
                    .get(name)
                    .and_then(|dep| dep.get("specifier"));
                let after = installed.and_then(|r| r["dependencies"].get(name)?.get("specifier"));
                if before.is_some()
                    && before == after
                    && groups.iter().all(|g| current[g].get(name).is_none())
                {
                    manifest["peerDependencies"][name] = specifier.clone();
                }
            }
        }
    }
    if let Some(meta) = record.get("dependenciesMeta") {
        manifest["dependenciesMeta"] = meta.clone();
    }
    if let Some(directory) = record.get("publishDirectory") {
        manifest["publishConfig"]["directory"] = directory.clone();
        if let Some(link) = record.get("linkDirectory") {
            manifest["publishConfig"]["linkDirectory"] = link.clone();
        }
    }
    for group in groups {
        if let Some(entries) = record.get(group) {
            for (name, edge) in entries
                .as_object()
                .ok_or_else(|| format!("invalid baseline importer {id}/{group}"))?
            {
                let spec = edge["specifier"]
                    .as_str()
                    .ok_or_else(|| format!("missing baseline specifier for {id}/{group}/{name}"))?;
                manifest[group][name] = Value::from(spec);
            }
        }
    }
    Ok(manifest)
}
