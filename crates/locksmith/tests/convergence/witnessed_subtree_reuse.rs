mod branched_peer_pairs;
mod flattened_engine;
mod historical_preference;
mod importer_aliases;
mod joint_auto_peers;
mod linked_directories;
mod newly_required_peers;
mod projected_ancestors;
mod recorded_peer_pairs;
mod required_descendants;
mod retired_instances;
mod supplied_peer_child;

use super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, ValidateOptions, converge};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BASE: &str = "1.0.0";
const ADDED: &str = "2.0.0";

// The suite inherits host through plugin. Its direct renderer peer has the
// same release on both paths, but renderer itself loads a different engine.
// pnpm dedupePeers puts only the renderer release in the suite's identity.
fn suite(host: &str, hashed: bool) -> String {
    let peers = format!("host@{host})(renderer@{BASE}");
    if hashed {
        let digest = format!("{:x}", Sha256::digest(peers.as_bytes()));
        format!("{BASE}({})", &digest[..32])
    } else {
        format!("{BASE}({peers})")
    }
}

fn renderer(engine: &str) -> String {
    format!("{BASE}(engine@{engine})")
}

fn pin(specifier: &str, version: &str) -> Value {
    json!({"specifier":specifier,"version":version})
}

fn branch(added: bool, hashed: bool) -> Value {
    let mut importers = json!({".":{},"stable":{},"feature":{},
        "tools":{"dependencies":{"engine":pin(ADDED, ADDED)}}});
    let mut snapshots = json!({"engine@2.0.0":{}});
    for (id, version) in [("stable", BASE), ("feature", ADDED)] {
        if id == "feature" && !added {
            continue;
        }
        let suite = suite(version, hashed);
        let plugin = format!("{BASE}(host@{version})");
        let renderer = renderer(version);
        importers[id]["dependencies"]["suite"] = pin(BASE, &suite);
        if id == "stable" {
            importers[id]["dependencies"]["renderer"] = pin(BASE, &renderer);
        }
        snapshots[format!("suite@{suite}")] = json!({
            "dependencies":{"plugin":plugin,"renderer":renderer},
            "transitivePeerDependencies":["host"]
        });
        snapshots[format!("plugin@{plugin}")] = json!({"dependencies":{"host":version}});
        snapshots[format!("renderer@{renderer}")] = json!({"dependencies":{"engine":version}});
        snapshots[format!("host@{version}")] = json!({});
        snapshots[format!("engine@{version}")] = json!({});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["packages"]["suite@1.0.0"]["peerDependencies"] = json!({"renderer":"1"});
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"]["renderer@1.0.0"]["peerDependencies"] = json!({"engine":"*"});
    doc["settings"] =
        json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
    if hashed {
        // The host-only and engine-only contexts remain below this limit.
        doc["settings"]["peersSuffixMaxLength"] = 18.into();
    }
    doc
}

fn manifest(doc: &Value, id: &str) -> Value {
    let mut manifest = json!({});
    for (alias, pin) in doc["importers"][id]["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
    {
        manifest["dependencies"][alias] = pin["specifier"].clone();
    }
    manifest
}

fn installed_graph(base: &Value, candidate: &Value) -> Lockfile {
    installed_workspaces(base, candidate, &["feature"])
}

fn installed_workspaces(base: &Value, candidate: &Value, workspaces: &[&str]) -> Lockfile {
    installed_locks(&parse(base.clone()), &parse(candidate.clone()), workspaces)
}

fn installed_locks(target: &Lockfile, input: &Lockfile, workspaces: &[&str]) -> Lockfile {
    let (base, candidate) = (target.project().unwrap(), input.project().unwrap());
    let manifests: Vec<_> = workspaces
        .iter()
        .map(|&id| (id, manifest(base, id), manifest(candidate, id)))
        .collect();
    let changes: Vec<_> = manifests
        .iter()
        .map(|(id, before, after)| change(id, before, after))
        .collect();
    let validate = ValidateOptions {
        no_orphans: true,
        ..Default::default()
    };
    target.validate(validate).unwrap();
    input.validate(validate).unwrap();
    let options = ConvergeOptions {
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(target, input, &changes, options).unwrap();
    let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
    parsed.validate(validate).unwrap();
    assert!(parsed.documents_equal(&result));
    let again = converge(target, &parsed, &changes, options).unwrap();
    assert!(again.documents_equal(&parsed));
    parsed
}

fn suite_bindings<'a>(doc: &'a Value, project: &str) -> (&'a Value, &'a Value) {
    let suite = doc["importers"][project]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    child_bindings(doc, suite)
}

fn child_bindings<'a>(doc: &'a Value, suite: &str) -> (&'a Value, &'a Value) {
    let children = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
    let plugin = children["plugin"].as_str().unwrap();
    let renderer = children["renderer"].as_str().unwrap();
    (
        &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"],
        &doc["snapshots"][format!("renderer@{renderer}")]["dependencies"]["engine"],
    )
}

#[derive(Debug, Clone, Copy)]
enum SuppliedBy {
    Importer,
    ImporterAlias,
    WorkspaceRoot,
    OrdinarySibling,
    OrdinaryAlias,
}

#[test]
fn a_flattened_suite_can_reuse_the_complete_locked_renderer_and_its_engine() {
    for hashed in [false, true] {
        let target = branch(false, hashed);
        let candidate = branch(true, hashed);
        let output = installed_graph(&target, &candidate);
        let doc = output.project().unwrap();
        for id in ["stable", "feature"] {
            let (host, engine) = suite_bindings(doc, id);
            assert_eq!(host, BASE, "hashed={hashed}, {id}");
            assert_eq!(engine, BASE, "hashed={hashed}, {id}");
            assert_eq!(
                doc["importers"][id]["dependencies"]["suite"]["version"],
                suite(BASE, hashed)
            );
        }
        assert_eq!(doc["snapshots"], target["snapshots"]);
        assert_eq!(doc["packages"], target["packages"]);
    }
}

#[test]
fn a_suite_upgrade_can_reuse_the_renderer_still_supplied_by_its_importer() {
    let mut target = branch(false, false);
    let mut installed = branch(true, false);
    let stable = suite(BASE, false);
    let previous = stable.replacen(BASE, "0.9.0", 1);
    target["packages"]["suite@0.9.0"] = target["packages"]["suite@1.0.0"].clone();
    target["snapshots"][format!("suite@{previous}")] =
        target["snapshots"][format!("suite@{stable}")].clone();
    target["importers"]["feature"]["dependencies"] =
        json!({"suite":pin("0.9.0",&previous),"host":pin(BASE,BASE)});
    for doc in [&mut target, &mut installed] {
        let feature = &mut doc["importers"]["feature"]["dependencies"];
        feature["renderer"] = pin(BASE, &renderer(BASE));
        feature["engine"] = pin(BASE, BASE);
    }
    let result = installed_graph(&target, &installed);
    let doc = result.project().unwrap();
    let feature = &doc["importers"]["feature"]["dependencies"];
    assert_eq!(feature["suite"]["version"], stable);
    let edges = &doc["snapshots"][format!("suite@{stable}")]["dependencies"];
    assert_eq!(edges["renderer"], feature["renderer"]["version"]);
    assert_eq!(
        suite_bindings(doc, "feature"),
        suite_bindings(doc, "stable")
    );
}

#[test]
fn reusing_a_locked_renderer_cannot_introduce_a_required_linux_only_descendant() {
    for (group, expected_engine) in [("dependencies", ADDED), ("optionalDependencies", BASE)] {
        let mut target = branch(false, false);
        let mut candidate = branch(true, false);
        for doc in [&mut target, &mut candidate] {
            doc["packages"]["native@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-native"},"os":["linux"]});
            doc["snapshots"]["native@1.0.0"] = json!({});
            doc["snapshots"]["engine@1.0.0"][group]["native"] = BASE.into();
        }
        let output = installed_graph(&target, &candidate);
        let doc = output.project().unwrap();
        let (host, engine) = suite_bindings(doc, "feature");
        assert_eq!(engine, expected_engine, "{group}");
        assert_eq!(
            host, expected_engine,
            "the two suites have a single flattened identity per host"
        );
        assert_eq!(doc["snapshots"]["engine@1.0.0"][group]["native"], BASE);
    }
}

#[test]
fn an_ordinary_engine_in_the_suite_and_its_renderers_own_engine_can_be_distinct() {
    let mut target = branch(false, false);
    let mut candidate = branch(true, false);
    for doc in [&mut target, &mut candidate] {
        for (key, body) in doc["snapshots"].as_object_mut().unwrap() {
            if key.starts_with("suite@") {
                body["dependencies"]["engine"] = ADDED.into();
            }
        }
    }
    // The stable suite already loads engine@2 itself and a renderer that
    // privately loads engine@1. A new caller can reuse both of these edges.
    let output = installed_graph(&target, &candidate);
    let doc = output.project().unwrap();
    let (host, renderer_engine) = suite_bindings(doc, "feature");
    assert_eq!(host, BASE);
    assert_eq!(renderer_engine, BASE);
    assert_eq!(
        doc["snapshots"][format!("suite@{}", suite(BASE, false))]["dependencies"]["engine"],
        ADDED
    );
    assert_eq!(doc["snapshots"], target["snapshots"]);
}

#[test]
fn a_flattened_suite_must_keep_an_explicit_renderer_instance() {
    for (supplied, hashed) in [
        (SuppliedBy::Importer, false),
        (SuppliedBy::Importer, true),
        (SuppliedBy::ImporterAlias, false),
        (SuppliedBy::WorkspaceRoot, false),
        (SuppliedBy::OrdinarySibling, false),
        (SuppliedBy::OrdinaryAlias, false),
    ] {
        let mut target = branch(false, hashed);
        let mut candidate = branch(true, hashed);
        let provider = renderer(ADDED);
        match supplied {
            SuppliedBy::Importer => {
                candidate["importers"]["feature"]["dependencies"]["renderer"] =
                    pin(BASE, &provider);
            }
            SuppliedBy::ImporterAlias => {
                candidate["importers"]["feature"]["dependencies"]["paint"] =
                    pin("npm:renderer@1.0.0", &format!("renderer@{provider}"));
            }
            SuppliedBy::WorkspaceRoot => {
                // The stable importer supplies its own renderer, closer than the root.
                let key = format!("renderer@{provider}");
                target["snapshots"][&key] = candidate["snapshots"][&key].clone();
                for doc in [&mut target, &mut candidate] {
                    doc["importers"]["."]["dependencies"]["renderer"] = pin(BASE, &provider);
                }
            }
            SuppliedBy::OrdinarySibling | SuppliedBy::OrdinaryAlias => {
                let (bundle, name, dependency, inherited) = match supplied {
                    SuppliedBy::OrdinaryAlias => (
                        suite(ADDED, false),
                        "drawing-kit",
                        format!("renderer@{provider}"),
                        json!(["host", "renderer"]),
                    ),
                    _ => (
                        format!("{BASE}(host@{ADDED})"),
                        "renderer",
                        provider.clone(),
                        json!(["host"]),
                    ),
                };
                candidate["importers"]["feature"]["dependencies"] =
                    json!({"bundle":pin(BASE, &bundle)});
                candidate["packages"]["bundle@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-bundle"}});
                candidate["snapshots"][format!("bundle@{bundle}")] = json!({
                    "dependencies":{"engine":ADDED,name:dependency,"suite":suite(ADDED, hashed)},
                    "transitivePeerDependencies":inherited
                });
            }
        }
        let output = installed_graph(&target, &candidate);
        let doc = output.project().unwrap();
        let (_, stable_engine) = suite_bindings(doc, "stable");
        let feature = &doc["importers"]["feature"]["dependencies"];
        let selected = if let Some(bundle) = feature["bundle"]["version"].as_str() {
            &doc["snapshots"][format!("bundle@{bundle}")]["dependencies"]["suite"]
        } else {
            &feature["suite"]["version"]
        };
        let selected = selected.as_str().unwrap();
        let (_, feature_engine) = child_bindings(doc, selected);
        assert_eq!(stable_engine, BASE);
        assert_eq!(feature_engine, ADDED, "{supplied:?} hashed={hashed}");
        assert_eq!(
            doc["snapshots"][format!("suite@{selected}")]["dependencies"]["renderer"],
            provider
        );
    }
}

// The shell itself has a flattened suite peer. Its locked record already
// selected a suite with an optional style peer, while the fresh shell selected
// a suite without style. Both use the renderer provided by the shell.
fn shell_branch(added: bool, direct_suite: bool) -> Value {
    let mut doc = branch(added, false);
    // Only the unstyled target suite loads the Linux-only engine. The shell
    // selects the portable styled suite, so that restriction applies only if
    // the unstyled suite is independently reachable.
    doc["packages"]["engine@1.0.0"]["os"] = json!(["linux"]);
    doc["packages"]["suite@1.0.0"]["peerDependencies"]["style"] = "*".into();
    doc["packages"]["suite@1.0.0"]["peerDependenciesMeta"] = json!({"style":{"optional":true}});
    doc["packages"]["style@1.0.0"] = json!({"resolution":{"integrity":"sha512-style"}});
    doc["packages"]["shell@1.0.0"] = json!({"resolution":{"integrity":"sha512-shell"},
        "peerDependencies":{"suite":"1"}});
    doc["snapshots"]["style@1.0.0"] = json!({});
    doc["snapshots"][format!("renderer@{}", renderer(ADDED))] =
        json!({"dependencies":{"engine":ADDED}});
    let styled = format!("{}(style@{BASE})", suite(BASE, false));
    doc["snapshots"][format!("suite@{styled}")] = json!({
        "dependencies":{"plugin":format!("{BASE}(host@{BASE})"),"renderer":renderer(ADDED),"style":BASE},
        "transitivePeerDependencies":["host"]
    });
    for (project, host, suite_pin) in [
        ("profile", BASE, styled),
        ("feature", ADDED, suite(ADDED, false)),
    ] {
        if project == "feature" && !added {
            continue;
        }
        let shell = format!("{BASE}(host@{host})(suite@{BASE})");
        doc["snapshots"][format!("shell@{shell}")] = json!({
            "dependencies":{"engine":ADDED,"plugin":format!("{BASE}(host@{host})"),"renderer":renderer(ADDED),"suite":suite_pin},
            "transitivePeerDependencies":["host"]
        });
        doc["importers"][project]["dependencies"] = json!({"shell":pin(BASE, &shell)});
        if project == "feature" && direct_suite {
            doc["importers"][project]["dependencies"]["suite"] = pin(BASE, &suite_pin);
            doc["importers"][project]["dependencies"]["renderer"] = pin(BASE, &renderer(ADDED));
        }
    }
    doc
}

#[test]
fn a_locked_shell_can_cut_a_subtree_but_a_second_importer_edge_keeps_it_live() {
    let target = shell_branch(false, false);
    for direct in [false, true] {
        let candidate = shell_branch(true, direct);
        let output = installed_graph(&target, &candidate);
        let doc = output.project().unwrap();
        let feature = &doc["importers"]["feature"]["dependencies"];
        let shell = feature["shell"]["version"].as_str().unwrap();
        let children = &doc["snapshots"][format!("shell@{shell}")]["dependencies"];
        let suite = children["suite"].as_str().unwrap();
        let (host, engine) = child_bindings(doc, suite);
        assert_eq!(engine, ADDED);
        if direct {
            let (_, engine) = suite_bindings(doc, "feature");
            assert_eq!(
                engine, ADDED,
                "the independently reachable suite uses the explicit renderer"
            );
        } else {
            assert_eq!(host, BASE);
            assert_eq!(
                doc["snapshots"][format!("suite@{suite}")]["dependencies"]["style"],
                BASE
            );
            assert_eq!(doc["snapshots"], target["snapshots"]);
        }
    }
}

#[test]
fn the_renderer_supplied_above_an_ordinary_dependency_cycle_reaches_its_suite() {
    let target = branch(false, false);
    for explicit in [false, true] {
        let mut candidate = branch(true, false);
        let context = suite(ADDED, false);
        let feature = &mut candidate["importers"]["feature"]["dependencies"];
        *feature = json!({"bridge":pin(BASE, &context)});
        if explicit {
            feature["renderer"] = pin(BASE, &renderer(ADDED));
        }
        for (name, dependencies) in [
            ("bridge", json!({"relay":context})),
            ("relay", json!({"bridge":context,"suite":context})),
        ] {
            candidate["packages"][format!("{name}@{BASE}")] =
                json!({"resolution":{"integrity":format!("sha512-{name}")}});
            candidate["snapshots"][format!("{name}@{context}")] = json!({"dependencies":dependencies,"transitivePeerDependencies":["host","renderer"]});
        }
        let result = installed_graph(&target, &candidate);
        let doc = result.project().unwrap();
        let feature = &doc["importers"]["feature"]["dependencies"];
        let bridge = feature["bridge"]["version"].as_str().unwrap();
        let relay = doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["relay"]
            .as_str()
            .unwrap();
        let links = &doc["snapshots"][format!("relay@{relay}")]["dependencies"];
        assert_eq!(links["bridge"], bridge);
        let (host, engine) = child_bindings(doc, links["suite"].as_str().unwrap());
        if explicit {
            assert_eq!(engine, ADDED);
        } else {
            assert_eq!(engine, BASE);
            assert_eq!(host, BASE);
            assert!(
                !doc["packages"]
                    .as_object()
                    .unwrap()
                    .contains_key("host@2.0.0")
            );
        }
    }
}

fn v13(added: bool, feature_engine: &str) -> Value {
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"dedupePeers":true},
        "projects":{".":{},"feature":{},"tools":{"dependencies":{"engine":ADDED}}},
        "packages":{"engine@1.0.0":{"integrity":"sha512-engine1"},
            "engine@2.0.0":{"integrity":"sha512-engine2"},
            "renderer@1.0.0":{"integrity":"sha512-renderer","peerDependencies":{"engine":"*"}},
            "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":"*"}},
            "suite@1.0.0":{"integrity":"sha512-suite","peerDependencies":{"renderer":"1"}}}});
    let mut renderers = vec![json!({"peerDependencies":{"engine":{"version":BASE}}})];
    let mut plugins = Vec::new();
    let mut suites = Vec::new();
    for (id, host, engine) in [("stable", BASE, BASE), ("feature", ADDED, feature_engine)] {
        if id == "feature" && !added {
            continue;
        }
        doc["packages"][format!("host@{host}")] =
            json!({"integrity":format!("sha512-host-{host}")});
        plugins.push(json!({"peerDependencies":{"host":{"version":host}}}));
        if engine != BASE {
            renderers.push(json!({"peerDependencies":{"engine":{"version":engine}}}));
        }
        suites.push(
            json!({"dependencies":{"plugin":{"version":BASE,"with":{"host":host}}},
            "peerDependencies":{"host":{"version":host,"below":true},
                "renderer":{"version":BASE,"with":{"engine":engine}}}}),
        );
        doc["projects"][id] = json!({"dependencies":{
            "suite":{"specifier":BASE,"with":{"host":host}},
            "renderer":{"specifier":BASE,"with":{"engine":engine}}}});
    }
    for (name, instances) in [
        ("plugin", plugins),
        ("renderer", renderers),
        ("suite", suites),
    ] {
        doc["packages"][format!("{name}@{BASE}")]["snapshots"] = instances.into();
    }
    doc
}

#[test]
fn v13_reuses_a_below_host_only_when_the_direct_renderer_keeps_its_selected_instance() {
    let target = v13(false, BASE);
    for (engine, expected_host) in [(BASE, BASE), (ADDED, ADDED)] {
        let result = installed_graph(&target, &v13(true, engine));
        let doc = result.project().unwrap();
        let (host, actual_engine) = suite_bindings(doc, "feature");
        assert_eq!(host, expected_host);
        assert_eq!(actual_engine, engine);
        let feature = &doc["importers"]["feature"]["dependencies"];
        let suite = feature["suite"]["version"].as_str().unwrap();
        let record = &doc["snapshots"][format!("suite@{suite}")];
        assert_eq!(
            record["dependencies"]["renderer"],
            feature["renderer"]["version"]
        );
        assert!(record["dependencies"].get("host").is_none());
        assert_eq!(record["transitivePeerDependencies"], json!(["host"]));
    }
}
