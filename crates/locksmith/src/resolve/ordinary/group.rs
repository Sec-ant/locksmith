use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
};

use super::{Value, graph, instance, pin};
use crate::{model::schema, peer};

pub(super) fn provides(alias: &str, reference: &Value, name: &str) -> bool {
    alias == name
        || reference
            .as_str()
            .is_some_and(|r| peer::canonical_binding(alias, r).0 == name)
}

pub(super) fn importer_provides(body: &Value, name: &str) -> bool {
    schema::DEPENDENCY_GROUPS.iter().any(|group| {
        graph::section(body, group)
            .into_iter()
            .flatten()
            .any(|(alias, dep)| {
                provides(alias, &dep["version"], name)
                    || dep["version"]
                        .as_str()
                        .is_some_and(|r| r.starts_with("link:"))
                        && dep["specifier"].as_str().is_some_and(|spec| {
                            pin::alias(spec).is_some_and(|(actual, _)| actual == name)
                                || spec.strip_prefix("workspace:").is_some_and(|request| {
                                    pin::workspace_request(alias, request).0 == name
                                })
                        })
            })
    })
}

/// An unbound peer cannot acquire a binding when neither graph offers a
/// provider under its declared name or the real name of an installed alias.
pub(super) fn no_provider(doc: &Value, name: &str) -> bool {
    !graph::section(doc, "packages")
        .into_iter()
        .flatten()
        .any(|(key, package)| {
            pin::package_parts(key).is_some_and(|(actual, _)| actual == name)
                || package["name"].as_str() == Some(name)
        })
        && !graph::section(doc, "snapshots")
            .into_iter()
            .flatten()
            .any(|(_, body)| {
                graph::dep_edges(body).any(|(_, alias, reference)| provides(alias, reference, name))
            })
        && !graph::section(doc, "importers")
            .into_iter()
            .flatten()
            .any(|(_, body)| importer_provides(body, name))
}

/// A new unbound peer can be reported by an unchanged ordinary sibling
/// independently of the group being restored. Keep that sibling's interface
/// while comparing the parent's ordinary edges.
pub(super) fn comparable_members<'a>(
    docs: [&'a Value; 2],
    old: &'a Value,
    new: &'a Value,
    unavailable: &mut HashMap<&'a str, bool>,
    ordinary: impl Fn(&str) -> bool,
) -> Option<Cow<'a, Value>> {
    let field = "transitivePeerDependencies";
    if old.get(field) == new.get(field) {
        return Some(Cow::Borrowed(old));
    }
    let original: BTreeSet<_> = graph::transitive(old).collect();
    let installed: BTreeSet<_> = graph::transitive(new).collect();
    if !original.is_subset(&installed) || original == installed {
        return None;
    }
    for name in installed.difference(&original).copied() {
        if !*unavailable
            .entry(name)
            .or_insert_with(|| docs.iter().all(|doc| no_provider(doc, name)))
        {
            return None;
        }
        let mut propagated = false;
        for (group, alias, reference) in graph::dep_edges(new) {
            let installed_child = instance(docs[1], alias, reference.as_str()?)?;
            if !graph::transitive(&docs[1]["snapshots"][installed_child]).any(|peer| peer == name) {
                continue;
            }
            let prior = old[group].get(alias)?.as_str()?;
            let release = pin::package_key(installed_child);
            if prior != reference.as_str()?
                || instance(docs[0], alias, prior)? != installed_child
                || !ordinary(alias)
                || !docs[0]["packages"][release]["resolution"]["integrity"].is_string()
                || !graph::same_package(
                    &docs[0]["packages"][release],
                    &docs[1]["packages"][release],
                )
            {
                return None;
            }
            propagated |=
                !graph::transitive(&docs[0]["snapshots"][installed_child]).any(|peer| peer == name);
        }
        if !propagated {
            return None;
        }
    }
    let mut comparable = old.clone();
    comparable[field] = new[field].clone();
    Some(Cow::Owned(comparable))
}
