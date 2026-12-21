//! Rebind locked snapshots and track generated records across provisional passes.
mod siblings;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use crate::{
    LinkedPeerEncoding, Value, model::graph, model::patch::hash_in_key, model::pin,
    model::pin::reference,
};

use super::{
    Merger, Origin, SavedRecord, bindings::Bindings, bound_reference, canonical_binding,
    canonical_providers, file_alias_needs_witness, identity::context,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RebindStage {
    Identity,
    Record,
}

impl<'a> Merger<'a> {
    pub(crate) fn configure_context(
        &mut self,
        order: [usize; 4],
        dedupe_peers: bool,
        linked_peer_encoding: impl Into<Option<LinkedPeerEncoding>>,
    ) {
        self.preferred_sources = Some(order);
        self.dedupe_peers = dedupe_peers;
        self.linked_peer_encoding = linked_peer_encoding.into();
    }
    pub(crate) fn recontextualize(
        &mut self,
        side: usize,
        key: &str,
        providers: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
    ) -> Option<String> {
        let source = self.resolution_bindings(side, key, previous_providers)?;
        let patch = hash_in_key(key);
        let origin = self
            .origins
            .get(key)
            .map(|origin| (origin.side, origin.original.clone()));
        let (side, key) = origin
            .as_ref()
            .map_or((side, key), |(side, key)| (*side, key.as_str()));
        self.recontextualize_bindings(
            (side, key),
            source,
            patch,
            &canonical_providers(providers),
            previous_providers,
            RebindStage::Record,
        )
    }

    pub(crate) fn recontextualize_source(
        &mut self,
        side: usize,
        key: &str,
        providers: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
    ) -> Option<String> {
        let source = self.original_bindings(side, key, previous_providers)?;
        self.recontextualize_bindings(
            (side, key),
            source,
            hash_in_key(key),
            &canonical_providers(providers),
            previous_providers,
            RebindStage::Record,
        )
    }

    /// Apply the changed names from the complete importer scope. Expanding aliases
    /// again on that subset could shadow an unchanged, explicitly named provider.
    pub(crate) fn rebind_importer_changes(
        &mut self,
        side: usize,
        key: &str,
        changes: &BTreeMap<String, String>,
        declared: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
    ) -> Option<String> {
        let source = self.original_bindings(side, key, previous_providers)?;
        let mut changes = Cow::Borrowed(changes);
        for (name, binding) in source.peers.iter() {
            if let Some(provider) = changes.get(name)
                && file_alias_needs_witness(declared, name, provider, binding)
            {
                if previous_providers.get(name) != Some(provider) {
                    return None;
                }
                changes.to_mut().remove(name);
            }
        }
        if !changes.is_empty() {
            let checkpoint = self
                .provisional
                .as_ref()
                .expect("active importer pass")
                .len();
            let implicit = self.implicit_peer_changes(
                side,
                key,
                &source,
                &changes,
                declared,
                previous_providers,
            );
            if !implicit.is_empty() {
                let mut selected = changes.as_ref().clone();
                selected.extend(implicit);
                if let Some(rebound) = self.recontextualize_bindings(
                    (side, key),
                    source.clone(),
                    hash_in_key(key),
                    &selected,
                    previous_providers,
                    RebindStage::Record,
                ) {
                    return Some(rebound);
                }
                self.rollback_to(checkpoint);
            }
        }
        self.recontextualize_bindings(
            (side, key),
            source,
            hash_in_key(key),
            &changes,
            previous_providers,
            RebindStage::Record,
        )
    }

    fn recontextualize_bindings(
        &mut self,
        (side, key): (usize, &str),
        source: Bindings,
        patch: Option<&str>,
        providers: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
        stage: RebindStage,
    ) -> Option<String> {
        let mut target = std::rc::Rc::unwrap_or_clone(source.peers);
        for (name, binding) in &mut target {
            if let Some(provider) = providers.get(name)
                && !(source.versions_only.contains(name) && pin::package_key(provider) == binding)
            {
                *binding = provider.clone();
            }
        }
        self.rebind_to_patch(side, key, &target, previous_providers, patch, stage)
    }

    // Only the settled importer pass owns generated records. Intermediate
    // provider assignments may temporarily give the same identity another body.
    pub(crate) fn begin_pass(&mut self) {
        self.provisional = Some(Vec::new());
    }

    pub(crate) fn finish_pass(&mut self, settled: bool) {
        self.previous_bindings.clear();
        if !settled {
            // The next pass sees the proposed keys, including opaque hashes.
            // Keep their peer choices long enough to recognize a cycle between
            // independently upgraded releases, without committing the records.
            for record in self.provisional.as_ref().expect("active importer pass") {
                let origin = &self.origins[&record.key];
                if self.documents[origin.side].is_some_and(crate::model::schema::is_v13) {
                    self.previous_bindings
                        .insert(record.key.clone(), origin.bindings.clone());
                }
            }
            self.rollback_to(0);
        }
        self.provisional.take().expect("active importer pass");
    }

    fn rollback_to(&mut self, checkpoint: usize) {
        let records = self.provisional.as_mut().expect("active rebound journal");
        for SavedRecord { key, body, origin } in records.drain(checkpoint..).rev() {
            if let Some(body) = body {
                self.generated.insert(key.clone(), body);
            } else {
                self.generated.remove(&key);
            }
            if let Some(origin) = origin {
                self.origins.insert(key, origin);
            } else {
                self.origins.remove(&key);
            }
        }
    }

    pub(crate) fn discard_generated(&mut self, key: &str) {
        self.generated.remove(key);
        self.origins.remove(key);
    }

    pub(crate) fn repatch(&mut self, side: usize, key: &str, hash: Option<&str>) -> Option<String> {
        if hash_in_key(key) == hash {
            return Some(key.into());
        }
        let bindings = self.binding_context(side, key, &BTreeMap::new())?;
        let package = pin::package_key(key);
        let suffix = crate::model::patch::split_suffix(&key[package.len()..])
            .ok()?
            .peers;
        let desired = match hash {
            Some(hash) => format!("{package}(patch_hash={hash}){suffix}"),
            None => format!("{package}{suffix}"),
        };
        let body = self
            .generated
            .get(key)
            .or_else(|| self.documents[side]?.get("snapshots")?.get(key))?
            .clone();
        let (side, original) = self
            .origins
            .get(key)
            .map_or((side, key.to_owned()), |origin| {
                (origin.side, origin.original.clone())
            });
        self.save_rebound(side, &original, &bindings, &desired, body)?;
        Some(desired)
    }

    pub(crate) fn record_context(
        &mut self,
        side: usize,
        original: &str,
        key: &str,
        bindings: BTreeMap<String, String>,
    ) {
        self.origins.insert(
            key.into(),
            Origin {
                side,
                original: original.into(),
                bindings: bindings.into(),
            },
        );
    }

    /// Propagate inherited peer bindings through a locked release's graph.
    /// A failed attempt leaves previously generated records intact.
    pub(crate) fn rebind(
        &mut self,
        side: usize,
        key: &str,
        target: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
    ) -> Option<String> {
        self.rebind_to_patch(
            side,
            key,
            target,
            previous_providers,
            hash_in_key(key),
            RebindStage::Record,
        )
    }

    fn rebind_to_patch(
        &mut self,
        side: usize,
        key: &str,
        target: &BTreeMap<String, String>,
        previous_providers: &BTreeMap<String, String>,
        patch: Option<&str>,
        stage: RebindStage,
    ) -> Option<String> {
        let source = self.original_bindings(side, key, previous_providers)?;
        let verified = self
            .bindings
            .get(&(side, key.to_owned()))
            .is_some_and(Option::is_some);
        let encoding = self
            .linked_peer_encoding
            .unwrap_or(source.linked_peer_encoding);
        if verified && hash_in_key(key) == patch && source.peers.as_ref() == target {
            let desired = if encoding != source.linked_peer_encoding
                && target.values().any(|value| value.starts_with("link:"))
            {
                self.rebound_identity(side, key, &source, target, patch)
            } else {
                key.into()
            };
            if stage == RebindStage::Record {
                let body = self.documents[side]?.get("snapshots")?.get(key)?;
                self.save_rebound(side, key, target, &desired, body.clone())?;
            }
            return Some(desired);
        }
        if source.peers.keys().ne(target.keys()) {
            return None;
        }
        let desired = self.rebound_identity(side, key, &source, target, patch);
        if stage == RebindStage::Identity || !self.rebinding.insert(desired.clone()) {
            // The identity is determined before traversing the body. A back
            // edge can reference it while the owning frame finishes the node.
            return Some(desired);
        }
        let owns_journal = self.provisional.is_none();
        let checkpoint = self.provisional.get_or_insert_with(Vec::new).len();
        let result = self.rebind_body(side, key, &source, target, &desired, previous_providers);
        self.rebinding.remove(&desired);
        if result.is_none() {
            self.rollback_to(checkpoint);
        }
        if owns_journal {
            self.provisional = None;
        }
        result.map(|()| desired)
    }

    fn source_peer_edges(&self, side: usize, key: &str) -> impl Fn(&str) -> bool + 'a + use<'a> {
        let doc = self.documents[side].expect("retained source");
        let metadata = &doc["packages"][pin::package_key(key)];
        let selected = self.selected_peers(side, key);
        move |name| {
            selected
                .and_then(|peers| peers.direct(name))
                .unwrap_or_else(|| graph::declares_peer(doc, metadata, name))
        }
    }

    fn rebind_body(
        &mut self,
        side: usize,
        key: &str,
        source: &Bindings,
        target: &BTreeMap<String, String>,
        desired: &str,
        previous_providers: &BTreeMap<String, String>,
    ) -> Option<()> {
        let doc = self.documents[side]?;
        let original = &doc["snapshots"][key];
        let checkpoint = self
            .provisional
            .as_ref()
            .expect("active rebound journal")
            .len();
        let publish = |peers: &mut Self, body: Value, bindings: &BTreeMap<String, String>| {
            Self::check_bindings([doc], pin::package_key(key), bindings, &body)?;
            peers.save_rebound(side, key, bindings, desired, body)
        };
        // The same shortened key can represent a provider reached through two
        // children. Settle their concrete bindings before writing either body.
        let relations = self.sibling_relations(side, key);
        let mut siblings = siblings::Targets::new();
        if !relations.is_empty() {
            for _ in 0..=graph::dep_edges(original).count() {
                let mut bindings = Cow::Borrowed(target);
                let projected = self.rebind_children(
                    side,
                    key,
                    source,
                    &mut bindings,
                    previous_providers,
                    (&siblings, RebindStage::Identity),
                );
                self.rollback_to(checkpoint);
                let Some(projected) = projected else {
                    break;
                };
                let updates = siblings::targets(&relations, &projected, desired);
                if updates != siblings {
                    siblings = updates;
                    continue;
                }
                if !siblings.is_empty() {
                    let mut bindings = Cow::Borrowed(target);
                    if let Some(body) = self.rebind_children(
                        side,
                        key,
                        source,
                        &mut bindings,
                        previous_providers,
                        (&siblings, RebindStage::Record),
                    ) && publish(self, body, &bindings).is_some()
                    {
                        return Some(());
                    }
                }
                break;
            }
        }
        // A conflicting or cyclic sibling assignment can leave a prior record
        // in use. Restore the ordinary children while the enclosing scope settles.
        self.rollback_to(checkpoint);
        let mut bindings = Cow::Borrowed(target);
        let body = self.rebind_children(
            side,
            key,
            source,
            &mut bindings,
            previous_providers,
            (&siblings::Targets::new(), RebindStage::Record),
        )?;
        publish(self, body, &bindings)
    }

    fn rebind_children(
        &mut self,
        side: usize,
        key: &str,
        source: &Bindings,
        target: &mut Cow<'_, BTreeMap<String, String>>,
        previous_providers: &BTreeMap<String, String>,
        (siblings, stage): (&siblings::Targets<'_>, RebindStage),
    ) -> Option<Value> {
        let doc = self.documents[side]?;
        let original = doc.get("snapshots")?.get(key)?;
        let mut body = original.clone();
        let flat = source.flat || self.dedupe_peers;
        let source = &source.peers;
        let mut child_scope = None;
        let direct = self.source_peer_edges(side, key);
        let changed: BTreeSet<&str> = source
            .iter()
            .filter(|(name, value)| target.get(*name) != Some(*value))
            .map(|(name, _)| name.as_str())
            .collect();
        for group in ["dependencies", "optionalDependencies"] {
            if let Some(deps) = body.get_mut(group).and_then(Value::as_object_mut) {
                for (name, value) in deps {
                    if direct(name) {
                        if let Some(mut binding) = bound_reference(name, value.as_str()?, |name| {
                            target.get(name).map(String::as_str)
                        }) {
                            if flat && !binding.contains('(') && !binding.starts_with("link:") {
                                binding = self.concrete_provider(
                                    side,
                                    name,
                                    value.as_str()?,
                                    &binding,
                                    target,
                                )?;
                                if target.get(name) != Some(&binding) {
                                    target.to_mut().insert(name.clone(), binding.clone());
                                }
                            }
                            *value = Value::String(binding);
                        }
                        continue;
                    }
                    let reference = value.as_str()?;
                    if reference.starts_with("link:") {
                        continue;
                    }
                    let child =
                        graph::snapshot_key(name, reference, graph::section(doc, "snapshots"));
                    let local = siblings.get(&(group, name.as_str()));
                    if local.is_none() && !affected_by(doc, &child, &changed) {
                        continue;
                    }
                    if child_scope.is_none() {
                        let mut scope = previous_providers.clone();
                        scope.extend(source.as_ref().clone());
                        for g in ["dependencies", "optionalDependencies"] {
                            for (n, v) in graph::section(original, g).into_iter().flatten() {
                                scope.insert(n.clone(), v.as_str()?.into());
                            }
                        }
                        child_scope = Some(scope);
                    }
                    let scope = child_scope.as_ref().expect("inherited provider scope");
                    let original = self.original_bindings(side, &child, scope)?;
                    let mut next = original.peers.as_ref().clone();
                    for (peer, binding) in &mut next {
                        if let Some(provider) = local.and_then(|local| local.get(peer.as_str())) {
                            *binding = provider.clone();
                        } else if changed.contains(peer.as_str())
                            && source
                                .get(peer)
                                .is_some_and(|v| v == binding || v == pin::package_key(binding))
                            && let Some(new) = target.get(peer)
                        {
                            *binding = new.clone();
                        }
                    }
                    if next != *original.peers {
                        let child = self.recontextualize_bindings(
                            (side, &child),
                            original,
                            hash_in_key(&child),
                            &canonical_providers(&next),
                            scope,
                            stage,
                        )?;
                        *value = Value::String(pin::reference(name, &child));
                    }
                }
            }
        }
        Some(body)
    }

    // Flattened identities specify a version, while dependency edges still
    // require a concrete snapshot. Preserve an existing context for that
    // release or rebind a locked replacement under the known provider scope.
    pub(crate) fn concrete_provider(
        &mut self,
        side: usize,
        name: &str,
        original: &str,
        binding: &str,
        providers: &BTreeMap<String, String>,
    ) -> Option<String> {
        let (actual, version) = canonical_binding(name, binding);
        let key = format!("{actual}@{version}");
        if self.generated.contains_key(&key)
            || self
                .documents
                .iter()
                .flatten()
                .any(|doc| doc.get("snapshots").and_then(|v| v.get(&key)).is_some())
        {
            return Some(binding.into());
        }
        if pin::package_key(original) == binding {
            return Some(original.into());
        }
        let (old_name, old_version) = canonical_binding(name, original);
        let old_key = format!("{old_name}@{old_version}");
        let mut scope = self.resolution_context(side, &old_key, providers)?;
        scope.extend(
            providers
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        let release = pin::PackageKey::from_record(&key);
        let candidates = self.release_candidates(release)?.to_vec();
        let order = self
            .preferred_sources
            .unwrap_or_else(|| fallback_source_order(side));
        for source in order {
            for (candidate, _) in &candidates {
                if self.documents[source]
                    .and_then(|doc| doc.get("snapshots")?.get(candidate.as_str()))
                    .is_none()
                {
                    continue;
                }
                if let Some(resolved) =
                    self.recontextualize_source(source, candidate.as_str(), &scope, &scope)
                {
                    return Some(reference(name, &resolved));
                }
            }
        }
        None
    }

    pub(crate) fn prefer_record(
        &self,
        old_side: usize,
        existing: &Value,
        side: usize,
        incoming: &Value,
    ) -> Option<bool> {
        if existing == incoming && (old_side == side || self.preferred_sources.is_none()) {
            return Some(false);
        }
        let order = self.preferred_sources?;
        if old_side == side {
            return (self.dedupe_peers && same_releases(existing, incoming)).then_some(false);
        }
        let rank = |side| {
            order
                .iter()
                .position(|source| *source == side)
                .expect("source rank")
        };
        Some(rank(side) < rank(old_side))
    }

    fn save_rebound(
        &mut self,
        side: usize,
        original: &str,
        bindings: &BTreeMap<String, String>,
        key: &str,
        body: Value,
    ) -> Option<()> {
        if let Some(existing) = self.generated.get(key) {
            if existing == &body && self.preferred_sources.is_none() {
                return Some(());
            }
            let old_side = self.origin_side(key)?;
            let replace = self
                .prefer_record(old_side, existing, side, &body)
                .or_else(|| {
                    self.preferred_sources?;
                    cycle_record(key, existing, &body)
                })?;
            if !replace {
                return Some(());
            }
        }
        let previous = self.generated.insert(key.into(), body);
        let origin = self.origins.insert(
            key.into(),
            Origin {
                side,
                original: original.into(),
                bindings: bindings.clone().into(),
            },
        );
        if let Some(records) = &mut self.provisional {
            records.push(SavedRecord {
                key: key.into(),
                body: previous,
                origin,
            });
        }
        Some(())
    }

    pub(super) fn check_bindings<'d>(
        documents: impl IntoIterator<Item = &'d Value>,
        package: &str,
        bindings: &BTreeMap<String, String>,
        snapshot: &Value,
    ) -> Option<()> {
        for doc in documents {
            let Some(metadata) = doc["packages"].get(package) else {
                continue;
            };
            for name in graph::direct_peer_names(doc, metadata, snapshot) {
                let actual = graph::dependency(snapshot, name).map(|(_, value)| value);
                let Some(binding) = bound_reference(name, actual.unwrap_or_default(), |name| {
                    bindings.get(name).map(String::as_str)
                }) else {
                    continue;
                };
                let actual = actual?;
                if actual != binding {
                    return None;
                }
            }
        }
        Some(())
    }
}

fn fallback_source_order(side: usize) -> [usize; 4] {
    match side {
        0 => [0, 1, 2, 3],
        1 => [1, 2, 0, 3],
        2 => [2, 0, 1, 3],
        _ => [3, 0, 1, 2],
    }
}

// Two sides of a peer cycle print each other's release without their nested
// providers. A fully spelled sibling on the parent can still distinguish the
// competing child records. Every difference must identify the same winner.
fn cycle_record(key: &str, existing: &Value, candidate: &Value) -> Option<bool> {
    if !same_releases(existing, candidate)
        || existing.get("transitivePeerDependencies") != candidate.get("transitivePeerDependencies")
    {
        return None;
    }
    let parent = context(key)?;
    let (parent_name, parent_version) = pin::package_key(key).rsplit_once('@')?;
    let mut selected = None;
    for group in ["dependencies", "optionalDependencies"] {
        for (name, old) in graph::section(existing, group).into_iter().flatten() {
            let new = candidate.get(group)?.get(name)?;
            if new == old {
                continue;
            }
            let (child_name, old) = canonical_binding(name, old.as_str()?);
            let (_, new) = canonical_binding(name, new.as_str()?);
            if parent.get(child_name).copied() != Some(pin::package_key(old)) {
                return None;
            }
            let before = context(old)?;
            let after = context(new)?;
            if before.get(parent_name).copied() != Some(parent_version)
                || after.get(parent_name).copied() != Some(parent_version)
                || before.keys().ne(after.keys())
            {
                return None;
            }
            for (peer, old_value) in before {
                let new_value = after[peer];
                if old_value == new_value {
                    continue;
                }
                let wanted = *parent.get(peer)?;
                let replace = if new_value == wanted {
                    true
                } else if old_value == wanted {
                    false
                } else {
                    return None;
                };
                if selected
                    .replace(replace)
                    .is_some_and(|last| last != replace)
                {
                    return None;
                }
            }
        }
    }
    selected
}

pub(crate) fn same_releases(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    // This list also records unresolved inherited peers. Distinct nested
    // contexts can therefore have different lists while sharing a deduplicated
    // identity. Keep the selected record together with its own derived list.
    let fields = |body: &serde_json::Map<String, Value>| {
        body.len() - usize::from(body.contains_key("transitivePeerDependencies"))
    };
    fields(a) == fields(b)
        && a.iter()
            .filter(|(field, _)| field.as_str() != "transitivePeerDependencies")
            .all(|(field, value)| {
                let Some(other) = b.get(field) else {
                    return false;
                };
                if !matches!(field.as_str(), "dependencies" | "optionalDependencies") {
                    return value == other;
                }
                let (Some(value), Some(other)) = (value.as_object(), other.as_object()) else {
                    return false;
                };
                value.len() == other.len()
                    && value.iter().all(|(name, reference)| {
                        let (Some(reference), Some(other)) =
                            (reference.as_str(), other.get(name).and_then(Value::as_str))
                        else {
                            return false;
                        };
                        pin::package_or_link(reference) == pin::package_or_link(other)
                            && hash_in_key(reference) == hash_in_key(other)
                    })
            })
}

impl Merger<'_> {
    /// The local rebinder can change each ordinary child's inherited scope.
    /// When one of those children also supplies a sibling's peer, convergence
    /// can use its installed witness to assign the coupled identities together.
    pub(crate) fn needs_joint_projection(
        &self,
        side: usize,
        root: &str,
        original: &BTreeMap<String, String>,
        desired: &BTreeMap<String, String>,
    ) -> bool {
        let doc = self.documents[side].expect("retained source");
        let changed = original
            .iter()
            .filter(|(name, pin)| desired.get(*name) != Some(*pin))
            .map(|(name, _)| name.as_str())
            .collect();

        let snapshots = graph::section(doc, "snapshots");
        let mut seen = BTreeSet::from([root.to_owned()]);
        let mut pending = vec![root.to_owned()];
        while let Some(key) = pending.pop() {
            let record = &doc["snapshots"][&key];
            let direct = self.source_peer_edges(side, &key);
            let children: Vec<_> = graph::dep_edges(record)
                .filter_map(|(_, name, pin)| {
                    let pin = pin.as_str()?;
                    (!direct(name) && !pin.starts_with("link:"))
                        .then(|| (name.as_str(), graph::snapshot_key(name, pin, snapshots)))
                })
                .collect();
            let moving: BTreeSet<_> = children
                .iter()
                .filter(|(_, key)| affected_by(doc, key, &changed))
                .map(|&(name, _)| name)
                .collect();
            if !moving.is_empty()
                && children
                    .iter()
                    .any(|(_, key)| affected_by(doc, key, &moving))
            {
                return true;
            }
            pending.extend(
                children
                    .into_iter()
                    .filter(|(name, key)| moving.contains(name) && seen.insert(key.clone()))
                    .map(|(_, key)| key),
            );
        }
        false
    }
}

fn affected_by(doc: &Value, key: &str, changed: &BTreeSet<&str>) -> bool {
    if let Some(bindings) = context(key)
        && bindings.keys().any(|name| changed.contains(name))
    {
        return true;
    }
    let snapshot = &doc["snapshots"][key];
    graph::direct_peer_names(doc, &doc["packages"][pin::package_key(key)], snapshot)
        .chain(graph::transitive(snapshot))
        .any(|name| {
            changed.contains(name)
                || graph::dependency(snapshot, name)
                    .and_then(|(_, raw)| pin::package_key(raw).rsplit_once('@'))
                    .is_some_and(|(actual, _)| changed.contains(actual))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verified_linked_bindings_use_the_configured_encoding() {
        let doc = json!({
            "importers": {".": {"dependencies": {
                "local": {"version": "link:con"},
                "lib": {"version": "1.0.0(local@con+)"}
            }}, "con": {}},
            "packages": {"lib@1.0.0": {"peerDependencies": {"local": "*"}}},
            "snapshots": {"lib@1.0.0(local@con+)": {"dependencies": {"local": "link:con"}}}
        });
        let mut merger = Merger::new([Some(&doc), None, None]);
        merger.configure_context([0, 1, 2, 3], false, LinkedPeerEncoding::Path);
        let bindings = BTreeMap::from([("local".into(), "link:con".into())]);
        let key = merger.rebind(0, "lib@1.0.0(local@con+)", &bindings, &bindings);
        assert_eq!(key.as_deref(), Some("lib@1.0.0(local@con)"));
        let (_, body) = merger.rebound_snapshot("lib@1.0.0(local@con)").unwrap();
        assert_eq!(body["dependencies"]["local"], "link:con");
    }

    #[test]
    fn conflicting_rebind_preserves_only_previously_generated_snapshots() {
        let doc = json!({
            "packages": {
                "a@1.0.0": {"peerDependencies": {"x": "*"}},
                "parent@1.0.0": {"peerDependencies": {"x": "*"}},
                "z@1.0.0": {"peerDependencies": {"x": "*"}},
                "leaf@1.0.0": {}, "leaf@2.0.0": {}, "x@1.0.0": {}, "x@2.0.0": {}
            },
            "snapshots": {
                "a@1.0.0(x@1.0.0)": {"dependencies": {"x": "1.0.0"}},
                "parent@1.0.0(x@1.0.0)": {"dependencies": {
                    "a": "1.0.0(x@1.0.0)", "x": "1.0.0", "z": "1.0.0(x@1.0.0)"
                }},
                "z@1.0.0(x@1.0.0)": {"dependencies": {"leaf": "1.0.0", "x": "1.0.0"}},
                "z@1.0.0(x@2.0.0)": {"dependencies": {"leaf": "2.0.0", "x": "2.0.0"}},
                "leaf@1.0.0": {}, "leaf@2.0.0": {}, "x@1.0.0": {}, "x@2.0.0": {}
            }
        });
        let mut merger = Merger::new([Some(&doc), None, None]);
        let old = BTreeMap::from([("x".into(), "1.0.0".into())]);
        let new = BTreeMap::from([("x".into(), "2.0.0".into())]);
        let existing = "z@1.0.0(x@2.0.0)";
        assert_eq!(
            merger.rebind(0, existing, &new, &new).as_deref(),
            Some(existing)
        );
        assert!(
            merger
                .rebind(0, "parent@1.0.0(x@1.0.0)", &new, &old)
                .is_none()
        );
        assert!(merger.rebound_snapshot("a@1.0.0(x@2.0.0)").is_none());
        let (_, body) = merger.rebound_snapshot(existing).unwrap();
        assert_eq!(body["dependencies"]["leaf"], "2.0.0");
    }
}
