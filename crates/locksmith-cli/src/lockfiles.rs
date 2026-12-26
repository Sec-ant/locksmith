//! Read lockfiles for the CLI and Git driver and atomically persist their results.
use crate::status::Result;
use locksmith::{Lockfile, LockfileError, MergeInput};
use std::{
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
};
use tempfile::Builder;

pub(super) fn parallel_parse(bytes: u64) -> bool {
    bytes >= 128 * 1024 && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 3)
}

type ReadResult<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub(super) fn read_three<P: AsRef<Path>>(
    files: [&P; 3],
    versions: [Option<&node_semver::Version>; 3],
    manifest: Option<&node_semver::Version>,
) -> ReadResult<[Lockfile; 3]> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("merge_input_parsing");
    let paths = [0, 1, 2].map(|i| (files[i].as_ref(), versions[i]));
    let read_source =
        |(path, version): (&Path, Option<&node_semver::Version>)| -> ReadResult<Lockfile> {
            let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            // A source's own runner and bootstrap pin precede the final manifest.
            let runner = if version.is_none()
                && manifest.is_some()
                && MergeInput::from(text.as_str())
                    .recorded_pnpm_version()
                    .is_none()
            {
                manifest
            } else {
                version
            };
            Ok(Lockfile::parse_for_pnpm(text, runner)?)
        };
    // The base size approximates each of the three lockfiles from the same workspace.
    if paths[0]
        .0
        .metadata()
        .is_ok_and(|file| parallel_parse(file.len().saturating_mul(3)))
    {
        return thread::scope(|scope| {
            let spawn =
                |path| thread::Builder::new().spawn_scoped(scope, move || read_source(path));
            let base = spawn(paths[0]);
            let ours = spawn(paths[1]);
            let theirs = read_source(paths[2]);
            let finish =
                |worker: std::io::Result<thread::ScopedJoinHandle<'_, ReadResult<Lockfile>>>,
                 path| {
                    match worker {
                        Ok(worker) => worker.join().expect("lockfile parser"),
                        Err(_) => read_source(path),
                    }
                };
            Ok([finish(base, paths[0])?, finish(ours, paths[1])?, theirs?])
        });
    }
    Ok([
        read_source(paths[0])?,
        read_source(paths[1])?,
        read_source(paths[2])?,
    ])
}

pub(super) enum Sources {
    Parsed([Lockfile; 3]),
    Yaml([String; 3]),
}

impl Sources {
    pub(super) fn read<P: AsRef<Path>>(
        files: [&P; 3],
        versions: [Option<&node_semver::Version>; 3],
        manifest: Option<&node_semver::Version>,
    ) -> Result<Self> {
        match read_three(files, versions, manifest) {
            Ok(locks) => Ok(Self::Parsed(locks)),
            Err(e)
                if matches!(
                    e.downcast_ref::<LockfileError>(),
                    Some(LockfileError::Parse(_))
                ) =>
            {
                let [base, ours, theirs] = files.map(fs::read_to_string);
                Ok(Self::Yaml([base?, ours?, theirs?]))
            }
            Err(e) => Err(e as Box<dyn Error>),
        }
    }

    pub(super) fn inputs(&self) -> [MergeInput<'_>; 3] {
        match self {
            Self::Parsed(locks) => locks.each_ref().map(MergeInput::from),
            Self::Yaml(text) => text.each_ref().map(|s| MergeInput::from(s.as_str())),
        }
    }
}

const MAX_SYMLINK_DEPTH: usize = 40;

fn resolve_write_target(path: &Path) -> Result<std::borrow::Cow<'_, Path>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {}
        Ok(meta) if meta.is_dir() => {
            return Err(format!("{}: is a directory", path.display()).into());
        }
        Ok(_) => return Ok(std::borrow::Cow::Borrowed(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(std::borrow::Cow::Borrowed(path));
        }
        Err(e) => return Err(format!("{}: {e}", path.display()).into()),
    }
    if let Ok(resolved) = fs::canonicalize(path) {
        return Ok(std::borrow::Cow::Owned(resolved));
    }
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_DEPTH {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = fs::read_link(&current)
                    .map_err(|err| format!("{}: {err}", current.display()))?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."))
                        .join(link_target)
                };
            }
            Ok(meta) if meta.is_dir() => {
                return Err(format!("{}: is a directory", current.display()).into());
            }
            Ok(_) => return Ok(std::borrow::Cow::Owned(current)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(std::borrow::Cow::Owned(current));
            }
            Err(e) => return Err(format!("{}: {e}", current.display()).into()),
        }
    }
    Err(format!("{}: too many levels of symbolic links", path.display()).into())
}

fn stage(target: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let existing_perms = match fs::metadata(target) {
        Ok(meta) if meta.is_dir() => {
            return Err(format!("{}: is a directory", target.display()).into());
        }
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", target.display()).into()),
    };
    let mut builder = Builder::new();
    #[cfg(unix)]
    if existing_perms.is_none() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut temp = builder
        .tempfile_in(dir)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    temp.write_all(bytes)
        .map_err(|e| format!("{}: {e}", target.display()))?;
    if let Some(perms) = existing_perms {
        temp.as_file()
            .set_permissions(perms)
            .map_err(|e| format!("{}: {e}", target.display()))?;
    }
    Ok(temp)
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = resolve_write_target(path)?;
    stage(&target, bytes)?
        .persist(&*target)
        .map_err(|e| format!("{}: {}", target.display(), e.error))?;
    Ok(())
}

/// Resolve a pair of destinations before publishing either file. A final
/// symlink must only be followed once, before the collision check. The
/// directory handle anchors the rename even if a parent link changes.
pub(super) struct WriteTarget {
    path: PathBuf,
    directory: cap_std::fs::Dir,
}

impl WriteTarget {
    pub(super) fn resolve(path: &Path) -> Result<Self> {
        let resolved = resolve_write_target(path)?;
        let path = if resolved.try_exists()? {
            fs::canonicalize(&resolved)?
        } else {
            let parent = resolved
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            fs::canonicalize(parent)?.join(resolved.file_name().ok_or("expected a file name")?)
        };
        let parent = path.parent().ok_or("expected a file")?;
        let directory = cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
        Ok(Self { path, directory })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> Result<()> {
        let mut temp = stage(&self.path, bytes)?.into_temp_path();
        let source = temp.file_name().expect("named temporary file");
        let name = self.path.file_name().expect("resolved output file");
        self.directory.rename(source, &self.directory, name)?;
        temp.disable_cleanup(true);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn publishing_a_checked_destination_never_follows_a_retargeted_link() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("pnpm-lock.yaml");
        let link = dir.path().join("report");
        let checked = dir.path().join("decisions.json");
        fs::write(&lock, "original lock").unwrap();
        symlink(&checked, &link).unwrap();
        let target = WriteTarget::resolve(&link).unwrap();
        assert_ne!(target.path(), fs::canonicalize(&lock).unwrap());
        fs::remove_file(&link).unwrap();
        symlink(&lock, &link).unwrap();
        target.publish(b"report").unwrap();
        assert_eq!(fs::read(&lock).unwrap(), b"original lock");
        assert_eq!(fs::read(&checked).unwrap(), b"report");
    }

    #[test]
    fn write_atomic_follows_dangling_symlink_chains_and_rejects_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let final_target = dir.path().join("real.yaml");
        let hop2 = dir.path().join("hop2.yaml");
        let hop1 = dir.path().join("hop1.yaml");
        symlink(&final_target, &hop2).unwrap();
        symlink(&hop2, &hop1).unwrap();

        write_atomic(&hop1, b"ok\n").unwrap();
        assert!(
            fs::symlink_metadata(&hop1)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&hop2)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&final_target).unwrap(), "ok\n");

        let a = dir.path().join("cycle-a");
        let b = dir.path().join("cycle-b");
        symlink(&b, &a).unwrap();
        symlink(&a, &b).unwrap();
        assert!(write_atomic(&a, b"nope\n").is_err());
    }
}
