//! Expand and compact pins whose version follows from a specifier.
use super::{GROUPS, Object, Result, invalid, object, put, take_map, unique_paths};
use crate::{
    Value,
    model::{pin, schema},
};
use serde_json::json;
use std::collections::BTreeMap;

fn specifier<'a>(pin: &'a Object, id: &str, name: &str) -> Result<&'a str> {
    pin.get("specifier")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("missing specifier for {id}/{name}")))
}

// Only exact releases and protocol references carry their own resolution.
// In particular, a dist-tag or range must have an explicit version.
fn implied_release(spec: &str) -> Option<&str> {
    let version = match spec.strip_prefix("npm:") {
        Some(alias) => pin::package_parts(alias)?.1,
        None => spec,
    };
    (version.contains(':')
        || version.parse::<node_semver::Version>().is_ok()
        || crate::model::manifest::npm_version_valid(version))
    .then_some(version)
}

// Before pnpm 12.30 a catalog used only by explicit links or injected
// directories could store a range or tag as a scalar. Each workspace
// must still carry its own local pin.
fn local_entries(
    projects: Option<&Value>,
    policy: crate::model::patch::RangePolicy,
) -> BTreeMap<(&str, &str), bool> {
    let mut linked = BTreeMap::new();
    if policy == crate::model::patch::RangePolicy::Native {
        for project in projects
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|p| p.values())
        {
            for group in GROUPS {
                for (name, dep) in super::entries(project, group) {
                    if let Some(slot) = dep
                        .as_str()
                        .or_else(|| dep["specifier"].as_str())
                        .and_then(schema::catalog_name)
                    {
                        let injected = dep["injected"] == true
                            || project["dependenciesMeta"][name]["injected"] == true;
                        *linked.entry((slot, name.as_str())).or_insert(true) &=
                            dep["version"].as_str().is_some_and(|v| {
                                v.starts_with("link:")
                                    || (injected && pin::file_pin(name, v).is_some())
                            });
                    }
                }
            }
        }
    }
    linked
}

fn catalog_version(spec: &str, linked: bool) -> Option<(&str, bool)> {
    implied_release(spec)
        .map(|version| (version, false))
        .or_else(|| (linked && !spec.starts_with("npm:")).then_some((spec, true)))
}

pub(super) fn expand_catalogs(
    root: &mut Object,
    policy: crate::model::patch::RangePolicy,
) -> Result<Option<String>> {
    let mut legacy_shorthand = None;
    if let Some(mut catalogs) = root.shift_remove("catalogs") {
        let linked = local_entries(root.get("projects"), policy);
        for (catalog, deps) in catalogs
            .as_object_mut()
            .ok_or_else(|| invalid("expected catalogs mapping"))?
        {
            for (name, pin) in deps
                .as_object_mut()
                .ok_or_else(|| invalid(format!("expected catalog {catalog} mapping")))?
            {
                if let Some(spec) = pin.as_str() {
                    let local = linked.get(&(catalog.as_str(), name.as_str())) == Some(&true);
                    let (version, legacy) = catalog_version(spec, local)
                        .ok_or_else(|| invalid(format!("missing version for {catalog}/{name}")))?;
                    if legacy && legacy_shorthand.is_none() {
                        legacy_shorthand = Some(format!("{catalog}/{name}"));
                    }
                    *pin = json!({"specifier":spec,"version":version});
                } else if !pin["specifier"].is_string() || !pin["version"].is_string() {
                    return Err(invalid(format!("invalid catalog entry {catalog}/{name}")));
                }
            }
        }
        root.insert("catalogs".into(), catalogs);
    }
    Ok(legacy_shorthand)
}

struct Implied<'a> {
    catalogs: Option<&'a Value>,
    packages: Option<&'a Object>,
    injected: BTreeMap<String, String>,
    linked: BTreeMap<String, String>,
}

impl<'a> Implied<'a> {
    fn new(root: &'a Object, linked: BTreeMap<String, String>) -> Self {
        let injected = unique_paths(
            root.get("packages")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|m| m.keys())
                .filter_map(|key| {
                    let (name, locator) = pin::package_parts(key)?;
                    Some((name.into(), locator.strip_prefix("file:")?.into()))
                }),
        );
        Self {
            catalogs: root.get("catalogs"),
            packages: root.get("packages").and_then(Value::as_object),
            injected,
            linked,
        }
    }

    fn version(&self, id: &str, name: &str, spec: &str) -> Option<String> {
        if let Some(target) = spec.strip_prefix("workspace:") {
            let (package, _) = pin::workspace_request(name, target);
            return match (self.injected.get(package), self.linked.get(package)) {
                (Some(path), None) => Some(pin::reference(name, &format!("{package}@file:{path}"))),
                (None, Some(path)) => Some(format!("link:{}", schema::relative_path(id, path)?)),
                _ => None,
            };
        }
        if let Some(catalog) = schema::catalog_name(spec) {
            let pin = &self.catalogs?[catalog][name];
            let version = pin["version"].as_str()?;
            return Some(match pin::alias(pin["specifier"].as_str()?) {
                Some((target, _)) => format!("{target}@{version}"),
                None => version.into(),
            });
        }
        // pnpm 12.30.0 wrote runtime: on the project but tool: on the
        // package. Use that key only when the document actually contains it.
        if let Some(runtime) = spec.strip_prefix("runtime:")
            && self
                .packages
                .is_some_and(|p| p.contains_key(&format!("{name}@tool:{runtime}")))
        {
            return Some(format!("tool:{runtime}"));
        }
        implied_release(spec)?;
        Some(spec.strip_prefix("npm:").unwrap_or(spec).to_owned())
    }
}

pub(super) fn expand(root: &mut Object, repair: bool) -> Result<Object> {
    let mut projects = take_map(root, "projects")?;
    let linked = unique_paths(
        projects
            .iter()
            .filter_map(|(id, p)| Some((p["name"].as_str()?.into(), id.clone()))),
    );
    let implied = Implied::new(root, linked);
    for (id, project) in &mut projects {
        let project = project
            .as_object_mut()
            .ok_or_else(|| invalid(format!("expected a mapping for project {id}")))?;
        if project.contains_key("peerDependencies") {
            return Err(invalid(format!(
                "unexpected peerDependencies in project {id}"
            )));
        }
        project.remove("name");
        let mut meta = Object::new();
        for group in GROUPS {
            let Some(deps) = project.get_mut(group) else {
                continue;
            };
            for (name, value) in deps
                .as_object_mut()
                .ok_or_else(|| invalid(format!("expected a mapping for {id}/{group}")))?
            {
                let mut pin = match value.take() {
                    Value::String(spec) => Object::from_iter([("specifier".into(), spec.into())]),
                    other => object(other, name)?,
                };
                let spec = specifier(&pin, id, name)?;
                if !pin.contains_key("version") {
                    // Removing an injected directory can erase the only source
                    // of its path. Keep the request unresolved until repair can
                    // verify a parent's file pin against the final workspace.
                    let version = match implied.version(id, name, spec) {
                        Some(version) => version,
                        None if repair && spec.starts_with("workspace:") => spec.to_owned(),
                        None => {
                            return Err(invalid(format!(
                                "cannot infer a version for {id}/{name} from {spec}"
                            )));
                        }
                    };
                    pin.insert("version".into(), version.into());
                }
                let mut flags = Object::new();
                for key in schema::PROJECT_FLAGS {
                    if let Some(flag) = pin.remove(key) {
                        match flag.as_bool() {
                            Some(true) => {
                                flags.insert(key.into(), flag);
                            }
                            Some(false) => (),
                            None => {
                                return Err(invalid(format!(
                                    "expected a boolean for {id}/{name}/{key}"
                                )));
                            }
                        }
                    }
                }
                put(&mut meta, name, flags);
                *value = Value::Object(pin);
            }
        }
        if let Some(legacy) = project.get("dependenciesMeta")
            && (!legacy.is_object() || !meta.is_empty())
        {
            return Err(invalid(format!(
                "invalid or mixed dependenciesMeta in project {id}"
            )));
        }
        put(project, "dependenciesMeta", meta);
    }
    Ok(projects)
}

fn linked_projects(projects: &Object) -> BTreeMap<String, String> {
    let mut claims = Vec::new();
    for (id, record) in projects {
        for (alias, dep) in super::graph::children(record) {
            if let Some(spec) = dep["specifier"]
                .as_str()
                .and_then(|v| v.strip_prefix("workspace:"))
                && let Some(path) = dep["version"]
                    .as_str()
                    .and_then(|v| v.strip_prefix("link:"))
            {
                let to = schema::linked_importer(id, path);
                if projects.contains_key(&to) {
                    claims.push((pin::workspace_request(alias, spec).0.to_string(), to));
                }
            }
        }
    }
    let links = unique_paths(claims.into_iter());
    let names = unique_paths(
        links
            .iter()
            .map(|(name, path)| (path.clone(), name.clone())),
    );
    links
        .into_iter()
        .filter(|(_, path)| names.contains_key(path))
        .collect()
}

pub(super) fn compact(root: &Object, projects: &mut Object, separate_meta: bool) -> Result<()> {
    let linked = linked_projects(projects);
    for (name, id) in &linked {
        projects[id]["name"] = name.as_str().into();
    }
    let implied = Implied::new(root, linked);
    for (id, record) in projects {
        let separate = separate_meta || !schema::can_inline_meta(record);
        let project = record.as_object_mut().expect("project mapping");
        let meta = if separate {
            Object::new()
        } else {
            take_map(project, "dependenciesMeta")?
        };
        for group in GROUPS {
            let Some(deps) = project.get_mut(group).and_then(Value::as_object_mut) else {
                continue;
            };
            for (name, dep) in deps {
                let spec = specifier(dep.as_object().expect("expanded project pin"), id, name)?;
                let omit = implied
                    .version(id, name, spec)
                    .is_some_and(|v| dep["version"] == v);
                let mut compact = Object::new();
                compact.insert("specifier".into(), spec.into());
                if !omit {
                    compact.insert("version".into(), dep["version"].take());
                }
                if let Some(with) = dep.get_mut("with") {
                    compact.insert("with".into(), with.take());
                }
                for flag in schema::PROJECT_FLAGS {
                    if meta.get(name).is_some_and(|m| m[flag] == true) {
                        compact.insert(flag.into(), true.into());
                    }
                }
                *dep = if compact.len() == 1 {
                    compact.remove("specifier").unwrap()
                } else {
                    compact.into()
                };
            }
        }
    }
    Ok(())
}

pub(super) fn compact_catalogs(
    catalogs: &mut Value,
    projects: Option<&Value>,
    policy: crate::model::patch::RangePolicy,
) {
    let linked = local_entries(projects, policy);
    for (slot, catalog) in catalogs.as_object_mut().into_iter().flatten() {
        for (name, dep) in catalog.as_object_mut().into_iter().flatten() {
            let local = linked.get(&(slot.as_str(), name.as_str())) == Some(&true);
            if let Some(spec) = dep["specifier"].as_str()
                && catalog_version(spec, local).is_some_and(|(v, _)| dep["version"] == v)
            {
                *dep = spec.into();
            }
        }
    }
}
