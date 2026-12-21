//! Reuse a target peer provider on a verified set of consumer paths.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, manifest::Overrides, patch, pin, schema},
    peer::{
        self,
        range::{PeerRange, PeerVersionMatching},
    },
};

mod path_reuse;
mod projection;
mod scoped;
mod witness;
use super::locked_subtree::{resolved, verified_subtree};
use super::required_peers::Adopter;
use projection::project;

const PROJECT: DocumentKind = DocumentKind::Project;

/// Move one provider group or importer scope toward the target. A whole-graph
/// replacement retires its source provider. A local replacement reduces the
/// number of reachable non-target snapshots while preserving explicit pins.
pub(super) fn reuse(
    result: &mut Lockfile,
    target: &Lockfile,
    config: &WorkspaceConfig,
    supplied: Option<&WorkspaceConfig>,
    projects: &super::WorkspaceProjects<'_>,
    hook: Option<&crate::resolve::published::HookWitness<'_>>,
) -> Result<bool, LockfileError> {
    if !config.resolution.lock.auto_install_peers {
        return Ok(false);
    }
    let doc = result.project().expect("assembled project");
    let base = target.project().expect("target project");

    let Some(index) = Index::new(doc, base, result.peer_selections(PROJECT)) else {
        return scoped::reuse(result, target, config, supplied, projects, hook);
    };
    let mut peers = peer::Merger::from_locks(PROJECT, [Some(result), Some(target), None]);
    peers.configure_context(
        [0, 1, 2, 3],
        config.resolution.lock.dedupe_peers,
        supplied.map(|c| c.linked_peer_encoding),
    );
    let rules = Overrides::new(doc, config);
    let mut ownership = graph::SourceOwnership::new(doc);
    let mut required_peers = super::required_peers::PeerChecks::new(doc, doc, config, projects);
    let mut verified = HashSet::new();
    let retained = std::cell::OnceCell::new();
    let live_target = std::cell::OnceCell::new();
    let live_output = std::cell::OnceCell::new();
    for (source, possible) in &index.providers {
        let (name, _) = pin::package_parts(pin::package_key(source)).expect("registry package");
        let Some(consumers) = index.consumers(source, name, result, &mut peers) else {
            continue;
        };
        let Some(ranges) = consumers
            .iter()
            .map(|key| peer_ranges(doc, &rules, key, name))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let mut choices = Vec::new();
        for &destination in possible.iter() {
            let (_, version) = pin::package_parts(pin::package_key(destination)).unwrap();
            let version = version.parse().expect("indexed registry release");
            if !ranges.iter().flatten().all(|range| range.accepts(&version))
                || !index.admits_provider_scope(
                    &mut peers,
                    source,
                    destination,
                    &consumers,
                    &rules,
                    &mut ownership,
                )
                || !verified_subtree(result, target, destination, &mut verified)
                || !super::platform::accepts_with((doc, source), (doc, destination), |needed| {
                    projects.admits(&mut ownership, source, needed)
                })
                || !required_peers.preserves(source, destination, Adopter::Candidate)
            {
                continue;
            }
            // A locked instance of this exact consumer, with only this peer
            // changed, identifies its preferred version among several releases.
            let witnessed = consumers
                .iter()
                .filter(|&&key| {
                    let raw = pin::reference(name, destination);
                    let bindings = peers
                        .binding_context(0, key, &BTreeMap::new())
                        .expect("verified consumer binding");
                    let mut desired = bindings.clone();
                    desired.insert(name.to_owned(), raw.clone());
                    let Some(prior) =
                        projected_key(&mut peers, doc, key, &bindings, &desired, config)
                    else {
                        return false;
                    };
                    let package = pin::package_key(key);
                    let mut body = doc["snapshots"][key].clone();
                    let (group, _) = graph::dependency(&body, name).expect("checked peer edge");
                    body[group][name] = raw.into();
                    graph::same_package(&doc["packages"][package], &base["packages"][package])
                        && graph::same_snapshot(&base["snapshots"][&prior], &body)
                        && target.peer_selections(PROJECT).and_then(|w| w.get(&prior))
                            == result.peer_selections(PROJECT).and_then(|w| w.get(key))
                        && live_target
                            .get_or_init(|| live_instances(base))
                            .contains(prior.as_str())
                        && live_output
                            .get_or_init(|| live_instances(doc))
                            .contains(destination)
                })
                .count();
            if witnessed > 0
                || retained
                    .get_or_init(|| retained_instances(doc, base))
                    .contains(destination)
            {
                choices.push((witnessed != 0, destination));
            }
        }
        let witnessed = choices.iter().any(|(witness, _)| *witness);
        choices.retain(|(exact, _)| *exact == witnessed);
        let dest = match choices.as_slice() {
            [] => continue,
            [(_, only)] => *only,
            _ => {
                let Some(preferred) = index.historical_provider(
                    &mut peers,
                    name,
                    &consumers,
                    live_target.get_or_init(|| live_instances(base)),
                ) else {
                    continue;
                };
                if !choices.iter().any(|&(_, key)| key == preferred) {
                    continue;
                }
                preferred
            }
        };
        if let Some(next) = project(
            result, target, config, supplied, &index, &mut peers, source, dest, &consumers,
            projects,
        )? {
            if let Some(witness) = hook
                && !witness.admits_fold(result, &next)?
            {
                continue;
            }
            *result = next;
            return Ok(true);
        }
    }
    scoped::reuse(result, target, config, supplied, projects, hook)
}

// A lock records the effective peer range. An override selected solely by
// parent, name and group can be ranked without the published manifest. When
// its authored range matters, every still-possible replacement must agree.
fn peer_ranges(
    doc: &Value,
    rules: &Overrides<'_>,
    key: &str,
    name: &str,
) -> Option<Vec<PeerRange>> {
    let package = pin::package_key(key);
    let (parent, release) = pin::package_parts(package)?;
    let range = doc["packages"][package]["peerDependencies"][name].as_str()?;
    let config = rules.configuration();
    let policy = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut ranges = vec![PeerRange::new(range, policy)];
    let applicable = rules
        .relevant(name, parent, release)
        .into_iter()
        .filter(|rule| !rule.excludes_group("peerDependencies"))
        .collect::<Vec<_>>();
    if applicable.is_empty() {
        return Some(ranges);
    }
    let mut require_override = |spec| {
        // A deleted or promoted ordinary edge cannot witness an external peer.
        // When the peer remains installed, only range replacements can add a
        // version constraint to the one in its package record.
        if let Some(effective) = rules.resolve(".", name, spec).ok()?
            && crate::model::manifest::valid_peer_range(&effective, config)
        {
            ranges.push(PeerRange::new(&effective, policy));
        }
        Some(())
    };
    if applicable.iter().any(|r| r.depends_on_authored_range()) {
        for rule in applicable {
            require_override(rule.value.as_str()?)?;
        }
    } else {
        let manifest = serde_json::json!({"name": parent, "version": release});
        let spec = rules
            .select(&manifest, name, range, Some("peerDependencies"))
            .ok()??;
        require_override(spec)?;
    }
    Some(ranges)
}

fn projected_key(
    peers: &mut peer::Merger<'_>,
    doc: &Value,
    key: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    config: &WorkspaceConfig,
) -> Option<String> {
    if schema::is_v13(doc) {
        if peers.context_identity(0, key, before, &BTreeMap::new())? != key {
            return None;
        }
        peers.context_identity(0, key, after, &BTreeMap::new())
    } else {
        peers.projected_identity([key; 2], [before; 2], after, config, doc)
    }
}

#[derive(Clone, Copy)]
enum Use<'a> {
    Root(&'a str, &'static str, &'a str),
    Edge(&'a str, &'static str, &'a str),
    Below(&'a str, &'a str),
}

struct Index<'a> {
    doc: &'a Value,
    base: &'a Value,
    providers: BTreeMap<&'a str, std::rc::Rc<[&'a str]>>,
    parents: HashMap<&'a str, Vec<Use<'a>>>,
}

type ParentUses<'a> = HashMap<&'a str, Vec<Use<'a>>>;

fn parent_uses<'a>(
    doc: &'a Value,
    wire: Option<&'a graph::PeerSelections>,
) -> Option<ParentUses<'a>> {
    let snapshots = graph::section(doc, "snapshots")?;
    let mut parents = HashMap::<_, Vec<_>>::new();
    let mut scratch = String::new();
    for (id, record) in graph::section(doc, "importers")? {
        for (group, alias, raw) in
            graph::references(record, PROJECT, "importers", id, true, &mut Vec::new())
        {
            if let Some(child) = resolved(doc, alias, raw, &mut scratch) {
                parents
                    .entry(child)
                    .or_default()
                    .push(Use::Root(id, group, alias));
            }
        }
    }
    for (parent, record) in snapshots {
        for (group, alias, raw) in graph::dep_edges(record) {
            if let Some(child) = resolved(doc, alias, raw.as_str()?, &mut scratch) {
                parents
                    .entry(child)
                    .or_default()
                    .push(Use::Edge(parent, group, alias));
            }
        }
        if let Some(table) = wire.and_then(|w| w.get(parent)) {
            for (alias, binding) in table {
                if let graph::PeerBinding::Below(raw) = binding
                    && let Some(child) = resolved(doc, alias, raw, &mut scratch)
                {
                    parents
                        .entry(child)
                        .or_default()
                        .push(Use::Below(parent, alias));
                }
            }
        }
    }
    Some(parents)
}

impl<'a> Index<'a> {
    fn new(
        doc: &'a Value,
        base: &'a Value,
        wire: Option<&'a graph::PeerSelections>,
    ) -> Option<Self> {
        let snapshots = graph::section(doc, "snapshots")?;
        let packages = graph::section(doc, "packages")?;
        // Most locks have no added registry release also present at another
        // version in the target. Avoid allocating the reverse index for them.
        let names: HashSet<_> = packages
            .keys()
            .filter(|k| base["packages"].get(k).is_none())
            .filter_map(|k| pin::package_parts(k).map(|(n, _)| n))
            .collect();
        if names.is_empty() {
            return None;
        }
        let patches = patch::index(doc);
        let mut existing = HashMap::<_, Vec<_>>::new();
        let mut added = Vec::new();
        for key in snapshots.keys().map(String::as_str) {
            let pkg = pin::package_key(key);
            let Some((name, version)) = pin::package_parts(pkg) else {
                continue;
            };
            if !names.contains(name)
                || version.parse::<node_semver::Version>().is_err()
                || !doc["packages"][pkg]["resolution"]["integrity"].is_string()
                || patch::desired_hash_with_index(key, doc, [doc; 4], Some(&patches)).ok()
                    != Some(patch::hash_in_key(key))
            {
                continue;
            }
            if base["snapshots"].get(key).is_some() {
                existing.entry(name).or_default().push(key);
            } else if base["packages"].get(pkg).is_none() {
                added.push((name, key));
            }
        }
        let existing: HashMap<_, std::rc::Rc<[_]>> = existing
            .into_iter()
            .map(|(name, keys)| (name, keys.into()))
            .collect();
        let providers: BTreeMap<_, _> = added
            .into_iter()
            .filter_map(|(name, k)| Some((k, existing.get(name)?.clone())))
            .collect();
        if providers.is_empty() {
            return None;
        }
        let parents = parent_uses(doc, wire)?;
        Some(Self {
            doc,
            base,
            providers,
            parents,
        })
    }

    fn consumers(
        &self,
        provider: &str,
        name: &str,
        lock: &Lockfile,
        peers: &mut peer::Merger<'_>,
    ) -> Option<BTreeSet<&'a str>> {
        let reference = pin::reference(name, provider);
        let mut consumers = BTreeSet::new();
        let mut required = false;
        for use_ in self.parents.get(provider)? {
            match *use_ {
                Use::Below(_, alias) if alias == name => (),
                Use::Edge(key, group, alias) if alias == name => {
                    let pkg = pin::package_key(key);
                    let package = &self.doc["packages"][pkg];
                    // The v13 wire role distinguishes a bound optional peer
                    // from an ordinary optional fallback of the same name.
                    let optional = package["peerDependenciesMeta"][name]["optional"] == true;
                    if (group != "dependencies"
                        && !(optional && lock.peer_selections(PROJECT).is_some()))
                        || !package["resolution"]["integrity"].is_string()
                        || package["peerDependencies"][name].as_str().is_none()
                        || pin::package_parts(pkg).is_none()
                        || self.base["snapshots"].get(key).is_some()
                        || lock.peer_selections(PROJECT).is_some_and(|w| {
                            w.get(key).and_then(|p| p.get(name))
                                != Some(&graph::PeerBinding::Direct)
                        })
                        || peers.binding_context(0, key, &BTreeMap::new())?.get(name)
                            != Some(&reference)
                    {
                        return None;
                    }
                    required |= !optional;
                    consumers.insert(key);
                }
                _ => return None,
            }
        }
        required.then_some(consumers)
    }

    // Two automatic peers can both have drifted. Changing either one alone
    // need not reproduce a target consumer key. Its historical instances can
    // still distinguish the peer they all loaded from another version merely
    // retained elsewhere as an ordinary dependency.
    fn historical_provider(
        &self,
        peers: &mut peer::Merger<'_>,
        name: &str,
        consumers: &BTreeSet<&str>,
        live: &HashSet<pin::SnapshotKey<&str>>,
    ) -> Option<&'a str> {
        let mut agreed = None;
        let mut scratch = String::new();
        for &consumer in consumers {
            let pkg = pin::package_key(consumer);
            if !graph::same_package(&self.doc["packages"][pkg], &self.base["packages"][pkg]) {
                return None;
            }
            let prior: Vec<_> = peers
                .locked_instances(1, pkg)
                .filter(|&key| {
                    patch::hash_in_key(key) == patch::hash_in_key(consumer) && live.contains(key)
                })
                .collect();
            if prior.is_empty() {
                return None;
            }
            for key in prior {
                let (group, raw) = graph::dependency(&self.base["snapshots"][key], name)?;
                let direct = if schema::is_v13(self.base) {
                    peers.selected_peers(1, key)?.direct(name) == Some(true)
                } else {
                    group == "dependencies"
                };
                if !direct {
                    return None;
                }
                let provider = resolved(self.base, name, raw, &mut scratch)?;
                let scope = peers.binding_context(1, key, &BTreeMap::new())?;
                if scope.get(name) != Some(&pin::reference(name, provider))
                    || agreed.is_some_and(|previous| previous != provider)
                {
                    return None;
                }
                agreed = Some(provider);
            }
        }
        agreed
    }

    fn admits_provider_scope(
        &self,
        peers: &mut peer::Merger<'_>,
        source: &str,
        destination: &str,
        consumers: &BTreeSet<&str>,
        rules: &Overrides<'_>,
        ownership: &mut graph::SourceOwnership<'a>,
    ) -> bool {
        let config = rules.configuration();
        let requirements = |k: &str| {
            graph::peer_names(
                self.doc,
                &self.doc["packages"][pin::package_key(k)],
                &self.doc["snapshots"][k],
            )
        };
        let Some((old, new)) = peers
            .recorded_bindings(0, source)
            .zip(peers.recorded_bindings(0, destination))
        else {
            return false;
        };
        let previous_names = requirements(source);
        let next_names = requirements(destination);
        let package = &self.doc["packages"][pin::package_key(destination)];
        let mut nested = Vec::new();
        let admitted = next_names.into_iter().all(|name| {
            let Some(pin) = new.get(name) else {
                return (previous_names.contains(name) && !old.contains_key(name))
                    || (package["peerDependenciesMeta"][name]["optional"] == true
                        && consumers.iter().all(|&key| {
                            witness::scope_admits(
                                self,
                                key,
                                name,
                                None,
                                config,
                                witness::Scope::Consumer,
                            )
                        }));
            };
            if old.get(name) == Some(pin) {
                return true;
            }
            // The provider's release changed. Its own automatic peer can
            // change with it if the target witnesses a valid binding and
            // no path supplies a competing runtime to the consumer.
            let Some(ranges) = peer_ranges(self.doc, rules, destination, name) else {
                return false;
            };
            let Some(version) = pin::package_key(pin).parse().ok() else {
                return false;
            };
            if !ranges.iter().all(|r| r.accepts(&version)) {
                return false;
            }
            // A nested identity distinguishes concrete providers of the same
            // release. A flattened, already installed owner can retain its own
            // recorded body when the incoming binding encodes that exact key.
            let flattened = config.resolution.lock.dedupe_peers
                && old.get(name).is_some_and(|prior| {
                    if pin::package_key(prior) != pin::package_key(pin) {
                        return false;
                    }
                    let mut alternate = (*new).clone();
                    alternate.insert(name.to_owned(), prior.clone());
                    projected_key(peers, self.doc, destination, &new, &alternate, config).as_deref()
                        == Some(destination)
                });
            if !flattened {
                let mut scratch = String::new();
                let bound = [source, destination].map(|k| {
                    resolved(
                        self.doc,
                        name,
                        self.direct_pin(peers, k, name)?,
                        &mut scratch,
                    )
                });
                if let [before, Some(after)] = bound
                    && before != Some(after)
                {
                    nested.push((before, after));
                }
            }
            consumers.iter().all(|&key| {
                witness::scope_admits(self, key, name, Some(pin), config, witness::Scope::Consumer)
                    && (flattened
                        || witness::conflicting_suppliers(
                            self,
                            key,
                            name,
                            pin,
                            config,
                            witness::Scope::Consumer,
                        )
                        .is_some_and(|blocked| blocked.is_empty()))
            })
        });
        admitted && self.preserves_nested_bindings(peers, source, nested, ownership, config)
    }

    fn direct_pin(&self, peers: &peer::Merger<'_>, key: &str, name: &str) -> Option<&'a str> {
        let package = &self.doc["packages"][pin::package_key(key)];
        if !graph::declares_peer(self.doc, package, name)
            || peers
                .selected_peers(0, key)
                .is_some_and(|roles| roles.direct(name) != Some(true))
        {
            return None;
        }
        graph::dependency(&self.doc["snapshots"][key], name).map(|(_, raw)| raw)
    }

    // An automatic provider can be resolved at the importer even if its
    // immediate consumer has a local copy of the same package. Preserve the
    // peers in that provider's own peer chain that actually used an importer pin.
    fn preserves_nested_bindings(
        &self,
        peers: &peer::Merger<'_>,
        source: &str,
        mut pending: Vec<(Option<&'a str>, &'a str)>,
        ownership: &mut graph::SourceOwnership<'a>,
        config: &WorkspaceConfig,
    ) -> bool {
        let mut displaced = BTreeMap::<&str, BTreeSet<&str>>::new();
        let mut introduced = BTreeMap::<&str, BTreeSet<Option<&str>>>::new();
        let mut seen = HashSet::new();
        let mut scratch = String::new();
        while let Some((a, b)) = pending.pop() {
            if !seen.insert((a, b)) {
                continue;
            }
            let package = &self.doc["packages"][pin::package_key(b)];
            for name in graph::direct_peer_names(self.doc, package, &self.doc["snapshots"][b]) {
                let new = self.direct_pin(peers, b, name);
                let Some(old) = a.and_then(|key| self.direct_pin(peers, key, name)) else {
                    // A dependency reached only through auto-installed peers receives
                    // a new peer from the importing project. Ordinary siblings inside
                    // the consumer of that chain do not supply it.
                    let after = new.and_then(|raw| resolved(self.doc, name, raw, &mut scratch));
                    introduced.entry(name).or_default().insert(after.or(new));
                    if let Some(child) = after {
                        pending.push((None, child));
                    }
                    continue;
                };
                if new == Some(old) {
                    continue;
                }
                let before = resolved(self.doc, name, old, &mut scratch);
                let after = new.and_then(|raw| resolved(self.doc, name, raw, &mut scratch));
                if let (Some(before), Some(after)) = (before, after) {
                    if before == after {
                        continue;
                    }
                    pending.push((Some(before), after));
                }
                displaced
                    .entry(name)
                    .or_default()
                    .insert(before.unwrap_or(old));
            }
        }
        if displaced.is_empty() && introduced.is_empty() {
            return true;
        }
        let names = displaced
            .keys()
            .chain(introduced.keys())
            .map(|&name| name.to_owned())
            .collect();
        let mut preserved = true;
        ownership.visit(&BTreeSet::from([source]), |_, id| {
            let scope = peer::peer_provider_subset(
                &self.doc["importers"],
                id,
                config.resolution.workspace_root_peers,
                &names,
            );
            preserved &= scope.iter().all(|(name, raw)| {
                let supplied = resolved(self.doc, name, raw, &mut scratch).unwrap_or(raw);
                !displaced
                    .get(name.as_str())
                    .is_some_and(|old| old.contains(supplied))
                    && introduced.get(name.as_str()).is_none_or(|needed| {
                        needed.iter().all(|&binding| binding == Some(supplied))
                    })
            });
        });
        preserved
    }
}

fn live_instances(doc: &Value) -> HashSet<pin::SnapshotKey<&str>> {
    graph::reachable_snapshots_from(doc, graph::section(doc, "importers").into_iter().flatten())
}

// A removed root declaration is no longer a workspace preference. Trace pins
// retained on the same importer aliases and child edges in both graphs.
fn retained_instances<'a>(doc: &'a Value, base: &Value) -> HashSet<&'a str> {
    let mut scratch = String::new();
    let mut pending = Vec::new();
    for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
        for (group, name, raw) in
            graph::references(importer, PROJECT, "importers", id, true, &mut Vec::new())
        {
            let old = base["importers"][id][group][name]["version"].as_str();
            let child = resolved(doc, name, raw, &mut scratch);
            if child == old.and_then(|r| resolved(base, name, r, &mut scratch)) {
                pending.extend(child);
            }
        }
    }
    let mut retained = HashSet::new();
    while let Some(key) = pending.pop() {
        if !retained.insert(key) {
            continue;
        }
        for (group, name, value) in graph::dep_edges(&doc["snapshots"][key]) {
            let old = base["snapshots"][key][group][name].as_str();
            let child = value
                .as_str()
                .and_then(|r| resolved(doc, name, r, &mut scratch));
            if child == old.and_then(|r| resolved(base, name, r, &mut scratch)) {
                pending.extend(child);
            }
        }
    }
    retained
}
