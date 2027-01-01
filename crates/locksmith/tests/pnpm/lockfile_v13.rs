//! Compare a v13 merge with a fresh resolution, then install the merged
//! bytes in a new workspace so a stale node_modules cannot mask bad pins.
use super::{
    generated_installs::{native_install, with_registry},
    pnpm_version,
};
use locksmith::{FormatOptions, Lockfile, ValidateOptions, merge};
use serde_json::{Value, json};
use std::{env, fs, path::Path, process::Command};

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
            let workspace = |dir: &str, projects: &[&str]| {
                let path = root.join(dir);
                fs::create_dir_all(&path).unwrap();
                let mut settings =
                    json!({"registry":registry,"minimumReleaseAge":0,"packages":["apps/*"]});
                if version.major() == 12 {
                    settings["lockfile"] = json!({"format":"v13"});
                }
                fs::write(
                    path.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                fs::write(
                    path.join("package.json"),
                    r#"{"name":"root","private":true}"#,
                )
                .unwrap();
                for app in projects {
                    let manifest = json!({"name":format!("app-{app}"),"private":true,"dependencies":{"host":format!("{app}.0.0"),"plugin":"1.0.0"}});
                    let app = path.join("apps").join(app);
                    fs::create_dir_all(&app).unwrap();
                    fs::write(app.join("package.json"), manifest.to_string()).unwrap();
                }
                path
            };
            let base = native_install(&workspace("base", &[]), &store, registry, false);
            let left = native_install(&workspace("left", &["1"]), &store, registry, false);
            let right = native_install(&workspace("right", &["2"]), &store, registry, false);
            let expected = workspace("expected", &["1", "2"]);
            let expected_graph = native_install(&expected, &store, registry, false);
            let result = merge(&base, &left, &right, None).unwrap();
            assert_eq!(result.project().unwrap()["lockfileVersion"], "13.0");
            let text = result
                .to_yaml(FormatOptions {
                    canonical: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(result.project(), expected_graph.project());
            // 12.19 inlined small peer maps. Newer versions expand them.
            if (version.major(), version.minor()) >= (12, 20) {
                assert_eq!(
                    text,
                    fs::read_to_string(expected.join("pnpm-lock.yaml")).unwrap()
                );
            }
            let fresh = workspace("fresh", &["1", "2"]);
            let lockfile = fresh.join("pnpm-lock.yaml");
            fs::write(&lockfile, &text).unwrap();
            let installed = native_install(&fresh, &store, registry, true);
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
        },
    )
}

fn manifest(dir: &Path, data: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.json"), data.to_string()).unwrap();
}

fn offline(dir: &Path, args: &[&str]) {
    super::assert_success(
        Command::new(env::var_os("PNPM_BIN").unwrap())
            .current_dir(dir)
            .env("CI", "true")
            .env("NO_UPDATE_NOTIFIER", "1")
            .args(args)
            .args(["--offline", "--ignore-scripts", "--store-dir"])
            .arg(dir.parent().unwrap().join("store"))
            .output()
            .unwrap(),
    );
}

fn read_lock(dir: &Path) -> Lockfile {
    Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
}

fn frozen(dir: &Path, lock: &Lockfile) -> Lockfile {
    let text = lock
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let path = dir.join("pnpm-lock.yaml");
    fs::write(&path, &text).unwrap();
    offline(dir, &["install", "--frozen-lockfile"]);
    assert_eq!(fs::read_to_string(path).unwrap(), text);
    Lockfile::parse(&text).unwrap()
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
