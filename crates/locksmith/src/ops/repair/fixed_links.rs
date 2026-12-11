//! Apply fixed local overrides before following a stale dependency into the registry.
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::{error::missing, graph, manifest, pin, workspace_links::same_link_target},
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
    ) -> Result<(), LockfileError> {
        let edits = self.replacements(doc, key)?;
        for (group, name, target) in edits {
            let body = &doc["snapshots"][key];
            // A child that consumes this provider must already bind the fixed path.
            // A patch to this edge alone cannot manufacture a new peer instance.
            for (_, sibling, other) in
                graph::dep_edges(body).filter(|(_, sibling, _)| sibling.as_str() != name)
            {
                let Some(locator) = other.as_str().and_then(pin::SnapshotLocator::from_raw) else {
                    continue;
                };
                let child = graph::snapshot_key(
                    sibling,
                    locator.as_str(),
                    graph::section(doc, "snapshots"),
                );
                let binding_matches = doc["packages"]
                    .get(pin::package_key(&child))
                    .zip(doc["snapshots"].get(&child))
                    .is_some_and(|(package, body)| {
                        !peer::peer_names(package, body).contains(name.as_str())
                            || graph::dependency(body, &name)
                                .is_some_and(|(_, pin)| same_link_target(&target, pin))
                    });
                if !binding_matches {
                    return Err(missing(
                        &["snapshots", key, &name],
                        "fixed link requires a matching child peer binding",
                    ));
                }
            }
            doc.to_mut()["snapshots"][key][group][name] = Value::String(target);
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
