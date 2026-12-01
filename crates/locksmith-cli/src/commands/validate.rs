use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use locksmith::{Lockfile, LockfileError};
use serde_json::json;

use crate::{
    ExitStatus, Result,
    ui::Ui,
    workspace::{self, Members, Project},
};

pub fn run(
    file: &Path,
    check_workspace: bool,
    options: locksmith::ValidateOptions,
    workspace_root: Option<&Path>,
    json_output: bool,
    ui: &Ui,
) -> Result<()> {
    let outcome = check(file, check_workspace, options, workspace_root, ui);
    if !json_output {
        return outcome;
    }
    let file_str = file.display().to_string();
    let mut out = io::BufWriter::new(io::stdout().lock());
    match outcome {
        Ok(()) => {
            serde_json::to_writer(
                &mut out,
                &json!({
                    "ok": true,
                    "file": file_str,
                    "workspace": check_workspace,
                    "issues": [],
                }),
            )?;
            writeln!(out)?;
            out.flush()?;
            Ok(())
        }
        Err(error) => {
            let code = match error.downcast_ref::<LockfileError>() {
                Some(
                    LockfileError::Parse(_)
                    | LockfileError::InvalidDocument(_)
                    | LockfileError::InvalidGraph(_)
                    | LockfileError::ManifestMismatch { .. },
                ) => 1,
                _ => 2,
            };
            let report = match error.downcast_ref::<LockfileError>() {
                Some(LockfileError::InvalidGraph(issues)) => json!({
                    "ok": false,
                    "file": file_str,
                    "workspace": check_workspace,
                    "issues": issues.iter().map(|issue| json!({
                        "document": issue.document.to_string(),
                        "path": issue.path,
                        "message": issue.message,
                    })).collect::<Vec<_>>(),
                }),
                _ => json!({
                    "ok": false,
                    "file": file_str,
                    "workspace": check_workspace,
                    "error": error.to_string(),
                    "issues": [],
                }),
            };
            serde_json::to_writer(&mut out, &report)?;
            writeln!(out)?;
            out.flush()?;
            Err(Box::new(ExitStatus(code)))
        }
    }
}

fn check(
    file: &Path,
    check_workspace: bool,
    options: locksmith::ValidateOptions,
    workspace_root: Option<&Path>,
    ui: &Ui,
) -> Result<()> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let lock = Lockfile::try_from(text)?;
    if !check_workspace {
        return Ok(lock.validate(options)?);
    }

    let root = file
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let read = |relative: &str| {
        let path = root.join(relative);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display()).into()),
        }
    };
    let read_manifest = |relative: &str| {
        let path = root.join(relative);
        match workspace::read_regular_file(&path) {
            Ok(Some(text)) => Ok(Some(text)),
            Ok(None) => Err(format!("{}: expected a regular manifest file", path.display()).into()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display()).into()),
        }
    };
    let canonical_root = root.canonicalize()?;
    let max_depth = workspace::parent_depth(&canonical_root, workspace_root)?;
    let manifest = workspace::read_manifest(".", read_manifest)?;
    let has_root_manifest = manifest.is_some();
    let mut project = Project::from_manifest_with_depth(
        manifest.unwrap_or_else(|| serde_json::json!({})),
        lock.recorded_pnpm_version(),
        max_depth,
        |p, hook| {
            if hook {
                crate::hooks::working_source(&canonical_root, workspace_root, p)
            } else {
                read(p)
            }
        },
    )?;
    if !has_root_manifest && !project.workspace {
        return Err("missing root package manifest".into());
    }
    if project.config.get("pnpmfileChecksum").is_none()
        && (project.config["ignorePnpmfile"] == true
            || !project.config["globalPnpmfile"].is_string())
        && lock
            .project()
            .is_some_and(|doc| doc.get("pnpmfileChecksum").is_some())
    {
        lock.validate(locksmith::ValidateOptions {
            pnpm_major: options
                .pnpm_major
                .or_else(|| project.pnpm_version.as_ref().map(|v| v.major())),
            ..options
        })?;
        return Err("workspace validation requires effective manifests: source for the recorded pnpmfile is unavailable".into());
    }
    let hooks =
        crate::hooks::Hooks::working(&mut project, &canonical_root, workspace_root, max_depth, ui)?;
    hooks.prepare()?;
    let config = project.bootstrap_configuration(Some((&lock).into()), || read(".npmrc"))?;
    let patches = workspace::patches_with_depth(&config, max_depth, read)?;
    let mut directories = Members::directories_on_disk(&project, &canonical_root, max_depth)?;
    #[cfg(feature = "bench-profile")]
    let manifests_span = locksmith::profile::span("validate_manifest_reads");
    let boundary = workspace_root.unwrap_or(&canonical_root);
    let collect = |directories: BTreeMap<String, PathBuf>| -> Result<_> {
        let mut manifests = BTreeMap::new();
        let mut external_members = BTreeSet::new();
        for (id, directory) in directories {
            if let Some(manifest) = workspace::read_manifest(&id, read_manifest)? {
                // A parent glob can discover ordinary members through a linked ancestor.
                // pnpm treats a directory link at the member itself as an external project.
                let external = if id == ".." || id.starts_with("../") {
                    fs::symlink_metadata(canonical_root.join(&id))?.is_symlink()
                } else {
                    !directory.starts_with(boundary)
                };
                if external {
                    external_members.insert(id.clone());
                }
                manifests.insert(id, manifest);
            }
        }
        Ok((manifests, external_members))
    };
    let (mut manifests, external_members) = if directories.len() >= 32 {
        let cpus = std::thread::available_parallelism().map_or(2, |cpus| cpus.get());
        let readers = [8, 4]
            .into_iter()
            .find(|&readers| readers <= cpus && readers * 32 <= directories.len())
            .unwrap_or(2);
        let range_size = directories.len().div_ceil(readers);
        // Join adjacent ranges in order so the first manifest error is stable.
        std::thread::scope(|scope| -> Result<_> {
            let mut workers = Vec::with_capacity(readers - 1);
            while directories.len() > range_size {
                let boundary = directories.keys().nth(range_size).unwrap().clone();
                let later = directories.split_off(&boundary);
                let range = std::mem::replace(&mut directories, later);
                workers
                    .push(scope.spawn(move || collect(range).map_err(|error| error.to_string())));
            }
            let last = collect(directories);
            let results = workers
                .into_iter()
                .map(|worker| {
                    worker
                        .join()
                        .expect("manifest reader panicked")
                        .map_err(Into::into)
                })
                .chain([last]);
            let mut manifests = BTreeMap::new();
            let mut external = BTreeSet::new();
            for result in results {
                let (mut more, mut links) = result?;
                manifests.append(&mut more);
                external.append(&mut links);
            }
            Ok((manifests, external))
        })?
    } else {
        collect(directories)?
    };
    if has_root_manifest {
        manifests.insert(".".into(), project.root);
    }
    #[cfg(feature = "bench-profile")]
    drop(manifests_span);
    hooks.manifests(&mut manifests)?;
    let read_linked = |id: &str| {
        let directory = canonical_root.join(id);
        let io = |e| LockfileError::WorkspaceInput(format!("{}: {e}", directory.display()));
        let invalid = || {
            LockfileError::InvalidDocument(format!("no usable linked package manifest at {id:?}"))
        };
        match fs::symlink_metadata(&directory) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(e)),
            Ok(_) => {}
        }
        let file = directory.join("package.json").canonicalize().map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                invalid()
            } else {
                io(e)
            }
        })?;
        if config
            .pnpm_version
            .as_ref()
            .is_some_and(|v| v.major() >= 12)
            && !file.starts_with(boundary)
        {
            return Err(invalid());
        }
        let contents = workspace::read_regular_file(&file)
            .map_err(io)?
            .ok_or_else(invalid)?;
        let manifest =
            workspace::parse_manifest("package.json", &contents).map_err(|_| invalid())?;
        hooks
            .manifest(manifest)
            .map(Some)
            .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))
    };
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("validate_workspace_graph");
    lock.validate_workspace(
        &manifests,
        &external_members,
        &config,
        &patches,
        options,
        read_linked,
    )?;
    hooks.check_lock(&lock)
}
