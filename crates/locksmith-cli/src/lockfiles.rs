//! Read lockfiles for the CLI and Git driver and atomically persist their results.
use crate::status::{Result, UsageError};
use cap_std::fs::{Dir, DirBuilder, OpenOptions};
use locksmith::{Lockfile, LockfileError, MergeInput};
use std::{
    error::Error,
    ffi::OsStr,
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

pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = resolve_write_target(path)?;
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let existing_perms = match fs::metadata(&*target) {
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
    temp.persist(&*target)
        .map_err(|e| format!("{}: {}", target.display(), e.error))?;
    Ok(())
}

/// Bind all requested paths together. Recheck the full set before each rename.
pub(super) struct ConvergenceOutputs {
    lock: WriteTarget,
    output: Option<WriteTarget>,
    report: WriteTarget,
}

impl ConvergenceOutputs {
    pub(super) fn resolve(lock: &Path, output: Option<&Path>, report: &Path) -> Result<Self> {
        Ok(Self {
            lock: WriteTarget::resolve(lock)?,
            output: output.map(WriteTarget::resolve).transpose()?,
            report: WriteTarget::resolve(report)?,
        })
    }

    fn check_owners(&self) -> Result<()> {
        self.report.check_owner()?;
        if let Some(output) = &self.output {
            output.check_owner()?;
        }
        // A workspace operation may have retargeted the live lock to the
        // report or output path while the file was being staged.
        self.lock.check_owner()
    }

    pub(super) fn write_report(&self, bytes: &[u8]) -> Result<()> {
        let distinct: &[&WriteTarget] = match &self.output {
            Some(output) => &[&self.lock, output],
            None => &[&self.lock],
        };
        self.report.publish(bytes, distinct, || self.check_owners())
    }

    pub(super) fn write_yaml(
        &self,
        bytes: &[u8],
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let target = self.output.as_ref().unwrap_or(&self.lock);
        target.publish(bytes, &[], || {
            verify()?;
            self.check_owners()
        })
    }
}

/// Rechecking the requested name never redirects the bound rename.
struct WriteTarget {
    requested: PathBuf,
    path: PathBuf,
    directory: Dir,
}

impl WriteTarget {
    fn resolve(requested: &Path) -> Result<Self> {
        let resolved = resolve_write_target(requested)?;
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
        let directory = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
        Ok(Self {
            requested: requested.to_owned(),
            path,
            directory,
        })
    }

    fn name(&self) -> &OsStr {
        self.path.file_name().expect("resolved output file")
    }

    fn same_directory(&self, other: &Self) -> io::Result<bool> {
        use cap_fs_ext::MetadataExt;
        let a = self.directory.dir_metadata()?;
        let b = other.directory.dir_metadata()?;
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    }

    /// A replacement can have identical bytes and still point to another file.
    fn check_owner(&self) -> Result<()> {
        let current = Self::resolve(&self.requested)?;
        if self.path != current.path || !self.same_directory(&current)? {
            return Err(format!(
                "{} changed its destination during convergence",
                self.requested.display()
            )
            .into());
        }
        Ok(())
    }

    /// Use a private sibling directory to stage the actual basename. The
    /// filesystem can identify aliases even when neither final name exists.
    /// All creation, lookup, cleanup and publication use the bound directory.
    fn publish(
        &self,
        bytes: &[u8],
        distinct: &[&Self],
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let options = &mut DirBuilder::new();
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt;
            options.mode(0o700);
        }
        // Builder supplies a random name and retries collisions. Cleanup is
        // relative to the open parent, never an ambient temporary path.
        let scratch = Builder::new().disable_cleanup(true).make_in(".", |path| {
            self.directory
                .create_dir_with(path.file_name().unwrap(), options)
        })?;
        let name = scratch.path().file_name().unwrap();
        let result = self.publish_in(name, bytes, distinct, verify);
        let cleanup = self.directory.remove_dir(name);
        result?;
        cleanup?;
        Ok(())
    }

    fn publish_in(
        &self,
        stage_name: &OsStr,
        bytes: &[u8],
        distinct: &[&Self],
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let stage = self.directory.open_dir(stage_name)?;
        let name = self.name();
        // Create a normal file, including on Windows. A named tempfile retains
        // FILE_ATTRIBUTE_TEMPORARY if published via a directory-relative rename.
        let file = stage.open_with(name, OpenOptions::new().write(true).create_new(true))?;
        let result = self
            .stage_file(&stage, file, bytes, distinct)
            .and_then(|()| {
                // Recheck after the potentially long write, just before publication.
                verify()?;
                stage.rename(name, &self.directory, name)?;
                Ok(())
            });
        if result.is_err() {
            stage.remove_file(name)?;
        }
        result
    }

    fn stage_file(
        &self,
        stage: &Dir,
        mut file: cap_std::fs::File,
        bytes: &[u8],
        distinct: &[&Self],
    ) -> Result<()> {
        let name = self.name();
        for other in distinct {
            if self.same_directory(other)? && stage.try_exists(other.name())? {
                return Err(UsageError(
                    "--report needs a separate file from the lockfile and --output".into(),
                )
                .into());
            }
        }
        if self.directory.try_exists(name)? {
            let permissions = self.directory.symlink_metadata(name)?.permissions();
            file.set_permissions(permissions)?;
        }
        file.write_all(bytes)?;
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
        let targets = ConvergenceOutputs::resolve(&lock, None, &link).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&lock, &link).unwrap();
        assert!(targets.write_report(b"report").is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"original lock");
        assert!(!checked.exists());
    }

    #[test]
    fn retargeting_the_workspace_lock_invalidates_an_in_place_write_even_for_equal_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("pnpm-lock.yaml");
        let old = dir.path().join("old.yaml");
        let other = dir.path().join("other.yaml");
        for file in [&old, &other] {
            fs::write(file, "same").unwrap();
        }
        symlink(&old, &lock).unwrap();
        let targets = ConvergenceOutputs::resolve(&lock, None, &other).unwrap();
        fs::remove_file(&lock).unwrap();
        symlink(&other, &lock).unwrap();
        assert!(targets.write_report(b"report").is_err());
        assert!(targets.write_yaml(b"new", || Ok(())).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"same");
        assert_eq!(fs::read(&lock).unwrap(), b"same");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_separate_output_cannot_replace_a_lock_redirected_after_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("pnpm-lock.yaml");
        let output = dir.path().join("selected.yaml");
        let report = dir.path().join("report.json");
        fs::write(&lock, "original").unwrap();
        fs::write(&output, "replacement").unwrap();
        let targets = ConvergenceOutputs::resolve(&lock, Some(&output), &report).unwrap();
        targets.write_report(b"{}").unwrap();
        fs::remove_file(&lock).unwrap();
        symlink(&output, &lock).unwrap();
        assert!(targets.write_yaml(b"proposal", || Ok(())).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"replacement");
        assert_eq!(fs::read(&report).unwrap(), b"{}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_replaced_report_directory_invalidates_both_publications() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("pnpm-lock.yaml");
        fs::write(&lock, "original").unwrap();
        let parent = dir.path().join("out");
        fs::create_dir(&parent).unwrap();
        let output = parent.join("result");
        let targets = ConvergenceOutputs::resolve(&lock, None, &output).unwrap();
        let moved = dir.path().join("moved");
        fs::rename(&parent, &moved).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::write(&output, "replacement").unwrap();
        assert!(targets.write_report(b"report").is_err());
        assert!(targets.write_yaml(b"proposal", || Ok(())).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"original");
        assert_eq!(fs::read(&output).unwrap(), b"replacement");
        assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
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
