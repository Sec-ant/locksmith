use super::{FIELDS, WorkspaceProjects, node_range_covers, unrestricted};
use crate::{
    Value,
    model::{graph, pin, schema},
};
use serde_json::Map;
use std::collections::{HashMap, HashSet};

/// A required direct dependency can establish the Node floor for packages
/// installed with it. Production and development roots can be installed separately.
pub(in crate::resolve) struct InstallGroups<'doc, 'roots> {
    documents: [&'doc Value; 2],
    roots: Option<&'roots Value>,
    final_importers: Option<&'roots Map<String, Value>>,
    selections: Option<&'doc graph::PeerSelections>,
    uncovered: HashMap<String, HashSet<pin::SnapshotKey<&'doc str>>>,
}

impl<'doc, 'roots> InstallGroups<'doc, 'roots> {
    pub(in crate::resolve) fn new(
        documents: [&'doc Value; 2],
        roots: Option<&'roots Value>,
        final_importers: Option<&'roots Map<String, Value>>,
        selections: Option<&'doc graph::PeerSelections>,
    ) -> Self {
        Self {
            documents,
            selections,
            roots,
            final_importers,
            uncovered: HashMap::new(),
        }
    }

    pub(super) fn admits(
        &mut self,
        projects: &WorkspaceProjects<'_>,
        parent: &str,
        needed: &HashSet<&str>,
    ) -> bool {
        needed.iter().all(|&range| {
            if !self.uncovered.contains_key(range) {
                let reachable = self.uncovered_roots(projects, range);
                self.uncovered.insert(range.to_owned(), reachable);
            }
            !self.uncovered[range].contains(parent)
        })
    }

    fn uncovered_roots(
        &self,
        projects: &WorkspaceProjects<'_>,
        range: &str,
    ) -> HashSet<pin::SnapshotKey<&'doc str>> {
        let [base, current] = self.documents;
        let selected = self
            .roots
            .and_then(Value::as_object)
            .or_else(|| graph::section(current, "importers"));
        let mut roots = Vec::new();
        let mut scratch = String::new();
        for (id, record) in selected.into_iter().flatten() {
            if projects
                .node_ranges
                .get(id.as_str())
                .is_some_and(|declared| node_range_covers(range, declared))
            {
                continue;
            }
            let final_record = match self.final_importers {
                Some(overlay) => overlay.get(id).unwrap_or(&base["importers"][id]),
                None => &current["importers"][id],
            };
            for group in graph::DEPENDENCIES {
                let Some(edges) = graph::section(record, group) else {
                    continue;
                };
                let required = match group {
                    "devDependencies" => Some("devDependencies"),
                    "dependencies" | "optionalDependencies" => Some("dependencies"),
                    _ => None,
                };
                let admitted = required.is_some_and(|required| {
                    graph::section(final_record, required)
                        .into_iter()
                        .flatten()
                        .any(|(name, entry)| {
                            // A retained sibling may differ from the fresh install. Only sources
                            // recording its final pin can attest to the release it will load.
                            let mut sources = self
                                .documents
                                .into_iter()
                                .filter(|doc| {
                                    doc["importers"][id][required][name].get("version")
                                        == entry.get("version")
                                })
                                .peekable();
                            sources.peek().is_some()
                                && sources.all(|doc| {
                                    direct_engine(doc, name, entry, &mut scratch)
                                        .is_some_and(|engine| node_range_covers(range, engine))
                                })
                        })
                });
                if !admitted {
                    roots.extend(edges.iter().filter_map(|(name, entry)| {
                        Some((
                            name.as_str(),
                            pin::ImporterReference::from_record(entry)?.snapshot()?,
                        ))
                    }));
                }
            }
        }
        graph::reachable_from_references(current, roots, self.selections)
    }
}

fn direct_engine<'a>(
    doc: &'a Value,
    name: &str,
    entry: &Value,
    scratch: &mut String,
) -> Option<&'a str> {
    let locator = pin::ImporterReference::from_record(entry)?.snapshot()?;
    let (key, _) =
        schema::resolve_snapshot_record(name, locator, graph::section(doc, "snapshots"), scratch)?;
    direct_release_engine(doc, key.package().as_str())
}

fn direct_release_engine<'a>(doc: &'a Value, release: &str) -> Option<&'a str> {
    let package = &doc["packages"][release];
    package["resolution"]["integrity"].as_str()?;
    FIELDS
        .iter()
        .all(|field| package.get(*field).is_none_or(unrestricted))
        .then(|| package["engines"]["node"].as_str())
        .flatten()
}

/// The final importer independently installs this exact release in the same
/// required dependency group as every path that can reach the wrapper.
pub(in crate::resolve) fn paired_engine_covers(
    doc: &Value,
    release: &str,
    needed: &HashSet<&str>,
) -> bool {
    direct_release_engine(doc, release)
        .is_some_and(|engine| needed.iter().all(|range| node_range_covers(range, engine)))
}
