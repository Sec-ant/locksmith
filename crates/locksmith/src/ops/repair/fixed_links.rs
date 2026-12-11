//! Apply fixed local overrides before following a stale dependency into the registry.
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::{error::missing, graph, manifest, pin, schema, workspace_links::same_link_target},
    peer,
};
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashSet},
};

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

type VerifiedBindings<'a> = HashSet<(pin::SnapshotKey<&'a str>, &'a str, &'a str)>;

pub(super) struct ReplacedLink {
    parent: String,
    group: &'static str,
    name: String,
}

impl ReplacedLink {
    // Check surviving siblings after their missing records have been restored.
    // A fixed path on its own cannot manufacture a new peer instance.
    pub(super) fn check_peer_bindings<'a>(
        &'a self,
        doc: &'a Value,
        verified: &mut VerifiedBindings<'a>,
    ) -> Result<(), LockfileError> {
        let snapshots = graph::section(doc, "snapshots");
        let mut scratch = String::new();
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
            let matches =
                schema::resolve_snapshot_record(sibling, locator, snapshots, &mut scratch)
                    .is_some_and(|(key, record)| {
                        let verification = (key, self.name.as_str(), target);
                        if verified.contains(&verification) {
                            return true;
                        }
                        if sibling_binding_matches(doc, key, record, &self.name, target)
                            != Some(true)
                        {
                            return false;
                        }
                        verified.insert(verification);
                        true
                    });
            if !matches {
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
    key: pin::SnapshotKey<&str>,
    body: &Value,
    name: &str,
    target: &str,
) -> Option<bool> {
    let snapshots = graph::section(doc, "snapshots");
    let mut scratch = String::new();
    let package = |key: &str| doc["packages"].get(pin::package_key(key));
    let own = &package(key.as_str())?["peerDependencies"];
    if own.get(name).is_none() && !graph::transitive(body).any(|peer| peer == name) {
        return Some(true);
    }

    // Each path carries the ordinary alias visible there. Record the reverse
    // edges so an instance's identity can be checked against its own consumers.
    let root = (key.into_str(), None);
    let mut parents = BTreeMap::from([(root, Vec::new())]);
    let mut pending = vec![(root, body, own)];
    let mut required = BTreeSet::new();
    let mut direct = BTreeSet::new();
    let mut witnesses = Vec::new();
    while let Some((state, body, own)) = pending.pop() {
        let (_, inherited_alias) = state;
        if own.get(name).is_some() {
            if !all_peer_pins(body, name, |raw| match inherited_alias {
                None => same_link_target(target, raw),
                Some(local) => pin::SnapshotLocator::from_raw(raw)
                    .and_then(|locator| {
                        schema::resolve_snapshot_record(name, locator, snapshots, &mut scratch)
                    })
                    .is_some_and(|(key, _)| key.as_str() == local),
            }) {
                return Some(false);
            }
            direct.insert(state);
            witnesses.push((state, inherited_alias.unwrap_or(target)));
        } else if graph::dependency(body, name).is_some() {
            // A named ordinary dependency supplies the subtree in its own scope.
            continue;
        }
        required.insert(state);
        let mut local_alias = None;
        let mut tied = false;
        for (_, alias, reference) in graph::dep_edges(body) {
            let raw = reference.as_str()?;
            let (release, version) = peer::canonical_binding(alias, raw);
            if own.get(alias).is_some() || release != name {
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
            if let Some(other) = local_alias
                && other != raw
            {
                match peer::alias_version_order(version, peer::canonical_binding(name, other).1)? {
                    Ordering::Greater => tied = false,
                    Ordering::Less => continue,
                    Ordering::Equal => {
                        tied = true;
                        continue;
                    }
                }
            }
            local_alias = Some(raw);
        }
        // A release tie cannot establish which physical instance pnpm installed.
        if tied {
            return Some(false);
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
            let peers = &package(key.as_str())?["peerDependencies"];
            if peers.get(name).is_none() && !graph::transitive(child).any(|peer| peer == name) {
                continue;
            }
            let child_state = (key.into_str(), scope);
            parents
                .entry(child_state)
                .or_insert_with(|| {
                    pending.push((child_state, child, peers));
                    Vec::new()
                })
                .push(state);
        }
    }

    let mut merger = None;
    let mut seen = BTreeSet::new();
    let mut proven = BTreeSet::new();
    while let Some((state, binding)) = witnesses.pop() {
        if !seen.insert((state, binding)) {
            continue;
        }
        if instance_admits_binding(doc, &mut merger, state.0, name, binding) {
            proven.insert(state);
            // A declared peer attests its own edge, independently of its children.
            witnesses.extend(
                parents[&state]
                    .iter()
                    .filter(|p| !direct.contains(p))
                    .map(|&p| (p, binding)),
            );
        }
    }
    Some(proven.contains(&root) && proven == required)
}

fn instance_admits_binding<'a>(
    doc: &'a Value,
    merger: &mut Option<peer::Merger<'a>>,
    key: &str,
    name: &str,
    binding: &str,
) -> bool {
    if let Some(tokens) = peer::explicit_bindings(key) {
        if let Some(token) = tokens.get(name) {
            return peer::token_matches(name, binding, name, token);
        }
        if tokens.keys().all(|token| *token == "patch_hash") {
            return true;
        }
    }
    // A bounded digest or a different named peer needs the snapshot's full
    // binding context before we can decide whether it makes a claim here.
    let merger = merger.get_or_insert_with(|| peer::Merger::new([Some(doc), None, None]));
    let offered = BTreeMap::from([(name.to_owned(), binding.to_owned())]);
    merger
        .binding_context(0, key, &offered)
        .is_some_and(|peers| {
            peers.get(name).is_none_or(|raw| {
                let (recorded_name, recorded) = peer::canonical_binding(name, raw);
                let (expected_name, expected) = peer::canonical_binding(name, binding);
                recorded_name == expected_name && same_link_target(recorded, expected)
            })
        })
}

fn all_peer_pins(body: &Value, name: &str, mut matches: impl FnMut(&str) -> bool) -> bool {
    let mut pins = graph::SNAPSHOT_GROUPS
        .iter()
        .filter_map(|&group| body[group].get(name))
        .peekable();
    pins.peek().is_some() && pins.all(|pin| pin.as_str().is_some_and(&mut matches))
}
