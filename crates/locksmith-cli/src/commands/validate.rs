use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Write},
    path::Path,
};

use locksmith::{Lockfile, LockfileError};
use serde_json::json;

use crate::{
    args::ValidateArgs,
    registry::{self, Lookup, Network, ProjectRc},
    status::{ExitStatus, Result},
    ui::Ui,
    workspace::{self, Members, Project},
};

pub(super) fn run(args: &ValidateArgs, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    let outcome = check(args, workspace_root, ui);
    if !args.is_json() {
        return outcome;
    }
    let file_str = args.file.display().to_string();
    let mut out = io::BufWriter::new(io::stdout().lock());
    match outcome {
        Ok(()) => {
            serde_json::to_writer(
                &mut out,
                &json!({
                    "ok": true,
                    "file": file_str,
                    "workspace": args.workspace,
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
                    "workspace": args.workspace,
                    "issues": issues.iter().map(|issue| json!({
                        "document": issue.document.to_string(),
                        "path": issue.path,
                        "message": issue.message,
                    })).collect::<Vec<_>>(),
                }),
                _ => json!({
                    "ok": false,
                    "file": file_str,
                    "workspace": args.workspace,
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

fn check(args: &ValidateArgs, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    let file = &args.file;
    let options = locksmith::ValidateOptions {
        no_orphans: args.no_orphans,
        canonical: args.canonical,
        pnpm_major: args.pnpm_version.as_ref().map(|v| v.major()),
    };
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let lock = Lockfile::try_from(text)?;
    if !args.workspace {
        return Ok(lock.validate(options)?);
    }

    let root = super::lockfile_parent(file);
    let read = |relative: &str| {
        let path = root.join(relative);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display()).into()),
        }
    };
    let read_manifest = |relative: &str| workspace::read_disk_manifest(&root.join(relative));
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
    let mut manifests = BTreeMap::new();
    let mut external_members = BTreeSet::new();
    for part in crate::status::parallel_chunks(&directories, 32, 16, 16, |slice| {
        let mut local_manifests = BTreeMap::new();
        let mut local_external = BTreeSet::new();
        for (id, directory) in slice {
            let manifest =
                workspace::read_manifest(id, read_manifest).map_err(|e| e.to_string())?;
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
    // A registry lookup can retry validation. A linked package must see the
    // same effective manifest throughout this hook session.
    let linked = RefCell::new(BTreeMap::<String, serde_json::Value>::new());
    let read_linked = |id: &str| {
        if let Some(manifest) = linked.borrow().get(id) {
            return Ok(Some(manifest.clone()));
        }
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
        if config.runner_semantics().native_resolver() && !file.starts_with(boundary) {
            return Err(invalid());
        }
        let contents = workspace::read_regular_file(&file)
            .map_err(io)?
            .ok_or_else(invalid)?;
        let manifest =
            workspace::parse_manifest("package.json", &contents).map_err(|_| invalid())?;
        let effective = hooks
            .manifest(manifest)
            .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))?;
        linked.borrow_mut().insert(id.to_owned(), effective.clone());
        Ok(Some(effective))
    };
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("validate_workspace_graph");
    registry::resolve(
        Lookup::Required,
        &hooks,
        args.allow_network
            .then_some(Network::Project(ProjectRc::Working(&canonical_root))),
        &project.config,
        project.pnpm_version.as_ref(),
        ui,
        |registry| {
            lock.validate_workspace_with(
                &locksmith::WorkspaceValidation {
                    manifests: &manifests,
                    external_members: &external_members,
                    configuration: &config,
                    patches: &patches,
                    lockfile_dir: Some(&canonical_root),
                    registry,
                },
                options,
                read_linked,
            )
            .map_err(|e| vec![e])
        },
    )?;
    hooks.check_lock(&lock)
}
