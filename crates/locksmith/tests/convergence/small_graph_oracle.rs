//! Exhaust small offline resolution domains and compare the public result with
//! the graphs admitted by their declarations and baseline retention criteria.
use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SITES: [&str; 2] = [".", "app"];

fn version(index: usize) -> String {
    format!("1.{index}.0")
}

fn manifest(host: usize, plugin: Option<usize>, leaf: Option<usize>) -> Value {
    let leaf = leaf.map_or_else(|| "^1.0.0".to_owned(), version);
    let mut value = json!({"dependencies":{"host":version(host),"leaf":leaf}});
    if let Some(p) = plugin {
        value["dependencies"]["plugin"] = version(p).into();
    }
    value
}

#[derive(Debug)]
struct Graph {
    hosts: [usize; 2],
    plugins: [Option<usize>; 2],
    leaves: [usize; 2],
    leaf_request: [Option<usize>; 2],
    // Which artifact was actually installed for each plugin release.
    artifacts: [usize; 2],
}

impl Graph {
    fn manifest(&self, site: usize) -> Value {
        manifest(
            self.hosts[site],
            self.plugins[site],
            self.leaf_request[site],
        )
    }

    fn document(&self) -> Value {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{},"packages":{},"snapshots":{}});
        for (index, site) in SITES.iter().enumerate() {
            let host = version(self.hosts[index]);
            doc["importers"][site]["dependencies"]["host"] =
                json!({"specifier":host,"version":host});
            doc["packages"][format!("host@{host}")] =
                json!({"resolution":{"integrity":format!("sha512-host-{host}")}});
            doc["snapshots"][format!("host@{host}")] = json!({});
            let leaf = version(self.leaves[index]);
            let declarations = self.manifest(index);
            doc["importers"][site]["dependencies"]["leaf"] =
                json!({"specifier":declarations["dependencies"]["leaf"],"version":leaf});
            doc["packages"][format!("leaf@{leaf}")] =
                json!({"resolution":{"integrity":format!("sha512-leaf-{leaf}")}});
            doc["snapshots"][format!("leaf@{leaf}")] = json!({});
            if let Some(p) = self.plugins[index] {
                let plugin = version(p);
                let instance = format!("{plugin}(host@{host})");
                doc["importers"][site]["dependencies"]["plugin"] =
                    json!({"specifier":plugin,"version":instance});
                doc["packages"][format!("plugin@{plugin}")] = json!({"resolution":{"integrity":format!("sha512-plugin-{p}-{}",self.artifacts[p])},"peerDependencies":{"host":"*"}});
                doc["snapshots"][format!("plugin@{instance}")] =
                    json!({"dependencies":{"host":host}});
            }
        }
        doc
    }

    fn lock(&self) -> Lockfile {
        parse(self.document())
    }
}

#[derive(Debug)]
struct Assignment {
    // An importer chooses a peer binding and the package table maps each release
    // to one artifact. Unused entries in this model carry no constraints.
    hosts: [usize; 2],
    leaves: [usize; 2],
    artifacts: [usize; 2],
}

fn solutions(original: &Graph, installed: &Graph, edited: usize) -> Vec<Assignment> {
    let mut solutions = Vec::new();
    let pairs = [[0, 0], [0, 1], [1, 0], [1, 1]];
    for hosts in pairs {
        for leaves in pairs {
            for artifacts in pairs {
                let assignment = Assignment {
                    hosts,
                    leaves,
                    artifacts,
                };
                let legal = (0..2).all(|site| {
                    // A new dependency uses its installed artifact. An unchanged
                    // workspace protects the artifact it already runs.
                    let source = if site == edited { installed } else { original };
                    let plugin = source.plugins[site].unwrap();
                    hosts[site] == source.hosts[site]
                        && artifacts[plugin] == source.artifacts[plugin]
                        && installed.leaf_request[site].is_none_or(|v| v == leaves[site])
                        && [original.leaves[site], installed.leaves[site]].contains(&leaves[site])
                });
                if legal {
                    solutions.push(assignment);
                }
            }
        }
    }
    // Among feasible assignments, converge retains the most compatible old leaf pins.
    let retained = |a: &Assignment| {
        (0..2)
            .filter(|&site| a.leaves[site] == original.leaves[site])
            .count()
    };
    if let Some(best) = solutions.iter().map(retained).max() {
        solutions.retain(|a| retained(a) == best);
    }
    solutions
}

fn observes(doc: &Value, installed: &Graph, assignment: &Assignment) -> bool {
    // The independently enumerated assignment determines every expected
    // importer, snapshot, and artifact, not only the plugin's peer binding.
    let expected = Graph {
        hosts: assignment.hosts,
        plugins: installed.plugins,
        leaves: assignment.leaves,
        leaf_request: installed.leaf_request,
        artifacts: assignment.artifacts,
    }
    .document();
    ["importers", "packages", "snapshots"]
        .into_iter()
        .all(|section| doc[section] == expected[section])
}

#[test]
fn local_edits_with_shared_snapshots_have_exactly_the_witnessed_solutions() {
    // Exhaust the two-workspace domain, including a real collision when both
    // snapshots have the same ID and a package collision across distinct IDs.
    for bits in 0usize..2048 {
        let [
            edited,
            root_host,
            app_host,
            existing_plugin,
            changed_host,
            new_plugin,
            first_artifact,
            second_artifact,
            root_leaf,
            app_leaf,
            narrow_leaf,
        ] = std::array::from_fn(|n| (bits >> n) & 1);
        let retained = 1 - edited;
        let mut old = Graph {
            hosts: [root_host, app_host],
            plugins: [None, None],
            leaves: [root_leaf, app_leaf],
            leaf_request: [None, None],
            artifacts: [0, 0],
        };
        old.plugins[retained] = Some(existing_plugin);
        let mut installed = Graph {
            hosts: old.hosts,
            plugins: old.plugins,
            leaves: old.leaves.map(|previous| 1 - previous),
            leaf_request: [None, None],
            artifacts: [first_artifact, second_artifact],
        };
        if narrow_leaf == 1 {
            installed.leaf_request[edited] = Some(installed.leaves[edited]);
        }
        installed.hosts[edited] = changed_host;
        installed.plugins[edited] = Some(new_plugin);
        let manifests: BTreeMap<_, _> = SITES
            .iter()
            .enumerate()
            .map(|(i, id)| (id.to_string(), installed.manifest(i)))
            .collect();
        let before = old.manifest(edited);
        let edits = [change(SITES[edited], &before, &manifests[SITES[edited]])];
        let config = WorkspaceConfig::default();
        let options = ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        };
        let base = old.lock();
        let candidate = installed.lock();
        let previous = SITES
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id.to_owned(), old.manifest(i)))
            .collect();
        for (lock, workspace) in [(&base, &previous), (&candidate, &manifests)] {
            lock.validate_workspace(
                workspace,
                &Default::default(),
                &config,
                &Default::default(),
                Default::default(),
                |_| Ok(None),
            )
            .unwrap();
        }
        let answers = solutions(&old, &installed, edited);
        match converge(&base, &candidate, &edits, options) {
            Ok(out) => {
                assert!(
                    answers
                        .iter()
                        .any(|a| observes(out.project().unwrap(), &installed, a)),
                    "case {bits}: {:?} vs {:?}",
                    answers,
                    out.project()
                );
                out.validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &Default::default(),
                    locksmith::ValidateOptions {
                        no_orphans: true,
                        ..Default::default()
                    },
                    |_| Ok(None),
                )
                .unwrap();
            }
            Err(error) => {
                assert!(
                    answers.is_empty(),
                    "case {bits}: witnessed {answers:?} but got {error}"
                );
                let release = format!("plugin@{}", version(installed.plugins[edited].unwrap()));
                assert!(
                    matches!(&error, LockfileError::Conflicts(conflicts) if conflicts.iter().any(|c| c.path == ["packages", &release])),
                    "case {bits}: {error}"
                );
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Supply {
    Automatic,
    SuiteAdapter,
    ImporterAdapter,
    ImporterRuntime,
}

#[derive(Debug)]
struct Subtree {
    supply: Supply,
    consumer_ranges: [&'static str; 2],
    // Runtime peer declarations of adapter@1 and adapter@2, respectively.
    runtime_ranges: [Option<&'static str>; 2],
}

impl Subtree {
    fn admits(&self, adapter: u8, runtime: u8) -> bool {
        // This registry has two releases per provider. Its declarations use
        // only exact versions and '*', which can be checked without a resolver.
        let accepts = |range: &str, release: u8| range == "*" || range == format!("{release}.0.0");
        let keeps_explicit = match self.supply {
            Supply::Automatic => true,
            Supply::SuiteAdapter | Supply::ImporterAdapter => adapter == 2,
            Supply::ImporterRuntime => runtime == 2,
        };
        keeps_explicit
            && self
                .consumer_ranges
                .iter()
                .all(|range| accepts(range, adapter))
            && self.runtime_ranges[usize::from(adapter - 1)]
                .is_none_or(|range| accepts(range, runtime))
    }

    fn manifest(&self) -> Value {
        let mut feature = json!({"dependencies":{"suite":"1.0.0"}});
        match self.supply {
            Supply::ImporterAdapter => feature["dependencies"]["adapter"] = "2.0.0".into(),
            Supply::ImporterRuntime => feature["dependencies"]["runtime"] = "2.0.0".into(),
            _ => (),
        }
        feature
    }

    fn add_adapter(&self, snapshots: &mut Value, release: u8, runtime: &str) -> String {
        if self.runtime_ranges[usize::from(release - 1)].is_none() {
            let adapter = format!("{release}.0.0");
            snapshots[format!("adapter@{adapter}")] = json!({});
            return adapter;
        }
        let adapter = format!("{release}.0.0(runtime@{runtime})");
        snapshots[format!("adapter@{adapter}")] = json!({"dependencies":{"runtime":runtime}});
        snapshots[format!("runtime@{runtime}")] = json!({});
        adapter
    }

    // In pnpm v9 lockfiles each consumer's nested suffix records its concrete
    // adapter, including that adapter's runtime. A suite supplying the adapter
    // itself inherits only the runtime peer. Installing feature first and then
    // adding stable yields the two-version input even for unrestricted ranges.
    fn document(&self, feature: Option<(u8, u8)>) -> Value {
        let mut importers = json!({
            ".":{}, "feature":{},
            "stable":{"dependencies":{"anchor":{"specifier":"1.0.0","version":"1.0.0"}}}
        });
        let mut snapshots = json!({"runtime@1.0.0":{}});
        let baseline_adapter = self.add_adapter(&mut snapshots, 1, "1.0.0");
        snapshots["anchor@1.0.0"] =
            json!({"dependencies":{"adapter":baseline_adapter,"runtime":"1.0.0"}});
        if let Some((release, runtime)) = feature {
            let runtime = format!("{runtime}.0.0");
            let adapter = self.add_adapter(&mut snapshots, release, &runtime);
            let consumer = format!("1.0.0(adapter@{adapter})");
            let mut suite = json!({"dependencies":{"reader":consumer,"writer":consumer}});
            let suite_pin = if self.supply == Supply::SuiteAdapter {
                suite["dependencies"]["adapter"] = adapter.clone().into();
                if self.runtime_ranges[usize::from(release - 1)].is_some() {
                    suite["transitivePeerDependencies"] = json!(["runtime"]);
                    format!("1.0.0(runtime@{runtime})")
                } else {
                    "1.0.0".to_owned()
                }
            } else {
                suite["transitivePeerDependencies"] = json!(["adapter"]);
                consumer.clone()
            };
            let deps = &mut importers["feature"]["dependencies"];
            deps["suite"] = json!({"specifier":"1.0.0","version":suite_pin});
            if self.supply == Supply::ImporterAdapter {
                deps["adapter"] = json!({"specifier":"2.0.0","version":adapter});
            }
            if self.supply == Supply::ImporterRuntime {
                deps["runtime"] = json!({"specifier":"2.0.0","version":"2.0.0"});
                snapshots["runtime@2.0.0"] = json!({});
            }
            snapshots[format!("suite@{suite_pin}")] = suite;
            for name in ["reader", "writer"] {
                snapshots[format!("{name}@{consumer}")] =
                    json!({"dependencies":{"adapter":adapter}});
            }
        }
        let mut doc = super::lock(importers, snapshots).project().unwrap().clone();
        doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        let packages = &mut doc["packages"];
        for (release, range) in (1..=2).zip(self.runtime_ranges) {
            if let (Some(record), Some(range)) =
                (packages.get_mut(format!("adapter@{release}.0.0")), range)
            {
                record["peerDependencies"] = json!({"runtime":range});
            }
        }
        if feature.is_some() {
            for (name, range) in ["reader", "writer"].into_iter().zip(self.consumer_ranges) {
                packages[format!("{name}@1.0.0")]["peerDependencies"] = json!({"adapter":range});
            }
        }
        doc
    }

    fn check_minimum(&self) {
        let baseline = self.document(None);
        let mut legal = Vec::new();
        for adapter in 1..=2 {
            for runtime in 1..=2 {
                if self.admits(adapter, runtime) {
                    let doc = self.document(Some((adapter, runtime)));
                    let added = doc["snapshots"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .filter(|key| baseline["snapshots"].get(*key).is_none())
                        .count();
                    legal.push((added, (adapter, runtime), doc));
                }
            }
        }
        let minimum = legal.iter().map(|(cost, _, _)| *cost).min().unwrap();
        let base = parse(baseline);
        let installed = parse(self.document(Some((2, 2))));
        let before = json!({});
        let after = self.manifest();
        let changes = [change("feature", &before, &after)];
        let config = WorkspaceConfig::default();
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let result = converge(&base, &installed, &changes, options).unwrap();
        let actual = result.project().unwrap();
        assert!(
            legal
                .iter()
                .any(|(cost, _, doc)| *cost == minimum && actual == doc),
            "{self:?}: expected {:?} with {minimum} additional snapshots, got {:?}",
            legal
                .iter()
                .filter(|(cost, _, _)| *cost == minimum)
                .map(|(_, pins, _)| pins)
                .collect::<Vec<_>>(),
            actual["snapshots"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>()
        );
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result),
            "{self:?}: second convergence changed the minimum"
        );
    }
}

#[test]
fn a_new_subtree_uses_the_minimum_number_of_added_peer_snapshots() {
    for new_runtime in ["*", "2.0.0"] {
        for supply in [
            Supply::Automatic,
            Supply::SuiteAdapter,
            Supply::ImporterAdapter,
        ] {
            for consumer_ranges in [
                ["*", "*"],
                ["*", "2.0.0"],
                ["2.0.0", "*"],
                ["2.0.0", "2.0.0"],
            ] {
                Subtree {
                    supply,
                    consumer_ranges,
                    runtime_ranges: [Some("1.0.0"), Some(new_runtime)],
                }
                .check_minimum();
            }
        }
        // The new adapter release introduced a peer of its own. Choosing the
        // old adapter removes that requirement from the edited subtree.
        Subtree {
            supply: Supply::Automatic,
            consumer_ranges: ["*", "*"],
            runtime_ranges: [None, Some(new_runtime)],
        }
        .check_minimum();
    }
    // Reusing the baseline release introduces its runtime peer. The feature
    // can accept that runtime only when its own importer permits it.
    for supply in [Supply::Automatic, Supply::ImporterRuntime] {
        Subtree {
            supply,
            consumer_ranges: ["*", "*"],
            runtime_ranges: [Some("1.0.0"), None],
        }
        .check_minimum();
    }
}

/// A provider release is always available, but its plugin context may be
/// missing. Enumerate *whole assignments* and minimize the number of new
/// plugin instances before applying the documented version preference.
#[test]
fn stable_assignments_minimize_new_instances_across_every_installation_history() {
    use locksmith::{ConvergeStrategy, Convergence};
    let host = ["1.0.0", "1.1.0", "1.2.0"];
    let before = json!({"dependencies":{"host":"0.9.0","plugin":"1.0.0"}});
    let after = json!({"dependencies":{"host":"^1","plugin":"1.0.0"}});
    let edits = [change("editor", &before, &after)];
    for mask in 1u8..8 {
        let witnessed = |i: usize| mask & (1 << i) != 0;
        let make = |chosen: Option<usize>| {
            let mut doc = json!({"lockfileVersion":"9.0","importers":{},"packages":{
                "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"*"}}
            },"snapshots":{}});
            for (i, id) in ["b", "c", "d", "editor"].into_iter().enumerate() {
                let pin = if id == "editor" {
                    chosen.map_or("0.9.0", |j| host[j])
                } else {
                    host[i]
                };
                let range = if id == "editor" && chosen.is_some() {
                    "^1"
                } else {
                    pin
                };
                let mut deps = json!({"host":{"specifier":range,"version":pin}});
                doc["packages"][format!("host@{pin}")] =
                    json!({"resolution":{"integrity":format!("sha512-v{pin}")}});
                doc["snapshots"][format!("host@{pin}")] = json!({});
                if id == "editor" || witnessed(i) {
                    let instance = format!("1.0.0(host@{pin})");
                    deps["plugin"] = json!({"specifier":"1.0.0","version":instance});
                    doc["snapshots"][format!("plugin@{instance}")] =
                        json!({"dependencies":{"host":pin}});
                }
                doc["importers"][id] = json!({"dependencies":deps});
            }
            parse(doc)
        };
        let base = make(None);
        let winner = (0..host.len()).filter(|&i| witnessed(i)).max().unwrap();
        for installed in 0..host.len() {
            let output =
                Convergence::new(&base, &make(Some(installed)), &edits, Default::default())
                    .strategy(ConvergeStrategy::Stable)
                    .resolve()
                    .unwrap();
            let graph = output.project().unwrap();
            let deps = &graph["importers"]["editor"]["dependencies"];
            assert_eq!(
                deps["host"]["version"], host[winner],
                "mask {mask}, installed {installed}"
            );
            let key = format!("plugin@{}", deps["plugin"]["version"].as_str().unwrap());
            assert_eq!(
                graph["snapshots"][key]["dependencies"]["host"],
                host[winner]
            );
            assert!(output.documents_equal(&make(Some(winner))));
        }
    }
}
