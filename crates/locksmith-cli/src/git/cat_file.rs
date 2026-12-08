//! Keep a buffered Git cat-file process synchronized across object requests.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use super::oid;
use crate::status::Result;

/// Bound the number of outstanding commands even for non-workspace callers.
const MAX_COMMANDS: usize = 512;

type Header = (String, bool, usize);

enum BlobResponse {
    Missing,
    Blob(Vec<u8>),
    Other,
}

pub(super) struct Batch {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    poisoned: bool,
}

impl Batch {
    pub(super) fn open(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = Some(child.stdin.take().expect("piped git stdin"));
        let output = Some(BufReader::new(
            child.stdout.take().expect("piped git stdout"),
        ));
        Ok(Self {
            child,
            input,
            output,
            poisoned: false,
        })
    }

    pub(super) fn read_blob(&mut self, object: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        Ok(self
            .read_blobs(&[object], limit)?
            .pop()
            .expect("one response"))
    }

    pub(super) fn header(&mut self, object: &str) -> Result<Option<Header>> {
        Ok(self.headers(&[object])?.pop().expect("one response"))
    }

    pub(super) fn headers<S: AsRef<str>>(&mut self, objects: &[S]) -> Result<Vec<Option<Header>>> {
        self.exchange("info", objects, parse_header)
    }

    pub(super) fn read_blobs<S: AsRef<str>>(
        &mut self,
        objects: &[S],
        limit: usize,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let responses = self.exchange("contents", objects, |output, object| {
            read_blob_response(output, object, limit)
        })?;
        // Non-blob replies have already been fully drained, along with the
        // other replies in the transaction, so semantic errors can be
        // reported without desynchronizing the reusable stream.
        objects
            .iter()
            .zip(responses)
            .map(|(object, response)| match response {
                BlobResponse::Missing => Ok(None),
                BlobResponse::Blob(bytes) => Ok(Some(bytes)),
                BlobResponse::Other => {
                    Err(format!("expected a Git blob at {}", object.as_ref()).into())
                }
            })
            .collect()
    }

    fn exchange<S: AsRef<str>, R>(
        &mut self,
        command: &str,
        objects: &[S],
        mut read: impl FnMut(&mut BufReader<ChildStdout>, &str) -> Result<R>,
    ) -> Result<Vec<R>> {
        if self.poisoned {
            return Err("git cat-file stream is no longer synchronized".into());
        }
        let mut responses = Vec::with_capacity(objects.len());
        for chunk in objects.chunks(MAX_COMMANDS) {
            let mut request = Vec::new();
            for object in chunk {
                let object = object.as_ref();
                if object.contains(['\n', '\r', '\0']) {
                    return Err(format!("invalid git object name: {object:?}").into());
                }
                writeln!(request, "{command} {object}")?;
            }
            request.extend_from_slice(b"flush\n");
            // With --batch-command --buffer Git queues commands until flush:
            // it reads the whole bounded request before writing any reply.
            // Drain every response before issuing the next request, so neither
            // pipe can block waiting for the other.
            self.poisoned = true;
            let input = self.input.as_mut().expect("cat-file stdin open");
            input
                .write_all(&request)
                .and_then(|()| input.flush())
                .map_err(|error| {
                    format!(
                        "sending git cat-file request for {}: {error}",
                        chunk[0].as_ref()
                    )
                })?;
            let output = self.output.as_mut().expect("cat-file stdout open");
            for object in chunk {
                responses.push(read(output, object.as_ref())?);
            }
            self.poisoned = false;
        }
        Ok(responses)
    }
}

fn parse_header(output: &mut BufReader<ChildStdout>, object: &str) -> Result<Option<Header>> {
    let mut header = String::new();
    if output.read_line(&mut header)? == 0 {
        return Err(
            format!("git cat-file closed its output before responding for {object}").into(),
        );
    }
    let line = header
        .strip_suffix('\n')
        .ok_or_else(|| format!("truncated git cat-file response for {object}"))?;
    if line.strip_suffix(" missing") == Some(object) {
        return Ok(None);
    }
    let mut fields = line.split_whitespace();
    let id = fields
        .next()
        .filter(|id| oid(id))
        .ok_or_else(|| format!("expected a Git object at {object}"))?;
    let blob = match fields.next() {
        Some("blob") => true,
        Some("commit" | "tree" | "tag") => false,
        _ => return Err("invalid git object type".into()),
    };
    let length = fields
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("missing git object length")?;
    if fields.next().is_some() {
        return Err("invalid git cat-file response".into());
    }
    Ok(Some((id.to_owned(), blob, length)))
}

fn read_blob_response(
    output: &mut BufReader<ChildStdout>,
    object: &str,
    limit: usize,
) -> Result<BlobResponse> {
    let Some((_, blob, length)) = parse_header(output, object)? else {
        return Ok(BlobResponse::Missing);
    };
    if length > limit {
        // Do not allocate or drain an unexpectedly oversized object. The
        // exchange is poisoned until Drop closes and terminates the child.
        return Err(format!("Git blob {object} exceeds {limit} bytes").into());
    }
    let response = if blob {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length)?;
        bytes.resize(length, 0);
        output.read_exact(&mut bytes)?;
        BlobResponse::Blob(bytes)
    } else {
        let discarded = io::copy(&mut output.take(length as u64), &mut io::sink())?;
        if discarded != length as u64 {
            return Err("truncated git cat-file response".into());
        }
        BlobResponse::Other
    };
    let mut delimiter = [0];
    output.read_exact(&mut delimiter)?;
    if delimiter[0] != b'\n' {
        return Err("invalid git cat-file response".into());
    }
    Ok(response)
}

impl Drop for Batch {
    fn drop(&mut self) {
        drop(self.input.take());
        drop(self.output.take());
        if self.poisoned || self.child.wait().is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_closed_git_pipe_reports_the_object_being_requested() {
        for before_request in [true, false] {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                if before_request {
                    "exit 128"
                } else {
                    "read -r request; read -r flush; exit 128"
                },
            ]);
            let mut batch = Batch::open(&mut command).unwrap();
            if before_request {
                batch.child.wait().unwrap();
            }
            let error = batch.header("HEAD:file").unwrap_err().to_string();
            assert!(
                error.contains("git cat-file") && error.contains("HEAD:file"),
                "{error}"
            );
        }
    }

    #[test]
    fn rejects_incomplete_or_malformed_batch_responses() {
        let id = "0000000000000000000000000000000000000000";
        // An external Git process may fail mid-response; an invalid frame must
        // never be accepted or allow a subsequent read on the poisoned stream.
        for (response, limit) in [
            (format!("{id} blob 1"), usize::MAX),
            (format!("{id} unknown 1\nx\n"), usize::MAX),
            (format!("{id} blob NaN\nx\n"), usize::MAX),
            (format!("{id} blob 1 unexpected\nx\n"), usize::MAX),
            (format!("{id} blob 2\nx"), usize::MAX),
            (format!("{id} commit 2\nx"), usize::MAX),
            (format!("{id} blob 1\nx!"), usize::MAX),
            (format!("{id} blob 2\nxx\n"), 1),
        ] {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "read -r request; read -r flush; printf '%s' \"$1\"",
                "batch-fixture",
                &response,
            ]);
            let mut batch = Batch::open(&mut command).unwrap();
            assert!(batch.read_blob("HEAD", limit).is_err(), "{response:?}");
            let error = batch.read_blob("HEAD", usize::MAX).unwrap_err().to_string();
            assert!(
                error.contains("no longer synchronized"),
                "{response:?}: {error}"
            );
        }
    }

    #[test]
    fn closes_stdout_when_a_response_header_is_invalid() {
        let command = || {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "read -r request; printf 'invalid header\\n'; exec yes payload",
            ]);
            command
        };
        let mut batch = Batch::open(&mut command()).unwrap();
        let pid = batch.child.id().to_string();
        let (finished, completion) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let malformed = batch.read_blob("HEAD", usize::MAX).is_err();
            drop(batch);
            finished.send(malformed).unwrap();
        });
        let cleared = completion.recv_timeout(std::time::Duration::from_secs(5));
        if cleared.is_err() {
            Command::new("kill").args(["-KILL", &pid]).status().unwrap();
        }
        reader.join().unwrap();
        assert_eq!(cleared, Ok(true));
    }
}
