//! Preserve a provider an importer and an adopted consumer actually shared.
use crate::{
    Lockfile, LockfileError, MergeContext, Value,
    model::{catalog, error::missing, graph, manifest, pin},
    peer,
    resolve::{
        locked_subtree::{matching_children, matching_roots},
        required_peers,
    },
};
use std::collections::{BTreeMap, BTreeSet, HashSet};

// The source side identifies a complete witnessed binding, including local
// artifacts that pnpm represents by their package version in a peer suffix.
#[derive(Default)]
pub(crate) struct PeerSources(BTreeMap<String, BTreeMap<String, usize>>);

pub(crate) struct ConflictingProviders {
    snapshot: String,
    peer: String,
}

impl From<ConflictingProviders> for LockfileError {
    fn from(error: ConflictingProviders) -> Self {
        missing(
            &["snapshots", &error.snapshot, &error.peer],
            "the merged importers require different installed providers for the same peer instance",
        )
    }
}

impl PeerSources {
    pub(in crate::resolve) fn requires(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub(in crate::resolve) fn requires_binding(&self, key: &str, name: &str) -> bool {
        self.0
            .get(key)
            .is_some_and(|names| names.contains_key(name))
    }

    pub(in crate::resolve) fn require(
        &mut self,
        key: &str,
        name: &str,
        side: usize,
    ) -> Result<bool, ConflictingProviders> {
        let peers = self.0.entry(key.to_owned()).or_default();
        match peers.insert(name.to_owned(), side) {
            Some(previous) if previous != side => Err(ConflictingProviders {
                snapshot: key.to_owned(),
                peer: name.to_owned(),
            }),
            previous => Ok(previous.is_none()),
        }
    }

    pub(in crate::resolve) fn extend(&mut self, more: Self) -> Result<(), LockfileError> {
        let mut changed = false;
        let mut first = None;
        for (key, names) in &more.0 {
            for (name, &side) in names {
                first.get_or_insert((key.as_str(), name.as_str()));
                changed |= self.require(key, name, side)?;
            }
        }
        if !changed {
            let (key, name) = first.expect("a failed source check identifies a peer");
            return Err(missing(
                &["snapshots", key, name],
                "no compatible source preserves the importer's installed peer provider",
            ));
        }
        Ok(())
    }

    pub(in crate::resolve) fn accepts(&self, key: &str, doc: &Value, sources: &[&Value]) -> bool {
        self.matches(key, doc, sources, graph::same_package)
    }

    fn matches(
        &self,
        key: &str,
        doc: &Value,
        sources: &[&Value],
        same_consumer: impl Fn(&Value, &Value) -> bool,
    ) -> bool {
        let Some(names) = self.0.get(key) else {
            return true;
        };
        let mut scratch = String::new();
        names.iter().all(|(name, &side)| {
            let native = sources[side];
            let Some(((group, chosen), (native_group, recorded))) =
                graph::dependency(&doc["snapshots"][key], name)
                    .zip(graph::dependency(&native["snapshots"][key], name))
            else {
                return false;
            };
            group == native_group
                && same_consumer(
                    &doc["packages"][pin::package_key(key)],
                    &native["packages"][pin::package_key(key)],
                )
                && required_peers::instance(native, ".", name, recorded, &mut scratch).is_some_and(
                    |wanted| {
                        required_peers::instance(doc, ".", name, chosen, &mut scratch)
                            == Some(wanted)
                    },
                )
        })
    }

    pub(crate) fn preserved(&self, result: &Lockfile, parents: [&Lockfile; 2]) -> bool {
        let doc = result.project().expect("assembled project");
        let sources = parents.map(|lock| lock.project().expect("merge parent"));
        // The final overrides can change the declared peer range on the same artifact.
        self.0.keys().all(|key| {
            self.matches(key, doc, &sources, |merged, native| {
                merged["resolution"] == native["resolution"]
            })
        })
    }

    pub(in crate::resolve) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn adopted(
        ancestor: Option<&Lockfile>,
        parents: [&Lockfile; 2],
        result: &Lockfile,
        context: &MergeContext<'_>,
    ) -> Result<Self, ConflictingProviders> {
        let docs = parents.map(|lock| lock.project().expect("merge parent"));
        let base = ancestor.map(|lock| lock.project().expect("merge base"));
        let output = result.project().expect("assembled project");
        let mut required = Self::default();
        let mut disputed = BTreeMap::new();
        let mut names = BTreeSet::new();
        let packages = &docs[1]["packages"];
        let records = docs.map(|doc| &doc["snapshots"]);
        for key in graph::section(output, "snapshots")
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
        {
            if packages[pin::package_key(key)]
                .get("peerDependencies")
                .is_none()
                || records[0].get(key) == records[1].get(key)
            {
                continue;
            }
            if let Some(changes) = required_peers::file_peer_changes(parents, key) {
                let package = &output["packages"][pin::package_key(key)];
                for (name, _) in changes {
                    // Removing a package extension can leave this name only in a transitive peer suffix.
                    if graph::declares_peer(output, package, name) {
                        names.insert(name.to_owned());
                        disputed
                            .entry(key.as_str())
                            .or_insert_with(Vec::new)
                            .push(name);
                    }
                }
            }
        }
        if disputed.is_empty() {
            return Ok(required);
        }

        let mut importers = BTreeMap::<_, Vec<(&str, bool)>>::new();
        for side in [0, 1] {
            matching_roots(
                base.unwrap_or(docs[1 - side]),
                docs[side],
                output,
                |id, key, adopted| {
                    importers
                        .entry((side, id))
                        .or_default()
                        .push((key, adopted));
                },
            );
        }
        importers.retain(|_, roots| roots.iter().any(|(_, adopted)| *adopted));
        if importers.is_empty() {
            return Ok(required);
        }

        let scoped_rules = [0, 1].map(|side| {
            (docs[side]["overrides"] != output["overrides"]).then(|| {
                (
                    manifest::Overrides::new(docs[side], context.configurations[side + 1]),
                    manifest::Overrides::new(output, context.configuration),
                )
            })
        });
        let mut scratch = String::new();
        for ((side, id), roots) in importers {
            let native = docs[side];
            let scopes = [
                (native, context.configurations[side + 1]),
                (output, context.configuration),
            ]
            .map(|(doc, cfg)| {
                peer::peer_provider_subset(
                    &doc["importers"],
                    id,
                    cfg.resolution.workspace_root_peers,
                    &names,
                )
            });
            let importer = Importer {
                native,
                other: docs[1 - side],
                output,
                roots: &roots,
                scopes,
            };
            for &(root, adopted) in &roots {
                if !adopted {
                    continue;
                }
                let mut pending = vec![(root, BTreeMap::new())];
                let mut seen = HashSet::new();
                while let Some((key, mut hosts)) = pending.pop() {
                    if !seen.insert((key, hosts.clone())) {
                        continue;
                    }
                    for &name in disputed.get(key).into_iter().flatten() {
                        if let Some(chosen) =
                            importer.provider_side(root, key, name, side, hosts.get(name).copied())
                        {
                            required.require(key, name, chosen)?;
                        }
                    }
                    if let Some((before, after)) = &scoped_rules[side] {
                        importer.host_providers(key, &names, before, after, &mut hosts);
                    }
                    matching_children(native, output, key, &mut scratch, |child| {
                        pending.push((child, hosts.clone()))
                    });
                }
            }
        }
        Ok(required)
    }
}

// An importer can hold the provider directly or through an independent
// dependency. The adopted root's own subtree cannot witness itself.
struct Importer<'a> {
    native: &'a Value,
    other: &'a Value,
    output: &'a Value,
    roots: &'a [(&'a str, bool)],
    scopes: [BTreeMap<String, String>; 2],
}

impl<'a> Importer<'a> {
    // A nearer ordinary dependency supplies its descendants. A changed scoped
    // override supersedes an older sibling witness only when it identifies the
    // new physical provider independently of the authored dependency range.
    fn host_providers(
        &self,
        key: &str,
        names: &BTreeSet<String>,
        previous: &manifest::Overrides<'_>,
        final_rules: &manifest::Overrides<'_>,
        hosts: &mut BTreeMap<&'a str, (&'a str, &'a str)>,
    ) {
        let release = pin::package_key(key);
        let package = &self.output["packages"][release];
        let identity = pin::manifest_identity(release, package);
        for (group, name, value) in graph::dep_edges(&self.output["snapshots"][key]) {
            let Some((parent, version)) = identity.filter(|_| {
                names.contains(name) && !graph::declares_peer(self.output, package, name)
            }) else {
                continue;
            };
            hosts.remove(name.as_str());
            let after = value.as_str().expect("assembled dependency");
            let Some(before) = self.native["snapshots"][key][group][name].as_str() else {
                continue;
            };
            if before == after || previous.same_applicable_rules(final_rules, name, parent, version)
            {
                continue;
            }
            let rules = final_rules.relevant(name, parent, version);
            if manifest::OverrideTarget::all_unconditional(&rules)
                && rules.iter().all(|rule| {
                    manifest::override_selector(rule.selector).0.is_some()
                        && rule.value.as_str().is_some_and(|specifier| {
                            let config = final_rules.configuration();
                            catalog::snapshot_selector_matches(
                                self.output,
                                config,
                                name,
                                specifier,
                                after,
                                None,
                            ) && !catalog::snapshot_selector_matches(
                                self.native,
                                config,
                                name,
                                specifier,
                                before,
                                None,
                            )
                        })
                })
            {
                hosts.insert(name, (before, after));
            }
        }
    }

    fn provider_side(
        &self,
        root: &str,
        consumer: &str,
        name: &str,
        side: usize,
        host: Option<(&str, &str)>,
    ) -> Option<usize> {
        let docs = [self.native, self.output];
        let mut scratch = String::new();
        let (_, raw) = graph::dependency(&self.native["snapshots"][consumer], name)
            .expect("witnessed native peer");
        let wanted = required_peers::instance(self.native, ".", name, raw, &mut scratch)
            .expect("verified file or registry provider");
        if docs.into_iter().zip(&self.scopes).all(|(doc, scope)| {
            scope
                .get(name)
                .and_then(|r| required_peers::instance(doc, ".", name, r, &mut scratch))
                .as_ref()
                == Some(&wanted)
        }) {
            return Some(side);
        }

        if let Some((before, after)) = host
            && required_peers::instance(self.native, ".", name, before, &mut scratch).as_ref()
                == Some(&wanted)
            && let Some(other) = graph::dependency(&self.other["snapshots"][consumer], name)
                .and_then(|(_, raw)| {
                    required_peers::instance(self.other, ".", name, raw, &mut scratch)
                })
            && required_peers::instance(self.output, ".", name, after, &mut scratch) == Some(other)
        {
            return Some(1 - side);
        }

        let mut pending: Vec<_> = self
            .roots
            .iter()
            .map(|&(key, _)| key)
            .filter(|&k| k != root)
            .collect();
        let mut seen = HashSet::new();
        while let Some(key) = pending.pop() {
            if key == consumer || !seen.insert(key) {
                continue;
            }
            let previous = &self.native["snapshots"][key];
            let current = &self.output["snapshots"][key];
            for (group, alias, before) in graph::dep_edges(previous) {
                let Some(after) = current[group][alias].as_str() else {
                    continue;
                };
                if required_peers::instance(
                    self.native,
                    ".",
                    alias,
                    before.as_str().expect("snapshot reference"),
                    &mut scratch,
                )
                .as_ref()
                    == Some(&wanted)
                    && required_peers::instance(self.output, ".", alias, after, &mut scratch)
                        .as_ref()
                        == Some(&wanted)
                {
                    return Some(side);
                }
            }
            matching_children(self.native, self.output, key, &mut scratch, |child| {
                pending.push(child)
            });
        }
        None
    }
}
