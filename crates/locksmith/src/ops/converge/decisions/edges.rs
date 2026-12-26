//! Interpret references in the snapshot table they came from. In particular,
//! the same alias spelling can refer to different instances in two inputs.
use std::{borrow::Cow, collections::BTreeMap};

use crate::{
    Lockfile, Value,
    model::graph::impact::{Impact, Site},
    model::{graph, pin, schema},
    resolve::DirectBindings,
};

#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    pub(super) doc: &'a Value,
    lock: &'a Lockfile,
}

impl<'a> Source<'a> {
    pub(super) fn new(lock: &'a Lockfile) -> Self {
        Self {
            doc: lock.project().expect("converged project"),
            lock,
        }
    }

    pub(super) fn impact(self) -> Impact<'a> {
        Impact::build(
            self.doc,
            |section, key, visit| {
                references(&self.doc[section][key], section, |group, name, pin| {
                    visit(group, name, pin)
                });
            },
            |_, _, _, _| {},
        )
    }

    pub(super) fn target(
        self,
        from: &str,
        name: &str,
        raw: &'a str,
        scratch: &mut String,
    ) -> Cow<'a, str> {
        let Some(locator) = pin::SnapshotLocator::from_raw(raw) else {
            return Cow::Owned(crate::peer::root_provider(from, raw));
        };
        match schema::resolve_snapshot_record(
            name,
            locator,
            graph::section(self.doc, "snapshots"),
            scratch,
        ) {
            Some((key, _)) => Cow::Borrowed(key.into_str()),
            // Convergence may discard a broken installation-only record.
            None => Cow::Owned(scratch.clone()),
        }
    }

    pub(super) fn snapshot_changed(self, other: Self, key: &str) -> bool {
        let [a, b] = [self, other].map(|s| &s.doc["snapshots"][key]);
        let packages = [self, other].map(|s| &s.doc["packages"][pin::package_key(key)]);
        let mut scratch = String::new();
        !self.lock.same_project_peers(other.lock, key)
            || a.get("optional") != b.get("optional")
            || !graph::matching_snapshot_edges(a, b, |_, name, old, new| {
                let same = old == new
                    && [self, other]
                        .into_iter()
                        .all(|s| s.doc["snapshots"].get(old).is_none())
                    || self.target(".", name, old, &mut scratch)
                        == other.target(".", name, new, &mut scratch);
                same && graph::declares_peer(self.doc, packages[0], name)
                    == graph::declares_peer(other.doc, packages[1], name)
            })
    }
}

// An original installation can contain detached, incomplete records, even
// when its selected reachable graph has been checked successfully.
fn references<'a>(
    body: &'a Value,
    section: &str,
    mut visit: impl FnMut(&'static str, &'a str, &'a str),
) {
    if section == "importers" {
        for group in graph::DEPENDENCIES {
            let records = graph::section(body, group).into_iter().flatten();
            for (name, pin) in records
                .filter_map(|(name, dep)| Some((name, pin::ImporterReference::from_record(dep)?)))
            {
                visit(group, name, pin.as_str());
            }
        }
    } else {
        for (group, name, pin) in graph::dep_edges(body).filter_map(|(group, name, dep)| {
            Some((group, name, pin::SnapshotReference::from_record(dep)?))
        }) {
            visit(group, name, pin.as_str());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Edge<'a> {
    pub(super) group: &'static str,
    pub(super) peer: bool,
    pub(super) specifier: Option<&'a str>,
    pub(super) target: Cow<'a, str>,
}

impl<'a> Edge<'a> {
    pub(super) fn snapshot(&self) -> Option<&'a str> {
        match &self.target {
            Cow::Borrowed(key) => Some(key),
            Cow::Owned(_) => None,
        }
    }
    pub(super) fn role(&self) -> &'static str {
        match (self.peer, self.group) {
            (true, "dependencies") => "peer",
            (true, "optionalDependencies") => "optionalPeer",
            _ => self.group,
        }
    }
}

pub(super) type Edges<'a> = [Option<Edge<'a>>; 3];
pub(super) type Keys<'a> = [Option<&'a str>; 3];

/// Pair dependencies by name, retaining a forwarded binding separately when
/// an ordinary fallback and a v13 `below` binding share the same name.
pub(super) fn aligned<'a>(
    sources: [Source<'a>; 3],
    bindings: &mut DirectBindings<'a>,
    section: &'static str,
    keys: Keys<'a>,
) -> BTreeMap<(&'a str, bool), Edges<'a>> {
    let mut aligned = BTreeMap::<_, Edges<'a>>::new();
    let mut scratch = String::new();
    for (index, source) in sources.into_iter().enumerate() {
        let Some(key) = keys[index] else { continue };
        let body = &source.doc[section][key];
        let importer = section == "importers";
        references(body, section, |group, name, raw| {
            let target = source.target(if importer { key } else { "." }, name, raw, &mut scratch);
            let peer = !importer
                && graph::declares_peer(
                    source.doc,
                    &source.doc["packages"][pin::package_key(key)],
                    name,
                )
                && bindings.matches(index, key, name, raw);
            let specifier = body[group][name]["specifier"].as_str();
            aligned.entry((name, false)).or_default()[index] = Some(Edge {
                group,
                peer,
                specifier,
                target,
            });
        });
        if !importer {
            for (name, binding) in source
                .lock
                .project_peer_selection(key)
                .into_iter()
                .flatten()
            {
                if let Some(raw) = binding.below() {
                    let target = source.target(".", name, raw, &mut scratch);
                    let duplicate = graph::dependency(body, name).is_some();
                    aligned.entry((name.as_str(), duplicate)).or_default()[index] = Some(Edge {
                        group: "below",
                        peer: true,
                        specifier: None,
                        target,
                    });
                }
            }
        }
    }
    aligned
}

pub(super) fn site_path(site: Site<'_>) -> Vec<String> {
    let (section, key) = match site {
        Site::Importer(key) => ("importers", key),
        Site::Snapshot(key) => ("snapshots", key),
    };
    vec![section.into(), key.into()]
}
