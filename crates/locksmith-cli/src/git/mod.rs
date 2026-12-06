//! Read the committed merge inputs without consulting a partially updated index.
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    io::{self, BufReader, Write},
    process::{ChildStdout, Command, Output, Stdio},
};

use crate::status::Result;

mod cat_file;
pub(crate) mod local;
mod tree;
use cat_file::Batch;
use tree::TreeEntry;
pub(crate) use tree::{ObjectKind, entries};

pub fn output(args: &[&str]) -> Result<String> {
    checked(Command::new("git").args(args))
}

fn optional_output(args: &[&str]) -> Result<Option<Vec<u8>>> {
    let output = Command::new("git").args(args).output()?;
    match output.status.code() {
        Some(0) => Ok(Some(output.stdout)),
        Some(1) => Ok(None),
        _ => Err(failure(&output).into()),
    }
}

/// Repository hooks may read any tracked file. Compare their inputs from the
/// repository root even when the lockfile belongs to a nested workspace.
pub fn same_non_lock_files(left: &str, right: &str, lock_path: &str) -> Result<bool> {
    let exclude = format!(":(top,exclude,literal){lock_path}");
    Ok(optional_output(&[
        "diff-tree",
        "-r",
        "--quiet",
        "--no-ext-diff",
        "--no-renames",
        "--ignore-submodules=none",
        left,
        right,
        "--",
        ":(top)",
        &exclude,
    ])?
    .is_some())
}

fn revision_and_prefix_git(reference: &str) -> Result<(String, String)> {
    let resolved = output(&[
        "rev-parse",
        "--show-prefix",
        "--verify",
        "--end-of-options",
        &format!("{reference}^{{commit}}"),
    ])?;
    // The prefix may itself contain newlines, so split at the verified OID.
    let (prefix, revision) = resolved
        .trim_end_matches('\n')
        .rsplit_once('\n')
        .ok_or("invalid Git revision and prefix output")?;
    Ok((revision.to_owned(), prefix.to_owned()))
}

fn checked(command: &mut Command) -> Result<String> {
    checked_output(command.output()?)
}

fn checked_output(output: Output) -> Result<String> {
    if !output.status.success() {
        return Err(failure(&output).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn failure(output: &Output) -> String {
    format!(
        "git exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn merge_base(ours: &str, theirs: &str) -> Result<String> {
    let base = output(&["merge-base", "--all", ours, theirs])?;
    if !oid(base.trim()) {
        return Err("Git did not identify a unique merge base".into());
    }
    Ok(base.trim().to_owned())
}

pub struct DriverInputs {
    pub revisions: [String; 3],
    replay: bool,
}

fn replay_commit() -> Result<String> {
    let dir = output(&["rev-parse", "--absolute-git-dir"])?;
    let dir = std::path::Path::new(dir.trim_end());
    let saved = if dir.join("rebase-merge").is_dir() {
        let done = std::fs::read_to_string(dir.join("rebase-merge/done"))?;
        let mut fields = done
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .unwrap_or_default()
            .split_whitespace();
        match fields.next() {
            Some("pick" | "p" | "edit" | "e" | "reword" | "r" | "squash" | "s") => fields.next(),
            Some("fixup" | "f") => match fields.next() {
                Some("-C" | "-c") => fields.next(),
                other => other,
            },
            _ => None,
        }
        .ok_or("cannot identify the commit in this rebase step")?
        .to_owned()
    } else if dir.join("rebase-apply").is_dir() {
        std::fs::read_to_string(dir.join("rebase-apply/original-commit"))?
            .trim()
            .to_owned()
    } else {
        return Err("Git did not identify the incoming merge commit".into());
    };
    if !oid(&saved) {
        return Err("invalid rebase commit".into());
    }
    Ok(saved)
}

pub fn revisions(files: [&OsString; 3], path: &str) -> Result<DriverInputs> {
    // git merge exports one GITHEAD_<object id> for each incoming head.
    let mut heads = env::vars_os().filter_map(|(key, _)| {
        let head = key.to_str()?.strip_prefix("GITHEAD_")?;
        oid(head).then(|| head.to_owned())
    });
    let incoming = heads.next();
    if heads.next().is_some() {
        return Err("the driver requires a two-head git merge".into());
    }
    let current = output(&["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_owned();
    let replay = incoming.is_none();
    let (base, incoming) = if let Some(incoming) = incoming {
        (merge_base(&current, &incoming)?, incoming)
    } else {
        let incoming = replay_commit()?;
        let parents = output(&["rev-list", "--parents", "-1", &incoming])?;
        let fields: Vec<_> = parents.split_whitespace().collect();
        let [_, parent] = fields.as_slice() else {
            return Err("expected a single-parent rebase commit".into());
        };
        (parent.to_string(), incoming)
    };
    let revisions = [base, current, incoming];
    let hashes = checked(
        Command::new("git")
            .args(["hash-object", "--no-filters", "--"])
            .args(files),
    )?;
    let names = revisions.each_ref().map(|r| format!("{r}:{path}"));
    let expected = output(&["rev-parse", &names[0], &names[1], &names[2]])?;
    if hashes != expected {
        return Err(format!("Git's lock inputs do not match the merge revisions at {path}").into());
    }
    Ok(DriverInputs { revisions, replay })
}

fn mainline_tips() -> Result<Vec<String>> {
    if let Some(stdout) = optional_output(&["config", "--null", "--get", "locksmith.mainline"])? {
        let value = String::from_utf8(stdout)?;
        let reference = value.trim_end_matches('\0');
        let tip = output(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ])
        .map_err(|err| format!("invalid locksmith.mainline {reference:?}: {err}"))?;
        return Ok(vec![tip.trim_end().to_owned()]);
    }
    let Some(stdout) = optional_output(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])?
    else {
        return Ok(Vec::new());
    };
    let remote = String::from_utf8(stdout)?.trim().to_owned();
    let name = remote
        .strip_prefix("refs/remotes/origin/")
        .ok_or("invalid origin/HEAD")?;
    let refs = [format!("refs/heads/{name}"), remote];
    let tips = checked(
        Command::new("git")
            .args(["for-each-ref", "--format=%(refname) %(objectname)"])
            .args(&refs),
    )?;
    Ok(tips
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(r, _)| refs.iter().any(|wanted| wanted == r))
        .map(|(_, id)| id.to_owned())
        .collect())
}

/// Prefer a side on mainline history; keep ours for other ties.
pub fn preferred_target(inputs: &DriverInputs) -> Result<locksmith::MergeTarget> {
    let tips = mainline_tips()?;
    let [_, ours, theirs] = &inputs.revisions;
    let on_main = |commit: &str| -> Result<bool> {
        for tip in &tips {
            if commit == tip.as_str()
                || optional_output(&["merge-base", "--is-ancestor", commit, tip])?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    Ok(
        if !tips.contains(ours) && (tips.contains(theirs) || (on_main(theirs)? && !on_main(ours)?))
        {
            locksmith::MergeTarget::Theirs
        } else {
            locksmith::MergeTarget::Ours
        },
    )
}

pub fn merged_tree(inputs: &DriverInputs) -> Result<(String, BTreeSet<Vec<u8>>)> {
    let [base, ours, theirs] = &inputs.revisions;
    // Git 2.38 can preview a merge but cannot specify its base explicitly.
    // Give HEAD's tree the original parent for this preview only. No ref moves.
    let preview_head = if inputs.replay {
        output(&[
            "-c",
            "user.name=locksmith",
            "-c",
            "user.email=locksmith@localhost",
            "commit-tree",
            &format!("{ours}^{{tree}}"),
            "-p",
            base,
            "-m",
            "locksmith rebase preview",
        ])?
    } else {
        ours.clone()
    };
    let mut command = Command::new("git");
    // The preview must neither call us recursively nor execute other external
    // drivers twice. Their overlapping inputs remain conflicts in the preview.
    if let Some(drivers) = optional_output(&[
        "config",
        "-z",
        "--name-only",
        "--get-regexp",
        r"^merge\..*\.driver$",
    ])? {
        for key in std::str::from_utf8(&drivers)?.split_terminator('\0') {
            command.arg("-c").arg(format!("{key}=false"));
        }
    }
    let output = command
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            preview_head.trim(),
            theirs,
        ])
        .output()?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(failure(&output).into());
    }
    let mut records = output.stdout.split(|&b| b == 0);
    let tree = records
        .next()
        .and_then(|field| std::str::from_utf8(field).ok())
        .filter(|s| oid(s))
        .ok_or("invalid git merge-tree result")?;
    Ok((
        tree.into(),
        records
            .filter(|field| !field.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
    ))
}

/// Keep NUL-delimited Git path lists as bytes until the caller selects its inputs.
pub fn output_bytes(args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git").args(args).output()?;
    if !output.status.success() {
        return Err(failure(&output).into());
    }
    Ok(output.stdout)
}

pub fn stream_paths(
    args: &[&str],
    visit: impl FnOnce(&mut BufReader<ChildStdout>) -> Result<()>,
) -> Result<()> {
    let mut child = Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped Git stdout");
    std::thread::scope(|scope| {
        // Drain stderr while the caller consumes stdout; keep BufReader inside the
        // scope so an unwinding panic drops stdout before joining the child thread.
        let child = scope.spawn(move || child.wait_with_output());
        let mut paths = BufReader::new(stdout);
        let visited = visit(&mut paths);
        if visited.is_err() {
            // Keep Git's exit status meaningful if the caller stops reading early.
            let _ = io::copy(&mut paths, &mut io::sink());
        }
        drop(paths);
        let output = child.join().expect("Git output reader panicked")?;
        visited?;
        if !output.status.success() {
            return Err(failure(&output).into());
        }
        Ok(())
    })
}

fn lazy_fetch_disabled() -> Result<bool> {
    if env::var_os("GIT_NO_LAZY_FETCH").is_none() {
        return Ok(false);
    }
    let value = output(&[
        "--config-env=locksmith.noLazyFetch=GIT_NO_LAZY_FETCH",
        "config",
        "--type=bool",
        "--get",
        "locksmith.noLazyFetch",
    ])?;
    Ok(value.trim() == "true")
}

/// Fetch missing selected blobs together on a blobless clone, including link targets.
pub(crate) fn prefetch_manifests<'a>(
    objects: impl ExactSizeIterator<Item = &'a str>,
    local: Option<&local::LocalRepo>,
) -> Result<()> {
    if objects.len() == 0 || lazy_fetch_disabled()? {
        return Ok(());
    }
    if env::var_os("GIT_CONFIG_GLOBAL").is_none_or(|v| v == "/dev/null")
        && env::var_os("GIT_CONFIG_SYSTEM").is_none()
        && local.is_some_and(|repo| !repo.has_promisor)
    {
        return Ok(());
    }
    let Some(remotes) = optional_output(&[
        "config",
        "--null",
        "--type=bool",
        "--get-regexp",
        r"^remote\..*\.promisor$",
    ])?
    else {
        return Ok(());
    };
    let mut names = std::str::from_utf8(&remotes)?
        .split_terminator('\0')
        .filter_map(|record| {
            record
                .strip_suffix(".promisor\ntrue")?
                .strip_prefix("remote.")
        });
    let Some(remote) = names.next() else {
        return Ok(());
    };
    if names.next().is_some() {
        return Ok(());
    }

    let mut missing: BTreeSet<_> = objects.collect();
    let query = missing.iter().copied().collect::<Vec<_>>().join("\n");
    // On Git 2.38, --missing disables lazy fetches and --ignore-missing skips
    // absent input tips. All tips are selected blob IDs, so the walk ends at each one.
    let available = checked_output(with_input(
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            "--missing=allow-any",
            "--ignore-missing",
            "--stdin",
        ],
        query.as_bytes(),
    )?)?;
    for id in available.lines() {
        missing.remove(id);
    }
    if !missing.is_empty() {
        let missing = missing.into_iter().collect::<Vec<_>>().join("\n");
        // If the batch is incomplete, the following cat-file read retries each
        // required blob and reports any manifest that remains unavailable.
        with_input(
            &[
                "-c",
                "fetch.negotiationAlgorithm=noop",
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-prune",
                "--refmap=",
                "--recurse-submodules=no",
                "--filter=blob:none",
                "--stdin",
                "--",
                remote,
            ],
            missing.as_bytes(),
        )?;
    }
    Ok(())
}

fn with_input(args: &[&str], input: &[u8]) -> Result<Output> {
    let mut command = Command::new("git");
    command.args(args);
    command_with_input(command, input)
}

fn command_with_input(mut command: Command, input: &[u8]) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped Git stdin");
    std::thread::scope(|scope| {
        let written = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output()?;
        let written = written.join().expect("Git input writer panicked");
        if output.status.success() {
            written?;
        }
        Ok(output)
    })
}

/// Identify manifests whose effective Git attributes can change checkout bytes.
/// Git handles the worktree/index attribute sources, including nested,
/// system, user and repository attributes.
pub(crate) fn checkout_conversion_paths(
    root: &std::path::Path,
    paths: impl Iterator<Item = String>,
) -> Result<BTreeSet<String>> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if input.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .args(["check-attr", "-z", "--all", "--stdin"]);
    let result = command_with_input(command, &input)?;
    if !result.status.success() {
        return Err(failure(&result).into());
    }
    // Git can report unreadable attributes as a warning and still exit 0.
    if !result.stderr.is_empty() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned().into());
    }
    let mut converted = BTreeSet::new();
    if let Some(bytes) = result.stdout.strip_suffix(b"\0") {
        let mut fields = bytes.split(|&b| b == 0);
        while let Some(path) = fields.next() {
            let attr = fields.next().ok_or("invalid git check-attr output")?;
            let _value = fields.next().ok_or("invalid git check-attr output")?;
            if matches!(
                attr,
                b"text" | b"crlf" | b"eol" | b"ident" | b"filter" | b"working-tree-encoding"
            ) {
                // Conservatively use disk for any explicit conversion
                // attribute, including an unset attribute.
                converted.insert(std::str::from_utf8(path)?.to_owned());
            }
        }
    } else if !result.stdout.is_empty() {
        return Err("invalid git check-attr output".into());
    }
    Ok(converted)
}

/// Reuse the content stream and start a metadata stream only for size-limited reads.
pub struct Blobs {
    pub conflicts: BTreeSet<Vec<u8>>,
    config_files: &'static [&'static str],
    hook_files: &'static [&'static str],
    directories: BTreeMap<String, BTreeMap<Vec<u8>, TreeEntry>>,
    config_entries: BTreeMap<String, BTreeMap<Vec<u8>, TreeEntry>>,
    commit_trees: BTreeMap<String, String>,
    commit_parents: BTreeMap<String, Vec<String>>,
    local: Option<local::LocalRepo>,
    contents_command: Command,
    contents: Option<Batch>,
    check_command: Command,
    check: Option<Batch>,
}

impl Blobs {
    pub fn open(
        config_files: &'static [&'static str],
        hook_files: &'static [&'static str],
    ) -> Result<Self> {
        let mut this = Self::spawn(|| Command::new("git"), config_files, hook_files)?;
        this.local = local::LocalRepo::discover();
        Ok(this)
    }

    pub fn open_revision(
        reference: &str,
        config_files: &'static [&'static str],
        hook_files: &'static [&'static str],
    ) -> Result<(String, String, Self)> {
        let local = local::LocalRepo::discover();
        let (commit, prefix) = if let Some(repo) = &local
            && let Some(commit) = repo.resolve_commit(reference)
        {
            (commit, repo.prefix.clone())
        } else {
            revision_and_prefix_git(reference)?
        };
        let mut this = Self::spawn(|| Command::new("git"), config_files, hook_files)?;
        this.local = local;
        Ok((commit, prefix, this))
    }

    fn spawn(
        command: impl Fn() -> Command,
        config_files: &'static [&'static str],
        hook_files: &'static [&'static str],
    ) -> Result<Self> {
        Ok(Self {
            conflicts: BTreeSet::new(),
            config_files,
            hook_files,
            directories: BTreeMap::new(),
            config_entries: BTreeMap::new(),
            commit_trees: BTreeMap::new(),
            commit_parents: BTreeMap::new(),
            local: None,
            contents_command: {
                let mut cmd = command();
                cmd.args(["cat-file", "--batch"]);
                cmd
            },
            contents: None,
            check_command: {
                let mut check = command();
                check.args(["cat-file", "--batch-check"]);
                check
            },
            check: None,
        })
    }

    pub(crate) fn local_repo(&self) -> Option<&local::LocalRepo> {
        self.local.as_ref()
    }

    fn contents_batch(&mut self) -> Result<&mut Batch> {
        if self.contents.is_none() {
            self.contents = Some(Batch::open(&mut self.contents_command)?);
        }
        Ok(self.contents.as_mut().expect("initialized batch"))
    }

    pub(crate) fn parents(&mut self, commit: &str) -> Result<Vec<String>> {
        match self
            .local
            .as_ref()
            .and_then(|repo| repo.is_shallow_boundary(commit))
        {
            Some(true) => return Ok(Vec::new()),
            Some(false) => {
                if let Some(parents) = self.commit_parents.get(commit) {
                    return Ok(parents.clone());
                }
                if let Some((ObjectKind::Commit, bytes)) = self.read_raw_object(commit)?
                    && let Some((tree, parents)) = local::parse_commit(&bytes)
                {
                    self.commit_trees.insert(commit.to_owned(), tree);
                    self.commit_parents
                        .insert(commit.to_owned(), parents.clone());
                    return Ok(parents);
                }
            }
            None => {}
        }
        Ok(output(&["rev-list", "--parents", "-1", commit])?
            .split_whitespace()
            .skip(1)
            .map(str::to_owned)
            .collect())
    }

    pub(crate) fn read_raw_object(
        &mut self,
        object: &str,
    ) -> Result<Option<(ObjectKind, Vec<u8>)>> {
        if let Some(repo) = &self.local
            && let Some(local::LooseObject::Found(kind, bytes)) =
                repo.reader().read_object(object, usize::MAX)
        {
            return Ok(Some((kind, bytes)));
        }
        Ok(None)
    }

    #[cfg(test)]
    pub fn read_object(&mut self, object: &str) -> Result<Option<String>> {
        self.read_object_limit(object, usize::MAX)
    }

    pub fn read_object_limit(&mut self, object: &str, limit: usize) -> Result<Option<String>> {
        self.bytes(object, limit)?
            .map(|bytes| String::from_utf8(bytes).map_err(|e| format!("{object}: {e}").into()))
            .transpose()
    }

    /// Read many blob objects efficiently, decompressing loose objects in parallel
    /// and pipelining any packed misses over `cat-file --batch`.
    pub fn read_objects_batch(&mut self, oids: &[String]) -> Result<Vec<Option<String>>> {
        let mut results: Vec<Option<Vec<u8>>> = vec![None; oids.len()];
        let mut misses: Vec<usize> = Vec::new();
        if let Some(repo) = &self.local {
            let parts = crate::status::parallel_chunks(oids, 32, 16, 16, |slice| {
                let reader = repo.reader();
                slice
                    .iter()
                    .map(|id| match reader.read_object(id, usize::MAX) {
                        Some(local::LooseObject::Found(ObjectKind::Blob, bytes)) => Some(bytes),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            });
            let mut idx = 0;
            for part in parts {
                for val in part {
                    if let Some(bytes) = val {
                        results[idx] = Some(bytes);
                    } else {
                        misses.push(idx);
                    }
                    idx += 1;
                }
            }
        } else {
            misses.extend(0..oids.len());
        }
        for idx in misses {
            results[idx] = self.contents_batch()?.read_blob(&oids[idx], usize::MAX)?;
        }
        results
            .into_iter()
            .zip(oids)
            .map(|(opt, id)| {
                opt.map(|bytes| String::from_utf8(bytes).map_err(|e| format!("{id}: {e}").into()))
                    .transpose()
            })
            .collect()
    }

    fn bytes(&mut self, object: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        if let Some(repo) = &self.local
            && let Some(loose) = repo.reader().read_object(object, limit)
        {
            return match loose {
                local::LooseObject::Found(ObjectKind::Blob, bytes) => Ok(Some(bytes)),
                local::LooseObject::Found(_, _) => {
                    Err(format!("expected a Git blob at {object}").into())
                }
                local::LooseObject::TooLarge => {
                    Err(format!("Git blob {object} exceeds {limit} bytes").into())
                }
            };
        }
        let checked;
        let object = if limit == usize::MAX {
            object
        } else {
            let check = match &mut self.check {
                Some(check) => check,
                None => self.check.insert(Batch::open(&mut self.check_command)?),
            };
            let Some((id, blob, length)) = check.header(object)? else {
                return Ok(None);
            };
            if !blob {
                return Err(format!("expected a Git blob at {object}").into());
            }
            if length > limit {
                return Err(format!("Git blob {object} exceeds {limit} bytes").into());
            }
            checked = id;
            checked.as_str()
        };
        self.contents_batch()?.read_blob(object, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_git(path: &std::path::Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(path)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", path)
            .env("XDG_CONFIG_HOME", path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1");
        command
    }

    #[test]
    fn blobs_stays_synchronized_after_non_blob_object() {
        let dir = tempfile::tempdir().unwrap();
        let git = || fixture_git(dir.path());
        checked(git().args(["init", "-q"])).unwrap();
        let contents = "known blob contents\n";
        std::fs::write(dir.path().join("fixture.txt"), contents).unwrap();
        checked(git().args(["add", "fixture.txt"])).unwrap();
        checked(git().args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "fixture",
        ]))
        .unwrap();

        let head = checked(git().args(["rev-parse", "HEAD"])).unwrap();
        let tree = checked(git().args(["rev-parse", "HEAD^{tree}"])).unwrap();
        let mut blobs = Blobs::spawn(git, &[], &[]).unwrap();
        assert!(
            blobs
                .read_object_limit(&format!("{}:fixture.txt", head.trim()), contents.len() - 1)
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
        for object in [head.trim(), tree.trim()] {
            let error = blobs.read_object(object).unwrap_err().to_string();
            assert!(error.contains("expected a Git blob"));
        }
        assert_eq!(
            blobs
                .read_object(&format!("{}:fixture.txt", head.trim()))
                .unwrap()
                .as_deref(),
            Some(contents)
        );
    }

    #[test]
    fn shallow_boundary_hides_raw_parents_even_when_objects_are_present() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let git = || fixture_git(&source);
        checked(git().args(["init", "-q"])).unwrap();
        checked(git().args(["config", "user.name", "Test"])).unwrap();
        checked(git().args(["config", "user.email", "test@example.org"])).unwrap();
        checked(git().args(["commit", "--allow-empty", "-qm", "base"])).unwrap();
        let base = checked(git().args(["rev-parse", "HEAD"])).unwrap();
        checked(git().args(["commit", "--allow-empty", "-qm", "parent"])).unwrap();
        let parent = checked(git().args(["rev-parse", "HEAD"])).unwrap();
        let tree = checked(git().args(["rev-parse", "HEAD^{tree}"])).unwrap();
        let merge = checked(git().args([
            "commit-tree",
            tree.trim(),
            "-p",
            parent.trim(),
            "-p",
            base.trim(),
            "-m",
            "merge",
        ]))
        .unwrap();
        let merge = merge.trim();
        checked(git().args(["update-ref", "HEAD", merge])).unwrap();
        let check_parents = |path: &std::path::Path| {
            let git = || fixture_git(path);
            let mut blobs = Blobs::spawn(git, &[], &[]).unwrap();
            blobs.local = local::LocalRepo::from_repo(
                gix::open_opts(path, gix::open::Options::isolated()).unwrap(),
                String::new(),
            );
            assert!(blobs.local.is_some());
            let expected: Vec<_> = checked(git().args(["rev-list", "--parents", "-1", merge]))
                .unwrap()
                .split_whitespace()
                .skip(1)
                .map(str::to_owned)
                .collect();
            assert_eq!(blobs.parents(merge).unwrap(), expected);
            // Loading the tree can also populate the raw parent cache.
            blobs.commit_parents.clear();
            blobs.commit_trees.clear();
            assert!(blobs.resolve_tree_oid(merge).unwrap().is_some());
            assert_eq!(blobs.parents(merge).unwrap(), expected);
        };
        check_parents(&source);
        let shallow = dir.path().join("shallow");
        checked(
            fixture_git(dir.path())
                .args(["clone", "-q", "--no-local", "--depth", "1"])
                .arg(&source)
                .arg(&shallow),
        )
        .unwrap();
        assert!(
            !fixture_git(&shallow)
                .args(["cat-file", "-e", parent.trim()])
                .output()
                .unwrap()
                .status
                .success()
        );
        check_parents(&shallow);
        // Also test an explicitly shallow commit whose parent objects exist
        // locally: Git still treats it as a root.
        std::fs::write(source.join(".git/shallow"), format!("{merge}\n")).unwrap();
        assert!(
            git()
                .args(["cat-file", "-e", parent.trim()])
                .output()
                .unwrap()
                .status
                .success()
        );
        check_parents(&source);
    }
}
