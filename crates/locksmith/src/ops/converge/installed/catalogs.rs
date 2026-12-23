use super::{Restorations, Value, WorkspaceConfig, catalog, graph, schema};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn root_pin_fits(
    base: &Value,
    installed: &Value,
    config: &WorkspaceConfig,
    name: &str,
    specifier: &str,
    pin: &str,
) -> bool {
    if catalog::accepts_pin(name, specifier, pin, installed, config) {
        return true;
    }
    let Some(slot) = schema::catalog_name(specifier) else {
        return false;
    };
    // The installed graph was checked against this workspace's declarations.
    let declared = &config.catalogs[slot][name];
    let fits = |entry| catalog::consumer_fits(base, name, declared, pin, entry, Some(config));
    fits(installed["catalogs"][slot].get(name))
        || base["catalogs"][slot]
            .get(name)
            .is_some_and(|entry| fits(Some(entry)))
}

impl Restorations<'_> {
    /// A baseline catalog version can move with its importers only when every
    /// consumer can keep that release in its own peer context.
    pub(super) fn select_catalog_releases(
        &mut self,
        base: &Value,
        current: &Value,
        config: &WorkspaceConfig,
    ) {
        let mut slots = BTreeMap::<_, BTreeMap<_, _>>::new();
        for (index, (section, id, group, name, prior)) in self.edges.iter().enumerate() {
            if *section == "importers"
                && let Some(slot) = current["importers"][id][group][name]["specifier"]
                    .as_str()
                    .and_then(schema::catalog_name)
            {
                slots
                    .entry((slot, name.as_str()))
                    .or_default()
                    .insert((id.as_str(), *group), (index, *prior));
            }
        }
        if slots.is_empty() {
            return;
        }
        let users = std::cell::OnceCell::new();
        let mut keep = vec![true; self.edges.len()];
        for ((slot, name), edits) in slots {
            let installed = &current["catalogs"][slot][name];
            let Some(declared) = installed["specifier"].as_str() else {
                continue;
            };
            let previous = &base["catalogs"][slot][name];
            if previous["specifier"] == declared
                && previous["version"] != installed["version"]
                && users.get_or_init(|| catalog::consumers(current))[&(slot, name)]
                    .iter()
                    .all(|(id, group, entry)| {
                        let (doc, pin) = edits.get(&(id.as_str(), *group)).map_or(
                            (current, entry["version"].as_str().expect("installed pin")),
                            |(_, pin)| (base, *pin),
                        );
                        catalog::accepts_pin_from(
                            name,
                            entry["specifier"].as_str().expect("catalog consumer"),
                            pin,
                            base,
                            doc,
                            config,
                        )
                    })
            {
                self.catalogs.push((slot.to_owned(), name.to_owned()));
                continue;
            }
            if config.runner_semantics().checks_catalog_release(false) {
                for (_, (index, prior)) in edits {
                    keep[index] = catalog::consumer_fits(
                        base,
                        name,
                        declared,
                        prior,
                        Some(installed),
                        Some(config),
                    );
                }
            }
        }
        if keep.contains(&false) {
            let mut keep = keep.into_iter();
            self.edges
                .retain(|_| keep.next().expect("one decision per edit"));
            let roots: BTreeSet<_> = self
                .edges
                .iter()
                .map(|(_, _, _, name, pin)| {
                    graph::snapshot_key(name, pin, graph::section(base, "snapshots"))
                })
                .collect();
            self.missing.retain(|key| roots.contains(key));
        }
    }
}
