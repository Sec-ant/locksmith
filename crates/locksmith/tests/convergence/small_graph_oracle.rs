//! The edited workspace adds a plugin. An untouched workspace already has it.
//! Their host peers can coincide or differ. An offline solution must make one
//! global choice per package release and one binding per consumer instance.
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

    fn lock(&self) -> Lockfile {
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
        parse(doc)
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
    SITES.iter().enumerate().all(|(site, id)| {
        let plugin = installed.plugins[site].unwrap();
        let host = version(assignment.hosts[site]);
        let release = version(plugin);
        let key = format!("{release}(host@{host})");
        let roots = &doc["importers"][id]["dependencies"];
        roots["host"]["version"] == host
            && roots["plugin"]["version"] == key
            && roots["leaf"]["version"] == version(assignment.leaves[site])
            && doc["snapshots"][format!("plugin@{key}")] == json!({"dependencies":{"host":host}})
            && doc["packages"][format!("plugin@{release}")]["resolution"]["integrity"]
                == format!("sha512-plugin-{plugin}-{}", assignment.artifacts[plugin])
    })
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
