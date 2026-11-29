//! Hook imports and file reads share the same workspace and revision boundary.
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use crate::{
    Result,
    git::{self, Blobs},
    workspace,
};
use rquickjs::{
    Ctx, Exception, Module,
    loader::{Loader, Resolver},
    module::Declared,
};

#[derive(Clone)]
pub(super) struct Files {
    pub cwd: PathBuf,
    root: PathBuf,
    git: Option<Rc<RefCell<Tree>>>,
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
        Ok(Self {
            cwd,
            root,
            git: None,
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
        let prefix = root
            .strip_prefix(&repo)?
            .to_str()
            .ok_or("invalid workspace path")?
            .replace('\\', "/");
        let mut blobs = Blobs::open(workspace::CONFIG_FILES, &workspace::DEFAULT_HOOK_FILES)?;
        blobs.conflicts.clone_from(conflicts);
        Ok(Self {
            cwd,
            root,
            git: Some(Rc::new(RefCell::new(Tree {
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
        if let Some(tree) = &self.git {
            let mut tree = tree.borrow_mut();
            let Tree {
                revision,
                prefix,
                blobs,
            } = &mut *tree;
            let relative = rel
                .to_str()
                .ok_or("non-UTF-8 hook path")?
                .replace('\\', "/");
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
            let regular = fs::metadata(&physical)?.is_file();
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
        if let (Some(tree), Some(oid)) = (&self.git, oid) {
            tree.borrow_mut()
                .blobs
                .read_object(&oid)?
                .ok_or_else(|| format!("missing Git blob for {path}").into())
        } else {
            workspace::read_regular_file(&physical)?
                .ok_or_else(|| format!("expected a regular file at {path}").into())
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

    fn module(&self, path: &Path, commonjs: bool) -> Result<Option<PathBuf>> {
        if let Some(f) = self.file(path)? {
            return Ok(Some(f));
        }
        if !commonjs {
            return Ok(None);
        }
        for ext in [".js", ".json", ".cjs"] {
            if let Some(f) = self.file(&PathBuf::from(format!("{}{ext}", path.display())))? {
                return Ok(Some(f));
            }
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
                for target in [
                    entry.clone(),
                    PathBuf::from(format!("{}.js", entry.display())),
                    entry.join("index.js"),
                ] {
                    if let Some(f) = self.file(&target)? {
                        return Ok(Some(f));
                    }
                }
            }
        }
        self.file(&path.join("index.js"))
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
