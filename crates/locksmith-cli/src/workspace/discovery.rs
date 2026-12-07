//! Discover workspace members in the worktree, on disk, or in a committed Git tree.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::BufRead,
    path::{Path, PathBuf},
};

use glob::{MatchOptions, Pattern};
use serde_json::Value;

use crate::{
    git::{self, Blobs},
    status::Result,
};

use super::{MANIFEST_NAMES, Project, parse_manifest, patterns};

const MANIFEST_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Bound raw manifest text retained while parsing a batch. Unknown-size and
/// oversized objects get their own batch rather than being dropped or rejected.
fn manifest_batches(sizes: &[Option<usize>]) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut end = 0;
    std::iter::from_fn(move || {
        let mut bytes = sizes.get(end)?.unwrap_or(usize::MAX);
        let start = end;
        end += 1;
        while let Some(Some(next)) = sizes.get(end)
            && bytes.saturating_add(*next) < MANIFEST_BATCH_BYTES
        {
            bytes += next;
            end += 1;
        }
        Some(start..end)
    })
}

#[cfg(test)]
#[test]
fn manifest_batches_bound_retained_raw_bytes() {
    let budget = MANIFEST_BATCH_BYTES;
    let sizes = [
        Some(budget / 2),
        Some(budget / 2 - 1),
        Some(1),
        Some(budget),
        Some(budget + 1),
        None,
        Some(0),
        Some(2),
    ];
    assert_eq!(
        manifest_batches(&sizes).collect::<Vec<_>>(),
        [0..2, 2..3, 3..4, 4..5, 5..6, 6..8]
    );
    assert_eq!(manifest_batches(&[]).count(), 0);
}

pub fn manifests(
    project: &Project,
    blobs: &mut Blobs,
    tree: &str,
    prefix: &str,
) -> Result<BTreeMap<String, Value>> {
    manifests_with_depth(project, blobs, tree, prefix, 0)
}

pub fn manifests_with_depth(
    project: &Project,
    blobs: &mut Blobs,
    tree: &str,
    prefix: &str,
    max_parent_depth: usize,
) -> Result<BTreeMap<String, Value>> {
    Ok(manifests_with_depth_and_hashes(project, blobs, tree, prefix, max_parent_depth, None)?.0)
}

pub(crate) type ManifestHashes = BTreeMap<String, (String, gix::ObjectId)>;

pub fn manifests_with_depth_and_hashes(
    project: &Project,
    blobs: &mut Blobs,
    tree: &str,
    prefix: &str,
    max_parent_depth: usize,
    hash_kind: Option<gix::hash::Kind>,
) -> Result<(BTreeMap<String, Value>, ManifestHashes)> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("committed_manifests");
    let mut manifests = if project.has_root_manifest {
        BTreeMap::from([(".".into(), project.root.clone())])
    } else {
        BTreeMap::new()
    };
    let mut manifest_hashes = BTreeMap::new();
    if project.workspace {
        let members = Members::new_with_depth(project, max_parent_depth, Path::new(prefix))?;
        if members.include.is_empty() {
            return Ok((manifests, manifest_hashes));
        }
        let mut paths = BTreeMap::new();
        for (parent_prefix, descend) in &members.descend {
            let parent_levels = if parent_prefix.is_empty() {
                0
            } else {
                parent_prefix.split('/').count()
            };
            let mut base: Vec<&str> = prefix
                .trim_end_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            if parent_levels > base.len() {
                return Err(format!(
                    "workspace glob escapes the repository root: {parent_prefix:?}"
                )
                .into());
            }
            base.truncate(base.len() - parent_levels);
            let base_prefix = if base.is_empty() {
                String::new()
            } else {
                format!("{}/", base.join("/"))
            };
            let root = format!("{tree}:{}", base_prefix.trim_end_matches('/'));
            members.committed_paths(
                &root,
                parent_prefix,
                tree,
                &base_prefix,
                descend,
                &mut paths,
                blobs,
            )?;
        }
        git::prefetch_manifests(
            paths.values().map(|(_, _, id)| id.as_str()),
            blobs.local_repo(),
        )?;
        if !blobs.conflicts.is_empty() {
            blobs.check_linked_conflicts(
                tree,
                paths.values().map(|(blob_path, _, _)| blob_path.clone()),
            )?;
        }
        let entries: Vec<(String, String, String, String)> = paths
            .into_iter()
            .map(|(id, (blob_path, name, oid))| (id, blob_path, name, oid))
            .collect();
        for entries in entries.chunks(512) {
            let oids: Vec<String> = entries.iter().map(|(_, _, _, oid)| oid.clone()).collect();
            let sizes = blobs.blob_sizes_batch(&oids)?;
            for range in manifest_batches(&sizes) {
                let texts = blobs.read_objects_batch(&oids[range.clone()])?;
                let combined: Vec<_> = entries[range].iter().zip(texts).collect();
                for part in crate::status::parallel_chunks(&combined, 64, 8, 32, |slice| {
                    slice
                        .iter()
                        .map(|((id, blob_path, name, _), text)| {
                            let text = text
                                .as_deref()
                                .ok_or_else(|| format!("missing manifest at {tree}:{blob_path}"))?;
                            let manifest =
                                parse_manifest(blob_path, text).map_err(|e| e.to_string())?;
                            // The object database's requested OID may differ from
                            // the identity of the bytes actually returned (e.g.
                            // replacement refs). Hash the source we parsed instead.
                            let identity = hash_kind
                                .and_then(|kind| {
                                    gix::objs::compute_hash(
                                        kind,
                                        gix::objs::Kind::Blob,
                                        text.as_bytes(),
                                    )
                                    .ok()
                                })
                                .map(|hash| (name.clone(), hash));
                            Ok::<_, String>((id.clone(), identity, manifest))
                        })
                        .collect::<std::result::Result<Vec<_>, _>>()
                }) {
                    for (id, identity, manifest) in part? {
                        if let Some(identity) = identity {
                            manifest_hashes.insert(id.clone(), identity);
                        }
                        manifests.insert(id, manifest);
                    }
                }
            }
        }
    }
    Ok((manifests, manifest_hashes))
}

const GLOB_OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: true,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Walker {
    FastGlob,
    TinyGlobby,
    Native,
}

pub struct Members {
    walker: Walker,
    root: PathBuf,
    include: Vec<Pattern>,
    exclude: Vec<Pattern>,
    descend: BTreeMap<String, Vec<Pattern>>,
    excluded_trees: Vec<Pattern>,
    hidden_descend: Vec<Pattern>,
    component_patterns: BTreeMap<String, Pattern>,
    has_globstar: bool,
}
impl Members {
    pub fn new(project: &Project) -> Result<Self> {
        Self::new_with_depth(project, 0, Path::new(""))
    }

    pub fn new_with_depth(project: &Project, max_parent_depth: usize, root: &Path) -> Result<Self> {
        let walker = match project.pnpm_version.as_ref() {
            Some(v) if v < &node_semver::Version::from((10, 6, 0)) => Walker::FastGlob,
            Some(v) if v.major() < 12 => Walker::TinyGlobby,
            _ => Walker::Native,
        };
        let mut this = Self {
            include: vec![],
            exclude: vec![],
            walker,
            root: root.to_owned(),
            descend: BTreeMap::new(),
            excluded_trees: Vec::new(),
            hidden_descend: Vec::new(),
            component_patterns: BTreeMap::new(),
            has_globstar: false,
        };
        if !project.workspace {
            return Ok(this);
        }
        let patterns: Vec<String> = match project.config.get("packages") {
            None if project
                .pnpm_version
                .as_ref()
                .is_some_and(|v| v < &node_semver::Version::from((10, 5, 0))) =>
            {
                vec!["**".into()]
            }
            None => Vec::new(),
            Some(v) => serde_json::from_value(v.clone())?,
        };
        for value in patterns {
            let excluded = value.starts_with('!');
            let pattern = value.strip_prefix('!').unwrap_or(value.as_str());
            if pattern.contains(['(', ')', '\\']) || pattern.starts_with(['!', '/']) {
                return Err(format!("unsupported workspace glob {value:?}").into());
            }
            for alternative in patterns::expand(
                pattern,
                excluded,
                project.pnpm_version.as_ref(),
                max_parent_depth,
                root,
            )? {
                let parts = patterns::components(&alternative);
                if !parts.is_empty() {
                    for &part in &parts {
                        if !this.component_patterns.contains_key(part) {
                            this.component_patterns
                                .insert(part.into(), Pattern::new(part)?);
                        }
                    }
                    let joined = parts.join("/");
                    let compiled = Pattern::new(&format!("{joined}/package.json"))?;
                    if !excluded {
                        let parents = parts.iter().take_while(|&&p| p == "..").count();
                        // A wildcard may match zero characters before a literal
                        // leading dot. Record the prefixes that can reach such
                        // members despite a recursive subtree exclusion.
                        let hidden = parts.iter().rposition(|p| {
                            *p != ".." && p.trim_start_matches('*').starts_with('.')
                        });
                        this.include.push(compiled);
                        let descend = this.descend.entry(parts[..parents].join("/")).or_default();
                        for (index, part) in parts.iter().enumerate().skip(parents) {
                            if index + 1 < parts.len() || *part == "**" {
                                let prefix = Pattern::new(&parts[..=index].join("/"))?;
                                if hidden.is_some_and(|hidden| index < hidden) {
                                    this.hidden_descend.push(prefix.clone());
                                }
                                descend.push(prefix);
                            }
                        }
                    } else {
                        if parts.last() == Some(&"**") {
                            this.excluded_trees.push(compiled.clone());
                        }
                        this.exclude.push(compiled);
                    }
                }
            }
        }
        this.has_globstar = this.include.iter().any(|p| p.as_str().contains("**"));
        Ok(this)
    }

    pub(crate) fn is_simple_workspace(&self) -> bool {
        !self.include.is_empty() && self.descend.len() == 1 && self.descend.contains_key("")
    }

    pub fn working_directories(&self, prefix: &str) -> Result<BTreeSet<String>> {
        #[cfg(feature = "bench-profile")]
        let _span = locksmith::profile::span("worktree_member_discovery");
        let mut directories = BTreeSet::new();
        if self.include.is_empty() {
            return Ok(directories);
        }
        let args = [
            "ls-files",
            "-zcv",
            "--stage",
            "--others",
            "--exclude-standard",
        ];
        let mut exclude = None;
        if !self.include.iter().any(|p| p.as_str().contains("**"))
            && let Some(depth) = self
                .include
                .iter()
                .map(|p| p.as_str().matches('/').count())
                .max()
        {
            // Patterns include the manifest filename. Git's exclude is rooted
            // at the repository, so count the workspace prefix as well.
            let first_unused_depth = prefix.matches('/').count() + depth + 1;
            exclude = Some(format!("--exclude={}/", "/*".repeat(first_unused_depth)));
        }
        let root = std::env::current_dir()?.canonicalize()?;
        for (parent, descend) in &self.descend {
            let from = if parent.is_empty() { "." } else { parent };
            let base = root
                .ancestors()
                .nth(parent.split('/').filter(|p| !p.is_empty()).count())
                .ok_or("workspace glob escapes the filesystem root")?;
            let mut command = vec!["-C", from];
            command.extend(args);
            command.extend(exclude.as_deref());
            git::stream_paths(&command, |paths| {
                // An indexed regular file may have become a directory symlink in the worktree.
                let changed = git::output_bytes(&[
                    "-C",
                    from,
                    "diff-files",
                    "--relative",
                    "--name-only",
                    "-z",
                    "--diff-filter=T",
                    "--",
                    ".",
                ])?;
                let changed: BTreeSet<_> = changed.split(|&b| b == 0).collect();
                let mut record = Vec::new();
                loop {
                    record.clear();
                    if paths.read_until(0, &mut record)? == 0 {
                        break;
                    }
                    let record = record.strip_suffix(b"\0").unwrap_or(&record);
                    if record.is_empty() {
                        continue;
                    }
                    let (path, possible_link) = if let Some(path) = record.strip_prefix(b"? ") {
                        (path, true)
                    } else {
                        let tab = record
                            .iter()
                            .position(|&b| b == b'\t')
                            .ok_or("invalid git ls-files entry")?;
                        let path = &record[tab + 1..];
                        (
                            path,
                            record.get(2..8) == Some(b"120000")
                                || changed.contains(path)
                                || record[0].is_ascii_lowercase()
                                || record[0] == b'S',
                        )
                    };
                    let Ok(git_path) = std::str::from_utf8(path) else {
                        continue;
                    };
                    let logical;
                    let path = if parent.is_empty() {
                        git_path
                    } else {
                        logical = format!("{parent}/{git_path}");
                        &logical
                    };
                    if let Some((id, name)) = path.rsplit_once('/')
                        && MANIFEST_NAMES.contains(&name)
                        && self.contains(id)
                    {
                        directories.insert(importer_id(&root, id));
                    }
                    // Git lists a directory symlink itself, never its member manifests.
                    if !possible_link || !self.may_visit(path, descend) {
                        continue;
                    }
                    let link = base.join(git_path);
                    match fs::symlink_metadata(&link) {
                        Ok(meta) if meta.file_type().is_symlink() => {}
                        Ok(_) => continue,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e.into()),
                    }
                    let Some(target) = linked_directory(&link)? else {
                        continue;
                    };
                    let mut ancestors: BTreeSet<_> =
                        link.ancestors().skip(1).map(Path::to_owned).collect();
                    if ancestors.insert(target.clone()) {
                        let mut has_symlinks = false;
                        self.visit(
                            &target,
                            path,
                            descend,
                            &mut ancestors,
                            false,
                            false,
                            &mut has_symlinks,
                            &mut |id, _| {
                                directories.insert(importer_id(&root, id));
                            },
                        )?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(directories)
    }

    /// Discover manifests from disk, including projects absent from Git or the lockfile.
    pub fn directories_on_disk(
        project: &Project,
        root: &Path,
        max_parent_depth: usize,
    ) -> Result<BTreeMap<String, PathBuf>> {
        #[cfg(feature = "bench-profile")]
        let _span = locksmith::profile::span("disk_member_discovery");
        let members = Self::new_with_depth(project, max_parent_depth, root)?;
        Ok(members.walk_disk(root, false)?.0)
    }

    /// Discover candidate member directories on disk without visiting leaf children.
    pub fn candidate_directories_on_disk(
        project: &Project,
        root: &Path,
        max_parent_depth: usize,
    ) -> Result<BTreeMap<String, PathBuf>> {
        #[cfg(feature = "bench-profile")]
        let _span = locksmith::profile::span("disk_member_discovery");
        let members = Self::new_with_depth(project, max_parent_depth, root)?;
        Ok(members.walk_disk(root, true)?.0)
    }

    pub(crate) fn candidate_directories_on_disk_info(
        &self,
        root: &Path,
    ) -> Result<(BTreeMap<String, PathBuf>, bool)> {
        #[cfg(feature = "bench-profile")]
        let _span = locksmith::profile::span("disk_member_discovery");
        self.walk_disk(root, true)
    }

    fn walk_disk(
        &self,
        root: &Path,
        skip_leaf_read_dir: bool,
    ) -> Result<(BTreeMap<String, PathBuf>, bool)> {
        let mut found = BTreeMap::new();
        let mut has_symlinks = false;
        for (id, descend) in &self.descend {
            let path = root.join(id).canonicalize()?;
            let mut ancestors = BTreeSet::from([path.clone()]);
            self.visit(
                &path,
                id,
                descend,
                &mut ancestors,
                true,
                skip_leaf_read_dir,
                &mut has_symlinks,
                &mut |raw_id, directory| {
                    found.insert(importer_id(root, raw_id), directory.to_owned());
                },
            )?;
        }
        Ok((found, has_symlinks))
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        &self,
        directory: &Path,
        id: &str,
        descend: &[Pattern],
        ancestors: &mut BTreeSet<PathBuf>,
        split: bool,
        skip_leaf_read_dir: bool,
        has_symlinks: &mut bool,
        found: &mut dyn FnMut(&str, &Path),
    ) -> Result<()> {
        let entries =
            fs::read_dir(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
        if !split {
            return self.visit_entries(
                entries,
                id,
                descend,
                ancestors,
                split,
                skip_leaf_read_dir,
                has_symlinks,
                found,
            );
        }
        let entries: Vec<_> = entries.collect::<std::io::Result<Vec<_>>>()?;
        if entries.len() < 32 {
            return self.visit_entries(
                entries.into_iter().map(Ok),
                id,
                descend,
                ancestors,
                split,
                skip_leaf_read_dir,
                has_symlinks,
                found,
            );
        }
        let max_workers = if entries.len() >= 128 { 4 } else { 2 };
        for result in crate::status::parallel_chunks(&entries, 32, max_workers, 16, |slice| {
            let mut path = ancestors.clone();
            let mut discovered = Vec::new();
            let mut local_symlinks = false;
            self.visit_entries(
                slice.iter().map(Ok),
                id,
                descend,
                &mut path,
                false,
                skip_leaf_read_dir,
                &mut local_symlinks,
                &mut |id, dir| discovered.push((id.to_owned(), dir.to_owned())),
            )
            .map_err(|error| error.to_string())?;
            Ok::<_, String>((discovered, local_symlinks))
        }) {
            let (items, local_symlinks) = result?;
            *has_symlinks |= local_symlinks;
            for (id, path) in items {
                found(&id, &path);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_entries<E: std::borrow::Borrow<fs::DirEntry>>(
        &self,
        entries: impl IntoIterator<Item = std::io::Result<E>>,
        id: &str,
        descend: &[Pattern],
        ancestors: &mut BTreeSet<PathBuf>,
        split: bool,
        skip_leaf_read_dir: bool,
        has_symlinks: &mut bool,
        found: &mut dyn FnMut(&str, &Path),
    ) -> Result<()> {
        for entry in entries {
            let entry = entry?;
            let entry = entry.borrow();
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if MANIFEST_NAMES.contains(&name) && !id.is_empty() && self.contains(id) {
                found(
                    id,
                    entry.path().parent().expect("directory entry has a parent"),
                );
            }
            if matches!(name, ".git" | "node_modules" | "bower_components") {
                continue;
            }
            let child = if id.is_empty() {
                name.to_owned()
            } else {
                format!("{id}/{name}")
            };
            let kind = entry.file_type()?;
            if !kind.is_dir() && !kind.is_symlink() {
                continue;
            }
            if !self.may_visit(&child, descend) {
                continue;
            }
            let path = if kind.is_symlink() {
                *has_symlinks = true;
                let Some(target) = linked_directory(&entry.path())? else {
                    continue;
                };
                target
            } else if kind.is_dir() {
                entry.path()
            } else {
                continue;
            };
            if skip_leaf_read_dir
                && !self.has_globstar
                && !descend.iter().any(|p| p.matches_with(&child, GLOB_OPTIONS))
            {
                if !ancestors.contains(&path) {
                    // Opening a lower-case filename is not an exact-name test
                    // on a case-insensitive filesystem. Check directory entries
                    // but stop as soon as a supported manifest name is found.
                    let entries =
                        fs::read_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                    for entry in entries {
                        if entry?
                            .file_name()
                            .to_str()
                            .is_some_and(|name| MANIFEST_NAMES.contains(&name))
                        {
                            found(&child, &path);
                            break;
                        }
                    }
                }
                continue;
            }
            // Detect cycles on this branch; two aliases may both be genuine importer IDs.
            if ancestors.insert(path.clone()) {
                self.visit(
                    &path,
                    &child,
                    descend,
                    ancestors,
                    split,
                    skip_leaf_read_dir,
                    has_symlinks,
                    found,
                )?;
                ancestors.remove(&path);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn try_committed_paths_local(
        &self,
        tree: &str,
        alias: &str,
        prefix: &str,
        descend: &[Pattern],
        found: &mut BTreeMap<String, (String, String, String)>,
        blobs: &mut Blobs,
    ) -> Result<bool> {
        if !alias.is_empty() {
            return Ok(false);
        }
        let Some(repo) = blobs.local_repo().cloned() else {
            return Ok(false);
        };
        let Some(start_oid) = blobs.tree_subdir_oid(tree, prefix.trim_end_matches('/'))? else {
            return Ok(false);
        };
        let Some(root_entries) = blobs.tree_entries_list(&start_oid)? else {
            return Ok(false);
        };
        let mut local_found = BTreeMap::new();
        if !self.walk_local_tree(&repo, root_entries, "", prefix, descend, &mut local_found) {
            return Ok(false);
        }
        for (id, (blob_path, name, oid)) in local_found {
            Self::record_manifest(found, &id, &blob_path, &name, &oid);
        }
        Ok(true)
    }

    fn walk_local_tree(
        &self,
        repo: &git::local::LocalRepo,
        entries: Vec<(git::ObjectKind, String, Vec<u8>)>,
        rel_dir: &str,
        prefix: &str,
        descend: &[Pattern],
        found: &mut BTreeMap<String, (String, String, String)>,
    ) -> bool {
        let mut leaf_trees: Vec<(String, String)> = Vec::new();
        let mut recurse_trees: Vec<(String, String)> = Vec::new();
        for (kind, oid, raw_name) in entries {
            let Ok(name) = std::str::from_utf8(&raw_name) else {
                continue;
            };
            let rel_path = if rel_dir.is_empty() {
                name.to_owned()
            } else {
                format!("{rel_dir}/{name}")
            };
            match kind {
                git::ObjectKind::Blob => {
                    if !rel_dir.is_empty() && MANIFEST_NAMES.contains(&name) {
                        let normalized = importer_id(&self.root, rel_dir);
                        if self.matches_normalized(rel_dir, &normalized) {
                            let blob_path = format!("{prefix}{rel_path}");
                            Self::record_manifest(found, &normalized, &blob_path, name, &oid);
                        }
                    }
                }
                git::ObjectKind::Symlink => {
                    if self.may_visit(&rel_path, descend)
                        || (!rel_dir.is_empty() && MANIFEST_NAMES.contains(&name))
                    {
                        return false;
                    }
                }
                git::ObjectKind::Tree => {
                    if !self.may_visit(&rel_path, descend) {
                        continue;
                    }
                    if !self.has_globstar
                        && !descend
                            .iter()
                            .any(|p| p.matches_with(&rel_path, GLOB_OPTIONS))
                    {
                        leaf_trees.push((rel_path, oid));
                    } else {
                        recurse_trees.push((rel_path, oid));
                    }
                }
                git::ObjectKind::Commit => {}
            }
        }
        if !leaf_trees.is_empty() {
            let scan_leaf = |reader: &git::local::LocalReader,
                             (child_rel, child_oid): &(String, String)|
             -> Option<Option<(String, String, String, String)>> {
                let git::local::LooseObject::Found(git::ObjectKind::Tree, bytes) =
                    reader.read_object(child_oid, usize::MAX)?
                else {
                    return None;
                };
                let parsed = git::local::parse_tree(&bytes, repo.hash_kind)?;
                let mut best: Option<(&str, String)> = None;
                for (kind, oid, raw_name) in parsed {
                    let Ok(name) = std::str::from_utf8(&raw_name) else {
                        continue;
                    };
                    if !MANIFEST_NAMES.contains(&name) {
                        continue;
                    }
                    if kind == git::ObjectKind::Symlink {
                        return None;
                    }
                    if kind == git::ObjectKind::Blob {
                        let canonical_name = MANIFEST_NAMES
                            .iter()
                            .copied()
                            .find(|&n| n == name)
                            .expect("manifest name");
                        if best.as_ref().is_none_or(|(prev, _)| canonical_name < *prev) {
                            best = Some((canonical_name, oid));
                        }
                    }
                }
                let Some((name, oid)) = best else {
                    return Some(None);
                };
                // A leaf was selected by may_visit and does not match any
                // descend pattern, so it is already a workspace member.
                let normalized = importer_id(&self.root, child_rel);
                let blob_path = format!("{prefix}{child_rel}/{name}");
                Some(Some((normalized, blob_path, name.to_owned(), oid)))
            };
            for part in crate::status::parallel_chunks(&leaf_trees, 16, 16, 16, |slice| {
                let reader = repo.reader();
                let mut out = Vec::with_capacity(slice.len());
                for item in slice {
                    if let Some(found_item) = scan_leaf(&reader, item)? {
                        out.push(found_item);
                    }
                }
                Some(out)
            }) {
                let Some(items) = part else {
                    return false;
                };
                for (id, blob_path, name, oid) in items {
                    Self::record_manifest(found, &id, &blob_path, &name, &oid);
                }
            }
        }
        let reader = (!recurse_trees.is_empty()).then(|| repo.reader());
        for (child_rel, child_oid) in recurse_trees {
            let Some(git::local::LooseObject::Found(git::ObjectKind::Tree, bytes)) = reader
                .as_ref()
                .expect("reader")
                .read_object(&child_oid, usize::MAX)
            else {
                return false;
            };
            let Some(parsed) = git::local::parse_tree(&bytes, repo.hash_kind) else {
                return false;
            };
            if !self.walk_local_tree(repo, parsed, &child_rel, prefix, descend, found) {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn committed_paths(
        &self,
        object: &str,
        alias: &str,
        tree: &str,
        prefix: &str,
        descend: &[Pattern],
        found: &mut BTreeMap<String, (String, String, String)>,
        blobs: &mut Blobs,
    ) -> Result<()> {
        if self.try_committed_paths_local(tree, alias, prefix, descend, found, blobs)? {
            return Ok(());
        }
        let listing = git::output_bytes(&["ls-tree", "-rz", "--full-tree", object])?;
        let mut empty_links = BTreeSet::new();
        for entry in git::entries(&listing) {
            let (kind, oid, path) = entry?;
            if !matches!(kind, git::ObjectKind::Blob | git::ObjectKind::Symlink) {
                continue;
            }
            let Ok(path) = std::str::from_utf8(path) else {
                continue;
            };
            if kind != git::ObjectKind::Symlink
                && !MANIFEST_NAMES.contains(&path.rsplit('/').next().expect("path component"))
            {
                continue;
            }
            let logical = if alias.is_empty() {
                path.to_owned()
            } else {
                format!("{alias}/{path}")
            };
            // The scan starts at the ancestor selected by any leading ../ components.
            let relative = logical.trim_start_matches("../");
            let blob_path = format!("{prefix}{relative}");
            let manifest = logical
                .rsplit_once('/')
                .filter(|(_, name)| MANIFEST_NAMES.contains(name))
                .and_then(|(id, name)| {
                    let normalized = importer_id(&self.root, id);
                    self.matches_normalized(id, &normalized)
                        .then_some((normalized, name))
                });
            let manifest = manifest.filter(|(id, name)| {
                found
                    .get(id)
                    .is_none_or(|(_, preferred, _)| *name < preferred.as_str())
            });
            if kind == git::ObjectKind::Symlink {
                let directory = self.may_visit(&logical, descend);
                if manifest.is_none() && !directory {
                    continue;
                }
                let Some(target) = blobs.linked_object(tree, prefix, relative)? else {
                    continue;
                };
                if target.kind == git::ObjectKind::Tree && directory {
                    // Sibling aliases with equivalent glob matches have identical descendants.
                    // Reuse only empty matches: nonempty aliases each have their own importer IDs.
                    let (parent, name) = logical.rsplit_once('/').unwrap_or(("", &logical));
                    let pattern_matches: Vec<_> = self
                        .component_patterns
                        .values()
                        .map(|pattern| pattern.matches_with(name, GLOB_OPTIONS))
                        .collect();
                    let cache_key = (
                        parent.to_owned(),
                        target.physical_path.clone(),
                        target.links,
                        name.starts_with('.'),
                        pattern_matches,
                    );
                    if empty_links.contains(&cache_key) {
                        continue;
                    }
                    let start = found.len();
                    self.committed_paths(
                        &target.id, &logical, tree, prefix, descend, found, blobs,
                    )?;
                    if found.len() == start && blobs.conflicts.is_empty() {
                        empty_links.insert(cache_key);
                    }
                } else if target.kind == git::ObjectKind::Blob
                    && let Some((id, name)) = manifest
                {
                    Self::record_manifest(found, &id, &blob_path, name, &target.id);
                }
            } else if let Some((id, name)) = manifest {
                Self::record_manifest(found, &id, &blob_path, name, oid);
            }
        }
        Ok(())
    }

    fn record_manifest(
        found: &mut BTreeMap<String, (String, String, String)>,
        id: &str,
        blob_path: &str,
        name: &str,
        oid: &str,
    ) {
        let record = found
            .entry(id.to_owned())
            .or_insert_with(|| (blob_path.to_owned(), name.to_owned(), oid.to_owned()));
        if name < record.1.as_str() {
            *record = (blob_path.to_owned(), name.to_owned(), oid.to_owned());
        }
    }

    fn may_visit(&self, path: &str, descend: &[Pattern]) -> bool {
        if excluded_directory(path) {
            return false;
        }
        if !self.excluded_trees.is_empty() {
            // Match the full exclusion, including its globstar, in the same
            // coordinates as the member check. Keep traversing prefixes that
            // can reach an explicitly included hidden descendant.
            let normalized;
            let exclude_path = if self.walker != Walker::FastGlob && path.starts_with("../") {
                normalized = importer_id(&self.root, path);
                normalized.as_str()
            } else {
                path
            };
            let manifest = format!("{exclude_path}/package.json");
            if self
                .excluded_trees
                .iter()
                .any(|p| p.matches_with(&manifest, GLOB_OPTIONS))
                && !self
                    .hidden_descend
                    .iter()
                    .any(|p| p.matches_with(path, GLOB_OPTIONS))
            {
                return false;
            }
        }
        descend.iter().any(|p| p.matches_with(path, GLOB_OPTIONS)) || self.contains(path)
    }

    pub fn contains(&self, dir: &str) -> bool {
        if dir.starts_with("../") || dir == ".." {
            self.matches_normalized(dir, &importer_id(&self.root, dir))
        } else {
            self.matches_normalized(dir, dir)
        }
    }

    fn matches_normalized(&self, raw_dir: &str, normalized_dir: &str) -> bool {
        if normalized_dir.is_empty() || excluded_directory(raw_dir) {
            return false;
        }
        // fast-glob filters each pattern's traversal before deduplicating matches.
        // tinyglobby matches cwd-relative paths. pnpm's native walker expands each
        // include and then applies its excludes to the resulting importer IDs.
        let raw = format!("{raw_dir}/package.json");
        let normalized;
        let relative = if raw_dir == normalized_dir || self.walker == Walker::FastGlob {
            raw.as_str()
        } else {
            normalized = format!("{normalized_dir}/package.json");
            normalized.as_str()
        };
        let include = if self.walker == Walker::TinyGlobby {
            relative
        } else {
            &raw
        };
        self.include
            .iter()
            .any(|p| p.matches_with(include, GLOB_OPTIONS))
            && !self
                .exclude
                .iter()
                .any(|p| p.matches_with(relative, GLOB_OPTIONS))
    }
}

fn excluded_directory(path: &str) -> bool {
    path.split('/')
        .any(|p| matches!(p, ".git" | "node_modules" | "bower_components"))
}

fn linked_directory(path: &Path) -> Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(target) => Ok(fs::metadata(&target)?.is_dir().then_some(target)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(1921) => Ok(None), // ERROR_CANT_RESOLVE_FILENAME
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

/// Normalize a parent-relative glob match without resolving symlinks in its importer ID.
fn importer_id(root: &Path, path: &str) -> String {
    patterns::retrace(root, path, false)
}
