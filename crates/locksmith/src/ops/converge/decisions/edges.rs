//! Interpret references in the snapshot table they came from. In particular,
//! the same alias spelling can refer to different instances in two inputs.
use std::{borrow::Cow, collections::BTreeMap};

use crate::{
    DocumentKind, Lockfile, Value,
    model::graph::impact::{Impact, Site},
    model::{graph, pin, schema},
    peer,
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
            self.lock.peer_selections(DocumentKind::Project),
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
        raw: &str,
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

    // A different selection table calls for comparing the effective edges.
    // It does not by itself establish that the snapshot changed.
    pub(super) fn may_differ(self, other: Self, key: &str) -> bool {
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

pub(super) struct Roles<'a> {
    direct: DirectBindings<'a>,
    legacy: Option<peer::Merger<'a>>,
}

impl<'a> Roles<'a> {
    pub(super) fn new(sources: [Source<'a>; 3]) -> Self {
        Self {
            direct: DirectBindings::new(sources.map(|s| Some(s.lock))),
            legacy: None,
        }
    }
}

#[derive(Default)]
struct Dependency<'a> {
    ordinary: Edges<'a>,
    peer: Edges<'a>,
}

impl<'a> Dependency<'a> {
    // An ordinary fallback can coexist with a forwarded peer and must
    // never displace it. A direct peer, however, can replace the ordinary
    // dependency itself. Align that transition separately against each side.
    fn rows(mut self) -> impl Iterator<Item = Edges<'a>> {
        let direct =
            |row: &Option<Edge<'a>>| row.as_ref().is_some_and(|edge| edge.group != "below");
        for side in 1..=2 {
            if direct(&self.peer[0]) && self.peer[side].is_none() {
                self.peer[side] = self.ordinary[side].take();
            } else if self.ordinary[0].is_some()
                && self.peer[0].is_none()
                && direct(&self.peer[side])
            {
                self.ordinary[side] = self.peer[side].take();
            }
        }
        [self.ordinary, self.peer]
            .into_iter()
            .filter(|row| row.iter().any(Option::is_some))
    }
}

fn forwarded(target: Cow<'_, str>) -> Edge<'_> {
    Edge {
        group: "below",
        peer: true,
        specifier: None,
        target,
    }
}

pub(super) fn aligned<'a>(
    sources: [Source<'a>; 3],
    bindings: &mut Roles<'a>,
    section: &'static str,
    keys: Keys<'a>,
) -> impl Iterator<Item = (&'a str, Edges<'a>)> + use<'a> {
    let mut aligned = BTreeMap::<&'a str, Dependency<'a>>::new();
    let mut scratch = String::new();
    let importer = section == "importers";
    let mut has_forwarder = false;
    for (index, source) in sources.into_iter().enumerate() {
        let Some(key) = keys[index] else { continue };
        let body = &source.doc[section][key];
        references(body, section, |group, name, raw| {
            let target = source.target(if importer { key } else { "." }, name, raw, &mut scratch);
            let peer = !importer
                && graph::declares_peer(
                    source.doc,
                    &source.doc["packages"][pin::package_key(key)],
                    name,
                )
                && bindings.direct.matches(index, key, name, raw);
            let specifier = body[group][name]["specifier"].as_str();
            let dep = aligned.entry(name).or_default();
            let row = if peer {
                &mut dep.peer
            } else {
                &mut dep.ordinary
            };
            row[index] = Some(Edge {
                group,
                peer,
                specifier,
                target,
            });
        });
        if !importer && let Some(roles) = source.lock.project_peer_selection(key) {
            for (name, binding) in roles {
                if let Some(raw) = binding.below() {
                    let target = source.target(".", name, raw, &mut scratch);
                    aligned.entry(name).or_default().peer[index] = Some(forwarded(target));
                    has_forwarder = true;
                }
            }
        }
    }
    if has_forwarder {
        // v9 records a transitive peer name even when an optional peer is
        // absent. Compare only concrete bindings witnessed by its graph.
        for (index, source) in sources.into_iter().enumerate() {
            let Some(key) = keys[index].filter(|_| !schema::is_v13(source.doc)) else {
                continue;
            };
            let merger = bindings.legacy.get_or_insert_with(|| {
                peer::Merger::from_locks(DocumentKind::Project, sources.map(|s| Some(s.lock)))
            });
            let actual = merger.recorded_bindings(index, key);
            for name in graph::transitive(&source.doc["snapshots"][key]) {
                if let Some(raw) = actual.as_ref().and_then(|values| values.get(name))
                    && let Some(dep) = aligned.get_mut(name)
                    && dep.peer[index].is_none()
                    && dep.peer.iter().flatten().any(|edge| edge.group == "below")
                {
                    dep.peer[index] = Some(forwarded(source.target(".", name, raw, &mut scratch)));
                }
            }
        }
    }
    aligned
        .into_iter()
        .flat_map(|(name, dep)| dep.rows().map(move |rows| (name, rows)))
}

pub(super) fn site_path(site: Site<'_>) -> Vec<String> {
    let (section, key) = match site {
        Site::Importer(key) => ("importers", key),
        Site::Snapshot(key) => ("snapshots", key),
    };
    vec![section.into(), key.into()]
}
