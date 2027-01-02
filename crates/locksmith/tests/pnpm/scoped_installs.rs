//! Differential merge, repair and convergence of independent workspace edits.
use super::{
    cfg,
    generated_installs::{
        compact_settings, native_install, recover_native, with_registry, write_workspace,
    },
    override_tie_break,
};
use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, LockfileError, ManifestChange, MergeContext,
    MergeTarget, OverrideTieBreak, RepairContext, converge, merge, repair,
};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path, process::Command};

#[path = "../support/graph/scopes.rs"]
mod scopes;
use scopes::{Scope, ScopedGraph};

/// pnpm 9 reads workspace overrides from the root manifest and peer settings from .npmrc.
fn prepare(dir: &Path, graph: &ScopedGraph, scopes: &[Scope], registry: &str, mut config: Value) {
    config["packages"] = json!(["apps/*"]);
    config["registry"] = registry.into();
    config["minimumReleaseAge"] = 0.into();
    config["hoist"] = false.into();
    let mut manifests = graph.manifests(scopes);
    manifests.get_mut(".").unwrap()["pnpm"]["overrides"] = config["overrides"].clone();
    write_workspace(dir, &manifests, &config);
    if super::pnpm_version().major() == 9 {
        let auto_install = graph.auto_install;
        let npmrc = format!(
            "hoist=false\ndedupe-peer-dependents=false\n\
             resolve-peers-from-workspace-root=false\nauto-install-peers={auto_install}\n"
        );
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
    }
}

type Observation = (String, Vec<String>, Option<String>);

/// For these acyclic fixtures every reachable release is fixed by the same
/// declarations, override and lexical peer providers in both installations.
/// Inspect complete records along the independently enumerated paths: equal
/// terminal releases alone do not identify equal nested peer instances.
fn assert_native_acyclic_graph(
    doc: &serde_json::Value,
    witness: &serde_json::Value,
    checks: &[Observation],
    operation: &str,
) {
    let mut reached = BTreeSet::new();
    for (id, path, _) in checks {
        let actual = scopes::trace_path(doc, id, path);
        let expected = scopes::trace_path(witness, id, path);
        assert_eq!(
            actual, expected,
            "{operation}: {id} -> {path:?}: full reference and group trace"
        );
        for (name, edge) in path.iter().zip(actual) {
            if let Some((_, reference)) = edge {
                let key = format!("{name}@{reference}");
                if reached.insert(key.clone()) {
                    assert_eq!(
                        doc["snapshots"][&key], witness["snapshots"][&key],
                        "{operation}: snapshot {key}"
                    );
                    // The generated registry references use a release followed
                    // only by peer suffixes (no aliases or source protocols).
                    let package = format!("{name}@{}", reference.split('(').next().unwrap());
                    assert_eq!(
                        doc["packages"][&package], witness["packages"][&package],
                        "{operation}: package {package}"
                    );
                }
            }
        }
    }
}

/// Resolve from each consumer's real module location, including re-entry into a peer cycle.
fn observe_node(dir: &Path, paths: &[Observation]) -> Vec<Option<String>> {
    let result = Command::new("node")
        .current_dir(dir)
        .args([
            "-e",
            r#"
        const { createRequire } = require('node:module');
        const { resolve } = require('node:path');
        const releases = JSON.parse(process.argv[1]).map(([workspace, path]) => {
            let load = createRequire(resolve(workspace, 'package.json'));
            for (const parent of path.slice(0, -1))
                load = createRequire(load.resolve(parent + '/package.json'));
            const name = path.at(-1);
            try {
                return load(name + '/package.json').version;
            } catch (error) {
                if (name !== 'accent' || error.code !== 'MODULE_NOT_FOUND') throw error;
                return null;
            }
        });
        console.log(JSON.stringify(releases));
    "#,
        ])
        .arg(serde_json::to_string(paths).unwrap())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

struct Workspace<'a> {
    root: &'a Path,
    graph: &'a ScopedGraph,
    registry: &'a str,
}

impl Workspace<'_> {
    fn fresh(&self, name: &str, layout: &[Scope]) -> Lockfile {
        let dir = self.root.join(name);
        prepare(
            &dir,
            self.graph,
            layout,
            self.registry,
            self.graph.configuration(),
        );
        native_install(&dir, &self.root.join("store"), self.registry, false)
    }

    fn witness(&self, layout: &[Scope]) -> (Lockfile, Vec<Observation>) {
        let native = self.fresh("witness", layout);
        let mut checks = self.graph.observations(layout, "1.2.0");
        let observed = observe_node(&self.root.join("witness"), &checks);
        let manifests = self.graph.manifests(layout);
        for ((importer, path, expected), installed) in checks.iter_mut().zip(observed) {
            // pnpm 9–11 flatten cyclic peer IDs. After crossing to the cycle partner,
            // Node can reach an enclosing host even when an ordinary layer shadows it.
            if super::pnpm_version().major() <= 11
                && path.iter().any(|name| name == "partner")
                && path.last().is_some_and(|name| name == "host")
                && installed != *expected
            {
                let installed = installed.expect("required host in an installed peer cycle");
                let valid = manifests[importer.as_str()]["dependencies"]["host"] == installed
                    || path
                        .iter()
                        .take_while(|name| name.starts_with("layer-"))
                        .filter_map(|name| name.strip_prefix("layer-")?.parse::<usize>().ok())
                        .filter_map(|layer| self.graph.shadow.get(layer).copied().flatten())
                        .any(|minor| installed == format!("1.{minor}.0"));
                assert!(
                    valid,
                    "{importer} -> {path:?}: host {installed} outside generated provider scopes"
                );
                *expected = Some(installed);
            } else {
                assert_eq!(
                    installed, *expected,
                    "{importer} -> {path:?} after a clean pnpm install"
                );
            }
        }
        self.graph
            .assert_declaration_groups(native.project().unwrap(), &checks);
        scopes::assert_observations(native.project().unwrap(), checks.clone());
        let recovered = recover_native(&native, &manifests, &cfg(&self.graph.configuration()));
        self.verify("recovered", &recovered, layout, &native, &checks);
        if let Some(config) = compact_settings(self.graph.configuration()) {
            // Resolve the same layout directly in v13. Compare peer identities
            // against this installation and node lookups against the same scopes.
            let dir = self.root.join("witness-v13");
            prepare(&dir, self.graph, layout, self.registry, config.clone());
            let compact = native_install(&dir, &self.root.join("store"), self.registry, false);
            assert_eq!(compact.project().unwrap()["lockfileVersion"], "13.0");
            let recovered = recover_native(&compact, &manifests, &cfg(&config));
            self.verify("recovered-v13", &recovered, layout, &compact, &checks);
        }
        (native, checks)
    }

    fn verify(
        &self,
        name: &str,
        lock: &Lockfile,
        layout: &[Scope],
        fresh: &Lockfile,
        checks: &[Observation],
    ) {
        let doc = lock.project().unwrap();
        self.graph.assert_declaration_groups(doc, checks);
        scopes::assert_observations(doc, checks.to_vec());
        assert_eq!(
            doc["importers"],
            fresh.project().unwrap()["importers"],
            "{name}: peer instance identity"
        );
        if !self.graph.cycle {
            assert_native_acyclic_graph(doc, fresh.project().unwrap(), checks, name);
        }
        let dir = self.root.join(name);
        prepare(
            &dir,
            self.graph,
            layout,
            self.registry,
            if doc["lockfileVersion"] == "13.0" {
                compact_settings(self.graph.configuration())
                    .unwrap_or_else(|| self.graph.configuration())
            } else {
                self.graph.configuration()
            },
        );
        let text = lock.to_yaml(FormatOptions::default()).unwrap();
        fs::write(dir.join("pnpm-lock.yaml"), &text).unwrap();
        native_install(&dir, &self.root.join("store"), self.registry, true);
        assert_eq!(
            fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap(),
            text
        );
        for ((importer, path, release), installed) in checks.iter().zip(observe_node(&dir, checks))
        {
            assert_eq!(installed, *release, "{name}: {importer} -> {path:?}");
        }
    }
}

fn converge_edits(
    graph: &ScopedGraph,
    old: &Lockfile,
    witness: &Lockfile,
    before: &[Scope],
    after: &[Scope],
) -> Lockfile {
    let previous = graph.manifests(before);
    let manifests = graph.manifests(after);
    let changes: Vec<_> = manifests
        .iter()
        .filter(|(id, m)| previous.get(*id) != Some(*m))
        .map(|(id, manifest)| ManifestChange {
            importer: id,
            before: previous.get(id),
            after: Some(manifest),
        })
        .collect();
    let config = cfg(&graph.configuration());
    converge(
        old,
        witness,
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap()
}

fn compare(graph: &ScopedGraph, initial_host: u8, initial_accent: u8) {
    let base = [
        Scope {
            host: initial_host,
            accent: Some(initial_accent),
        },
        Scope {
            host: (initial_host + 1) % 3,
            accent: None,
        },
    ];
    let mut ours = base;
    ours[0].host = (initial_host + 2) % 3;
    let mut theirs = base;
    theirs[1].accent = Some((initial_accent + 1) % 3);
    compare_layouts(graph, base, ours, theirs);
}

fn compare_layouts(graph: &ScopedGraph, base: [Scope; 2], ours: [Scope; 2], theirs: [Scope; 2]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let final_scopes = [ours[0], theirs[1]];
    with_registry(graph.registry(), root, |registry| {
        let workspace = Workspace {
            root,
            graph,
            registry,
        };
        let old = workspace.fresh("base", &base);
        let left = workspace.fresh("ours", &ours);
        let right = workspace.fresh("theirs", &theirs);
        let (witness, checks) = workspace.witness(&final_scopes);
        let configuration = cfg(&graph.configuration());
        let manifests = graph.manifests(&final_scopes);
        let patches = Default::default();
        let context = MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&configuration; 3],
            configuration: &configuration,
            patches: &patches,
            registry: None,
        };
        // Delete the reachable record. A clean install of w0 alone supplies its
        // exact body; reconstructing from that parent must preserve the separate w1 graph.
        let parent = workspace.fresh("repair-parent", &final_scopes[..1]);
        let mut damaged = witness.project().unwrap().clone();
        let reference = damaged["importers"]["apps/w0"]["dependencies"]["plugin"]["version"]
            .as_str()
            .unwrap();
        let key = format!("plugin@{reference}");
        let original = damaged["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&key)
            .unwrap();
        assert_eq!(parent.project().unwrap()["snapshots"][&key], original);
        let input = damaged.to_string();
        let context_for_repair = RepairContext {
            manifests: &manifests,
            configuration: &configuration,
            patches: &patches,
            parents: &[(&parent, &configuration)],
            registry: None,
            no_orphans: false,
        };
        let left_record = left.project().unwrap()["snapshots"].get(&key);
        let right_record = right.project().unwrap()["snapshots"].get(&key);
        if let (Some(a), Some(b)) = (left_record, right_record)
            && a != b
        {
            let parents = [(&left, &configuration), (&right, &configuration)];
            let result = repair(&input, &context_for_repair.with_parents(&parents));
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
                    if path == ["snapshots", key.as_str()]),
                "incompatible parents for {key}"
            );
        }
        let repaired = repair(&input, &context_for_repair).unwrap();
        // Here the single missing record has an exact parent witness. This
        // repair must restore the complete original graph even with cycles.
        for section in ["importers", "packages", "snapshots"] {
            assert_eq!(
                repaired.project().unwrap()[section],
                witness.project().unwrap()[section],
                "repair: {section}"
            );
        }
        workspace.verify("repaired", &repaired, &final_scopes, &witness, &checks);
        let converged = converge_edits(graph, &old, &witness, &base, &final_scopes);
        workspace.verify("converged", &converged, &final_scopes, &witness, &checks);
        let merged = merge(&old, &left, &right, Some(&context)).unwrap();
        workspace.verify("merged", &merged, &final_scopes, &witness, &checks);
    });
}

proptest! {
    #![proptest_config(ProptestConfig {cases:3, max_shrink_iters:8, ..ProptestConfig::default()})]
    #[test]
    #[ignore = "requires PNPM_BIN, Node and tar; uses a loopback npm registry"]
    fn independent_workspace_edits_match_installed_pnpm(
        initial_host in 0u8..3, initial_accent in 0u8..3,
        shadow in proptest::collection::vec(proptest::option::of(0u8..3), 1..=3),
        cycle in any::<bool>(), auto_install in any::<bool>(), reverse_overrides in any::<bool>()
    ){
        compare(&ScopedGraph { shadow, cycle, auto_install, reverse_overrides,
            last_override_wins: override_tie_break()==OverrideTieBreak::Last }, initial_host, initial_accent);
    }
}

#[test]
#[ignore = "requires PNPM_BIN, Node and tar; uses a loopback npm registry"]
fn acyclic_scoped_edits_match_complete_native_graph() {
    let graph = ScopedGraph {
        shadow: vec![None, Some(0)],
        cycle: false,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: override_tie_break() == OverrideTieBreak::Last,
    };
    let base = [
        Scope {
            host: 0,
            accent: Some(0),
        },
        Scope {
            host: 1,
            accent: Some(1),
        },
    ];
    // Unlike compare's added optional provider, this branch removes one
    // while another importer changes host. The same competing tool override
    // policy must survive along the exact ordinary and peer paths.
    let ours = [Scope { host: 2, ..base[0] }, base[1]];
    let theirs = [
        base[0],
        Scope {
            accent: None,
            ..base[1]
        },
    ];
    compare_layouts(&graph, base, ours, theirs);
}

#[test]
#[ignore = "requires PNPM_BIN, Node and tar; uses a loopback npm registry"]
fn cyclic_peer_reentry_uses_the_edited_workspace_provider() {
    let graph = ScopedGraph {
        shadow: vec![Some(1)],
        cycle: true,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: override_tie_break() == OverrideTieBreak::Last,
    };
    let base = [
        Scope {
            host: 0,
            accent: None,
        },
        Scope {
            host: 1,
            accent: Some(1),
        },
    ];
    let mut edited = base;
    edited[1] = Scope {
        host: 0,
        accent: Some(0),
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    with_registry(graph.registry(), root, |registry| {
        let workspace = Workspace {
            root,
            graph: &graph,
            registry,
        };
        let old = workspace.fresh("base", &base);
        let (witness, checks) = workspace.witness(&edited);
        let out = converge_edits(&graph, &old, &witness, &base, &edited);
        workspace.verify("converged", &out, &edited, &witness, &checks);
    });
}

#[test]
#[ignore = "requires PNPM_BIN, Node and tar; uses a loopback npm registry"]
fn branch_edits_retain_the_installed_cycle_edge_of_each_importer() {
    for auto_install in [false, true] {
        let graph = ScopedGraph {
            shadow: vec![Some(0)],
            cycle: true,
            auto_install,
            reverse_overrides: false,
            last_override_wins: override_tie_break() == OverrideTieBreak::Last,
        };
        compare(&graph, 0, 0);
    }
}

#[test]
#[ignore = "requires PNPM_BIN, Node and tar; uses a loopback npm registry"]
fn ordinary_sibling_that_shared_the_importer_instance_retains_its_host_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let packages = vec![
        json!({"name":"host","version":"1.0.0"}),
        json!({"name":"host","version":"1.1.0"}),
        json!({"name":"color","version":"1.0.0"}),
        json!({"name":"color","version":"1.1.0"}),
        json!({"name":"plugin","version":"1.0.0","peerDependencies":{"host":"*"}}),
        json!({"name":"bridge","version":"1.0.0","peerDependencies":{"color":"*","plugin":"*"}}),
        json!({"name":"observer","version":"1.0.0","peerDependencies":{"bridge":"*"}}),
        json!({"name":"layer","version":"1.0.0","dependencies":{
            "host":"^1.0.0","plugin":"1.0.0","bridge":"1.0.0","observer":"1.0.0"
        }}),
    ];
    with_registry(packages, root, |registry| {
        let manifest = |version: &str| {
            json!({"name":"root","version":"1.0.0","private":true,"dependencies":{
                "host":version,"color":version,"plugin":"1.0.0","layer":"1.0.0"
            }})
        };
        let old = manifest("1.0.0");
        let new = manifest("1.1.0");
        let store = root.join("store");
        let install = |directory: &Path, manifest: &serde_json::Value, pin_local: bool| {
            fs::create_dir_all(directory).unwrap();
            let mut manifest = manifest.clone();
            let mut config = json!({"packages":[],"registry":registry,"minimumReleaseAge":0,
                "autoInstallPeers":false,"dedupePeerDependents":false,"hoist":false});
            // Build a native lock that originally saw just host 1.0.0. The
            // temporary override selects it for the first install and is
            // removed before obtaining the baseline so the dependency is
            // again an ordinary compatible range lock.
            if pin_local {
                config["overrides"] = json!({"layer>host":"1.0.0"});
                manifest["pnpm"]["overrides"] = config["overrides"].clone();
            }
            fs::write(directory.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                directory.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&config).unwrap(),
            )
            .unwrap();
            if super::pnpm_version().major() == 9 {
                fs::write(
                    directory.join(".npmrc"),
                    "hoist=false\ndedupe-peer-dependents=false\nauto-install-peers=false\n",
                )
                .unwrap();
            }
            native_install(directory, &store, registry, false)
        };
        let baseline = root.join("baseline");
        install(&baseline, &old, true);
        let base = install(&baseline, &old, false);
        let fresh_dir = root.join("fresh");
        let fresh = install(&fresh_dir, &new, false);
        let paths: Vec<Observation> = [
            vec!["plugin", "host"],
            vec!["layer", "host"],
            vec!["layer", "plugin", "host"],
            vec!["layer", "bridge", "plugin", "host"],
            vec!["layer", "observer", "bridge", "plugin", "host"],
        ]
        .into_iter()
        .map(|path| {
            (
                ".".into(),
                path.into_iter().map(str::to_owned).collect(),
                None,
            )
        })
        .collect();
        assert_eq!(
            observe_node(&baseline, &paths),
            vec![Some("1.0.0".into()); paths.len()]
        );
        assert_eq!(
            observe_node(&fresh_dir, &paths),
            vec![Some("1.1.0".into()); paths.len()]
        );
        // Both independently installed graphs must actually share the
        // root and local plugin reference for this provider-origin scenario.
        for lock in [&base, &fresh] {
            let doc = lock.project().unwrap();
            let root_path = scopes::trace_path(doc, ".", &paths[0].1);
            let local_path = scopes::trace_path(doc, ".", &paths[2].1);
            assert_eq!(root_path[0], local_path[1]);
        }
        let out = converge(
            &base,
            &fresh,
            &[ManifestChange {
                importer: ".",
                before: Some(&old),
                after: Some(&new),
            }],
            Default::default(),
        )
        .unwrap();
        let expected: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, (id, path, _))| {
                (
                    id.clone(),
                    path.clone(),
                    Some(if i == 0 { "1.1.0" } else { "1.0.0" }.into()),
                )
            })
            .collect();
        for lock in [&base, &fresh, &out] {
            let layer_host = scopes::trace_path(lock.project().unwrap(), ".", &paths[1].1);
            assert_eq!(
                layer_host[1].map(|(group, _)| group),
                Some("dependencies"),
                "layer's host is a required ordinary dependency"
            );
        }
        scopes::assert_observations(out.project().unwrap(), expected.clone());
        let dir = root.join("converged");
        install(&dir, &new, false);
        let lock = out.to_yaml(FormatOptions::default()).unwrap();
        fs::write(dir.join("pnpm-lock.yaml"), &lock).unwrap();
        fs::remove_dir_all(dir.join("node_modules")).unwrap();
        native_install(&dir, &store, registry, true);
        assert_eq!(
            fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap(),
            lock
        );
        assert_eq!(
            observe_node(&dir, &expected),
            expected
                .iter()
                .map(|(_, _, v)| v.clone())
                .collect::<Vec<_>>()
        );
    });
}
