//! Load parsed lockfiles for the CLI and Git driver, or raw YAML for merge recovery.
use crate::status::Result;
use locksmith::{Lockfile, LockfileError, MergeInput};
use std::{error::Error, fs, path::Path, thread};

pub(super) fn parallel_parse(bytes: u64) -> bool {
    bytes >= 128 * 1024 && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 3)
}

type ReadResult<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn read_source(path: &Path) -> ReadResult<Lockfile> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Lockfile::try_from(text)?)
}

pub(super) fn read_three<P: AsRef<Path>>(files: [&P; 3]) -> ReadResult<[Lockfile; 3]> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("merge_input_parsing");
    let paths = files.map(AsRef::as_ref);
    // The base size approximates each of the three lockfiles from the same workspace.
    if paths[0]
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
    pub(super) fn read<P: AsRef<Path>>(files: [&P; 3]) -> Result<Self> {
        match read_three(files) {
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
