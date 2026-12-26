//! Attribute peer findings and retain links outside the workspace boundary.
use super::{ExternalLink, LinkSource, PeerGroup};
use crate::{
    model::graph,
    model::graph::impact::{Impact, Site},
};
use std::collections::BTreeSet;

pub(super) fn attribute(
    checked: graph::CheckedGraph<'_, '_>,
    selections: Option<&graph::PeerSelections>,
    peers: &mut [PeerGroup],
) -> (usize, BTreeSet<ExternalLink>) {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("inspect_graph");
    let doc = checked.document();
    let snapshot_map = graph::section(doc, "snapshots");
    if snapshot_map.is_none_or(serde_json::Map::is_empty) {
        let importers = graph::section(doc, "importers");
        let links = graph::LinkedProjects::new(doc.get("importers"));
        let mut external_links = BTreeSet::new();
        for key in importers.into_iter().flat_map(|records| records.keys()) {
            checked.for_each_reference("importers", key, true, |_, name, pin| {
                let relative = pin
                    .strip_prefix("link:")
                    .expect("a validated snapshot-free graph contains only links");
                let id = links.resolve(key, relative);
                if !importers.is_some_and(|m| m.contains_key(&id)) {
                    external_links.insert(ExternalLink {
                        source_kind: LinkSource::Importer,
                        from: key.clone(),
                        dependency: name.to_string(),
                        target: id,
                    });
                }
            });
        }

        return (0, external_links);
    }
    let mut external_links = BTreeSet::new();
    let impact = Impact::build(
        doc,
        selections,
        |section, key, visit| checked.for_each_reference(section, key, true, visit),
        |section, key, name, target| {
            external_links.insert(ExternalLink {
                source_kind: if section == "importers" {
                    LinkSource::Importer
                } else {
                    LinkSource::Snapshot
                },
                from: key.into(),
                dependency: name.into(),
                target,
            });
        },
    );
    let (reachable, exposures) = impact.attribute(peers.iter().map(|group| {
        group
            .bindings
            .iter()
            .map(|s| Site::Snapshot(s.snapshot.as_str()))
    }));
    for (group, exposure) in peers.iter_mut().zip(exposures) {
        group.direct_workspaces = exposure.direct;
        group.reachable_workspaces = exposure.reachable;
        group.example_path = exposure.example_path;
    }
    (reachable, external_links)
}
