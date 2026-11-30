//! Execute project pnpmfiles against the files of the selected workspace revision.
mod files;
mod independence;
mod parent;
pub(crate) use parent::ParentInputs;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use locksmith::Lockfile;
use rquickjs::{
    CatchResultExt, Context, Ctx, Exception, Function, Module, Object, Promise, Runtime,
    function::Func,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    Result,
    workspace::{self, Project},
};
use files::Files;
pub(crate) use files::MAX_HOOK_BYTES;

pub(crate) fn working_source(
    cwd: &Path,
    root: Option<&Path>,
    path: &str,
) -> Result<Option<String>> {
    if !cwd.join(path).try_exists()? {
        return Ok(None);
    }
    Files::working(cwd, root)?.read(path).map(Some)
}

const BUDGET: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct PublicationError(String);

impl std::fmt::Display for PublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PublicationError {}

/// A missing session is the no-hook fast path. Each session owns its module cache.
#[derive(Default)]
pub struct Hooks(Option<Session>);

struct Session {
    context: Context,
    deadline: Rc<Cell<Instant>>,
    read: bool,
    after: bool,
    pre: bool,
    major: Option<u64>,
    extensions: Option<locksmith::WorkspaceConfig>,
}

impl Hooks {
    pub fn git(
        project: &mut Project,
        tree: &str,
        prefix: &str,
        depth: usize,
        conflicts: &BTreeSet<Vec<u8>>,
    ) -> Result<Self> {
        Self::open(project, depth, || {
            Files::git(tree, prefix, depth, conflicts)
        })
    }
    /// Source locks only need the configuration resulting from updateConfig.
    /// Closed modules exporting only readPackage/preResolution have no load-time effects.
    pub fn configure_git(
        project: &mut Project,
        tree: &str,
        prefix: &str,
        depth: usize,
        conflicts: &BTreeSet<Vec<u8>>,
    ) -> Result<()> {
        if project.config["globalPnpmfile"].is_null()
            && let Some(files) = project.config["pnpmfileChecksum"].as_object()
            && workspace::hook_paths_with_depth(&project.config, depth)?
                .iter()
                .all(|path| {
                    path.ends_with(".cjs")
                        && files
                            .get(path)
                            .and_then(Value::as_str)
                            .is_some_and(independence::config_unchanged)
                })
        {
            return Ok(());
        }
        Self::git(project, tree, prefix, depth, conflicts).map(drop)
    }

    pub fn working(
        project: &mut Project,
        cwd: &Path,
        root: Option<&Path>,
        depth: usize,
    ) -> Result<Self> {
        Self::open(project, depth, || Files::working(cwd, root))
    }
    fn open(
        project: &mut Project,
        depth: usize,
        files: impl FnOnce() -> Result<Files>,
    ) -> Result<Self> {
        let global = project.config["globalPnpmfile"]
            .as_str()
            .filter(|_| project.config["ignorePnpmfile"] != true);
        if project.config.get("pnpmfileChecksum").is_none() && global.is_none() {
            if project.config["ignorePnpmfile"] != true
                && project.config.get("pnpmfile").is_some()
                && project
                    .pnpm_version
                    .as_ref()
                    .is_none_or(|v| v >= &node_semver::Version::from((10, 13, 0)))
                && !workspace::hook_paths_with_depth(&project.config, depth)?.is_empty()
            {
                return Err("missing explicitly configured pnpmfile".into());
            }
            return Ok(Self::default());
        }
        let files = files()?;
        let has_global = global.is_some();
        let version = project.pnpm_version.as_ref().map(ToString::to_string);
        let mut paths = Vec::new();
        for name in global
            .into_iter()
            .map(str::to_owned)
            .chain(workspace::hook_paths_with_depth(&project.config, depth)?)
        {
            let path = files.cwd.join(name);
            let path = files.resolve("", path.to_str().ok_or("non-UTF-8 pnpmfile path")?, false)?;
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        let rt = Runtime::new()?;
        rt.set_memory_limit(128 * 1024 * 1024);
        rt.set_max_stack_size(1024 * 1024);
        let deadline = Rc::new(Cell::new(Instant::now() + BUDGET));
        let timeout = deadline.clone();
        rt.set_interrupt_handler(Some(Box::new(move || Instant::now() >= timeout.get())));
        rt.set_loader(files.clone(), files.clone());
        let context = Context::full(&rt)?;
        let major = project.pnpm_version.as_ref().map(|v| v.major());
        let (read, after, pre, configure, exports_hooks) = context.with(|ctx| -> Result<_> {
            let run = || -> rquickjs::Result<_> {
                let cwd = files.cwd.to_string_lossy().into_owned();
                let reader = files.clone();
                ctx.globals().set(
                    "__read",
                    Func::from(move |ctx: Ctx<'_>, name: String| {
                        reader
                            .read(&name)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                let stat = files.clone();
                ctx.globals().set(
                    "__exists",
                    Func::from(move |ctx: Ctx<'_>, name: String| {
                        stat.exists(&name)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                ctx.globals().set(
                    "__resolve",
                    Func::from(move |ctx: Ctx<'_>, base: String, name: String| {
                        files
                            .resolve(&base, &name, true)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                ctx.globals()
                    .set("__log", Func::from(|s: String| eprintln!("{s}")))?;
                ctx.globals().set("__env", Func::from(environment))?;
                let (path_module, evaluated) =
                    Module::declare_def::<llrt_path::PathModule, _>(ctx.clone(), "locksmith:path")?
                        .eval()?;
                finish::<()>(&ctx, &evaluated, deadline.get())?;
                let path: Object = path_module.get("default")?;
                let bootstrap: Function = ctx.eval(include_str!("host.js"))?;
                let platform = match std::env::consts::OS {
                    "macos" => "darwin",
                    "windows" => "win32",
                    os => os,
                };
                let pending: Promise =
                    bootstrap.call((paths, cwd, platform, version, has_global, path))?;
                let api: Object = finish(&ctx, &pending, deadline.get())?;
                let flags = (
                    api.get("read")?,
                    api.get("after")?,
                    api.get("pre")?,
                    api.get::<_, bool>("configureActive")?,
                    api.get::<_, bool>("exportsHooks")?,
                );
                ctx.globals().set("__locksmithHooks", api)?;
                Ok(flags)
            };
            run()
                .catch(&ctx)
                .map_err(|e| format!("pnpmfile: {e}").into())
        })?;
        // A global module may export finders or nothing at all. pnpm only
        // records a hook checksum when at least one hooks object was exported.
        if has_global && !exports_hooks && project.config.get("pnpmfileChecksum").is_none() {
            project
                .config
                .as_object_mut()
                .expect("workspace settings")
                .remove("globalPnpmfile");
        }
        let mut session = Session {
            context,
            deadline,
            read,
            after,
            pre,
            major,
            extensions: None,
        };
        if configure {
            let mut declared = project.config.clone();
            let checksum = declared
                .as_object_mut()
                .expect("workspace configuration")
                .remove("pnpmfileChecksum");
            let mut updated: Value = session.call("configure", &declared)?;
            for key in [
                "pnpmfileChecksum",
                "pnpmfile",
                "globalPnpmfile",
                "ignorePnpmfile",
            ] {
                if declared.get(key) != updated.get(key) {
                    return Err(
                        format!("pnpmfile updateConfig changed {key} during hook loading").into(),
                    );
                }
            }
            if let Some(checksum) = checksum {
                updated["pnpmfileChecksum"] = checksum;
            }
            project.config = updated;
        }
        if project.config.get("packageExtensions").is_some() {
            session.extensions = Some(project.configuration()?);
        }
        Ok(Self(Some(session)))
    }

    pub fn active(&self) -> bool {
        self.0.is_some()
    }

    pub fn reads_packages(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.read)
    }

    pub fn checks_lock(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.after)
    }

    pub fn can_change_graph(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.read || s.after || s.pre)
    }

    pub fn manifest(&self, raw: Value) -> Result<Value> {
        let raw = self.extend(raw)?;
        match &self.0 {
            Some(s) if s.read => s.call("publication", &raw),
            _ => Ok(raw),
        }
    }

    fn extend(&self, raw: Value) -> Result<Value> {
        if let Some(config) = self.0.as_ref().and_then(|s| s.extensions.as_ref())
            && let std::borrow::Cow::Owned(extended) = config.extend_manifest(&raw)?
        {
            return Ok(extended);
        }
        Ok(raw)
    }

    pub fn publication(&self, raw: Value) -> Result<Value> {
        let processed = self
            .manifest(raw.clone())
            .map_err(|e| PublicationError(e.to_string()))?;
        for key in ["name", "version", "dist"] {
            if processed.get(key) != raw.get(key) {
                return Err(PublicationError(format!(
                    "pnpmfile readPackage changed published artifact {key}"
                ))
                .into());
            }
        }
        Ok(processed)
    }

    pub fn prepare(&self) -> Result<()> {
        if let Some(s) = &self.0
            && s.pre
        {
            s.call::<()>("prepare", &Value::Null)?;
        }
        Ok(())
    }

    pub fn manifests(&self, manifests: &mut BTreeMap<String, Value>) -> Result<()> {
        if self.0.as_ref().is_some_and(|s| s.extensions.is_some()) {
            for raw in manifests.values_mut() {
                *raw = self.extend(raw.take())?;
            }
        }
        if let Some(s) = &self.0
            && s.read
        {
            *manifests = s.call("manifests", manifests)?;
        }
        Ok(())
    }

    pub fn check_lock(&self, lock: &Lockfile) -> Result<()> {
        if let Some(s) = &self.0
            && s.after
        {
            let raw = lock
                .project()
                .ok_or("pnpmfile afterAllResolved requires a project lock")?;
            let view = match s.major {
                Some(12) => std::borrow::Cow::Borrowed(raw),
                Some(9..=11) => std::borrow::Cow::Owned(legacy_resolution(raw, lock)?),
                _ => return Err("afterAllResolved requires the project's pnpm version".into()),
            };
            let result: Value = s.call("checkLock", &view)?;
            if result != *view {
                return Err("pnpmfile afterAllResolved changes this lock; the pre-hook resolution is required to reproduce it with pnpm".into());
            }
        }
        Ok(())
    }
}

fn finish<'js, T: rquickjs::FromJs<'js>>(
    ctx: &Ctx<'js>,
    pending: &Promise<'js>,
    deadline: Instant,
) -> rquickjs::Result<T> {
    loop {
        if let Some(result) = pending.result() {
            return result;
        }
        if Instant::now() >= deadline {
            return Err(Exception::throw_message(
                ctx,
                "pnpmfile execution timed out",
            ));
        }
        if !ctx.execute_pending_job() {
            return Err(rquickjs::Error::WouldBlock);
        }
    }
}

impl Session {
    fn call<T: DeserializeOwned>(&self, name: &str, input: &impl Serialize) -> Result<T> {
        self.deadline.set(Instant::now() + BUDGET);
        self.context.with(|ctx| {
            let run = || -> rquickjs::Result<T> {
                let api: Object = ctx.globals().get("__locksmithHooks")?;
                let f: Function = api.get(name)?;
                let arg = ctx.json_parse(serde_json::to_vec(input).expect("JSON value"))?;
                let p: Promise = f.call((arg,))?;
                let result: rquickjs::Value = finish(&ctx, &p, self.deadline.get())?;
                let json = ctx
                    .json_stringify(result)?
                    .map(|s| s.to_string())
                    .transpose()?;
                serde_json::from_str(json.as_deref().unwrap_or("null"))
                    .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
            };
            run()
                .catch(&ctx)
                .map_err(|e| format!("pnpmfile {name}: {e}").into())
        })
    }
}

// pnpm 9–11 pass the in-memory graph to afterAllResolved, with resolved
// snapshots keyed by peer identity and importer specifiers in a separate map.
fn legacy_resolution(raw: &Value, source: &Lockfile) -> Result<Value> {
    let mut lock = raw.clone();
    let doc = lock.as_object_mut().ok_or("invalid project lock")?;
    let packages = doc.remove("packages").unwrap_or_default();
    if let Some(snapshots) = doc.remove("snapshots") {
        let mut resolved = serde_json::Map::new();
        let mut checked_closure = false;
        for (id, record) in snapshots.as_object().ok_or("invalid lock snapshots")? {
            let key = locksmith::package_key(id);
            let Some(mut meta) = packages
                .get(key)
                .or_else(|| packages.get(id))
                .and_then(Value::as_object)
                .cloned()
            else {
                // A stale orphan has no resolved entry for the hook. Missing
                // reachable metadata is an error even when convergence kept its input.
                if !checked_closure {
                    source.workspace_closure()?;
                    checked_closure = true;
                }
                continue;
            };
            meta.extend(record.as_object().ok_or("invalid lock snapshot")?.clone());
            resolved.insert(id.clone(), Value::Object(meta));
        }
        doc.insert("packages".into(), Value::Object(resolved));
    }
    if let Some(importers) = doc.get_mut("importers").and_then(Value::as_object_mut) {
        for importer in importers.values_mut() {
            let mut specs = serde_json::Map::new();
            for group in ["dependencies", "optionalDependencies", "devDependencies"] {
                let edges = importer
                    .as_object_mut()
                    .ok_or("invalid importer")?
                    .entry(group)
                    .or_insert_with(|| serde_json::json!({}));
                for (name, edge) in edges
                    .as_object_mut()
                    .ok_or("invalid importer dependencies")?
                {
                    specs.insert(
                        name.clone(),
                        edge.get("specifier")
                            .ok_or("missing importer specifier")?
                            .clone(),
                    );
                    *edge = edge.get("version").ok_or("missing importer pin")?.clone();
                }
            }
            importer["specifiers"] = Value::Object(specs);
        }
    }
    Ok(lock)
}

fn environment(ctx: Ctx<'_>, name: String) -> rquickjs::Result<Option<String>> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return Ok(None);
    }
    let value = std::env::var_os(&name);
    if value.is_some() && !matches!(name.as_str(), "CI" | "NODE_ENV" | "NODE_DEBUG") {
        return Err(Exception::throw_message(
            &ctx,
            &format!(
                "pnpmfile needs external environment variable {name}; supply an effective workspace context"
            ),
        ));
    }
    Ok(value.map(|s| s.to_string_lossy().into_owned()))
}
