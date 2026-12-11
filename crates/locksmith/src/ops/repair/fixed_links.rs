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
            let child =
                graph::snapshot_key(sibling, locator.as_str(), graph::section(doc, "snapshots"));
            let binding_matches = doc["packages"]
                .get(pin::package_key(&child))
                .zip(doc["snapshots"].get(&child))
                .is_some_and(|(package, body)| {
                    !peer::peer_names(package, body).contains(self.name.as_str())
                        || graph::dependency(body, &self.name)
                            .is_some_and(|(_, pin)| same_link_target(target, pin))
                });
            if !binding_matches {
                return Err(missing(
                    &["snapshots", &self.parent, &self.name],
                    "fixed link requires a matching child peer binding",
                ));
            }
        }
        Ok(())
    }
}
