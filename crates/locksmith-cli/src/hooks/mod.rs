//! Execute project pnpmfiles against the files of the selected workspace revision.
mod files;
mod independence;
mod node;
mod parent;
mod workspace_extensions;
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
use sugar_path::SugarPath;

use crate::{
    status::Result,
    ui::Ui,
    workspace::{self, Project},
};
use files::Files;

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

fn combined_checksum(project: &Project) -> bool {
    locksmith::RunnerSemantics::for_version(project.pnpm_version.as_ref())
        .combined_hook_checksum()
        .unwrap_or(true)
}

/// pnpm registers the global entry first and excludes it from the local digest.
pub(crate) fn select_local_checksum(project: &mut Project, cwd: &Path) {
    if combined_checksum(project)
        && let Some(global) = project.config["globalPnpmfile"]
            .as_str()
            .map(|p| files::module_path(cwd, p))
        && let Some(sources) = project
            .config
            .get_mut("pnpmfileChecksum")
            .and_then(Value::as_object_mut)
    {
        sources.retain(|name, _| files::module_path(cwd, name) != global);
        if sources.is_empty() {
            project
                .config
                .as_object_mut()
                .unwrap()
                .remove("pnpmfileChecksum");
        }
    }
}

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
pub struct Hooks {
    session: Option<Session>,
    workspace_extensions: Vec<locksmith::WorkspaceConfig>,
}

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
        ui: &Ui,
    ) -> Result<Self> {
        Self::open(project, depth, *ui, || {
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
        ui: &Ui,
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
        Self::git(project, tree, prefix, depth, conflicts, ui).map(drop)
    }

    pub fn working(
        project: &mut Project,
        cwd: &Path,
        root: Option<&Path>,
        depth: usize,
        ui: &Ui,
    ) -> Result<Self> {
        Self::open(project, depth, *ui, || Files::working(cwd, root))
    }
    fn open(
        project: &mut Project,
        depth: usize,
        ui: Ui,
        files: impl FnOnce() -> Result<Files>,
    ) -> Result<Self> {
        let session = Self::load_user_hooks(project, depth, ui, files)?;
        // updateConfig may change both the user's extensions and the compatibility switch.
        let workspace_extensions = workspace_extensions::for_project(project)?;
        Ok(Self {
            session,
            workspace_extensions,
        })
    }

    fn load_user_hooks(
        project: &mut Project,
        depth: usize,
        ui: Ui,
        files: impl FnOnce() -> Result<Files>,
    ) -> Result<Option<Session>> {
        let global = project.config["globalPnpmfile"]
            .as_str()
            .filter(|p| !p.is_empty() && project.config["ignorePnpmfile"] != true);
        if project.config.get("pnpmfileChecksum").is_none() && global.is_none() {
            if project.config["ignorePnpmfile"] != true
                && project.config.get("pnpmfile").is_some()
                && combined_checksum(project)
                && !workspace::hook_paths_with_depth(&project.config, depth)?.is_empty()
            {
                return Err("missing explicitly configured pnpmfile".into());
            }
            return Ok(None);
        }
        let mut files = files()?;
        let has_global = global.is_some();
        let global_path = global.map(|name| files::module_path(&files.cwd, name));
        let many = combined_checksum(project);
        let version = project.pnpm_version.as_ref().map(ToString::to_string);
        let mut paths = Vec::new();
        for name in global
            .into_iter()
            .map(str::to_owned)
            .chain(workspace::hook_paths_with_depth(&project.config, depth)?)
        {
            let path = files::module_path(&files.cwd, &name);
            // The local declarations are already distinct. Only the global
            // entry can be repeated here, and it always registers first.
            let file = if many && !paths.is_empty() && Some(&path) == global_path.as_ref() {
                &paths[0]
            } else {
                let resolved =
                    files.resolve("", path.to_str().ok_or("non-UTF-8 pnpmfile path")?, false);
                let file = if paths.is_empty() && has_global {
                    resolved.map_err(|e| format!("global-pnpmfile {name:?} must resolve inside the selected workspace root: {e}"))?
                } else {
                    resolved?
                };
                paths.push(file);
                paths.last().unwrap()
            };
            if let Some(source) = project.config["pnpmfileChecksum"]
                .get(&name)
                .and_then(Value::as_str)
            {
                files.capture(file, source)?;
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
        select_local_checksum(project, &files.cwd);
        let flags = context.with(|ctx| -> Result<_> {
            let run = || -> rquickjs::Result<_> {
                let cwd = files.cwd.to_string_lossy().into_owned();
                let reader = files.clone();
                let read_deadline = deadline.clone();
                ctx.globals().set(
                    "__read",
                    Func::from(move |ctx: Ctx<'_>, name: String, module: bool| {
                        let text = if module {
                            reader.source(&name).and_then(|source| {
                                if matches!(
                                    Path::new(&name).extension().and_then(|e| e.to_str()),
                                    Some("ts" | "mts" | "cts")
                                ) {
                                    node::strip(&name, &source, read_deadline.get())
                                } else {
                                    Ok(source)
                                }
                            })
                        } else {
                            reader.read(&name)
                        };
                        text.map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                let node_deadline = deadline.clone();
                ctx.globals().set(
                    "__nodeRuntime",
                    Func::from(move |ctx: Ctx<'_>| {
                        node::runtime(node_deadline.get())
                            .map(|(arch, version)| vec![arch, version])
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                ctx.globals()
                    .set("__copiesConfig", Func::from(independence::copies_config))?;
                let stat = files.clone();
                ctx.globals().set(
                    "__exists",
                    Func::from(move |ctx: Ctx<'_>, name: String| {
                        stat.exists(&name)
                            .map_err(|e| Exception::throw_message(&ctx, &e.to_string()))
                    }),
                )?;
                let scope = files.clone();
                ctx.globals().set(
                    "__packageType",
                    Func::from(move |ctx: Ctx<'_>, file: String| {
                        scope
                            .package_type(Path::new(&file))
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
                    .set("__log", Func::from(move |s: String| ui.hook_log(&s)))?;
                ctx.globals().set("__env", Func::from(environment))?;
                let (path_module, evaluated) =
                    Module::declare_def::<llrt_path::PathModule, _>(ctx.clone(), "locksmith:path")?
                        .eval()?;
                finish::<()>(&ctx, &evaluated, deadline.get())?;
                let path: Object = path_module.get("default")?;
                // Keep unmatched parent components in a relative path, as Node
                // does for injected workspace dependencies outside an importer.
                path.set(
                    "normalize",
                    Func::from(|path: String| {
                        path.as_str().normalize().to_string_lossy().into_owned()
                    }),
                )?;
                let bootstrap: Function = ctx.eval(include_str!("host.js"))?;
                let platform = match std::env::consts::OS {
                    "macos" => "darwin",
                    "windows" => "win32",
                    os => os,
                };
                let pending: Promise =
                    bootstrap.call((paths, cwd, platform, version, many, has_global, path))?;
                let api: Object = finish(&ctx, &pending, deadline.get())?;
                let flags = (
                    api.get("read")?,
                    api.get("after")?,
                    api.get("pre")?,
                    api.get::<_, bool>("configureActive")?,
                    api.get::<_, bool>("exportsHooks")?,
                    api.get::<_, bool>("checksum")?,
                );
                api.get::<_, Function>("checkInputs")?.call::<_, ()>(())?;
                ctx.globals().set("__locksmithHooks", api)?;
                Ok(flags)
            };
            run()
                .catch(&ctx)
                .map_err(|e| format!("pnpmfile: {e}").into())
        })?;
        let (read, after, pre, configure, exports_hooks, checksum) = flags;
        // A global module may export finders or nothing at all. pnpm only
        // records a hook checksum when at least one hooks object was exported.
        let settings = project.config.as_object_mut().expect("workspace settings");
        if !checksum {
            settings.remove("pnpmfileChecksum");
        }
        if !exports_hooks {
            settings.remove("globalPnpmfile");
            return Ok(None);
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
        Ok(Some(session))
    }

    pub fn active(&self) -> bool {
        self.session.is_some()
    }

    pub fn reads_packages(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.read)
    }

    pub fn checks_lock(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.after)
    }

    pub fn manifest(&self, raw: Value) -> Result<Value> {
        let raw = self.extend(raw)?;
        match &self.session {
            Some(s) if s.read => s.call("publication", &raw),
            _ => Ok(raw),
        }
    }

    fn extend(&self, raw: Value) -> Result<Value> {
        if let Some(config) = self.session.as_ref().and_then(|s| s.extensions.as_ref())
            && let std::borrow::Cow::Owned(extended) = config.extend_manifest(&raw)?
        {
            return Ok(extended);
        }
        Ok(raw)
    }

    pub fn publication(&self, raw: &Value) -> Result<Value> {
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
        if let Some(s) = &self.session
            && s.pre
        {
            s.call::<()>("prepare", &Value::Null)?;
        }
        Ok(())
    }

    pub fn manifests(&self, manifests: &mut BTreeMap<String, Value>) -> Result<()> {
        for config in &self.workspace_extensions {
            for manifest in manifests.values_mut() {
                if let std::borrow::Cow::Owned(extended) = config.extend_manifest(manifest)? {
                    *manifest = extended;
                }
            }
        }
        if let Some(s) = &self.session
            && s.read
        {
            *manifests = s.call("manifests", manifests)?;
        }
        Ok(())
    }

    pub fn check_lock(&self, lock: &Lockfile) -> Result<()> {
        if let Some(s) = &self.session
            && s.after
        {
            let raw = lock
                .project()
                .ok_or("pnpmfile afterAllResolved requires a project lock")?;
            let view = match s.major {
                Some(12 | 13) => std::borrow::Cow::Borrowed(raw),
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
                // Getters may access unavailable inputs during serialization.
                api.get::<_, Function>("checkInputs")?.call::<_, ()>(())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_executes_the_entry_captured_at_project_discovery() {
        let dir = tempfile::tempdir().unwrap();
        for (name, export) in [
            ("hook.cjs", "exports.hooks="),
            ("hook.mjs", "export const hooks="),
        ] {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!("{export}{{readPackage(p){{p.version='1';return p}}}}"),
            )
            .unwrap();
            let mut project = Project::from_manifest_with_depth(
                serde_json::json!({"packageManager":"pnpm@10.34.9"}),
                None,
                0,
                |file, _| {
                    Ok(match file {
                        "pnpm-workspace.yaml" => Some(format!("pnpmfile: {name}\n")),
                        f if f == name => Some(std::fs::read_to_string(&path)?),
                        _ => None,
                    })
                },
            )
            .unwrap();
            std::fs::write(&path, "throw Error('edited after discovery')").unwrap();
            let session = Hooks::working(
                &mut project,
                dir.path(),
                None,
                0,
                &Ui::new(Default::default(), false, false),
            )
            .unwrap();
            assert_eq!(
                session.manifest(serde_json::json!({})).unwrap()["version"],
                "1"
            );
        }
    }
}
