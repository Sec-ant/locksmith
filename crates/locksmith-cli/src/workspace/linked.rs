//! Read non-member manifests in the same workspace view as the lockfile.
use crate::{git, workspace};
use locksmith::{LockfileError, Value, WorkspaceConfig};
use std::{fs, io::ErrorKind, path::Path};

type Manifest = Result<Option<Value>, LockfileError>;

pub(crate) fn working(
    canonical_root: &Path,
    boundary: &Path,
    config: &WorkspaceConfig,
    id: &str,
) -> Manifest {
    let directory = canonical_root.join(id);
    let io = |e| LockfileError::WorkspaceInput(format!("{}: {e}", directory.display()));
    let invalid =
        || LockfileError::InvalidDocument(format!("no usable linked package manifest at {id:?}"));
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
    let manifest = workspace::parse_manifest("package.json", &contents).map_err(|_| invalid())?;
    Ok(Some(manifest))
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
    let path = root
        .strip_prefix(boundary)
        .expect("ancestor")
        .join(id)
        .join("package.json");
    let path = path
        .to_str()
        .expect("UTF-8 importer path")
        .replace(std::path::MAIN_SEPARATOR, "/");
    let boundary = boundary.to_str().expect("UTF-8 workspace prefix");
    let mut read = || -> crate::status::Result<Value> {
        let file = blobs
            .file_object(tree, boundary, &path)?
            .filter(|entry| entry.kind == git::ObjectKind::Blob)
            .ok_or_else(|| format!("missing linked manifest at {path}"))?;
        let text = blobs
            .read_object_limit(&file.id, usize::MAX)?
            .ok_or("missing manifest blob")?;
        workspace::parse_manifest(&path, &text)
    };
    read()
        .map(Some)
        .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))
}
