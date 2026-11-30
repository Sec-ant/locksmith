//! Hook imports and file reads share the same workspace and revision boundary.
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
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

use rquickjs::{
    Ctx, Exception, Module,
    loader::{Loader, Resolver},
    module::Declared,
};

#[derive(Clone)]
pub(super) struct Files {
    pub cwd: PathBuf,
    root: PathBuf,
    backend: Backend,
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

impl Files {
    pub fn working(cwd: &Path, root: Option<&Path>) -> Result<Self> {
        let cwd = cwd.canonicalize()?;
        let root = root.unwrap_or(&cwd).canonicalize()?;
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self {
            cwd,
            root,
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
            backend: Backend::Git(Rc::new(RefCell::new(Tree {
                revision: tree.into(),
                prefix,
                blobs,
            }))),
        })
    }

    fn relative(&self, path: &Path) -> Result<PathBuf> {
        let mut normalized = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    normalized.pop();
                }
                Component::CurDir => (),
                other => normalized.push(other),
            }
        }
        let rel = normalized.strip_prefix(&self.root).map_err(|_| {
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
        Ok(rel.to_owned())
    }

    /// Return the physical filename so symlinks have Node's module identity.
    fn locate(&self, path: &Path) -> Result<Option<(PathBuf, bool, Option<String>)>> {
        let rel = self.relative(path)?;
        if let Backend::Git(tree) = &self.backend {
            let mut tree = tree.borrow_mut();
            let Tree {
                revision,
                prefix,
                blobs,
            } = &mut *tree;
            let relative = git_path(&rel)?;
            let Some(entry) = blobs.linked_object(revision, prefix, &relative)? else {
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
        } else {
            let physical = match self.root.join(rel).canonicalize() {
                Ok(p) => p,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
            self.relative(&physical)?;
            let regular = std::fs::metadata(&physical)?.is_file();
            Ok(Some((physical, regular, None)))
        }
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
        for ext in [".js", ".json", ".cjs"] {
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

    fn module(&self, path: &Path, commonjs: bool) -> Result<Option<PathBuf>> {
        if !commonjs {
            return self.file(path);
        }
        if let Some(file) = self.commonjs_file(path)? {
            return Ok(Some(file));
        }
        if let Some(pkg) = self.file(&path.join("package.json"))? {
            let manifest: serde_json::Value =
                serde_json::from_str(&self.read(pkg.to_str().ok_or("invalid package path")?)?)?;
            if manifest.get("exports").is_some() {
                return Err(format!(
                    "pnpmfile package exports require Node resolution at {}",
                    pkg.display()
                )
                .into());
            }
            if let Some(main) = manifest["main"].as_str() {
                let entry = path.join(main);
                if let Some(file) = self.commonjs_file(&entry)? {
                    return Ok(Some(file));
                }
                if let Some(file) = self.index(&entry)? {
                    return Ok(Some(file));
                }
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
        let dir = Path::new(base).parent().unwrap_or(&self.cwd);
        let path =
            if name.starts_with("./") || name.starts_with("../") || Path::new(name).is_absolute() {
                self.module(&dir.join(name), commonjs)?
            } else {
                let mut found = None;
                for parent in dir.ancestors().take_while(|p| p.starts_with(&self.root)) {
                    found = self.module(&parent.join("node_modules").join(name), true)?;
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
        let file = Path::new(name);
        let source = match name {
            "node:path" => "export const {basename,dirname,extname,format,parse,join,resolve,relative,normalize,isAbsolute,delimiter,sep}=globalThis.__hookPath; export default globalThis.__hookPath".into(),
            "node:fs" => "export const {readFileSync,existsSync}=globalThis.__hookFS; export default globalThis.__hookFS".into(),
            _ if file.extension().is_some_and(|s| s == "cjs") => format!("export default globalThis.__hookCjs({})", serde_json::json!(name)),
            _ => self.read(name).map_err(|e| Exception::throw_message(ctx,&e.to_string()))?,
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
