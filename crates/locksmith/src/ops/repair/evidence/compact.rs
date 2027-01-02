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
        self.matches_selector(key, wanted).then(|| {
            (
                std::cmp::Reverse(0),
                self.lock.project_peer_selection(key).map_or(0, |p| p.len()),
            )
        })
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

    fn matches_selector(self, key: &str, selector: &Value) -> bool {
        selector
            .as_object()
            .expect("validated selector")
            .iter()
            .all(|(name, wanted)| {
                let Some(actual) = self.binding(key, name) else {
                    return false;
                };
                self.same_release(name, actual, version(wanted).expect("validated reference"))
                    && wanted.get("with").is_none_or(|nested| {
                        let child = graph::snapshot_key(
                            name,
                            actual,
                            graph::section(self.doc, "snapshots"),
                        );
                        self.matches_selector(&child, nested)
                    })
            })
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
            if selector.is_some_and(|wanted| !parent.matches_selector(key.as_str(), wanted)) {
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
        &self,
        result: &mut Cow<'_, Value>,
        restored: &mut graph::PeerSelections,
    ) -> Result<bool, LockfileError> {
        let gaps = self.lock.unresolved_project_edges();
        if gaps.is_empty() {
            return Ok(false);
        }
        let doc = result.as_ref();
        let current = View {
            lock: self.lock,
            doc,
        };
        let parents: Vec<_> = self.compact_parents(doc).collect();
        let mut edits = Vec::new();
        let mut recovered = std::collections::HashSet::new();
        let live = OnceCell::new();
        for gap in gaps {
            let (section, id, group, name) = (gap.section, &gap.id, gap.group, &gap.name);
            let importer = section == "importers";
            let provider = group == "peerDependencies";
            if parents.is_empty() && gap.selector.is_none() {
                continue;
            }
            let owner = &doc[section][id];
            let entry = &self.lock.project().unwrap()[section][id][group][name];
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
            } else if !live
                .get_or_init(|| graph::reachable(doc))
                .snapshots
                .contains(id)
            {
                continue;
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
                            score < r && (provider || doc["snapshots"].get(key.as_str()).is_none())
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
                    for key in parent.consumers(current, id) {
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
                let missing = doc["snapshots"].get(key.as_str()).is_none();
                if missing {
                    recovered.insert(key.package().as_str().to_owned());
                }
                let reference = if pin::package_or_link(raw) == key.package().as_str() {
                    key.into_string()
                } else {
                    pin::reference(name, key.as_str())
                };
                if reference != raw {
                    edits.push((gap, field, reference, missing || !provider));
                }
            }
        }
        let mut changed = false;
        for (gap, field, reference, direct) in edits {
            // A missing variant can change the first ancestor selected by a
            // peer cycle. Revisit a surviving provider edge only if its own
            // release lost a variant in this repair.
            if !direct && !recovered.contains(pin::package_key(&gap.id)) {
                continue;
            }
            changed = true;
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
        Ok(changed)
    }
}
