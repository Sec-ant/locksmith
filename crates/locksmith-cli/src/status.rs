//! Common command failures and their process exit statuses.
use locksmith::LockfileError;
use std::{
    error::Error,
    fmt, io,
    thread::{self, ScopedJoinHandle},
};

pub(super) type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Explicit CLI usage error (exit code 2).
#[derive(Debug)]
pub(super) struct UsageError(pub(super) String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for UsageError {}

/// Exit status for a command that has already reported its result.
#[derive(Debug)]
pub(super) struct ExitStatus(pub(super) u8);

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exited with status {}", self.0)
    }
}

impl Error for ExitStatus {}

pub(super) fn error_status(error: &(dyn Error + 'static), validating: bool) -> u8 {
    match error.downcast_ref::<LockfileError>() {
        Some(
            LockfileError::Conflicts(_)
            | LockfileError::ResolutionRequired { .. }
            | LockfileError::UnmetPeers(_),
        ) => 1,
        Some(
            LockfileError::Parse(_)
            | LockfileError::InvalidDocument(_)
            | LockfileError::InvalidGraph(_)
            | LockfileError::ManifestMismatch { .. },
        ) if validating => 1,
        _ => 2,
    }
}

/// Process `items` in ordered chunks across scoped worker threads when large enough.
pub(crate) fn parallel_chunks<T: Sync, R: Send>(
    items: &[T],
    min_len: usize,
    max_workers: usize,
    min_per_worker: usize,
    f: impl Fn(&[T]) -> R + Sync,
) -> Vec<R> {
    let workers = if items.len() < min_len {
        1
    } else {
        let cpus = thread::available_parallelism().map_or(2, |c| c.get());
        cpus.min(max_workers)
            .min(items.len().div_ceil(min_per_worker))
            .max(1)
    };
    if workers <= 1 {
        return vec![f(items)];
    }
    let chunk = items.len().div_ceil(workers);
    let f = &f;
    thread::scope(|scope| {
        collect_chunks(items, chunk, f, |slice| {
            thread::Builder::new().spawn_scoped(scope, move || f(slice))
        })
    })
}

fn collect_chunks<'scope, T: Sync, R: Send + 'scope>(
    items: &'scope [T],
    chunk: usize,
    f: &impl Fn(&[T]) -> R,
    spawn: impl Fn(&'scope [T]) -> io::Result<ScopedJoinHandle<'scope, R>>,
) -> Vec<R> {
    let mut chunks = items.chunks(chunk);
    let first = chunks.next().unwrap_or(&[]);
    let handles: Vec<_> = chunks.map(|slice| (slice, spawn(slice))).collect();
    let mut results = Vec::with_capacity(handles.len() + 1);
    results.push(f(first));
    for (slice, worker) in handles {
        // An OS refusal to create a worker does not stop processing its chunk.
        results.push(match worker {
            Ok(handle) => handle.join().expect("parallel worker panicked"),
            Err(_) => f(slice),
        });
    }
    results
}

#[cfg(test)]
mod tests;
