//! Pure-Rust Git backend powered by `gix` (Gitoxide).
//! Supports loose objects, mmap packfiles (v1/v2, multi-pack-index, deltas),
//! SHA-1 & SHA-256, worktrees, packed-refs, reftables, and v2/v3/v4/split index.
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::ErrorKind,
    path::Path,
    sync::Arc,
};

use super::ObjectKind;

#[derive(Clone)]
pub(crate) struct LocalRepo {
    repo: Arc<gix::ThreadSafeRepository>,
    pub(crate) hash_kind: gix::hash::Kind,
    pub(crate) prefix: String,
    pub(crate) has_promisor_config: bool,
}

pub(crate) struct LocalReader {
    repo: gix::Repository,
}

pub(crate) enum LooseObject {
    Found(ObjectKind, Vec<u8>),
    TooLarge,
}

impl LocalRepo {
    pub(crate) fn discover() -> Option<Self> {
        // Gitoxide also understands its own replaceRefBase config key, and
        // alternate namespaces may have different native ref semantics.
        // Native Git also disables replacements on the mere presence of
        // GIT_NO_REPLACE_OBJECTS, not its value as a boolean.
        if env::var_os("GIT_REPLACE_REF_BASE").is_some_and(|base| base != "refs/replace/")
            || env::var_os("GIT_NO_REPLACE_OBJECTS").is_some()
            || env::var_os("GIT_NAMESPACE").is_some_and(|namespace| !namespace.is_empty())
            // Gitoxide resolves relative shallow overrides from the common
            // Git directory, while Git resolves them from the process cwd.
            || env::var_os("GIT_SHALLOW_FILE").is_some_and(|path| Path::new(&path).is_relative())
        {
            return None;
        }
        let repo = gix::discover_with_environment_overrides(Path::new(".")).ok()?;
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
        repo.workdir()?;
        // Namespaced Gitoxide ref lookup need not resolve the same revision as
        // native Git's local rev-parse and ls-tree commands.
        if repo.namespace().is_some() {
            return None;
        }

        let cfg = repo.config_snapshot();
        if cfg
            .plumbing()
            .strings("gitoxide.objects.replaceRefBase")
            .is_some_and(|bases| bases.iter().any(|base| base.as_slice() != b"refs/replace/"))
        {
            return None;
        }
        // Git follows replacement chains (including its depth limit), whereas
        // Gitoxide's object store applies only one substitution per lookup.
        // Decline the backend as a whole so revision and tree resolution,
        // metadata and blob reads all follow native Git's interpretation.
        let mut replacements: HashMap<_, _> = repo.objects.store_ref().replacements().collect();
        if replacements
            .values()
            .any(|target| replacements.contains_key(target))
        {
            return None;
        }
        // Native Git also recognizes nested replacement names and symbolic
        // targets that Gitoxide omits from its object replacement table.
        // Require every active ref to be represented by exactly the same
        // canonical direct mapping before trusting any local object read.
        if cfg.try_boolean("core.useReplaceRefs").ok()? != Some(false) {
            let references = repo.references().ok()?;
            for reference in references.prefixed("refs/replace/").ok()? {
                let reference = reference.ok()?;
                let source = gix::ObjectId::from_hex(
                    reference.name().as_bstr().strip_prefix(b"refs/replace/")?,
                )
                .ok()?;
                let target = reference.target().try_id()?.to_owned();
                replacements
                    .remove(&source)
                    .filter(|mapped| *mapped == target)?;
            }
        }
        replacements.is_empty().then_some(())?;
        // This is only a shortcut for repositories without promisor
        // configuration. Let Git parse configured boolean values, including
        // implicit and repeated declarations, and legacy remote names.
        let has_promisor_config = cfg.string("extensions.partialclone").is_some()
            || cfg.sections_by_name("remote").is_some_and(|mut sections| {
                sections.any(|s| s.body().contains_value_name("promisor"))
            });
        let hash_kind = repo.object_hash();
        Some(Self {
            repo: Arc::new(repo.into_sync()),
            hash_kind,
            prefix,
            has_promisor_config,
        })
    }

    pub(crate) fn reader(&self) -> LocalReader {
        LocalReader {
            repo: self.repo.to_thread_local(),
        }
    }

    pub(crate) fn resolve_commit(&self, reference: &str) -> Option<String> {
        let repo = self.repo.to_thread_local();
        // Parent selectors are interpreted by native Git in repositories
        // where the raw commit headers do not describe visible ancestry.
        if has_grafts(&repo) || repo.shallow_commits().ok()?.is_some() {
            return None;
        }
        let id = repo.rev_parse_single(reference).ok()?;
        let commit = id.object().ok()?.peel_to_commit().ok()?;
        Some(commit.id.to_string())
    }

    pub(super) fn is_shallow_boundary(&self, commit: &str) -> Option<bool> {
        let id = gix::ObjectId::from_hex(commit.as_bytes()).ok()?;
        let repo = self.repo.to_thread_local();
        if has_grafts(&repo) {
            return None;
        }
        Some(
            repo.shallow_commits()
                .ok()?
                .is_some_and(|commits| commits.binary_search(&id).is_ok()),
        )
    }

    /// Ordinary tracked regular-file paths used to accelerate member discovery.
    /// Their presence in the index says nothing about the worktree bytes.
    pub(crate) fn simple_index_paths(&self) -> Option<HashSet<String>> {
        use gix::index::entry::{Flags, Mode};
        let repo = self.repo.to_thread_local();
        let index = repo.open_index().ok()?;
        let mut paths = HashSet::with_capacity(index.entries().len());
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
            paths.insert(path);
        }
        Some(paths)
    }
}

fn has_grafts(repo: &gix::Repository) -> bool {
    env::var_os("GIT_GRAFT_FILE").is_some()
        || match fs::metadata(repo.common_dir().join("info/grafts")) {
            Ok(_) => true,
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
}

impl LocalReader {
    pub(crate) fn blob_size(&self, hash: &str) -> Option<usize> {
        let oid = gix::ObjectId::from_hex(hash.as_bytes()).ok()?;
        let header = self.repo.find_header(oid).ok()?;
        if header.kind() != gix::objs::Kind::Blob {
            return None;
        }
        usize::try_from(header.size()).ok()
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
            // patchcov: coverage ignore reason="An immutable valid Git object reports its exact body size in its header; this protects against inconsistent object storage"
            return Some(LooseObject::TooLarge);
            // patchcov: coverage end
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
    let tree = commit.tree().to_string();
    let parents = commit.parents().map(|id| id.to_string()).collect();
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
mod tests;
