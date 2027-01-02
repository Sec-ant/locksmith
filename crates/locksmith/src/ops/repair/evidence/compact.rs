//! Deleted v13 instances can leave a bare pin or redirect an edge to the
//! last surviving variant. Recover only the references. The ordinary graph
//! walk decides which package and snapshot bodies to import.
use super::{Evidence, compatible, same_artifact};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value,
    model::workspace_links::{RecordedImporter, WorkspaceDeclaration},
    model::{error::missing, graph, pin, schema},
};
use std::{borrow::Cow, cell::OnceCell, ops::Bound};

#[derive(Clone, Copy)]
struct View<'a> {
    lock: &'a Lockfile,
    doc: &'a Value,
}

fn version(entry: &Value) -> Option<&str> {
    entry.as_str().or_else(|| entry["version"].as_str())
}

impl<'a> View<'a> {
    fn target(self, name: &str, reference: &str) -> Option<pin::SnapshotKey<String>> {
        let snapshots = graph::section(self.doc, "snapshots")?;
        let key = schema::typed_snapshot_key(
            name,
            pin::SnapshotLocator::from_raw(reference)?,
            Some(snapshots),
        );
        snapshots.contains_key(key.as_str()).then_some(key)
    }

    fn selector_rank(self, key: &str, wanted: &Value) -> Option<(std::cmp::Reverse<usize>, usize)> {
        self.selector_cost(key, wanted)
            .map(|cost| (std::cmp::Reverse(0), cost))
    }

    fn binding(self, key: &str, name: &str) -> Option<&'a str> {
        self.lock
            .project_peer_selection(key)?
            .get(name)?
            .below()
            .or_else(|| graph::dependency(&self.doc["snapshots"][key], name).map(|(_, v)| v))
    }

    // Resolve both shorthand and fully named spellings against a graph
    // that actually contains the release. Link paths are opaque.
    fn same_release(self, name: &str, a: &str, b: &str) -> bool {
        let package =
            |v: &str| pin::SnapshotKey::resolve(name, v, |k| self.doc["packages"].get(k).is_some());
        let (a, b) = (pin::package_or_link(a), pin::package_or_link(b));
        a == b || (!a.starts_with("link:") && !b.starts_with("link:") && package(a) == package(b))
    }

    // An explicit empty selector prefers the unbound instance even
    // when nested below a provider whose release did not change.
    fn selector_cost(self, key: &str, selector: &Value) -> Option<usize> {
        let mut cost = self.lock.project_peer_selection(key).map_or(0, |p| p.len());
        for (name, wanted) in selector.as_object().expect("validated selector") {
            let actual = self.binding(key, name)?;
            if !self.same_release(name, actual, version(wanted).expect("validated reference")) {
                return None;
            }
            if let Some(nested) = wanted.get("with") {
                let child =
                    graph::snapshot_key(name, actual, graph::section(self.doc, "snapshots"));
                cost += self.selector_cost(&child, nested)?;
            }
        }
        Some(cost)
    }

    fn agreement(
        self,
        key: &str,
        current: View<'_>,
        owner: &Value,
        id: &str,
    ) -> Option<(std::cmp::Reverse<usize>, usize)> {
        let mut same = 0;
        let mut absent = 0;
        for alias in self
            .lock
            .project_peer_selection(key)
            .into_iter()
            .flat_map(|p| p.keys())
        {
            let visible = schema::DEPENDENCY_GROUPS
                .into_iter()
                .find_map(|g| version(&owner[g][alias]))
                .or_else(|| current.binding(id, alias));
            if let Some(v) = visible {
                if !self.same_release(alias, self.binding(key, alias)?, v) {
                    return None;
                }
                same += 1;
            } else if current.doc["snapshots"].get(id).is_some()
                && pin::package_parts(pin::package_key(id)).is_some_and(|(n, v)| {
                    n == alias
                        && self
                            .binding(key, alias)
                            .is_some_and(|peer| self.same_release(alias, peer, v))
                })
            {
                same += 1;
            } else {
                absent += 1;
            }
        }
        Some((std::cmp::Reverse(same), absent))
    }

    // Equal release versions may still refer to different nested instances.
    // A retained sibling must distinguish the candidate from the survivor.
    fn better_binding(
        self,
        candidate: &str,
        survivor: &str,
        current: View<'_>,
        owner: &Value,
        id: &str,
    ) -> bool {
        let mut better = false;
        for alias in self
            .lock
            .project_peer_selection(candidate)
            .into_iter()
            .flat_map(|p| p.keys())
        {
            let visible = schema::DEPENDENCY_GROUPS
                .into_iter()
                .find_map(|g| version(&owner[g][alias]))
                .or_else(|| current.binding(id, alias))
                .and_then(|v| current.target(alias, v));
            if let Some(visible) = visible {
                let candidate = self
                    .binding(candidate, alias)
                    .and_then(|v| self.target(alias, v));
                if candidate.as_ref() != Some(&visible) {
                    return false;
                }
                better |= current
                    .binding(survivor, alias)
                    .and_then(|v| current.target(alias, v))
                    .as_ref()
                    != Some(&visible);
            }
        }
        better
    }

    fn breaks_tie(
        self,
        current: View<'_>,
        gap: &graph::CompactReference,
        raw: &str,
        key: &pin::SnapshotKey<String>,
    ) -> bool {
        let name = &gap.name;
        // The witness must have seen both instances. A parent with only
        // its own choice cannot overrule an equally good current pin.
        let Some(survivor) = self.target(name, raw) else {
            return false;
        };
        if gap.group != "peerDependencies" {
            return self.better_binding(
                key.as_str(),
                survivor.as_str(),
                current,
                &current.doc[gap.section][&gap.id],
                &gap.id,
            );
        }
        if let Some((section, ancestor)) = &gap.inherited_from {
            let source = &current.doc[*section][ancestor];
            return schema::DEPENDENCY_GROUPS
                .into_iter()
                .find_map(|g| version(&source[g][name]))
                .and_then(|v| self.target(name, v))
                .as_ref()
                == Some(key);
        }
        // Without a visible ancestor pnpm breaks ties by array order.
        // Recover a lost first variant only from a parent with both
        // providers and no record of this fallback consumer.
        gap.sole_variant && self.doc["snapshots"].get(&gap.id).is_none()
    }

    // Losing a peer can shorten its consumer's key too. Search only that
    // release, matching all its direct and forwarded provider identities.
    fn consumers(self, current: View<'_>, id: &str) -> impl Iterator<Item = &'a String> {
        let package = pin::package_key(id);
        let peers = current
            .lock
            .project_peer_selection(id)
            .expect("selected provider");
        self.lock
            .peer_selections(DocumentKind::Project)
            .into_iter()
            .flat_map(move |table| {
                table.range::<str, _>((Bound::Included(package), Bound::Unbounded))
            })
            .take_while(move |(k, _)| k.starts_with(package))
            .filter(move |(key, other)| {
                pin::package_key(key) == package
                    && peers.len() == other.len()
                    && peers.iter().all(|(name, role)| {
                        other
                            .get(name)
                            .is_some_and(|other| role.below().is_some() == other.below().is_some())
                            && current
                                .binding(id, name)
                                .zip(self.binding(key, name))
                                .is_some_and(|(a, b)| self.same_release(name, a, b))
                    })
            })
            .map(|(key, _)| key)
    }
}

impl<'a> Evidence<'a> {
    fn compact_parents(&self, doc: &Value) -> impl Iterator<Item = View<'a>> {
        self.context
            .parents
            .iter()
            .flatten()
            .filter_map(move |&(lock, config)| {
                let parent = lock.project()?;
                compatible(doc, parent, self.context.configuration, config)
                    .then_some(View { lock, doc: parent })
            })
    }

    /// A compact workspace request loses its implied pin when its directory
    /// disappears. Only a matching declaration and directory in a compatible
    /// graph can identify it. The regular file check still verifies both records.
    pub(in crate::ops::repair) fn injected_reference(
        &self,
        doc: &Value,
        declaration: &WorkspaceDeclaration<'_>,
        group: &str,
    ) -> Result<String, LockfileError> {
        let (id, name) = (declaration.importer(), declaration.name());
        let path = ["importers", id, group, name];
        let mut agreed = None;
        let selector = self
            .lock
            .unresolved_project_edges()
            .iter()
            .find(|gap| gap.section == "importers" && gap.id == id && gap.name == name)
            .and_then(|gap| gap.selector.as_ref());
        for parent in self.compact_parents(doc) {
            let Some(pin) = graph::prior_importer_pin(&parent.doc["importers"][id], group, name)
            else {
                continue;
            };
            let Some(v) = pin["version"]
                .as_str()
                .filter(|v| pin::file_pin(name, v).is_some())
            else {
                continue;
            };
            let Some(key) = parent.target(name, v) else {
                continue;
            };
            if declaration.accepts_local_pin(&RecordedImporter::new(parent.doc, id), pin, None)
                != Some(true)
            {
                continue;
            }
            if selector.is_some_and(|wanted| parent.selector_cost(key.as_str(), wanted).is_none()) {
                continue;
            }
            if agreed.as_ref().is_some_and(|prior| prior != &key) {
                return Err(missing(
                    &path,
                    "parents disagree on the injected workspace pin",
                ));
            }
            agreed = Some(key);
        }
        agreed
            .map(|key| pin::reference(name, key.as_str()))
            .ok_or_else(|| missing(&path, "missing injected workspace pin"))
    }

    pub(in crate::ops::repair) fn qualify_compact_references(
        &mut self,
        result: &mut Cow<'_, Value>,
        restored: &mut graph::PeerSelections,
        owner_id: Option<&str>,
    ) -> Result<(), LockfileError> {
        let gaps = self.lock.unresolved_project_edges();
        if gaps.is_empty() {
            return Ok(());
        }
        // An absent ancestor can hide an intact consumer. Revisit its
        // original references once, just before traversing that consumer.
        if let Some(id) = owner_id {
            if let Some(pending) = self.pending_compact.remove(id) {
                self.qualify(result, restored, &pending)?;
            }
            return Ok(());
        }
        let live = OnceCell::new();
        let mut active = Vec::new();
        for gap in gaps {
            if gap.section == "importers"
                || live
                    .get_or_init(|| graph::reachable(result))
                    .snapshots
                    .contains(&gap.id)
            {
                active.push(gap);
            } else {
                self.pending_compact.entry(&gap.id).or_default().push(gap);
            }
        }
        self.qualify(result, restored, &active)
    }

    pub(in crate::ops::repair) fn newly_reachable(
        &mut self,
        scope: &graph::DependencyClosure,
    ) -> Vec<&'a graph::CompactReference> {
        let mut active = Vec::new();
        self.pending_compact.retain(|id, gaps| {
            let keep = !scope.snapshots.contains(*id);
            if !keep {
                active.append(gaps);
            }
            keep
        });
        active
    }

    pub(in crate::ops::repair) fn qualify(
        &self,
        result: &mut Cow<'_, Value>,
        restored: &mut graph::PeerSelections,
        gaps: &[&graph::CompactReference],
    ) -> Result<(), LockfileError> {
        let mut recovered = std::collections::HashSet::new();
        // Repair ordinary pins before the peers that inherit them.
        for peers in [false, true] {
            let group = gaps
                .iter()
                .copied()
                .filter(|gap| (gap.group == "peerDependencies") == peers);
            self.qualify_group(result, restored, group, &mut recovered)?;
        }
        Ok(())
    }

    fn qualify_group<'g>(
        &self,
        result: &mut Cow<'_, Value>,
        restored: &mut graph::PeerSelections,
        gaps: impl Iterator<Item = &'g graph::CompactReference>,
        recovered: &mut std::collections::HashSet<String>,
    ) -> Result<(), LockfileError> {
        let doc = result.as_ref();
        let current = View {
            lock: self.lock,
            doc,
        };
        let original = self.lock.project().expect("project");
        let parents: Vec<_> = self.compact_parents(doc).collect();
        let mut edits = Vec::new();
        for gap in gaps {
            let (section, id, group, name) = (gap.section, &gap.id, gap.group, &gap.name);
            let importer = section == "importers";
            let provider = group == "peerDependencies";
            if parents.is_empty() && gap.selector.is_none() {
                continue;
            }
            let owner = &doc[section][id];
            let entry = &original[section][id][group][name];
            let mut field = group;
            if importer {
                // A changed declaration may keep its installed version, even
                // if the manifest moved the dependency to a different group.
                let Some(retained) = schema::DEPENDENCY_GROUPS
                    .into_iter()
                    .find(|g| owner[*g][name].get("version") == entry.get("version"))
                else {
                    continue;
                };
                field = retained;
            }
            let raw = if provider {
                current.binding(id, name)
            } else {
                version(entry)
            }
            .expect("retained edge");
            let rank = match &gap.selector {
                Some(wanted) => current
                    .target(name, raw)
                    .and_then(|key| current.selector_rank(key.as_str(), wanted)),
                None => gap.rank,
            };
            let mut selected = None;
            for &parent in &parents {
                if !importer && !same_artifact(doc, parent.doc, pin::package_key(id)) {
                    continue;
                }
                let mut consider = |reference: &str| -> Result<(), LockfileError> {
                    if !parent.same_release(name, raw, reference) {
                        return Ok(());
                    }
                    let Some(key) = parent.target(name, reference) else {
                        return Ok(());
                    };
                    if !same_artifact(doc, parent.doc, key.package().as_str()) {
                        return Ok(());
                    }
                    let score = match &gap.selector {
                        Some(wanted) => parent.selector_rank(key.as_str(), wanted),
                        None => parent.agreement(key.as_str(), current, owner, id),
                    };
                    if !score.is_some_and(|score| {
                        rank.is_none_or(|r| {
                            let absent = original["snapshots"].get(key.as_str()).is_none();
                            (score < r && (provider || absent))
                                || (score == r
                                    && absent
                                    && gap.selector.is_none()
                                    && parent.breaks_tie(current, gap, raw, &key))
                        })
                    }) {
                        return Ok(());
                    }
                    if selected.as_ref().is_some_and(|prior| prior != &key) {
                        return Err(missing(
                            &[section, id, group, name],
                            "parents disagree on the compact peer reference",
                        ));
                    }
                    selected = Some(key);
                    Ok(())
                };
                if provider {
                    // An exact consumer retains the identity of an unbound
                    // peer even when its empty selector matches a sibling too.
                    let exact = parent.doc["snapshots"].get(id).is_some();
                    for key in parent.consumers(current, id).filter(|k| !exact || *k == id) {
                        consider(parent.binding(key, name).expect("matching peer"))?;
                    }
                } else {
                    let recorded = &parent.doc[section][id][group][name];
                    if recorded.get("specifier") == entry.get("specifier")
                        && let Some(reference) = version(recorded)
                    {
                        consider(reference)?;
                    }
                }
            }
            if selected.is_none() && gap.selector.is_some() && rank.is_none() {
                return Err(missing(
                    &[section, id, group, name],
                    "no matching peer selector",
                ));
            }
            if let Some(key) = selected {
                let missing = original["snapshots"].get(key.as_str()).is_none();
                if missing {
                    recovered.insert(key.package().as_str().to_owned());
                }
                let reference = if pin::package_or_link(raw) == key.package().as_str() {
                    key.into_string()
                } else {
                    pin::reference(name, key.as_str())
                };
                if reference != raw {
                    edits.push((
                        gap,
                        field,
                        reference,
                        missing || !provider || (gap.selector.is_some() && rank.is_none()),
                    ));
                }
            }
        }
        for (gap, field, reference, direct) in edits {
            // A missing variant can change the first ancestor selected by a
            // peer cycle. Revisit a surviving provider edge only if its own
            // release lost a variant in this repair.
            if !direct && !recovered.contains(pin::package_key(&gap.id)) {
                continue;
            }
            let (section, id, group, name) = (gap.section, &gap.id, gap.group, &gap.name);
            if section == "importers" {
                result.to_mut()[section][id][field][name]["version"] = reference.into();
            } else if group != "peerDependencies" {
                result.to_mut()[section][id][group][name] = reference.into();
            } else {
                let peers = self.lock.project_peer_selection(id).unwrap();
                match peers[name] {
                    graph::PeerBinding::Direct => {
                        let (field, _) = graph::dependency(&result[section][id], name).unwrap();
                        result.to_mut()[section][id][field][name] = reference.into();
                    }
                    graph::PeerBinding::Below(_) => {
                        restored
                            .entry(id.clone())
                            .or_insert_with(|| peers.clone())
                            .insert(name.clone(), graph::PeerBinding::Below(reference));
                    }
                }
            }
        }
        Ok(())
    }
}
