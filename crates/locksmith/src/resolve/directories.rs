//! Reconcile a local package with the same effective manifest as its importer.
//! A directory can have several snapshots. Keep each compatible child in its
//! original peer scope, consulting the importer only for a new selection.
use crate::{
    LockfileError, Value,
    model::{catalog, error::missing, graph, manifest, pin, schema},
};
use std::{collections::BTreeMap, path::Path};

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

pub(crate) fn reconcile(
    document: &Value,
    manifests: &BTreeMap<String, Value>,
    rules: &manifest::Overrides<'_>,
    lockfile_dir: Option<&Path>,
    scope: Option<&graph::DependencyClosure>,
) -> Result<Changes, LockfileError> {
    let mut changes = Changes::default();
    if !schema::is_v13(document) {
        return Ok(changes);
    }
    let config = rules.configuration();
    let early = config.runner_semantics().v13_directory_pins_only();
    let mut inputs = BTreeMap::new();
    for (key, package) in graph::section(document, "packages").into_iter().flatten() {
        if scope.is_some_and(|live| !live.packages.contains(key)) {
            continue;
        }
        let Some(path) = package["resolution"]["directory"].as_str() else {
            continue;
        };
        let Some(before) = package.get("specifiers") else {
            continue;
        };
        let id = graph::linked_importer(".", path);
        let Some(member) = manifests.get(&id) else {
            continue;
        };
        let after =
            manifest::directory_specifiers(&id, member, package, rules, lockfile_dir, early)?;
        if early || &after != before {
            inputs.insert(key.as_str(), (id, after, None::<Value>));
        }
    }
    if inputs.is_empty() {
        return Ok(changes);
    }
    for (key, original) in graph::section(document, "snapshots").into_iter().flatten() {
        let package_key = pin::package_key(key);
        let Some((id, after, common)) = inputs.get_mut(package_key) else {
            continue;
        };
        if scope.is_some_and(|live| !live.snapshots.contains(key)) {
            continue;
        }
        let package = &document["packages"][package_key];
        let before = &package["specifiers"];
        let peer = |name: &str| {
            package["peerDependencies"].get(name).is_some()
                || package["peerDependenciesMeta"].get(name).is_some()
        };
        let mut body = std::borrow::Cow::Borrowed(original);
        for (group, name, _) in graph::dep_edges(original) {
            if !peer(name)
                && (early || before[group].get(name).is_some())
                && after[group].get(name).is_none()
            {
                graph::remove_from_section(body.to_mut(), group, name);
            }
        }
        for (group, name, request) in graph::dep_edges(after) {
            if peer(name)
                || (early && original[group].get(name).is_some())
                || (!early && before[group].get(name) == Some(request))
            {
                continue;
            }
            let spec = request.as_str().expect("effective directory selector");
            let previous = graph::dependency(original, name);
            let current = &document["importers"][id.as_str()][group][name];
            let retained = previous.filter(|(old, version)| {
                before[*old].get(name) == Some(request)
                    || catalog::accepts_pin(name, spec, version, document, config)
            });
            let selected = retained.map(|(_, version)| version).or_else(|| {
                current["version"]
                    .as_str()
                    .filter(|_| current["specifier"] == *request)
            });
            if let Some(version) = selected {
                if original[group][name] != version {
                    body.to_mut()[group][name] = version.into();
                }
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
            if let Some(shared) = common {
                for group in graph::SNAPSHOT_GROUPS {
                    if let Some(names) = shared.get_mut(group).and_then(Value::as_object_mut) {
                        names.retain(|name, p| {
                            body[group][name].as_str().map(pin::package_or_link) == p.as_str()
                        });
                    }
                }
                shared
                    .as_object_mut()
                    .unwrap()
                    .retain(|_, g| !g.as_object().unwrap().is_empty());
            } else {
                let mut shared = serde_json::json!({});
                for (group, name, value) in graph::dep_edges(&body) {
                    if after[group].get(name).is_some() && !peer(name) {
                        shared[group][name] =
                            pin::package_or_link(value.as_str().expect("selected pin")).into();
                    }
                }
                *common = Some(shared);
            }
        }
        if let std::borrow::Cow::Owned(updated) = body {
            changes.bodies.push((key.clone(), updated));
        }
    }
    for (key, (_, declared, common)) in inputs {
        let after = common.unwrap_or(declared);
        if document["packages"][key]["specifiers"] != after {
            changes.declarations.push((key.to_owned(), after));
        }
    }
    Ok(changes)
}
