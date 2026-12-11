//! Apply fixed local overrides before following a stale dependency into the registry.
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::{error::missing, graph, manifest, pin, schema, workspace_links::same_link_target},
    peer,
};
use std::{borrow::Cow, collections::BTreeSet};

pub(super) struct FixedLinks<'a> {
    names: BTreeSet<&'a str>,
    overrides: manifest::Overrides<'a>,
}

impl<'a> FixedLinks<'a> {
    pub(super) fn from_document(document: &'a Value, config: &'a WorkspaceConfig) -> Option<Self> {
        if config.resolution.has_pnpmfile() {
            return None;
        }
        let names: BTreeSet<_> = graph::section(document, "overrides")?
            .iter()
            .filter(|(_, value)| value.as_str().is_some_and(|v| v.starts_with("link:")))
            .map(|(selector, _)| manifest::override_selector(selector).1)
            .collect();
        (!names.is_empty()).then(|| Self {
            names,
            overrides: manifest::Overrides::new(document, config),
        })
    }

    pub(super) fn needs_repair(
        &self,
        scope: &graph::ScopedGraph<'_>,
    ) -> Result<bool, LockfileError> {
        for key in &scope.closure().snapshots {
            if !self.replacements(scope.document(), key)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn repair_snapshot(
        &self,
        doc: &mut Cow<'_, Value>,
        key: &str,
        changed: &mut Vec<ReplacedLink>,
    ) -> Result<(), LockfileError> {
        for (group, name, target) in self.replacements(doc, key)? {
            doc.to_mut()["snapshots"][key][group][&name] = Value::String(target);
            changed.push(ReplacedLink {
                parent: key.to_owned(),
                group,
                name,
            });
        }
        Ok(())
    }

    fn replacements(
        &self,
        doc: &Value,
        key: &str,
    ) -> Result<Vec<(&'static str, String, String)>, LockfileError> {
        let mut edits = Vec::new();
        let release = pin::package_key(key);
        let body = &doc["snapshots"][key];
        let Some((package, (parent, version))) = doc["packages"]
            .get(release)
            .and_then(|package| Some((package, pin::manifest_identity(release, package)?)))
        else {
            return Ok(edits);
        };
        for (group, name, reference) in graph::dep_edges(body) {
            if !self.names.contains(name.as_str())
                || package["peerDependencies"].get(name).is_some()
                || graph::transitive(body).any(|peer| peer == name)
            {
                continue;
            }
            let Some(target) = self.overrides.fixed_link_target(parent, version, name)? else {
                continue;
            };
            if reference
                .as_str()
                .is_some_and(|pin| !same_link_target(&target, pin))
            {
                edits.push((group, name.clone(), target.into_owned()));
            }
        }
        Ok(edits)
    }
}

pub(super) struct ReplacedLink {
    parent: String,
    group: &'static str,
    name: String,
}

impl ReplacedLink {
    // Check surviving siblings after their missing records have been restored.
    // A fixed path on its own cannot manufacture a new peer instance.
    pub(super) fn check_peer_bindings(&self, doc: &Value) -> Result<(), LockfileError> {
        let body = &doc["snapshots"][&self.parent];
        let target = body[self.group][&self.name]
            .as_str()
            .expect("replaced link");
        for (_, sibling, other) in
            graph::dep_edges(body).filter(|(_, sibling, _)| *sibling != &self.name)
        {
            let Some(locator) = other.as_str().and_then(pin::SnapshotLocator::from_raw) else {
                continue;
            };
            if sibling_binding_matches(doc, sibling, locator, &self.name, target) != Some(true) {
                return Err(missing(
                    &["snapshots", &self.parent, &self.name],
                    "fixed link requires a matching child peer binding",
                ));
            }
        }
        Ok(())
    }
}

fn sibling_binding_matches(
    doc: &Value,
    sibling: &str,
    locator: pin::SnapshotLocator<'_>,
    name: &str,
    target: &str,
) -> Option<bool> {
    let snapshots = graph::section(doc, "snapshots");
    let mut scratch = String::new();
    let (key, body) = schema::resolve_snapshot_record(sibling, locator, snapshots, &mut scratch)?;
    let package = |key: &str| doc["packages"].get(pin::package_key(key));
    let direct = |body: &Value| all_peer_pins(body, name, |pin| same_link_target(target, pin));
    let own = &package(key.as_str())?["peerDependencies"];
    if own.get(name).is_some() {
        return Some(direct(body));
    }
    if !graph::transitive(body).any(|peer| peer == name) {
        return Some(true);
    }

    let mut seen = BTreeSet::from([(key.into_str(), None)]);
    let mut pending = vec![(body, own, None)];
    let mut found = false;
    while let Some((body, own, inherited_alias)) = pending.pop() {
        // A package's ordinary provider supplies its descendants in a new scope.
        if graph::dependency(body, name).is_some() {
            continue;
        }
        // An ordinary npm alias can also supply the peer under its published name.
        // Its exact snapshot explains only consumers that actually bind that instance.
        let mut local_alias = None;
        for (_, alias, reference) in graph::dep_edges(body) {
            let raw = reference.as_str()?;
            if own.get(alias).is_some() || peer::canonical_binding(alias, raw).0 != name {
                continue;
            }
            if !schema::resolve_snapshot_record(
                alias,
                pin::SnapshotLocator::from_raw(raw)?,
                snapshots,
                &mut scratch,
            )
            .is_some_and(|(key, _)| key.as_str() == raw)
            {
                continue;
            }
            if local_alias.is_some_and(|other| other != raw) {
                return Some(false);
            }
            local_alias = Some(raw);
        }
        let scope = local_alias.or(inherited_alias);
        for (_, dependency, reference) in graph::dep_edges(body) {
            if own.get(dependency).is_some() {
                continue;
            }
            let Some(locator) = reference.as_str().and_then(pin::SnapshotLocator::from_raw) else {
                continue;
            };
            let (key, child) =
                schema::resolve_snapshot_record(dependency, locator, snapshots, &mut scratch)?;
            if !seen.insert((key.into_str(), scope)) {
                continue;
            }
            let peers = &package(key.as_str())?["peerDependencies"];
            if peers.get(name).is_some() {
                let matches = match scope {
                    None => direct(child),
                    Some(local) => all_peer_pins(child, name, |raw| {
                        pin::SnapshotLocator::from_raw(raw)
                            .and_then(|locator| {
                                schema::resolve_snapshot_record(
                                    name,
                                    locator,
                                    snapshots,
                                    &mut scratch,
                                )
                            })
                            .is_some_and(|(key, _)| key.as_str() == local)
                    }),
                };
                if !matches {
                    return Some(false);
                }
                found = true;
            } else if graph::transitive(child).any(|peer| peer == name) {
                pending.push((child, peers, scope));
            }
        }
    }
    Some(found)
}

fn all_peer_pins(body: &Value, name: &str, mut matches: impl FnMut(&str) -> bool) -> bool {
    let mut pins = graph::SNAPSHOT_GROUPS
        .iter()
        .filter_map(|&group| body[group].get(name))
        .peekable();
    pins.peek().is_some() && pins.all(|pin| pin.as_str().is_some_and(&mut matches))
}
