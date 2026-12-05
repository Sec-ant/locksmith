//! Keep a single Git cat-file process synchronized across object requests.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use super::oid;
use crate::status::Result;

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
            .stderr(Stdio::null())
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
        let Some((_, blob, length)) = self.header(object)? else {
            return Ok(None);
        };
        self.poisoned = true;
        if length > limit {
            return Err(format!("Git blob {object} exceeds {limit} bytes").into());
        }
        let output = self.output.as_mut().expect("cat-file stdout open");
        let bytes = if blob {
            let mut bytes = vec![0; length];
            output.read_exact(&mut bytes)?;
            bytes
        } else {
            io::copy(&mut output.take(length as u64), &mut io::sink())?;
            Vec::new()
        };
        let mut delimiter = [0];
        output.read_exact(&mut delimiter)?;
        if delimiter[0] != b'\n' {
            return Err("invalid git cat-file response".into());
        }
        self.poisoned = false;
        if !blob {
            return Err(format!("expected a Git blob at {object}").into());
        }
        Ok(Some(bytes))
    }

    pub(super) fn header(&mut self, object: &str) -> Result<Option<(String, bool, usize)>> {
        if self.poisoned {
            return Err("git cat-file stream is no longer synchronized".into());
        }
        if object.contains(['\n', '\r']) {
            return Err(format!("invalid git object name: {object:?}").into());
        }
        self.poisoned = true;
        let input = self.input.as_mut().expect("cat-file stdin open");
        writeln!(input, "{object}")?;
        input.flush()?;
        let mut header = String::new();
        self.output
            .as_mut()
            .expect("cat-file stdout open")
            .read_line(&mut header)?;
        if header.trim_end().strip_suffix(" missing") == Some(object) {
            self.poisoned = false;
            return Ok(None);
        }
        let mut fields = header.split_whitespace();
        let id = fields
            .next()
            .filter(|id| oid(id))
            .ok_or_else(|| format!("expected a Git object at {object}"))?;
        let kind = fields.next().ok_or("missing git object type")?;
        let length = fields
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or("missing git object length")?;
        self.poisoned = false;
        let (id_len, blob) = (id.len(), kind == "blob");
        header.truncate(id_len);
        Ok(Some((header, blob, length)))
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        drop(self.input.take());
        drop(self.output.take());
        if self.poisoned {
            let _ = self.child.kill();
            let _ = self.child.wait();
            return;
        }
        if self.child.wait().is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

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
