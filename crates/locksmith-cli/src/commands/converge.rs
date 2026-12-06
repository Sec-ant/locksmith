//! Converge the installed candidate in the current workspace against a Git ref.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::Path,
};

use locksmith::{Lockfile, ManifestChange};
use serde_json::Value;

use crate::{
    git::{self, Blobs},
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

pub(super) fn run(
    reference: &str,
    allow_network: bool,
    no_orphans: bool,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<(String, Lockfile, Option<u64>)> {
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
    let max_depth = workspace::parent_depth(&std::env::current_dir()?, workspace_root)?;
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
    for key in project
        .config
        .as_object()
        .unwrap()
        .keys()
        .chain(working.config.as_object().unwrap().keys())
    {
        let a = project.config.get(key);
        let b = working.config.get(key);
        let supported = match key.as_str() {
            "catalog" | "catalogs" | "overrides" | "packageExtensions" | "configDependencies" => {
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
        if a != b && !supported {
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
        workspace::file_inputs_with_depth(&project.config, max_depth)?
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
            let baseline = scope.spawn(move || Lockfile::try_from(baseline_text));
            let manifests =
                || workspace_manifests(&project, &working, blobs, tree, prefix, max_depth);
            let candidate = || candidate_text.map(Lockfile::try_from).transpose();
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
    let patches = if base_config.requires_bootstrap_reconciliation(&config, &baseline, &candidate) {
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
    let result = crate::registry::resolve(
        crate::registry::Lookup::Converge,
        &work_hooks,
        allow_network.then_some(crate::registry::ProjectRc::Working),
        &working.config,
        working.pnpm_version.as_ref().map(|v| v.major()),
        ui,
        |registry| {
            let result = locksmith::converge(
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
            .map_err(|e| vec![e])?;
            if work_hooks.reads_packages() {
                config.verify_converged_publications(&result, &baseline, &candidate, registry)?;
            }
            Ok(result)
        },
    )?;
    work_hooks.check_lock(&result)?;
    policy.check_peers(&working.config, &result, &after, ui)?;
    Ok((
        original_working,
        result,
        working.pnpm_version.as_ref().map(|v| v.major()),
    ))
}

enum WorktreeManifest {
    Clean(String),
    Loaded(Option<Value>),
}

fn try_fast_worktree_manifests(
    working: &Project,
    repo: &git::local::LocalRepo,
    prefix: &str,
    max_depth: usize,
) -> Option<Result<Vec<(String, WorktreeManifest)>>> {
    if !prefix.is_empty() || max_depth != 0 || repo.has_conversion_config {
        return None;
    }
    let members = Members::new_with_depth(working, max_depth, Path::new(prefix)).ok()?;
    if !members.is_simple_workspace() {
        return None;
    }
    let index = repo.read_index()?;
    let canonical_root = std::env::current_dir().ok()?.canonicalize().ok()?;
    let (candidates, has_symlinks) = members
        .candidate_directories_on_disk_info(&canonical_root)
        .ok()?;
    if has_symlinks {
        return None;
    }
    // Require every candidate on disk to have a tracked package.json and every
    // tracked member manifest in the index to be present in candidates.
    let mut work = Vec::with_capacity(candidates.len());
    for id in candidates.keys() {
        let manifest_path = format!("{id}/package.json");
        let entry = index.entries.get(&manifest_path)?;
        work.push((id.clone(), entry.clone()));
    }
    for path in index.entries.keys() {
        if let Some((dir, name)) = path.rsplit_once('/')
            && workspace::MANIFEST_NAMES.contains(&name)
            && members.contains(dir)
            && !candidates.contains_key(dir)
        {
            return None;
        }
    }
    let converted = git::checkout_conversion_paths(
        &canonical_root,
        work.iter().map(|(id, _)| format!("{id}/package.json")),
    )
    .ok()?;
    let index_mtime = index.mtime;
    let parts = crate::status::parallel_chunks(&work, 32, 16, 16, |slice| {
        let mut out = Vec::with_capacity(slice.len());
        for (id, entry) in slice {
            let path = format!("{id}/package.json");
            let item = match fs::symlink_metadata(&path) {
                Ok(meta)
                    if !converted.contains(&path) && entry.matches_stat(&meta, index_mtime) =>
                {
                    WorktreeManifest::Clean(entry.oid_hex())
                }
                _ => WorktreeManifest::Loaded(
                    workspace::read_manifest(id, working_file).map_err(|e| e.to_string())?,
                ),
            };
            out.push((id.clone(), item));
        }
        Ok::<_, String>(out)
    });
    let mut combined = Vec::with_capacity(work.len());
    for part in parts {
        match part {
            Ok(items) => combined.extend(items),
            Err(e) => return Some(Err(e.into())),
        }
    }
    Some(Ok(combined))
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
    let local_repo = blobs.local_repo().cloned();
    let (before_res, after_res) = std::thread::scope(|scope| {
        let before = scope.spawn(move || {
            workspace::manifests_with_depth_and_oids(project, &mut blobs, tree, prefix, max_depth)
                .map_err(|error| error.to_string())
        });
        let fast = (|| -> Result<Option<Vec<(String, WorktreeManifest)>>> {
            #[cfg(feature = "bench-profile")]
            let _span = locksmith::profile::span("worktree_manifests");
            if let Some(repo) = local_repo.as_ref()
                && let Some(items) = try_fast_worktree_manifests(working, repo, prefix, max_depth)
            {
                return Ok(Some(items?));
            }
            let dirs: Vec<_> = Members::new_with_depth(working, max_depth, Path::new(prefix))?
                .working_directories(prefix)?
                .into_iter()
                .collect();
            for part in crate::status::parallel_chunks(&dirs, 32, 16, 16, |slice| {
                let mut out = Vec::with_capacity(slice.len());
                for id in slice {
                    if let Some(manifest) =
                        workspace::read_manifest(id, working_file).map_err(|e| e.to_string())?
                    {
                        out.push((id.clone(), manifest));
                    }
                }
                Ok::<_, String>(out)
            }) {
                for (id, manifest) in part? {
                    after.insert(id, manifest);
                }
            }
            Ok(None)
        })();
        (
            before.join().expect("committed manifest reader panicked"),
            fast,
        )
    });
    let (before, committed_oids) = before_res?;
    if let Some(items) = after_res? {
        for (id, item) in items {
            match item {
                WorktreeManifest::Loaded(Some(manifest)) => {
                    after.insert(id, manifest);
                }
                WorktreeManifest::Loaded(None) => {}
                WorktreeManifest::Clean(index_oid) => {
                    if committed_oids
                        .get(&id)
                        .is_some_and(|(name, oid)| name == "package.json" && oid == &index_oid)
                    {
                        after.insert(id.clone(), before[&id].clone());
                    } else if let Some(manifest) = workspace::read_manifest(&id, working_file)? {
                        after.insert(id, manifest);
                    }
                }
            }
        }
    }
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
            && let Some(manifest) = workspace::read_manifest(id, working_file)?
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
