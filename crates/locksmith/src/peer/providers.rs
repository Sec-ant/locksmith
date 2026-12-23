//! Build provider scopes and interpret aliased dependency references.
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use crate::{Value, model::graph, model::pin, model::schema};

use super::identity::root_provider;

pub(crate) fn importer_providers(
    importers: &Value,
    id: &str,
    inherit_root: bool,
) -> BTreeMap<String, String> {
    importer_providers_from(|path| importers.get(path), id, inherit_root)
}

pub(crate) fn importer_providers_from<'a>(
    get: impl FnMut(&str) -> Option<&'a Value>,
    id: &str,
    inherit_root: bool,
) -> BTreeMap<String, String> {
    importer_providers_filtered(get, id, inherit_root, |_, _| true)
}

pub(crate) fn importer_scope(
    importers: &Value,
    id: &str,
    inherit: bool,
) -> BTreeMap<String, String> {
    let scope = importer_providers(importers, id, inherit);
    match canonical_providers(&scope) {
        Cow::Borrowed(_) => scope,
        Cow::Owned(canonical) => canonical,
    }
}

#[derive(PartialEq)]
pub(crate) enum BindingName {
    Exact,
    Alias,
}

/// Look up a snapshot's direct provider, including an npm alias or the
/// package itself. An ordinary child cannot supply evidence for its own move.
pub(crate) fn snapshot_binding(
    doc: &Value,
    key: &str,
    name: &str,
    exclude: Option<(&str, &str)>,
) -> Option<(String, BindingName)> {
    sibling_binding(doc["snapshots"].get(key)?, name, exclude).or_else(|| {
        pin::package_parts(pin::package_key(key))
            .is_some_and(|(n, _)| n == name)
            .then(|| (pin::reference(name, key), BindingName::Exact))
    })
}

pub(super) fn sibling_binding(
    record: &Value,
    name: &str,
    exclude: Option<(&str, &str)>,
) -> Option<(String, BindingName)> {
    if let Some((group, raw)) = graph::dependency(record, name)
        && exclude != Some((group, name))
    {
        return Some((raw.to_owned(), BindingName::Exact));
    }
    let aliases = graph::dep_edges(record)
        .filter(|(group, alias, _)| exclude != Some((*group, alias.as_str())))
        .filter_map(|(_, alias, value)| {
            let raw = value.as_str()?;
            (canonical_binding(alias, raw).0 == name).then(|| (alias.clone(), raw.to_owned()))
        })
        .collect();
    canonical_providers(&aliases)
        .get(name)
        .map(|raw| (raw.clone(), BindingName::Alias))
}

// Select only names that participate in a peer constraint, preserving the
// precedence of direct declarations and aliases, including local shadowing.
pub(crate) fn peer_provider_subset(
    importers: &Value,
    id: &str,
    inherit_root: bool,
    names: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let scope = importer_providers_filtered(
        |path| importers.get(path),
        id,
        inherit_root,
        |name, reference| {
            names.contains(name)
                || alias_binding(reference).is_some_and(|(target, _)| names.contains(target))
        },
    );
    let mut canonical = match canonical_providers(&scope) {
        Cow::Borrowed(_) => scope,
        Cow::Owned(canonical) => canonical,
    };
    canonical.retain(|name, _| names.contains(name));
    canonical
}

fn importer_providers_filtered<'a>(
    mut get: impl FnMut(&str) -> Option<&'a Value>,
    id: &str,
    inherit_root: bool,
    keep: impl Fn(&str, &str) -> bool,
) -> BTreeMap<String, String> {
    let mut scope = BTreeMap::new();
    for path in [(inherit_root && id != ".").then_some("."), Some(id)]
        .into_iter()
        .flatten()
    {
        let Some(record) = get(path) else { continue };
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(record, group).into_iter().flatten() {
                if let Some(pin) = dep["version"].as_str() {
                    if keep(name, pin) {
                        scope.insert(name.clone(), root_provider(path, pin));
                    } else {
                        // A later local declaration may hide a root alias
                        // that was relevant even though this binding is not.
                        scope.remove(name);
                    }
                }
            }
        }
    }
    scope
}

pub(crate) fn canonical_providers(
    providers: &BTreeMap<String, String>,
) -> Cow<'_, BTreeMap<String, String>> {
    let mut result = Cow::Borrowed(providers);
    for value in providers.values() {
        let Some((name, version)) = alias_binding(value) else {
            continue;
        };
        if providers.contains_key(name) {
            continue;
        }
        let replace = result
            .get(name)
            .is_none_or(|old| alias_version_order(version, old) == Some(Ordering::Greater));
        if replace {
            result.to_mut().insert(name.into(), version.into());
        }
    }
    result
}

pub(crate) fn alias_version_order(left: &str, right: &str) -> Option<Ordering> {
    let release = |pin: &str| pin::package_key(pin).parse::<node_semver::Version>().ok();
    Some(release(left)?.cmp(&release(right)?))
}

/// A file alias can coexist with a registry peer under its real name. Switching
/// that peer to the directory requires evidence from the locked consumer.
pub(crate) fn file_alias_needs_witness(
    declared: &BTreeMap<String, String>,
    name: &str,
    provider: &str,
    binding: &str,
) -> bool {
    provider.starts_with("file:") && !declared.contains_key(name) && !binding.starts_with("file:")
}

pub(crate) fn bound_reference<'a>(
    name: &str,
    actual: &str,
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Option<String> {
    if let Some(value) = lookup(name) {
        return Some(value.into());
    }
    let (target, _) = canonical_binding(name, actual);
    let value = lookup(target)?;
    let (_, version) = canonical_binding(target, value);
    Some(if value.starts_with("link:") || version != value {
        value.into()
    } else {
        format!("{target}@{value}")
    })
}

pub(crate) fn canonical_binding<'a>(name: &'a str, reference: &'a str) -> (&'a str, &'a str) {
    alias_binding(reference).unwrap_or((name, reference))
}

fn alias_binding(reference: &str) -> Option<(&str, &str)> {
    if reference.starts_with("link:") || reference.starts_with("file:") {
        return None;
    }
    let key = pin::package_key(reference);
    let (name, _) = key.split_once("@file:").or_else(|| key.rsplit_once('@'))?;
    Some((name, &reference[name.len() + 1..]))
}

#[cfg(test)]
mod tests {
    use super::{bound_reference, canonical_providers};
    use std::collections::BTreeMap;

    #[test]
    fn projected_scope_is_exactly_the_full_canonical_scope_filtered() {
        use super::{importer_providers, peer_provider_subset};
        use serde_json::json;
        use std::collections::BTreeSet;
        let importers = json!({
            ".":{"dependencies":{
                "alias":{"version":"target@1.0.0"},
                "alt":{"version":"target@2.0.0"},
                "existing":{"version":"target@3.0.0"},
                "explicit":{"version":"1.0.0"},
                "alias-explicit":{"version":"explicit@2.0.0"},
                "link":{"version":"link:packages/shared"},
                "ignore":{"version":"1.0.0"}
            }},
            "app":{"dependencies":{
                "alias":{"version":"different@3.0.0"},
                "alt":{"version":"4.0.0"},
                "link":{"version":"link:../other"}
            },"devDependencies":{"existing":{"version":"target@4.0.0"}}}
        });
        for id in [".", "app", "missing"] {
            for inherit in [false, true] {
                let full = importer_providers(&importers, id, inherit);
                let canonical = canonical_providers(&full);
                for names in [
                    BTreeSet::new(),
                    ["target"].into_iter().map(str::to_owned).collect(),
                    ["target", "alias", "explicit", "link", "different"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ] {
                    let expected: BTreeMap<_, _> = canonical
                        .iter()
                        .filter(|(name, _)| names.contains(*name))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    assert_eq!(
                        peer_provider_subset(&importers, id, inherit, &names),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn file_package_alias_supplies_the_named_peer_even_with_an_at_sign_in_the_path() {
        let providers = BTreeMap::from([
            ("compat".into(), "@org/real@file:vendor/pkg@1.0.0".into()),
            ("local".into(), "file:vendor/local@2.0.0".into()),
        ]);
        let mut expected = providers.clone();
        expected.insert("@org/real".into(), "file:vendor/pkg@1.0.0".into());
        assert_eq!(canonical_providers(&providers).as_ref(), &expected);
    }

    #[test]
    fn aliased_peer_fallback_preserves_the_selected_package_reference() {
        for (binding, expected) in [
            ("2.0.0", "@org/real@2.0.0"),
            ("replacement@2.0.0", "replacement@2.0.0"),
            ("link:packages/real", "link:packages/real"),
            ("file:vendor/new@2.0.0", "@org/real@file:vendor/new@2.0.0"),
        ] {
            let reference = bound_reference("compat", "@org/real@file:vendor/old@1.0.0", |name| {
                (name == "@org/real").then_some(binding)
            });
            assert_eq!(reference.as_deref(), Some(expected));
        }
    }
}
