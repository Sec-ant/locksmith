//! Pure-Rust Git backend powered by `gix` (Gitoxide).
//! Supports loose objects, mmap packfiles (v1/v2, multi-pack-index, deltas),
//! SHA-1 & SHA-256, worktrees, packed-refs, reftables, and v2/v3/v4/split index.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use super::ObjectKind;

#[derive(Clone)]
pub(crate) struct LocalRepo {
    repo: Arc<gix::ThreadSafeRepository>,
    pub(crate) hash_kind: gix::hash::Kind,
    pub(crate) prefix: String,
    pub(crate) canonical_workdir: Option<PathBuf>,
    pub(crate) has_packs: bool,
    pub(crate) has_promisor: bool,
    pub(crate) has_conversion_config: bool,
}

impl std::fmt::Debug for LocalRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalRepo")
            .field("prefix", &self.prefix)
            .field("has_promisor", &self.has_promisor)
            .field("has_conversion_config", &self.has_conversion_config)
            .finish()
    }
}

pub(crate) struct LocalReader {
    repo: gix::Repository,
}

pub(crate) enum LooseObject {
    Found(ObjectKind, Vec<u8>),
    TooLarge,
}

#[derive(Clone, Debug)]
pub(crate) struct IndexEntry {
    pub(crate) ctime_sec: u32,
    pub(crate) ctime_nsec: u32,
    pub(crate) mtime_sec: u32,
    pub(crate) mtime_nsec: u32,
    pub(crate) size: u32,
    pub(crate) ino: u32,
    oid_hex: String,
}

impl IndexEntry {
    #[cfg(unix)]
    pub(crate) fn matches_stat(&self, meta: &fs::Metadata, index_mtime: SystemTime) -> bool {
        use std::os::unix::fs::MetadataExt;
        meta.is_file()
            && meta.modified().ok().is_some_and(|m| m < index_mtime)
            && (meta.ctime() as u32) == self.ctime_sec
            && (meta.ctime_nsec() as u32) == self.ctime_nsec
            && (meta.mtime() as u32) == self.mtime_sec
            && (meta.mtime_nsec() as u32) == self.mtime_nsec
            && meta.len() == u64::from(self.size)
            && (meta.ino() as u32) == self.ino
    }

    #[cfg(not(unix))]
    pub(crate) fn matches_stat(&self, _meta: &fs::Metadata, _index_mtime: SystemTime) -> bool {
        false
    }

    pub(crate) fn oid_hex(&self) -> String {
        self.oid_hex.clone()
    }
}

pub(crate) struct GitIndex {
    pub(crate) mtime: SystemTime,
    pub(crate) entries: HashMap<String, IndexEntry>,
}

impl LocalRepo {
    pub(crate) fn discover() -> Option<Self> {
        Self::discover_at(Path::new("."))
    }

    pub(crate) fn discover_at(path: &Path) -> Option<Self> {
        let repo = gix::discover_with_environment_overrides(path).ok()?;
        let rel = repo.prefix().ok()??;
        let mut parts = Vec::new();
        for comp in rel.components() {
            parts.push(comp.as_os_str().to_str()?);
        }
        let prefix = if parts.is_empty() {
            String::new()
        } else {
            format!("{}/", parts.join("/"))
        };
        Self::from_repo(repo, prefix)
    }

    pub(super) fn from_repo(repo: gix::Repository, prefix: String) -> Option<Self> {
        let canonical_workdir = repo.workdir()?.canonicalize().ok();
        let has_packs = fs::read_dir(repo.common_dir().join("objects/pack"))
            .ok()
            .is_some_and(|mut entries| {
                entries.any(|entry| {
                    entry
                        .ok()
                        .is_some_and(|e| e.path().extension().is_some_and(|ext| ext == "pack"))
                })
            });

        let cfg = repo.config_snapshot();
        let has_promisor = cfg.boolean("extensions.partialclone").unwrap_or(false)
            || cfg.sections_by_name("remote").is_some_and(|mut sections| {
                sections.any(|s| {
                    s.body()
                        .value("promisor")
                        .is_some_and(|v| v.as_slice().eq_ignore_ascii_case(b"true"))
                })
            });
        // Attributes are checked separately for each manifest. These settings
        // can affect text conversion even without a path-specific attribute.
        let has_conversion_config =
            cfg.string("core.autocrlf").is_some() || cfg.string("core.eol").is_some();

        let hash_kind = repo.object_hash();
        Some(Self {
            repo: Arc::new(repo.into_sync()),
            hash_kind,
            prefix,
            canonical_workdir,
            has_packs,
            has_promisor,
            has_conversion_config,
        })
    }

    pub(crate) fn reader(&self) -> LocalReader {
        LocalReader {
            repo: self.repo.to_thread_local(),
        }
    }

    pub(crate) fn resolve_commit(&self, reference: &str) -> Option<String> {
        self.reader().resolve_commit(reference)
    }

    pub(super) fn is_shallow_boundary(&self, commit: &str) -> Option<bool> {
        let id = gix::ObjectId::from_hex(commit.as_bytes()).ok()?;
        let repo = self.repo.to_thread_local();
        Some(
            repo.shallow_commits()
                .ok()?
                .is_some_and(|commits| commits.binary_search(&id).is_ok()),
        )
    }

    pub(crate) fn read_index(&self) -> Option<GitIndex> {
        use gix::index::entry::{Flags, Mode};
        let repo = self.repo.to_thread_local();
        // Capture the timestamp first, so a concurrent index replacement
        // cannot pair stale entries with a newer timestamp.
        let mtime = fs::metadata(repo.index_path()).ok()?.modified().ok()?;
        let index = repo.open_index().ok()?;
        let mut entries = HashMap::with_capacity(index.entries().len());
        for entry in index.entries() {
            if entry.stage_raw() != 0
                || entry
                    .flags
                    .intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE | Flags::INTENT_TO_ADD)
                || !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
            {
                return None;
            }
            let path = std::str::from_utf8(entry.path(&index)).ok()?.to_owned();
            entries.insert(
                path,
                IndexEntry {
                    ctime_sec: entry.stat.ctime.secs,
                    ctime_nsec: entry.stat.ctime.nsecs,
                    mtime_sec: entry.stat.mtime.secs,
                    mtime_nsec: entry.stat.mtime.nsecs,
                    size: entry.stat.size,
                    ino: entry.stat.ino,
                    oid_hex: entry.id.to_string(),
                },
            );
        }
        Some(GitIndex { mtime, entries })
    }
}

impl LocalReader {
    pub(crate) fn resolve_commit(&self, reference: &str) -> Option<String> {
        let id = self.repo.rev_parse_single(reference).ok()?;
        let commit = id.object().ok()?.peel_to_commit().ok()?;
        Some(commit.id.to_string())
    }

    pub(crate) fn read_object(&self, hash: &str, limit: usize) -> Option<LooseObject> {
        let oid = gix::ObjectId::from_hex(hash.as_bytes()).ok()?;
        if limit < usize::MAX {
            let header = self.repo.find_header(oid).ok()?;
            if header.size() as usize > limit {
                return Some(LooseObject::TooLarge);
            }
        }
        let obj = self.repo.find_object(oid).ok()?;
        if obj.data.len() > limit {
            return Some(LooseObject::TooLarge);
        }
        let kind = match obj.kind {
            gix::objs::Kind::Blob => ObjectKind::Blob,
            gix::objs::Kind::Tree => ObjectKind::Tree,
            gix::objs::Kind::Commit => ObjectKind::Commit,
            gix::objs::Kind::Tag => return None,
        };
        Some(LooseObject::Found(kind, obj.detach().data))
    }
}

/// Parse a raw Git commit object into `(tree_oid, parent_oids)`.
pub(crate) fn parse_commit(bytes: &[u8]) -> Option<(String, Vec<String>)> {
    let commit = gix::objs::CommitRef::from_bytes(bytes, gix::hash::Kind::Sha1)
        .or_else(|_| gix::objs::CommitRef::from_bytes(bytes, gix::hash::Kind::Sha256))
        .ok()?;
    let tree = std::str::from_utf8(commit.tree).ok()?.to_owned();
    let parents = commit
        .parents
        .iter()
        .map(|p| std::str::from_utf8(p).ok().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some((tree, parents))
}

/// Parse a raw binary Git tree object (supports both SHA-1 and SHA-256 OIDs).
pub(crate) fn parse_tree(
    bytes: &[u8],
    hash_kind: gix::hash::Kind,
) -> Option<Vec<(ObjectKind, String, Vec<u8>)>> {
    use gix::objs::tree::EntryKind;
    let iter = gix::objs::TreeRefIter::from_bytes(bytes, hash_kind);
    let mut entries = Vec::new();
    for entry in iter {
        let entry = entry.ok()?;
        let kind = match entry.mode.kind() {
            EntryKind::Link => ObjectKind::Symlink,
            EntryKind::Tree => ObjectKind::Tree,
            EntryKind::Commit => ObjectKind::Commit,
            EntryKind::Blob | EntryKind::BlobExecutable => ObjectKind::Blob,
        };
        entries.push((kind, entry.oid.to_string(), entry.filename.to_vec()));
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn gix_backend_reads_loose_and_packed_commits_trees_blobs_and_index() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir.path())
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ATTR_NOSYSTEM", "1")
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.org"]);
        git(&["config", "commit.gpgsign", "false"]);
        fs::write(dir.path().join("package.json"), r#"{"name":"root"}"#).unwrap();
        git(&["add", "package.json"]);
        git(&["commit", "-qm", "init"]);

        let check_repo = |path: &std::path::Path| {
            let local = LocalRepo::from_repo(
                gix::open_opts(path, gix::open::Options::isolated()).unwrap(),
                String::new(),
            )
            .unwrap();
            let hash_kind = local.hash_kind;
            let head = local.resolve_commit("HEAD").expect("resolve HEAD");
            let reader = local.reader();
            let Some(LooseObject::Found(ObjectKind::Commit, commit_bytes)) =
                reader.read_object(&head, usize::MAX)
            else {
                panic!("expected commit object");
            };
            let (tree_oid, parents) = parse_commit(&commit_bytes).expect("parse commit");
            assert!(parents.is_empty());
            let Some(LooseObject::Found(ObjectKind::Tree, tree_bytes)) =
                reader.read_object(&tree_oid, usize::MAX)
            else {
                panic!("expected tree object");
            };
            let entries = parse_tree(&tree_bytes, hash_kind).expect("parse tree");
            let (_, blob_oid, _) = entries
                .iter()
                .find(|(_, _, name)| name == b"package.json")
                .expect("package.json in tree");
            let Some(LooseObject::Found(ObjectKind::Blob, blob_bytes)) =
                reader.read_object(blob_oid, usize::MAX)
            else {
                panic!("expected blob object");
            };
            assert_eq!(blob_bytes, br#"{"name":"root"}"#);
            assert!(matches!(
                reader.read_object(blob_oid, 4),
                Some(LooseObject::TooLarge)
            ));
            let index = local.read_index().expect("read index");
            assert!(index.entries.contains_key("package.json"));
        };

        check_repo(dir.path());
        // Repack into .pack/.idx and verify identical results.
        git(&["gc", "--quiet"]);
        check_repo(dir.path());
    }
}
