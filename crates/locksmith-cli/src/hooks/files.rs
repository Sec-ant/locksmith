//! Hook imports and file reads share the same workspace and revision boundary.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::{
    Result,
    git::{self, Blobs},
    workspace,
};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, OpenOptions};

pub(crate) const MAX_HOOK_BYTES: usize = 64 * 1024 * 1024;

fn git_path(path: &Path) -> Result<String> {
    path.iter()
        .map(|part| part.to_str().ok_or_else(|| "non-UTF-8 hook path".into()))
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

// Node normalizes module specifiers lexically. fs operations traverse the original path.
pub(super) fn module_path(base: &Path, name: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for part in base.join(name).components() {
        if part == std::path::Component::ParentDir {
            path.pop();
        } else {
            path.push(part);
        }
    }
    path
}

use rquickjs::{
    Ctx, Exception, Function, Module,
    loader::{Loader, Resolver},
    module::Declared,
};

#[derive(Clone)]
pub(super) struct Files {
    pub cwd: PathBuf,
    root: PathBuf,
    backend: Backend,
    entries: Rc<BTreeMap<String, String>>,
}

#[derive(Clone)]
enum Backend {
    Working(Rc<Dir>),
    Git(Rc<RefCell<Tree>>),
}

struct Tree {
    revision: String,
    prefix: String,
    blobs: Blobs,
}

enum ModuleFormat {
    CommonJs,
    EsModule,
    Detect,
}

impl Files {
    pub fn working(cwd: &Path, root: Option<&Path>) -> Result<Self> {
        let cwd = cwd.canonicalize()?;
        let root = root.unwrap_or(&cwd).canonicalize()?;
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self {
            cwd,
            root,
            entries: Rc::default(),
            backend: Backend::Working(Rc::new(dir)),
        })
    }

    pub fn git(
        tree: &str,
        prefix: &str,
        depth: usize,
        conflicts: &BTreeSet<Vec<u8>>,
    ) -> Result<Self> {
        let repo = PathBuf::from(git::output(&["rev-parse", "--show-toplevel"])?.trim_end());
        let cwd: PathBuf = repo.join(prefix).components().collect();
        let root = cwd
            .ancestors()
            .nth(depth)
            .ok_or("invalid hook workspace root")?
            .to_path_buf();
        let prefix = git_path(root.strip_prefix(&repo)?)?;
        let mut blobs = Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
        blobs.conflicts.clone_from(conflicts);
        Ok(Self {
            cwd,
            root,
            entries: Rc::default(),
            backend: Backend::Git(Rc::new(RefCell::new(Tree {
                revision: tree.into(),
                prefix,
                blobs,
            }))),
        })
    }

    fn relative<'p>(&self, path: &'p Path) -> Result<&'p Path> {
        let rel = path.strip_prefix(&self.root).map_err(|_| {
            format!(
                "pnpmfile path {} leaves workspace {}",
                path.display(),
                self.root.display()
            )
        })?;
        if rel
            .components()
            .any(|p| p.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return Err("pnpmfile cannot read Git administrative files".into());
        }
        Ok(rel)
    }

    /// Return the physical filename so symlinks have Node's module identity.
    fn locate(&self, path: &Path) -> Result<Option<(PathBuf, bool, Option<String>)>> {
        let rel = self.relative(path)?;
        match &self.backend {
            Backend::Git(tree) => {
                let mut tree = tree.borrow_mut();
                let Tree {
                    revision,
                    prefix,
                    blobs,
                } = &mut *tree;
                let path = git_path(rel)?;
                let Some(entry) = blobs.file_object(revision, prefix, &path)? else {
                    return Ok(None);
                };
                let physical = Path::new(std::str::from_utf8(&entry.physical_path)?)
                    .strip_prefix(Path::new(prefix))?;
                let physical = self.root.join(physical);
                self.relative(&physical)?;
                Ok(Some((
                    physical,
                    entry.kind == git::ObjectKind::Blob,
                    Some(entry.id),
                )))
            }
            Backend::Working(root) => {
                let path = if rel.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    rel
                };
                let resolved = match root.canonicalize(path) {
                    Ok(p) => p,
                    Err(e)
                        if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                    {
                        return Ok(None);
                    }
                    // Capability-relative canonicalization rejects absolute symlinks,
                    // including ones whose targets are inside this workspace.
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                        return self.working_link(root, rel);
                    }
                    Err(e) => return Err(e.into()),
                };
                let physical = self.root.join(&resolved);
                self.relative(&physical)?;
                let regular = root.metadata(resolved)?.is_file();
                Ok(Some((physical, regular, None)))
            }
        }
    }

    fn working_link(
        &self,
        root: &Dir,
        rel: &Path,
    ) -> Result<Option<(PathBuf, bool, Option<String>)>> {
        let mut pending: VecDeque<_> = rel.iter().map(ToOwned::to_owned).collect();
        let mut physical = PathBuf::new();
        let mut links = 0;
        let mut directory = true;
        let mut regular = false;
        while let Some(part) = pending.pop_front() {
            if !directory {
                return Ok(None);
            }
            if part == ".." {
                if !physical.pop() {
                    return Err("pnpmfile path leaves workspace".into());
                }
                continue;
            }
            if part.eq_ignore_ascii_case(".git") {
                return Err("pnpmfile cannot read Git administrative files".into());
            }
            physical.push(&part);
            let meta = match root.symlink_metadata(&physical) {
                Ok(m) => m,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
            if meta.is_symlink() {
                links += 1;
                if links > 40 {
                    return Err("too many pnpmfile symlinks".into());
                }
                let link = root.read_link_contents(&physical)?;
                physical.pop();
                let target = if link.is_absolute() {
                    physical.clear();
                    self.relative(&link)?
                } else {
                    &link
                };
                for part in target.iter().rev() {
                    pending.push_front(part.to_owned());
                }
            } else {
                directory = meta.is_dir();
                regular = meta.is_file();
            }
        }
        Ok(Some((self.root.join(physical), regular, None)))
    }

    /// All loaders share the local entry bytes captured during project discovery.
    pub fn capture(&mut self, path: &str, source: &str) -> Result<()> {
        let entries = Rc::make_mut(&mut self.entries);
        if let Some(previous) = entries.get(path) {
            if previous != source {
                return Err(
                    format!("pnpmfile aliases captured different contents for {path}").into(),
                );
            }
        } else {
            entries.insert(path.to_owned(), source.to_owned());
        }
        Ok(())
    }

    pub fn source(&self, path: &str) -> Result<String> {
        if let Some(source) = self.entries.get(path) {
            return Ok(source.clone());
        }
        self.read(path)
    }

    pub fn read(&self, path: &str) -> Result<String> {
        let (physical, regular, oid) = self
            .locate(&self.cwd.join(path))?
            .ok_or_else(|| format!("missing pnpmfile input {path}"))?;
        if !regular {
            return Err(format!("expected a regular pnpmfile input at {path}").into());
        }
        match &self.backend {
            Backend::Git(tree) => tree
                .borrow_mut()
                .blobs
                .read_object_limit(&oid.expect("Git blob"), MAX_HOOK_BYTES)?
                .ok_or_else(|| format!("missing Git blob for {path}").into()),
            Backend::Working(root) => {
                // Follow the checked link target from the original directory handle.
                // No component may turn into another symlink between lookup and open.
                let rel = self.relative(&physical)?;
                let mut dir = root.try_clone()?;
                for part in rel.parent().expect("regular file").iter() {
                    dir = dir.open_dir_nofollow(part)?;
                }
                let mut options = OpenOptions::new();
                options.read(true).follow(FollowSymlinks::No).nonblock(true);
                let file = dir.open_with(rel.file_name().expect("regular file"), &options)?;
                let metadata = file.metadata()?;
                if !metadata.is_file() {
                    return Err(format!("expected a regular pnpmfile input at {path}").into());
                }
                if metadata.len() > MAX_HOOK_BYTES as u64 {
                    return Err(
                        format!("pnpmfile input exceeds {MAX_HOOK_BYTES} bytes: {path}").into(),
                    );
                }
                let mut text = String::new();
                file.take(MAX_HOOK_BYTES as u64 + 1)
                    .read_to_string(&mut text)?;
                if text.len() > MAX_HOOK_BYTES {
                    return Err(
                        format!("pnpmfile input exceeds {MAX_HOOK_BYTES} bytes: {path}").into(),
                    );
                }
                Ok(text)
            }
        }
    }

    pub fn exists(&self, path: &str) -> Result<bool> {
        Ok(self.locate(&self.cwd.join(path))?.is_some())
    }

    fn file(&self, path: &Path) -> Result<Option<PathBuf>> {
        Ok(self
            .locate(path)?
            .and_then(|(path, regular, _)| regular.then_some(path)))
    }

    fn commonjs_file(&self, path: &Path) -> Result<Option<PathBuf>> {
        if let Some(file) = self.file(path)? {
            return Ok(Some(file));
        }
        for ext in [".js", ".json"] {
            if let Some(f) = self.file(&PathBuf::from(format!("{}{ext}", path.display())))? {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    fn index(&self, path: &Path) -> Result<Option<PathBuf>> {
        if let Some(file) = self.file(&path.join("index.js"))? {
            return Ok(Some(file));
        }
        self.file(&path.join("index.json"))
    }

    fn package_manifest(&self, directory: &Path) -> Result<Option<serde_json::Value>> {
        let Some(pkg) = self.file(&directory.join("package.json"))? else {
            return Ok(None);
        };
        let text = self.read(pkg.to_str().ok_or("invalid package path")?)?;
        Ok(Some(serde_json::from_str(
            text.strip_prefix('\u{feff}').unwrap_or(&text),
        )?))
    }

    fn import_format(&self, file: &Path) -> Result<ModuleFormat> {
        match file.extension().and_then(|ext| ext.to_str()) {
            Some("cjs") => return Ok(ModuleFormat::CommonJs),
            Some("js") => (),
            _ => return Ok(ModuleFormat::EsModule),
        }
        for dir in file
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|p| p.starts_with(&self.root))
        {
            if dir.ends_with("node_modules") {
                break;
            }
            if let Some(package) = self.package_manifest(dir)? {
                return Ok(match package["type"].as_str() {
                    Some("commonjs") => ModuleFormat::CommonJs,
                    Some("module") => ModuleFormat::EsModule,
                    _ => ModuleFormat::Detect,
                });
            }
        }
        Ok(ModuleFormat::Detect)
    }

    fn commonjs_module(&self, path: &Path, package_root: Option<&Path>) -> Result<Option<PathBuf>> {
        let package = match package_root {
            Some(root) => self.package_manifest(root)?,
            None => None,
        };
        if package.as_ref().is_some_and(|p| !p["exports"].is_null()) {
            return Err(format!(
                "pnpmfile package exports require Node resolution at {}",
                path.display()
            )
            .into());
        }
        if let Some(file) = self.commonjs_file(path)? {
            return Ok(Some(file));
        }
        let manifest = if package_root == Some(path) {
            package
        } else {
            self.package_manifest(path)?
        };
        if let Some(main) = manifest.as_ref().and_then(|p| p["main"].as_str()) {
            let entry = module_path(path, main);
            if let Some(file) = self.commonjs_file(&entry)? {
                return Ok(Some(file));
            }
            if let Some(file) = self.index(&entry)? {
                return Ok(Some(file));
            }
        }
        self.index(path)
    }

    pub fn resolve(&self, base: &str, name: &str, commonjs: bool) -> Result<String> {
        match name.strip_prefix("node:").unwrap_or(name) {
            "path" => return Ok("node:path".into()),
            "fs" => return Ok("node:fs".into()),
            _ if name.starts_with("node:") => {
                return Err(format!("unsupported pnpmfile builtin {name}").into());
            }
            _ => (),
        }
        if self.entries.contains_key(name) {
            return Ok(name.to_owned());
        }
        let dir = Path::new(base).parent().unwrap_or(&self.cwd);
        let path = if name.starts_with("./")
            || name.starts_with("../")
            || Path::new(name).is_absolute()
        {
            let path = module_path(dir, name);
            if commonjs {
                self.commonjs_module(&path, None)?
            } else {
                self.file(&path)?
            }
        } else {
            let package = name
                .match_indices('/')
                .nth(usize::from(name.starts_with('@')))
                .map_or(name, |(end, _)| &name[..end]);
            let mut found = None;
            for parent in dir.ancestors().take_while(|p| p.starts_with(&self.root)) {
                let modules = parent.join("node_modules");
                found = self
                    .commonjs_module(&module_path(&modules, name), Some(&modules.join(package)))?;
                if found.is_some() {
                    break;
                }
            }
            found
        };
        let path = path
            .ok_or_else(|| format!("unavailable pnpmfile module {name:?} imported from {base}"))?;
        Ok(path.to_str().ok_or("non-UTF-8 module path")?.to_owned())
    }
}

impl Resolver for Files {
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> rquickjs::Result<String> {
        Files::resolve(self, base, name, false)
            .map_err(|e| Exception::throw_message(ctx, &e.to_string()))
    }
}

impl Loader for Files {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Module<'js, Declared>> {
        const COMMONJS: &str = "export default globalThis.__hookCjs(import.meta.filename)";
        let file = Path::new(name);
        let throw =
            |error: Box<dyn std::error::Error>| Exception::throw_message(ctx, &error.to_string());
        let source = match name {
            "node:path" => "export const {basename,dirname,extname,format,parse,join,resolve,relative,normalize,isAbsolute,delimiter,sep}=globalThis.__hookPath; export default globalThis.__hookPath".into(),
            "node:fs" => "export const {readFileSync,existsSync}=globalThis.__hookFS; export default globalThis.__hookFS".into(),
            _ => match self.import_format(file).map_err(throw)? {
                ModuleFormat::CommonJs => COMMONJS.into(),
                ModuleFormat::EsModule => self.source(name).map_err(throw)?,
                ModuleFormat::Detect => {
                    let detect: Function = ctx.globals().get("__hookEsmSource")?;
                    let esm: Option<String> = detect.call((name,))?;
                    esm.unwrap_or_else(|| COMMONJS.into())
                }
            },
        };
        let module = Module::declare(ctx.clone(), name, source)?;
        let meta = module.meta()?;
        meta.set("filename", name)?;
        meta.set(
            "dirname",
            file.parent().and_then(Path::to_str).unwrap_or(""),
        )?;
        Ok(module)
    }
}
