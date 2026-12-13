//! Resolve workspace paths against Git tree entries. Only logical workspace names
//! need to be UTF-8; symlink targets and merge-tree conflict paths are raw bytes.
use std::collections::{BTreeMap, BTreeSet};

use super::{Blobs, output_bytes};
use crate::status::Result;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjectKind {
    Blob,
    Symlink,
    Tree,
    Commit,
}

/// Split ls-tree -z records before decoding the ASCII header.
pub(crate) fn entries(listing: &[u8]) -> impl Iterator<Item = Result<(ObjectKind, &str, &[u8])>> {
    listing
        .split(|&b| b == 0)
        .filter(|r| !r.is_empty())
        .map(|record| {
            let tab = record
                .iter()
                .position(|&b| b == b'\t')
                .ok_or("invalid Git tree entry")?;
            let (header, name) = record.split_at(tab);
            let mut fields = std::str::from_utf8(header)?.split_whitespace();
            let kind = match (fields.next(), fields.next()) {
                (Some("120000"), Some("blob")) => ObjectKind::Symlink,
                (_, Some("blob")) => ObjectKind::Blob,
                (_, Some("tree")) => ObjectKind::Tree,
                (_, Some("commit")) => ObjectKind::Commit,
                _ => return Err("invalid Git entry mode or type".into()),
            };
            let id = fields.next().ok_or("missing Git object ID")?;
            Ok((kind, id, &name[1..]))
        })
}

pub struct LinkedObject {
    pub kind: ObjectKind,
    pub id: String,
    pub physical_path: Vec<u8>,
    pub links: usize,
}

#[derive(Clone)]
pub(super) struct TreeEntry {
    kind: ObjectKind,
    id: String,
}

impl Blobs {
    fn entry(&mut self, tree: &str, name: &[u8]) -> Result<Option<TreeEntry>> {
        if let Some(directory) = self.directories.get(tree) {
            return Ok(directory.get(name).cloned());
        }
        let config_names = || {
            self.config_files
                .iter()
                .copied()
                .chain(self.hook_files.iter().copied())
                .chain(["pnpm-lock.yaml"])
        };
        let restricted = config_names().any(|path| path.as_bytes() == name);
        let cache = if restricted {
            &mut self.config_entries
        } else {
            &mut self.directories
        };
        if !cache.contains_key(tree) {
            let mut args = vec!["ls-tree", "-z", "--full-tree", tree, "--"];
            if restricted {
                args.extend(config_names());
            }
            let listing = output_bytes(&args)?;
            let mut directory = BTreeMap::new();
            for entry in entries(&listing) {
                let (kind, id, name) = entry?;
                directory.insert(
                    name.to_vec(),
                    TreeEntry {
                        kind,
                        id: id.to_owned(),
                    },
                );
            }
            cache.insert(tree.to_owned(), directory);
        }
        Ok(cache[tree].get(name).cloned())
    }

    pub(crate) fn has_entry(&mut self, tree: &str, name: &str) -> Result<bool> {
        Ok(self.entry(tree, name.as_bytes())?.is_some())
    }

    pub fn read(&mut self, tree: &str, path: &str) -> Result<Option<String>> {
        self.read_limit(tree, path, usize::MAX)
    }

    pub fn read_limit(&mut self, tree: &str, path: &str, limit: usize) -> Result<Option<String>> {
        self.read_bytes(tree, path, limit)?
            .map(|bytes| String::from_utf8(bytes).map_err(|e| format!("{tree}:{path}: {e}").into()))
            .transpose()
    }

    pub fn read_bytes(&mut self, tree: &str, path: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let mut location = TreePath::new(tree);
        if !location.follow(self, path.as_bytes())?.inside(path)? {
            return Ok(None);
        }
        let entry = location.current();
        if entry.kind != ObjectKind::Blob {
            return Err(format!("expected a Git blob at {tree}:{path}").into());
        }
        let bytes = self
            .bytes(&entry.id, limit)?
            .ok_or_else(|| format!("missing Git blob {} at {tree}:{path}", entry.id))?;
        Ok(Some(bytes))
    }

    pub fn linked_object(
        &mut self,
        tree: &str,
        prefix: &str,
        path: &str,
    ) -> Result<Option<LinkedObject>> {
        let mut location = TreePath::new(tree);
        if !location.follow(self, prefix.as_bytes())?.inside(prefix)? {
            return Ok(None);
        }
        let mut ancestors = BTreeSet::from([location.physical_path()]);
        for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if !location.follow(self, part.as_bytes())?.inside(path)?
                || (location.current().kind == ObjectKind::Tree
                    && !ancestors.insert(location.physical_path()))
            {
                return Ok(None);
            }
        }
        Ok(Some(location.object()))
    }

    /// A file lookup may revisit a directory through ".." or a finite symlink path.
    pub fn file_object(
        &mut self,
        tree: &str,
        prefix: &str,
        path: &str,
    ) -> Result<Option<LinkedObject>> {
        let mut location = TreePath::new(tree);
        if !location.follow(self, prefix.as_bytes())?.inside(prefix)? {
            return Ok(None);
        }
        location.floor = location.parts.len();
        Ok(location
            .follow(self, path.as_bytes())?
            .inside(path)?
            .then(|| location.object()))
    }

    pub fn check_linked_conflicts(
        &mut self,
        tree: &str,
        inputs: impl Iterator<Item = String>,
    ) -> Result<()> {
        for path in inputs {
            TreePath::new(tree).follow(self, path.as_bytes())?;
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
enum Destination {
    Found,
    Missing,
    Outside,
}

impl Destination {
    fn inside(self, logical: &str) -> Result<bool> {
        match self {
            Self::Found => Ok(true),
            Self::Missing => Ok(false),
            Self::Outside => {
                Err(format!("linked path {logical} leaves the committed Git tree").into())
            }
        }
    }
}

struct TreePath {
    root: TreeEntry,
    floor: usize,
    parts: Vec<(Vec<u8>, TreeEntry)>,
    links: usize,
}

impl TreePath {
    fn new(tree: &str) -> Self {
        Self {
            floor: 0,
            root: TreeEntry {
                kind: ObjectKind::Tree,
                id: tree.to_owned(),
            },
            parts: Vec::new(),
            links: 0,
        }
    }

    fn object(&self) -> LinkedObject {
        LinkedObject {
            kind: self.current().kind,
            id: self.current().id.clone(),
            physical_path: self.physical_path(),
            links: self.links,
        }
    }

    fn current(&self) -> &TreeEntry {
        self.parts.last().map_or(&self.root, |(_, entry)| entry)
    }

    fn physical_path(&self) -> Vec<u8> {
        self.parts
            .iter()
            .map(|(name, _)| name.as_slice())
            .collect::<Vec<_>>()
            .join(&b'/')
    }

    fn follow(&mut self, blobs: &mut Blobs, path: &[u8]) -> Result<Destination> {
        if path.starts_with(b"/") {
            return Ok(Destination::Outside);
        }
        for part in path.split(|&b| b == b'/') {
            if self.current().kind != ObjectKind::Tree {
                return Ok(Destination::Missing);
            }
            match part {
                b"" | b"." => continue,
                b".." => {
                    if self.parts.len() == self.floor {
                        return Ok(Destination::Outside);
                    }
                    self.parts.pop();
                    continue;
                }
                _ => (),
            }
            if !blobs.conflicts.is_empty() {
                let mut current = self.physical_path();
                if !current.is_empty() {
                    current.push(b'/');
                }
                current.extend_from_slice(part);
                if blobs.conflicts.contains(&current) {
                    return Err(format!(
                        "resolve dependency configuration first:\n  {}",
                        String::from_utf8_lossy(&current)
                    )
                    .into());
                }
            }
            let Some(entry) = blobs.entry(&self.current().id, part)? else {
                return Ok(Destination::Missing);
            };
            if entry.kind == ObjectKind::Symlink {
                self.links += 1;
                // Match Git's bounded symlink traversal, including for cycles in committed trees.
                if self.links > 40 {
                    return Ok(Destination::Missing);
                }
                let target = blobs
                    .bytes(&entry.id, 64 * 1024)?
                    .ok_or("missing Git symlink blob")?;
                if target.is_empty() {
                    return Ok(Destination::Missing);
                }
                let destination = self.follow(blobs, &target)?;
                if destination != Destination::Found {
                    return Ok(destination);
                }
            } else {
                self.parts.push((part.to_vec(), entry));
            }
        }
        Ok(Destination::Found)
    }
}
