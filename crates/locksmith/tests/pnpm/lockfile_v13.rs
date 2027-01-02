//! Compare v13 merge and repair with a fresh resolution. Install each result
//! in a new workspace so a stale node_modules cannot mask bad pins.
use super::{
    cfg, frozen,
    generated_installs::{native_install, with_registry, write_workspace},
    offline, pnpm_version, read_lock,
    record_recovery::assert_recovery_from,
};
use locksmith::{FormatOptions, Lockfile, RepairContext, ValidateOptions, merge};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn merge_v13_and_install_two_distinct_peer_providers() {
    let version = pnpm_version();
    if (version.major(), version.minor()) < (12, 19) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"host","version":"2.0.0"}),
            json!({"name":"plugin","version":"1.0.0","peerDependencies":{"host":"*"}}),
        ],
        root,
        |registry| {
            let mut settings =
                json!({"registry":registry,"minimumReleaseAge":0,"packages":["apps/*"]});
            if version.major() == 12 {
                settings["lockfile"] = json!({"format":"v13"});
            }
            let projects = |apps: &[&str]| {
                let mut manifests =
                    BTreeMap::from([(".".into(), json!({"name":"root","private":true}))]);
                for app in apps {
                    manifests.insert(
                        format!("apps/{app}"),
                        json!({
                            "name":format!("app-{app}"),"private":true,
                            "dependencies":{"host":format!("{app}.0.0"),"plugin":"1.0.0"}
                        }),
                    );
                }
                manifests
            };
            let install = |dir: &str, manifests: &BTreeMap<String, Value>| {
                let path = root.join(dir);
                write_workspace(&path, manifests, &settings);
                native_install(&path, &store, registry, false)
            };
            let base = install("base", &projects(&[]));
            let left = install("left", &projects(&["1"]));
            let right = install("right", &projects(&["2"]));
            let manifests = projects(&["1", "2"]);
            let expected = install("expected", &manifests);
            assert_eq!(expected.project().unwrap()["lockfileVersion"], "13.0");
            // Each branch witnesses a different instance of the same plugin.
            // Neither contains the other app or its provider.
            let config = cfg(&settings);
            // All ordered pairs and triples containing both branches,
            // including a duplicate witness or a base in any position.
            let mut orders = vec![vec![&left, &right], vec![&right, &left]];
            for a in 0..3 {
                for b in 0..3 {
                    for c in 0..3 {
                        let order = [a, b, c];
                        if order.contains(&1) && order.contains(&2) {
                            orders.push(order.map(|i| [&base, &left, &right][i]).to_vec());
                        }
                    }
                }
            }
            let recovered = assert_recovery_from(
                &expected,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &BTreeMap::new(),
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
                &orders,
            );
            let merged = merge(&base, &left, &right, None).unwrap();
            for (dir, result) in [("fresh", merged), ("recovered", recovered)] {
                assert!(result.documents_equal(&expected), "{dir}");
                let text = result
                    .to_yaml(FormatOptions {
                        canonical: true,
                        ..Default::default()
                    })
                    .unwrap();
                // 12.19 inlined small peer maps. Newer versions expand them.
                if (version.major(), version.minor()) >= (12, 20) {
                    assert_eq!(
                        text,
                        fs::read_to_string(root.join("expected/pnpm-lock.yaml")).unwrap()
                    );
                }
                let fresh = root.join(dir);
                write_workspace(&fresh, &manifests, &settings);
                let lockfile = fresh.join("pnpm-lock.yaml");
                fs::write(&lockfile, &text).unwrap();
                let installed = native_install(&fresh, &store, registry, true);
                assert!(installed.documents_equal(&expected), "{dir}");
                installed
                    .validate(ValidateOptions {
                        canonical: true,
                        no_orphans: true,
                        ..Default::default()
                    })
                    .unwrap();
                assert_eq!(text, fs::read_to_string(&lockfile).unwrap());
                for app in ["1", "2"] {
                    let plugin = fresh
                        .join("apps")
                        .join(app)
                        .join("node_modules/plugin")
                        .canonicalize()
                        .unwrap();
                    let host = plugin.parent().unwrap().join("host/package.json");
                    let manifest: serde_json::Value =
                        serde_json::from_str(&fs::read_to_string(host).unwrap()).unwrap();
                    assert_eq!(manifest["version"], format!("{app}.0.0"));
                }
            }
        },
    )
}

fn manifest(dir: &Path, data: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.json"), data.to_string()).unwrap();
}

fn assert_installed_base(host: &Path, chain: &[&str], major: u8) {
    let mut package = host.join("node_modules/top").canonicalize().unwrap();
    for peer in chain {
        package = package.parent().unwrap().join(peer).canonicalize().unwrap();
    }
    let actual: Value =
        serde_json::from_slice(&fs::read(package.join("package.json")).unwrap()).unwrap();
    assert_eq!(actual["name"], "base");
    assert_eq!(
        actual["version"],
        format!("{major}.0.0"),
        "{}",
        host.display()
    );
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn compact_shared_peer_paths_match_v9_in_a_frozen_install() {
    if pnpm_version() < &(12, 28, 0).into() {
        return;
    }
    // Each layer sees all its predecessors. Naming layer-11 costs 4,096
    // bindings by expansion. Adding base directly to top costs one more.
    for (first, extra) in [("base", false), ("base", true), ("adapter", true)] {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = |dir: &str, hosts: &[u8], format: &str| {
            let ws = tmp.path().join(dir);
            manifest(&ws, json!({"name":"root","private":true}));
            fs::write(
                ws.join("pnpm-workspace.yaml"),
                format!("packages: ['packages/*']\nlockfile:\n  format: {format}\n"),
            )
            .unwrap();
            let mut deps = json!({});
            let mut peer = |name: &str, peers: &Value| {
                manifest(
                    &ws.join(name),
                    json!({"name":name,"version":"1.0.0","peerDependencies":peers}),
                );
                deps[name] = format!("file:../../{name}").into();
            };
            if first == "adapter" {
                peer(first, &json!({"base":"*"}));
            }
            let mut peers = json!({first:"*"});
            for layer in 0..12 {
                let name = format!("layer-{layer}");
                peer(&name, &peers);
                peers[name] = "*".into();
            }
            let mut top = json!({"layer-11":"*"});
            if extra {
                top[first] = "*".into();
            }
            peer("top", &top);
            for major in hosts {
                manifest(
                    &ws.join(format!("base-{major}")),
                    json!({"name":"base","version":format!("{major}.0.0")}),
                );
                deps["base"] = format!("file:../../base-{major}").into();
                let name = format!("host-{major}");
                manifest(
                    &ws.join("packages").join(&name),
                    json!({"name":name,"dependencies":deps}),
                );
            }
            ws
        };
        let resolve = |dir, hosts: &[u8], format| {
            let ws = workspace(dir, hosts, format);
            offline(&ws, &["install", "--lockfile-only", "--no-frozen-lockfile"]);
            read_lock(&ws)
        };
        // Older pnpm can write either branch separately but cannot write
        // both providers together in v13. Use v9 as the independent oracle.
        let base = resolve("base", &[], "v13");
        let left = resolve("left", &[1], "v13");
        let right = resolve("right", &[2], "v13");
        let original = resolve("v9", &[1, 2], "v9");
        let merged = merge(&base, &left, &right, None).unwrap();
        let fresh = workspace("fresh", &[1, 2], "v13");
        let installed = frozen(&fresh, &merged);
        for section in ["importers", "snapshots"] {
            assert_eq!(
                installed.project().unwrap()[section],
                original.project().unwrap()[section],
                "{first} {extra} {section}"
            );
        }
        let chain: &[&str] = if first == "adapter" {
            &["layer-11", "layer-0", "adapter", "base"]
        } else {
            &["layer-11", "layer-0", "base"]
        };
        for i in [1, 2] {
            assert_installed_base(&fresh.join(format!("packages/host-{i}")), chain, i);
        }
    }
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn compact_peer_references_survive_deploy_merging_linked_and_injected_paths() {
    if pnpm_version() < &(12, 28, 0).into() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    manifest(&ws, json!({"name":"root","private":true}));
    fs::write(
        ws.join("pnpm-workspace.yaml"),
        "packages: ['packages/*']\ndedupeInjectedDeps: false\nlockfile:\n  format: v13\n",
    )
    .unwrap();
    manifest(
        &ws.join("packages/lib"),
        json!({"name":"lib","version":"1.0.0"}),
    );
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "settings":{"autoInstallPeers":true,"autoDedupe":false,"dedupeInjectedDeps":false,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{},"packages/lib":{}},
        "packages":{"lib@file:packages/lib":{}}
    });
    for (name, peers) in [
        ("adapter", json!({"base":"*"})),
        ("top", json!({"adapter":"*","lib":"*"})),
    ] {
        manifest(
            &ws.join(name),
            json!({"name":name,"version":"1.0.0","peerDependencies":peers}),
        );
        doc["packages"][format!("{name}@file:{name}")] =
            json!({"peerDependencies":peers,"snapshots":[]});
    }
    // Each host installs only top. Deploy rewrites both forms of lib to
    // the same file URL, leaving adapter's nested base as the only witness.
    for (major, lib) in [(1, "link:packages/lib"), (2, "file:packages/lib")] {
        let host = format!("packages/host-{major}");
        manifest(
            &ws.join(&host),
            json!({"name":format!("host-{major}"),"dependencies":{"top":"file:../../top"}}),
        );
        manifest(
            &ws.join(format!("base-{major}")),
            json!({"name":"base","version":format!("{major}.0.0")}),
        );
        let base = format!("file:base-{major}");
        let adapter = json!({"version":"file:adapter","with":{"base":base}});
        doc["projects"][host]["dependencies"]["top"] = json!({
            "specifier":"file:../../top","version":"file:top",
            "with":{"adapter":adapter,"lib":lib}
        });
        doc["packages"][format!("base@{base}")] = json!({});
        for (key, bindings) in [
            ("adapter@file:adapter", json!({"base":{"version":base}})),
            (
                "top@file:top",
                json!({"adapter":adapter,"lib":{"version":lib}}),
            ),
        ] {
            doc["packages"][key]["snapshots"]
                .as_array_mut()
                .unwrap()
                .push(json!({"peerDependencies":bindings}));
        }
    }
    let original = Lockfile::parse(&doc.to_string()).unwrap();
    let installed = frozen(&ws, &original);
    assert_eq!(installed.project(), original.project());
    for major in [1, 2] {
        let name = format!("host-{major}");
        let chain = &["adapter", "base"];
        assert_installed_base(&ws.join("packages").join(&name), chain, major);
        let out = tmp.path().join(&name);
        offline(
            &ws,
            &[
                "--filter",
                &name,
                "deploy",
                "--frozen-lockfile",
                out.to_str().unwrap(),
            ],
        );
        let deployed = read_lock(&out);
        let bases = deployed.project().unwrap()["snapshots"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with("base@"))
            .count();
        assert_eq!(bases, 1, "{name}");
        assert_installed_base(&out, chain, major);
    }
}
