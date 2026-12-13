//! pnpm's v13 wire format. Keep the declared version but expose the same
//! importer pins and peer-qualified snapshot identities to every operation.
//! See pnpm/crates/lockfile/src/next_format at pnpm v12.29.0 / v13 alpha.
mod flow;
mod graph;
mod packages;
mod projects;
mod write;

use crate::{LockfileError, Map, Value, model::schema};
use graph::Instances;
use std::collections::BTreeMap;

type Object = Map<String, Value>;
type Result<T> = std::result::Result<T, LockfileError>;

use crate::model::graph::DEPENDENCIES as GROUPS;
const DEPS: [&str; 2] = ["dependencies", "optionalDependencies"];
const PEERS: &str = "peerDependencies";
const RECORDS: [&str; 6] = [
    "catalogs",
    "overrides",
    "patchedDependencies",
    "packageExtensionsChecksum",
    "pnpmfileChecksum",
    "ignoredOptionalDependencies",
];

fn invalid(message: impl std::fmt::Display) -> LockfileError {
    LockfileError::InvalidDocument(format!("lockfile 13.0: {message}"))
}

fn object(value: Value, name: &str) -> Result<Object> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(invalid(format!("expected a mapping for {name}"))),
    }
}

fn take_map(parent: &mut Object, key: &str) -> Result<Object> {
    parent
        .remove(key)
        .map_or_else(|| Ok(Object::new()), |v| object(v, key))
}

fn put(parent: &mut Object, key: &str, entries: Object) {
    if !entries.is_empty() {
        parent.insert(key.into(), entries.into());
    }
}

fn version(entry: &Value) -> Option<&str> {
    entry.as_str().or_else(|| entry["version"].as_str())
}

fn reference<'a>(dep: &'a Value, id: &str, name: &str) -> Result<&'a str> {
    version(dep)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(format!("missing version for {id}/{name}")))
}

fn entries<'a>(record: &'a Value, field: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    schema::section(record, field).into_iter().flatten()
}

// A peer suffix alone cannot recover the consumer's alias or a hashed
// provider. Keep the exact transitive pins beside the source layout.
pub(super) type TransitivePins = BTreeMap<String, Object>;

#[derive(Debug, Default)]
pub(super) struct Hints {
    transitive: TransitivePins,
    // pnpm 12.19–12.21 read dependency flags from a separate project map.
    separate_meta: bool,
}

pub(super) fn decode(root: &mut Object) -> Result<Hints> {
    for field in ["importers", "snapshots"].into_iter().chain(RECORDS) {
        if root.contains_key(field) {
            return Err(invalid(format!("unexpected top-level {field}")));
        }
    }
    let mut settings = take_map(root, "settings")?;
    for field in RECORDS {
        if let Some(record) = settings.shift_remove(field) {
            root.insert(field.into(), record);
        }
    }
    put(root, "settings", settings);
    projects::expand_catalogs(root)?;
    let separate_meta = root
        .get("projects")
        .and_then(Value::as_object)
        .is_some_and(|projects| {
            projects
                .values()
                .any(|project| project.get("dependenciesMeta").is_some())
        });
    let projects = projects::expand(root)?;
    let mut graph = Instances::default();
    let mut packages = Object::new();
    for (key, record) in take_map(root, "packages")? {
        let (metadata, variants) = packages::split(&key, object(record, &key)?)?;
        graph.add_package(&key, variants);
        packages.insert(key, metadata.into());
    }
    put(root, "packages", packages);
    graph.add_projects(projects);
    Ok(Hints {
        transitive: graph.restore(root)?,
        separate_meta,
    })
}

fn unique_paths(pairs: impl Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut paths = BTreeMap::new();
    for (name, id) in pairs {
        paths
            .entry(name)
            .and_modify(|prior: &mut Option<String>| {
                if prior.as_ref() != Some(&id) {
                    *prior = None;
                }
            })
            .or_insert(Some(id));
    }
    paths
        .into_iter()
        .filter_map(|(n, id)| Some((n, id?)))
        .collect()
}

pub(crate) fn render(
    doc: &Value,
    kind: crate::DocumentKind,
    sources: &[std::sync::Arc<super::source::Source>],
    out: &mut String,
) -> Result<()> {
    let hints = sources
        .iter()
        .filter_map(|source| source.v13.get(&kind))
        .collect::<Vec<_>>();
    flow::render(write::encode(doc, &hints)?, out);
    Ok(())
}
