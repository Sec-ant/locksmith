//! Reconcile a local package with the same effective manifest as its importer.
//! A directory can have several snapshots. Keep each compatible child in its
//! original peer scope, consulting the importer only for a new selection.
use crate::{
    LockfileError, Value,
    model::{
        error::missing,
        graph, manifest, pin, schema,
        workspace_links::{Directory, FrozenWorkspace, LocalPathIdentity, local_path_identity},
    },
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

// A project link starts at its importer. A snapshot link starts at the lockfile.
fn snapshot_pin<'a>(id: &str, version: &'a str) -> Cow<'a, str> {
    if let Some(path) = version.strip_prefix("link:")
        && let LocalPathIdentity::Workspace(relative) = local_path_identity(path)
    {
        return Cow::Owned(format!("link:{}", graph::linked_importer(id, &relative)));
    }
    Cow::Borrowed(version)
}

#[derive(Default)]
pub(crate) struct Changes {
    declarations: Vec<(String, Value)>,
    bodies: Vec<(String, Value)>,
}

impl Changes {
    pub(crate) fn is_empty(&self) -> bool {
        self.declarations.is_empty() && self.bodies.is_empty()
    }

    pub(crate) fn changes_edges(&self) -> bool {
        !self.bodies.is_empty()
    }

    pub(crate) fn apply(self, doc: &mut Value) {
        for (key, specs) in self.declarations {
            doc["packages"][key]["specifiers"] = specs;
        }
        for (key, body) in self.bodies {
            doc["snapshots"][key] = body;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Inputs<'a> {
    pub(crate) lockfile_dir: Option<&'a Path>,
    pub(crate) read_linked: Option<&'a crate::model::workspace_links::LinkedManifest<'a>>,
}

struct Project<'a> {
    owner: String,
    manifest: Cow<'a, Value>,
    declared: Value,
    effective_peers: Value,
    common: Option<Value>,
}

pub(crate) fn reconcile<'a>(
    document: &Value,
    manifests: &BTreeMap<String, Value>,
    rules: &manifest::Overrides<'_>,
    Inputs {
        lockfile_dir,
        read_linked,
    }: Inputs<'_>,
    scope: Option<&graph::DependencyClosure>,
    selected: impl Fn(&str) -> Option<&'a graph::InstancePeers>,
) -> Result<Changes, LockfileError> {
    let mut changes = Changes::default();
    if !schema::is_v13(document) {
        return Ok(changes);
    }
    let config = rules.configuration();
    let early = config.runner_semantics().v13_directory_pins_only();
    let external = BTreeSet::new();
    let workspace = std::cell::LazyCell::new(|| {
        FrozenWorkspace::new(manifests, config, document, &external, read_linked)
    });
    let directories = graph::section(document, "packages")
        .into_iter()
        .flatten()
        .filter_map(|(key, package)| {
            let path = package["resolution"]["directory"].as_str()?;
            package.get("specifiers")?;
            Some((key.as_str(), path))
        })
        .collect::<BTreeMap<_, _>>();
    if directories.is_empty() {
        return Ok(changes);
    }
    let mut inputs = BTreeMap::new();
    let importers = graph::section(document, "importers")
        .into_iter()
        .flatten()
        .filter(|(id, _)| scope.is_none_or(|live| live.importers.contains(*id)));
    // Follow each instance only after reconciling its parent. Removed edges
    // cannot require a deleted manifest, but any surviving path still can.
    let mut traversal = graph::Traversal::from_importers(document, importers, false);
    while let Some((key, original)) = traversal.pop() {
        let package_key = pin::package_key(key);
        let Some(&path) = directories.get(package_key) else {
            traversal.follow_snapshot(key, original, false);
            continue;
        };
        let package = &document["packages"][package_key];
        let project = match inputs.entry(package_key) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let id = workspace.directory_project(path);
                let member = if let Some(member) = manifests.get(&id) {
                    Cow::Borrowed(member)
                } else {
                    let Some(read) = read_linked else {
                        traversal.follow_snapshot(key, original, false);
                        continue;
                    };
                    Cow::Owned(read(&id)?.ok_or_else(|| {
                        missing(
                            &["packages", package_key],
                            "missing directory package manifest",
                        )
                    })?)
                };
                let declared = manifest::directory_specifiers(
                    path,
                    &member,
                    package,
                    rules,
                    lockfile_dir,
                    early,
                )?;
                let (peers, meta) = manifest::peer_declarations(
                    path,
                    &member,
                    &declared["optionalDependencies"],
                    rules,
                )?;
                if matches!(member, Cow::Owned(_)) {
                    let empty = serde_json::json!({});
                    if package.get("peerDependencies").unwrap_or(&empty) != &peers
                        || package.get("peerDependenciesMeta").unwrap_or(&empty) != &meta
                    {
                        return Err(missing(
                            &["packages", package_key],
                            "changed directory peers need a resolved snapshot",
                        ));
                    }
                }
                let effective_peers =
                    serde_json::json!({"peerDependencies": peers, "peerDependenciesMeta": meta});
                entry.insert(Project {
                    owner: id,
                    manifest: member,
                    declared,
                    effective_peers,
                    common: None,
                })
            }
        };
        let Project {
            owner: id,
            manifest,
            declared: after,
            effective_peers,
            common,
        } = project;
        let before = &package["specifiers"];
        let directory = Directory {
            document,
            manifest,
            id: path,
            effective_peers,
            root: lockfile_dir,
            pins_only: early,
        };
        let roles = graph::SelectedPeers {
            snapshot: original,
            bindings: selected(key),
        };
        let peer = |name: &str| directory.peer_replaces_child(roles, name);
        let mut body = Cow::Borrowed(original);
        for (group, name, _) in graph::dep_edges(original) {
            if !peer(name)
                && after[group].get(name).is_none()
                && (early
                    || before[group].get(name).is_some()
                    || graph::dependency(after, name).is_some())
            {
                graph::remove_from_section(body.to_mut(), group, name);
            }
        }
        for (group, name, request) in graph::dep_edges(after) {
            if peer(name) {
                continue;
            }
            let spec = request.as_str().expect("effective directory selector");
            let previous = graph::dependency(original, name);
            if previous.is_none()
                && group == "optionalDependencies"
                && !early
                && before[group].get(name) == Some(request)
            {
                continue;
            }
            let current = if matches!(manifest, Cow::Borrowed(_)) {
                &document["importers"][id.as_str()][group][name]
            } else {
                &Value::Null
            };
            let candidate = current["version"].as_str().filter(|_| {
                current["specifier"] == *request
                    || spec.starts_with("file:")
                    || spec.starts_with("link:")
            });
            if let Some((old, version)) = previous {
                // Early runners accepted both encodings for a workspace request.
                // A final project switching modes still supersedes the old edge.
                let switching = spec.starts_with("workspace:")
                    && candidate.is_some_and(|pin| {
                        pin.starts_with("link:") != version.starts_with("link:")
                    });
                if !switching
                    && directory.matches(
                        &workspace,
                        name,
                        spec,
                        version,
                        before[old][name].as_str(),
                    )?
                {
                    if old != group {
                        body.to_mut()[group][name] = version.into();
                    }
                    continue;
                }
            }
            if let Some(version) = candidate.map(|pin| snapshot_pin(id, pin))
                && directory.matches(&workspace, name, spec, &version, Some(spec))?
            {
                body.to_mut()[group][name] = version.into_owned().into();
            } else if previous.is_none() && group == "optionalDependencies" {
                continue;
            } else {
                return Err(missing(
                    &["snapshots", key, group, name],
                    "directory child needs a compatible pin from the final workspace",
                ));
            }
        }
        if early {
            // In 12.19 only an ordinary dependency shared by every variant
            // belongs on the package. A peer may have the very same version.
            let ordinary_pin = |group: &str, name: &str| {
                body[group][name]
                    .as_str()
                    .filter(|_| after[group].get(name).is_some() && !peer(name))
                    .map(pin::package_or_link)
            };
            if let Some(shared) = common {
                for group in graph::SNAPSHOT_GROUPS {
                    if let Some(names) = shared.get_mut(group).and_then(Value::as_object_mut) {
                        names.retain(|name, pin| ordinary_pin(group, name) == pin.as_str());
                    }
                }
                shared
                    .as_object_mut()
                    .unwrap()
                    .retain(|_, g| !g.as_object().unwrap().is_empty());
            } else {
                let mut shared = serde_json::json!({});
                for (group, name, _) in graph::dep_edges(&body) {
                    if let Some(pin) = ordinary_pin(group, name) {
                        shared[group][name] = pin.into();
                    }
                }
                *common = Some(shared);
            }
        }
        traversal.follow_snapshot(key, &body, false);
        if let Cow::Owned(updated) = body
            && updated != *original
        {
            changes.bodies.push((key.to_owned(), updated));
        }
    }
    for (
        key,
        Project {
            declared, common, ..
        },
    ) in inputs
    {
        let after = common.unwrap_or(declared);
        if document["packages"][key]["specifiers"] != after {
            changes.declarations.push((key.to_owned(), after));
        }
    }
    Ok(changes)
}
