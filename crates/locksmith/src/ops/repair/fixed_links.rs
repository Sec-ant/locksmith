//! Apply fixed local overrides before following a stale dependency into the registry.
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::{
        catalog, config, error::missing, graph, manifest, patch, pin, schema,
        workspace_links::same_link_target,
    },
    peer, resolve,
};
use std::{
    borrow::Cow,
    cell::OnceCell,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

pub(super) struct FixedLinks<'a> {
    names: BTreeSet<&'a str>,
    overrides: manifest::Overrides<'a>,
    alias_by_real_name: Option<bool>,
    original: &'a Value,
    extensions: Option<&'a Value>,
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
            alias_by_real_name: config.runner_semantics().peer_alias_by_real_name(),
            original: document,
            extensions: config.resolution.package_extensions.as_ref(),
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
            doc.to_mut()["snapshots"][key][group][&name] = Value::String(target.clone());
            changed.push(ReplacedLink {
                parent: key.to_owned(),
                group,
                name,
                target,
            });
        }
        Ok(())
    }

    pub(super) fn check_final_links(
        &self,
        scope: &graph::ScopedGraph<'_>,
        changed: &[ReplacedLink],
        roots: &BTreeSet<String>,
    ) -> Result<(), LockfileError> {
        let doc = scope.document();
        let evidence = OnceCell::new();
        let admits_alias = |alias: &str| {
            if self.alias_by_real_name == Some(true) {
                return Some(true);
            }
            let (names, possible, all_projects) = evidence
                .get_or_init(|| {
                    // Older pnpm filters ordinary aliases by the peer names of resolved
                    // packages. This includes names present only in peer metadata.
                    let rules = self
                        .extensions
                        .and_then(Value::as_object)
                        .map(resolve::extensions::rules_by_package)
                        .unwrap_or_default();
                    let mut names = HashSet::new();
                    let mut possible = HashSet::new();
                    for key in &scope.closure().packages {
                        let package = &doc["packages"][key];
                        if !rules.is_empty()
                            && let Some((name, version)) = pin::manifest_identity(key, package)
                            && let Some(rules) = rules.get(name)
                        {
                            let fields = config::extension_fields(rules, name, version)?;
                            possible.extend(fields[2].keys().chain(fields[3].keys()).copied());
                        }
                        for field in ["peerDependencies", "peerDependenciesMeta"] {
                            if let Some(fields) = graph::section(package, field) {
                                names.extend(fields.keys().map(String::as_str));
                            }
                        }
                    }
                    let all_projects = self.original["importers"]
                        .as_object()
                        .is_some_and(|map| map.keys().all(|id| roots.contains(id)));
                    Some((names, possible, all_projects))
                })
                .as_ref()?;
            if names.contains(alias) {
                Some(true)
            } else {
                // A missing claim may still come from an unchecked project or
                // from a matching extension without an independently recorded peer.
                (self.alias_by_real_name == Some(false)
                    && *all_projects
                    && !possible.contains(alias))
                .then_some(false)
            }
        };
        let mut verified = HashSet::new();
        for link in changed {
            if scope.closure().snapshots.contains(&link.parent) && link.is_selected(doc) {
                link.check_peer_bindings(doc, &mut verified, &admits_alias)?;
            }
        }
        Ok(())
    }

    pub(super) fn restore_retired_links(
        &self,
        doc: &mut Value,
        reachable: &BTreeSet<String>,
        changed: &[ReplacedLink],
    ) {
        let snapshots = graph::section(self.original, "snapshots");
        let mut scratch = String::new();
        let mut peer_evidence = None;
        let mut checked_tarballs = HashMap::new();
        for link in changed {
            if reachable.contains(&link.parent) || !link.is_selected(doc) {
                continue;
            }
            let original = &self.original["snapshots"][&link.parent][link.group][&link.name];
            let Some(raw) = original.as_str() else {
                continue;
            };
            if let Some(locator) = pin::SnapshotLocator::from_raw(raw)
                && !schema::resolve_snapshot_record(&link.name, locator, snapshots, &mut scratch)
                    .is_some_and(|(key, _)| {
                        let key = key.into_str();
                        let Some(package) = self.original["packages"].get(pin::package_key(key))
                        else {
                            return false;
                        };
                        // pnpm removes even literal trailing groups from the release key.
                        // The recorded download distinguishes URLs sharing that key.
                        pin::package_parts(key).is_none_or(|(name, reference)| {
                            if reference.starts_with("file:") {
                                return catalog::file_artifact_matches(
                                    self.original,
                                    &link.name,
                                    pin::package_key(reference),
                                    raw,
                                );
                            }
                            !catalog::is_tarball_url(reference)
                                || *checked_tarballs.entry(key).or_insert_with(|| {
                                    recorded_tarball(
                                        self.original,
                                        package,
                                        key,
                                        name,
                                        reference,
                                        &mut peer_evidence,
                                    )
                                    .is_some()
                                })
                        })
                    })
            {
                continue;
            }
            doc["snapshots"][&link.parent][link.group][&link.name] = original.clone();
        }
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

fn recorded_tarball<'a>(
    original: &'a Value,
    package: &Value,
    key: &str,
    name: &str,
    reference: &str,
    peer_evidence: &mut Option<peer::Merger<'a>>,
) -> Option<()> {
    let url = package["resolution"]["tarball"].as_str()?;
    let artifact = catalog::tarball_snapshot_key(name, url, reference)?;
    // An exact URL may end with a literal group. Only the part beyond the
    // recorded download can claim a patch or peer context.
    let suffix = key.strip_prefix(&artifact)?;
    let peers = if let Some(hash) = patch::checked_hash_in_suffix(suffix).ok()? {
        if patch::desired_hash(key, original, [original; 4]).ok()? != Some(hash) {
            return None;
        }
        &suffix["(patch_hash=)".len() + hash.len()..]
    } else {
        suffix
    };
    (peers.is_empty()
        || peer_evidence
            .get_or_insert_with(|| peer::Merger::new([Some(original), None, None]))
            .witnesses_recorded_peer_suffix(0, key, peers))
    .then_some(())
}

type VerifiedBindings<'a> = HashSet<(pin::SnapshotKey<&'a str>, &'a str, &'a str)>;

pub(super) struct ReplacedLink {
    parent: String,
    group: &'static str,
    name: String,
    target: String,
}

impl ReplacedLink {
    fn is_selected(&self, doc: &Value) -> bool {
        doc["snapshots"][&self.parent][self.group][&self.name].as_str() == Some(&self.target)
    }

    // Check only siblings of a fixed link still selected by the final graph.
    // A fixed path on its own cannot manufacture a new peer instance.
    fn check_peer_bindings<'a>(
        &'a self,
        doc: &'a Value,
        verified: &mut VerifiedBindings<'a>,
        admits_alias: &impl Fn(&str) -> Option<bool>,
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
                        if sibling_binding_matches(
                            doc,
                            key,
                            record,
                            &self.name,
                            target,
                            admits_alias,
                        ) != Some(true)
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
    admits_alias: &impl Fn(&str) -> Option<bool>,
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
        let child_scope = OnceCell::new();
        let select_child_scope = |scratch: &mut String| {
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
                    scratch,
                )
                .is_some_and(|(key, _)| key.as_str() == raw)
                {
                    continue;
                }
                if !admits_alias(alias)? {
                    continue;
                }
                if let Some(other) = local_alias
                    && other != raw
                {
                    match peer::alias_version_order(
                        version,
                        peer::canonical_binding(name, other).1,
                    )? {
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
            // A tie cannot establish the physical provider for a consuming child.
            (!tied).then_some(local_alias.or(inherited_alias))
        };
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
            let scope = (*child_scope.get_or_init(|| select_child_scope(&mut scratch)))?;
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

    // Direct consumers attest their own binding. Only a non-direct instance
    // that encodes peers can distinguish labels propagating to its parents.
    let labels_matter = required.iter().any(|state| {
        !direct.contains(state)
            && peer::explicit_bindings(state.0)
                .as_ref()
                .is_none_or(|tokens| !has_no_binding_claim(tokens, name))
    });
    let mut merger = None;
    let mut proven = BTreeSet::new();
    let mut by_binding = BTreeMap::new();
    for (state, binding) in witnesses {
        if !instance_admits_binding(doc, &mut merger, state.0, name, binding) {
            return Some(false);
        }
        proven.insert(state);
        by_binding
            .entry(labels_matter.then_some(binding))
            .or_insert_with(Vec::new)
            .extend(
                parents[&state]
                    .iter()
                    .filter(|p| !direct.contains(p))
                    .copied(),
            );
    }

    // Each label has an independent reverse walk. Retain their union while
    // releasing the visited states before the next distinct label.
    let mut seen = BTreeSet::new();
    for (binding, mut pending) in by_binding {
        seen.clear();
        while let Some(state) = pending.pop() {
            if !seen.insert(state)
                || binding.is_some_and(|raw| {
                    !instance_admits_binding(doc, &mut merger, state.0, name, raw)
                })
            {
                continue;
            }
            proven.insert(state);
            pending.extend(
                parents[&state]
                    .iter()
                    .filter(|p| !direct.contains(p))
                    .copied(),
            );
        }
        if proven.len() == required.len() {
            break;
        }
    }
    Some(proven.contains(&root) && proven == required)
}

fn has_no_binding_claim(tokens: &BTreeMap<&str, &str>, name: &str) -> bool {
    !tokens.contains_key(name) && tokens.keys().all(|token| *token == "patch_hash")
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
        if has_no_binding_claim(&tokens, name) {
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
