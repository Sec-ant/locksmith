//! pnpm's v13 wire format. Keep the declared version but expose the same
//! importer pins and peer-qualified snapshot identities to every operation.
//! See pnpm/crates/lockfile/src/next_format at pnpm v12.29.0 / v13 alpha.
mod bindings;
use crate::model::graph::{
    CompactReference, InstancePeers as Peers, PeerBinding as Binding, PeerSelections as Table,
};
pub(crate) use bindings::Bindings;
mod flow;
mod graph;
mod packages;
mod projects;
mod write;
pub(crate) use write::projected_selections;

use crate::{
    LockfileError, Map, Value,
    model::{patch, schema},
};
use graph::Instances;
use std::collections::{BTreeMap, BTreeSet};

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

pub(crate) fn duplicate_snapshot(key: &str) -> LockfileError {
    invalid(format!("duplicate snapshot {key}"))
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

#[derive(Debug, Default)]
pub(super) struct Hints {
    bindings: std::sync::Arc<Table>,
    pub(super) unresolved: Vec<CompactReference>,
    inferred: BTreeSet<String>,
    // pnpm 12.19–12.21 read dependency flags from a separate project map.
    separate_meta: bool,
    // Retain the first abbreviated range or tag for runner-specific diagnostics.
    pub(super) legacy_catalog: Option<String>,
    separate_specifiers: BTreeSet<String>,
}

const EXPANSION_LIMIT: usize = 64 * 1024 * 1024;

pub(super) fn decode(
    root: &mut Object,
    patch_policy: patch::RangePolicy,
    catalog_policy: patch::RangePolicy,
    repair: bool,
) -> Result<Hints> {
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
    let legacy_catalog = projects::expand_catalogs(root, catalog_policy)?;
    let separate_meta = root
        .get("projects")
        .and_then(Value::as_object)
        .is_some_and(|projects| {
            projects
                .values()
                .any(|project| project.get("dependenciesMeta").is_some())
        });
    let projects = projects::expand(root, repair)?;
    let mut graph = Instances {
        repairing: repair,
        patch_policy,
        ..Default::default()
    };
    let mut packages = Object::new();
    let mut separate_specifiers = BTreeSet::new();
    let mut remaining = EXPANSION_LIMIT;
    for (key, record) in take_map(root, "packages")? {
        let variants_listed = repair && record.get("snapshots").is_some();
        let separate = record.get("specifiers").is_some();
        let (metadata, variants) = packages::split(&key, object(record, &key)?, &mut remaining)?;
        // Match pnpm's file_directory ID. A terminal parenthesis in a
        // directory name must not become a peer suffix in the shared graph.
        let terminated = (key.ends_with(['(', ')'])
            && metadata["resolution"]["type"] == "directory")
            .then(|| format!("{key}/"));
        graph.add_package(&key, terminated.as_deref().unwrap_or(&key), variants);
        let id = terminated.unwrap_or(key);
        if variants_listed {
            graph.variant_lists.insert(id.clone());
        }
        if separate {
            separate_specifiers.insert(id.clone());
        }
        if packages.insert(id, metadata.into()).is_some() {
            return Err(invalid(
                "duplicate directory package after path normalization",
            ));
        }
    }
    put(root, "packages", packages);
    graph.add_projects(projects);
    let mut unresolved = Vec::new();
    let mut inferred = BTreeSet::new();
    Ok(Hints {
        bindings: graph
            .restore(root, repair.then_some((&mut unresolved, &mut inferred)))?
            .into(),
        unresolved,
        inferred,
        legacy_catalog,
        separate_meta: separate_meta || !separate_specifiers.is_empty(),
        separate_specifiers,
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

fn hints(
    kind: crate::DocumentKind,
    sources: &[std::sync::Arc<super::source::Source>],
) -> Vec<&Hints> {
    sources
        .iter()
        .filter_map(|source| source.v13.get(&kind))
        .collect()
}

pub(crate) fn render(
    doc: &Value,
    kind: crate::DocumentKind,
    sources: &[std::sync::Arc<super::source::Source>],
    bindings: &Bindings,
    patch_policy: patch::RangePolicy,
    out: &mut String,
) -> Result<()> {
    flow::render(
        write::encode(
            doc,
            &hints(kind, sources),
            bindings.table(kind),
            patch_policy,
        )?,
        out,
    );
    Ok(())
}
