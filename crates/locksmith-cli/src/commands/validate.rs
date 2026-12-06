use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Write},
    path::Path,
};

use locksmith::{Lockfile, LockfileError};
use serde_json::json;

use crate::{
    status::{ExitStatus, Result},
    ui::Ui,
    workspace::{self, Members, Project},
};

pub(super) fn run(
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
            let code = crate::status::error_status(error.as_ref(), true);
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
    let config = crate::resolution::bootstrap_configuration(
        project.configuration()?,
        &project.config,
        Some((&lock).into()),
        || read(".npmrc"),
    )?;
    let patches = workspace::patches_with_depth(&config, max_depth, read)?;
    let directories: Vec<_> =
        Members::candidate_directories_on_disk(&project, &canonical_root, max_depth)?
            .into_iter()
            .collect();
    #[cfg(feature = "bench-profile")]
    let manifests_span = locksmith::profile::span("validate_manifest_reads");
    let boundary = workspace_root.unwrap_or(&canonical_root);
    // For packed Git worktrees without text filters, verify unmodified regular
    // `package.json` files via `.git/index` stat checks and read their blobs
    // from mmap'd packfiles instead of opening thousands of worktree files.
    let git_fast = (directories.len() >= 32)
        .then(|| crate::git::local::LocalRepo::discover_at(&canonical_root))
        .flatten()
        .filter(|repo| {
            repo.has_packs
                && !repo.has_conversion_config
                && !repo.has_promisor
                && repo.canonical_workdir.as_deref().is_some_and(|wd| {
                    let expected = if repo.prefix.is_empty() {
                        wd.to_path_buf()
                    } else {
                        wd.join(repo.prefix.trim_end_matches('/'))
                    };
                    expected == canonical_root
                })
        })
        .and_then(|repo| {
            let index = repo.read_index()?;
            let converted = crate::git::checkout_conversion_paths(
                &canonical_root,
                directories.iter().filter_map(|(id, dir)| {
                    if dir.strip_prefix(&canonical_root).ok()?.to_str()? == id.as_str() {
                        Some(format!("{id}/package.json"))
                    } else {
                        None
                    }
                }),
            )
            .ok()?;
            Some((repo, index, converted))
        });
    let mut manifests = BTreeMap::new();
    let mut external_members = BTreeSet::new();
    for part in crate::status::parallel_chunks(&directories, 32, 16, 16, |slice| {
        let mut local_manifests = BTreeMap::new();
        let mut local_external = BTreeSet::new();
        let reader = git_fast.as_ref().map(|(repo, _, _)| repo.reader());
        for (id, directory) in slice {
            let fast_manifest = git_fast.as_ref().and_then(|(repo, index, converted)| {
                if directory.strip_prefix(&canonical_root).ok()?.to_str()? != id.as_str() {
                    return None;
                }
                let path = format!("{id}/package.json");
                if converted.contains(&path) {
                    return None;
                }
                let index_key = if repo.prefix.is_empty() {
                    path.clone()
                } else {
                    format!("{}{path}", repo.prefix)
                };
                let entry = index.entries.get(&index_key)?;
                let meta = fs::symlink_metadata(directory.join("package.json")).ok()?;
                if !entry.matches_stat(&meta, index.mtime) {
                    return None;
                }
                let crate::git::local::LooseObject::Found(crate::git::ObjectKind::Blob, bytes) =
                    reader.as_ref()?.read_object(&entry.oid_hex(), usize::MAX)?
                else {
                    // patchcov: coverage ignore reason="A valid regular-file Git index entry names a blob, active replacement refs are excluded and this read has no size limit; this guards against index corruption"
                    return None;
                    // patchcov: coverage end
                };
                let text = String::from_utf8(bytes).ok()?;
                workspace::parse_manifest(&format!("{id}/package.json"), &text).ok()
            });
            let manifest = match fast_manifest {
                Some(manifest) => Some(manifest),
                None => workspace::read_manifest(id, read_manifest).map_err(|e| e.to_string())?,
            };
            if let Some(manifest) = manifest {
                // A parent glob can discover ordinary members through a linked ancestor.
                // pnpm treats a directory link at the member itself as an external project.
                let external = if id == ".." || id.starts_with("../") {
                    fs::symlink_metadata(canonical_root.join(id))?.is_symlink()
                } else {
                    !directory.starts_with(boundary)
                };
                if external {
                    local_external.insert(id.clone());
                }
                local_manifests.insert(id.clone(), manifest);
            }
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((local_manifests, local_external))
    }) {
        let (mut more, mut links) =
            part.map_err(|error| -> Box<dyn std::error::Error> { error })?;
        manifests.append(&mut more);
        external_members.append(&mut links);
    }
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
