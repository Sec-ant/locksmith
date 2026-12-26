//! A package can change distribution under an unchanged release key, and a
//! catalog can change its allowed range while retaining every installed pin.
//! Count the record once. Attribute it to all its actual users.
use std::collections::{BTreeMap, BTreeSet};

use super::{ConvergeDecision, ConvergeDelta, DecisionKind, Exposure, Group, Site, Source, shown};
use crate::{
    Value,
    model::{catalog, graph, pin, schema},
    resolve,
};

pub(super) struct Record<'a> {
    path: Vec<String>,
    decisions: Vec<ConvergeDecision>,
    changed: [bool; 2],
    users: [BTreeMap<Site<'a>, Use>; 3],
}

struct Use {
    runtime: bool,
    target: Option<String>,
}

pub(super) fn source_label<T: PartialEq + ?Sized>(
    values: &[Option<&T>; 3],
    value: &T,
) -> &'static str {
    let source = values
        .iter()
        .position(|&v| v == Some(value))
        .expect("value belongs to an input");
    ["baseline source", "installed source", "converged source"][source]
}

impl<'a> Record<'a> {
    fn new(path: Vec<String>) -> Self {
        Self {
            path,
            decisions: Vec::new(),
            changed: [false; 2],
            users: Default::default(),
        }
    }

    fn field(&mut self, key: &str, rows: [Option<&Value>; 3], keep: Option<&str>, artifact: bool) {
        let vals = rows.map(|row| row?.get(key)?.as_str());
        let changed =
            [0, 1].map(|i| vals[0] != vals[i + 1] && (!artifact || rows[i + 1].is_some()));
        if !changed.contains(&true) {
            return;
        }
        for (prior, change) in self.changed.iter_mut().zip(changed) {
            *prior |= change;
        }
        let mut path = self.path.clone();
        path.push(key.into());
        let (kind, reason) = if vals[0] == vals[2] {
            (
                DecisionKind::Restored,
                if artifact {
                    "Recovered the distribution recorded for this release."
                } else {
                    "Recovered the baseline catalog entry."
                }
                .to_owned(),
            )
        } else if let Some(request) = keep {
            (
                DecisionKind::Choice,
                if artifact {
                    format!(
                        "The update requested for {request} preserves its installed distribution."
                    )
                } else {
                    format!(
                        "The update requested for {request} selects the installed catalog release."
                    )
                },
            )
        } else if !artifact && key == "specifier" {
            (
                DecisionKind::Required,
                "The workspace changed the catalog declaration.".to_owned(),
            )
        } else {
            let reason = if artifact {
                "The selected release has different distribution evidence under the same key."
            } else {
                "The catalog selects this version. Its declaration alone does not establish uniqueness."
            };
            (DecisionKind::Unresolved, reason.to_owned())
        };
        // A URL, Git source or local directory can carry credentials or
        // private paths. Show which inputs agree without exposing locations.
        let displayed = if artifact && key != "integrity" {
            vals.map(|value| value.map(|v| source_label(&vals, v)))
        } else {
            vals
        };
        self.decisions
            .push(ConvergeDecision::new(path, displayed, kind, reason));
    }

    pub(super) fn sites(&self) -> impl Iterator<Item = Site<'a>> + '_ {
        self.users.iter().flat_map(|sites| sites.keys().copied())
    }

    pub(super) fn apply(
        self,
        exposures: &[BTreeMap<Site<'a>, Exposure>; 3],
        deltas: &mut [ConvergeDelta; 2],
        groups: &mut BTreeMap<Vec<String>, Group>,
        additional: &mut [BTreeSet<String>; 2],
    ) {
        let artifact = self.path[0] == "packages";
        let live = |side: usize| {
            self.users[side]
                .keys()
                .any(|site| exposures[side][site].example_path.is_some())
        };
        let mut reported = false;
        for (i, delta) in deltas.iter_mut().enumerate() {
            if !self.changed[i] || artifact && !(live(0) && live(i + 1)) {
                continue;
            }
            reported = true;
            if artifact {
                delta.artifact_changes += 1;
            } else {
                delta.catalog_changes += 1;
            }
            let group = groups.entry(self.path.clone()).or_default();
            for side in [i + 1, 0] {
                for (site, usage) in &self.users[side] {
                    let exposure = &exposures[side][site];
                    if let Some(path) = &exposure.example_path {
                        let reached = if usage.runtime {
                            exposure.reachable.as_slice()
                        } else {
                            &path[..1]
                        };
                        additional[i].extend(reached.iter().cloned());
                        group.reached.extend(reached.iter().cloned());
                        let mut witness = path.clone();
                        witness.extend(usage.target.iter().cloned());
                        group.witness.get_or_insert((false, witness));
                    }
                }
            }
        }
        if reported {
            groups
                .get_mut(&self.path)
                .expect("reported record")
                .decisions
                .extend(self.decisions);
        }
    }
}

pub(super) fn changes<'a>(
    sources: [Source<'a>; 3],
    keep: &BTreeSet<(String, String)>,
) -> Vec<Record<'a>> {
    let docs = sources.map(|s| s.doc);
    let mut scratch = String::new();
    let selected: BTreeMap<_, _> = keep
        .iter()
        .filter_map(|(id, alias)| {
            let (_, dep) = super::super::importer_dependency(docs[2], id, alias)?;
            let target =
                resolve::resolved_snapshot(docs[2], alias, dep["version"].as_str()?, &mut scratch)?;
            Some((
                pin::package_key(target),
                format!("{}:{}", shown(id), shown(alias)),
            ))
        })
        .collect();
    let mut artifacts = BTreeMap::new();
    for (key, base) in graph::section(docs[0], "packages").into_iter().flatten() {
        let rows = docs.map(|doc| doc["packages"].get(key).map(|p| &p["resolution"]));
        if !rows[1..]
            .iter()
            .flatten()
            .any(|r| **r != base["resolution"])
        {
            continue;
        }
        let mut record = Record::new(vec!["packages".into(), key.clone(), "resolution".into()]);
        for field in [
            "integrity",
            "tarball",
            "directory",
            "type",
            "repo",
            "commit",
            "path",
        ] {
            record.field(
                field,
                rows,
                selected.get(key.as_str()).map(String::as_str),
                true,
            );
        }
        if !record.decisions.is_empty() {
            artifacts.insert(key.as_str(), record);
        }
    }
    let entries: BTreeSet<_> = docs
        .into_iter()
        .flat_map(|doc| graph::section(doc, "catalogs").into_iter().flatten())
        .flat_map(|(slot, entries)| {
            entries
                .as_object()
                .into_iter()
                .flat_map(|obj| obj.keys().map(|n| (slot.as_str(), n.as_str())))
        })
        .collect();
    let consumers = (!keep.is_empty() && !entries.is_empty()).then(|| catalog::consumers(docs[1]));
    let mut catalogs = BTreeMap::new();
    for (catalog, name) in entries {
        let rows = docs.map(|doc| doc["catalogs"][catalog].get(name));
        let mut record = Record::new(vec!["catalogs".into(), catalog.into(), name.into()]);
        let request = consumers
            .as_ref()
            .and_then(|users| catalog::requested(users, catalog, name, keep))
            .map(|id| format!("{}:{}", shown(id), shown(name)));
        record.field("specifier", rows, None, false);
        record.field("version", rows, request.as_deref(), false);
        if !record.decisions.is_empty() {
            catalogs.insert((catalog, name), record);
        }
    }
    for (i, doc) in docs.into_iter().enumerate() {
        if !artifacts.is_empty() {
            for key in graph::section(doc, "snapshots")
                .into_iter()
                .flat_map(|s| s.keys())
            {
                if let Some(record) = artifacts.get_mut(pin::package_key(key)) {
                    record.users[i].insert(
                        Site::Snapshot(key),
                        Use {
                            runtime: true,
                            target: None,
                        },
                    );
                }
            }
        }
        if !catalogs.is_empty() {
            for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
                for group in schema::DEPENDENCY_GROUPS {
                    for (name, dep) in graph::section(importer, group).into_iter().flatten() {
                        if let Some(slot) = dep["specifier"].as_str().and_then(schema::catalog_name)
                            && let Some(record) = catalogs.get_mut(&(slot, name.as_str()))
                            && let Some(raw) = dep["version"].as_str()
                        {
                            let target =
                                sources[i].target(id, name, raw, &mut scratch).into_owned();
                            record.users[i].insert(
                                Site::Importer(id),
                                Use {
                                    runtime: group != "devDependencies",
                                    target: Some(target),
                                },
                            );
                        }
                    }
                }
            }
        }
    }
    artifacts
        .into_values()
        .chain(catalogs.into_values())
        .collect()
}
