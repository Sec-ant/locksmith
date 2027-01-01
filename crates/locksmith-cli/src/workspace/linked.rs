//! Read non-member manifests in the same workspace view as the lockfile.
use crate::{git, workspace};
use locksmith::{LockfileError, Value, WorkspaceConfig};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path},
};

type Manifest = Result<Option<Value>, LockfileError>;

pub(crate) enum WorkingTarget {
    OutsideWorkspace,
    Missing,
    Directory,
    Package(Value),
}

fn invalid_manifest(id: &str) -> LockfileError {
    LockfileError::InvalidDocument(format!("no usable linked package manifest at {id:?}"))
}

pub(crate) fn working(
    canonical_root: &Path,
    boundary: &Path,
    config: &WorkspaceConfig,
    id: &str,
) -> Manifest {
    match working_target(canonical_root, boundary, config, id)? {
        WorkingTarget::Missing => Ok(None),
        WorkingTarget::OutsideWorkspace | WorkingTarget::Directory => Err(invalid_manifest(id)),
        WorkingTarget::Package(manifest) => Ok(Some(manifest)),
    }
}

/// Keep the boundary decision separate from missing or malformed manifests.
/// Permission cleanup can use an alias without opening an external package.
pub(crate) fn working_target(
    canonical_root: &Path,
    boundary: &Path,
    config: &WorkspaceConfig,
    id: &str,
) -> Result<WorkingTarget, LockfileError> {
    let directory = canonical_root.join(id);
    let io = |e| LockfileError::WorkspaceInput(format!("{}: {e}", directory.display()));
    let invalid = || invalid_manifest(id);
    let canonical = |path: &Path| {
        path.canonicalize().map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                invalid()
            } else {
                io(e)
            }
        })
    };
    let native = config.runner_semantics().native_resolver();
    let normalized = native.then(|| {
        let mut normalized = canonical_root.to_path_buf();
        for component in Path::new(id).components() {
            if component == Component::ParentDir {
                normalized.pop();
            } else {
                normalized.push(component);
            }
        }
        normalized
    });
    if normalized
        .as_ref()
        .is_some_and(|path| !path.starts_with(boundary))
    {
        return Ok(WorkingTarget::OutsideWorkspace);
    }
    let exists = |path: &Path| match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(e)),
    };
    let missing = !exists(&directory)?;
    if let Some(normalized) = normalized {
        // A missing target in a sparse checkout inherits the location of its
        // nearest existing ancestor. An existing directory has its own identity.
        let existing = if missing {
            normalized
                .ancestors()
                .find(|path| fs::symlink_metadata(path).is_ok())
                .ok_or_else(invalid)?
        } else {
            directory.as_path()
        };
        if !canonical(existing)?.starts_with(boundary) {
            return Ok(WorkingTarget::OutsideWorkspace);
        }
    }
    if missing {
        return Ok(WorkingTarget::Missing);
    }
    for name in workspace::MANIFEST_NAMES {
        let path = directory.join(name);
        if !exists(&path)? {
            continue;
        }
        let file = canonical(&path)?;
        if native && !file.starts_with(boundary) {
            return Err(invalid());
        }
        let contents = workspace::read_regular_file(&file)
            .map_err(io)?
            .ok_or_else(invalid)?;
        return workspace::parse_manifest(name, &contents)
            .map(WorkingTarget::Package)
            .map_err(|_| invalid());
    }
    Ok(WorkingTarget::Directory)
}

pub(crate) fn tracked(
    blobs: &mut git::Blobs,
    tree: &str,
    prefix: &str,
    depth: usize,
    id: &str,
) -> Manifest {
    let root = Path::new(prefix);
    let boundary = root.ancestors().nth(depth).unwrap_or(Path::new(""));
    let path = root.strip_prefix(boundary).expect("ancestor").join(id);
    let path = path
        .to_str()
        .expect("UTF-8 importer path")
        .replace(std::path::MAIN_SEPARATOR, "/");
    let boundary = boundary.to_str().expect("UTF-8 workspace prefix");
    let mut read = || -> crate::status::Result<Value> {
        let missing = || format!("missing linked manifest at {path}");
        let directory = blobs
            .file_object(tree, boundary, &path)?
            .filter(|entry| entry.kind == git::ObjectKind::Tree)
            .ok_or_else(missing)?;
        for name in workspace::MANIFEST_NAMES {
            let path = format!("{path}/{name}");
            let file = match blobs.file_object(tree, boundary, &path)? {
                Some(file) if file.kind == git::ObjectKind::Blob => file,
                None if !blobs.has_entry(&directory.id, name)? => continue,
                _ => return Err(format!("invalid linked manifest at {path}").into()),
            };
            let text = blobs
                .read_object_limit(&file.id, usize::MAX)?
                .ok_or("missing manifest blob")?;
            return workspace::parse_manifest(&path, &text);
        }
        Err(missing().into())
    };
    read()
        .map(Some)
        .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))
}
