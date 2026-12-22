use super::{cfg, install};
use locksmith::{Lockfile, WorkspaceConfig};
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn raised_peer_minimum_survives_convergence_and_a_clean_frozen_install() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let runner = super::pnpm_version();
    if runner < &(12, 29, 0).into() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let settings = json!({"packages":[],"minimumReleaseAge":0});
    let config = cfg(&settings);
    let packages = ["1.0.0","1.1.0"].into_iter().flat_map(|version| [
        json!({"name":"host","version":version}),
        json!({"name":"consumer","version":version,"peerDependencies":{"host":format!("^{version}")}}),
        json!({"name":"wrapper","version":version,"dependencies":{"consumer":version}}),
    ]).collect();
    with_registry(packages, root.path(), |registry| {
        for name in ["consumer", "wrapper"] {
            if name == "wrapper" && runner < &(12, 30, 0).into() {
                continue;
            }
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
            let install = |range: &str, version: &str| {
                let manifest =
                    json!({"name":"app","private":true,"dependencies":{"host":range,name:version}});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                (manifest, native_install(&dir, &store, registry, false))
            };
            install("1.0.0", "1.0.0");
            let (before, baseline) = install("^1", "1.0.0");
            let (after, native) = install("^1", "1.1.0");
            let host = |lock: &Lockfile| {
                lock.project().unwrap()["importers"]["."]["dependencies"]["host"]["version"].clone()
            };
            assert_eq!(host(&baseline), "1.0.0");
            assert_eq!(host(&native), "1.1.0");
            let result = converge(
                &baseline,
                &native,
                &[ManifestChange {
                    importer: ".",
                    before: Some(&before),
                    after: Some(&after),
                }],
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(host(&result), host(&native));
            fs::write(
                dir.join("pnpm-lock.yaml"),
                result.to_yaml(Default::default()).unwrap(),
            )
            .unwrap();
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
            native_install(&dir, &store, registry, true);
            super::assert_success(
                Command::new(std::env::var_os("PNPM_BIN").unwrap())
                    .current_dir(&dir)
                    .args(["peers", "check", "--json"])
                    .output()
                    .unwrap(),
            );
        }
    });
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn newly_required_peers_keep_each_workspace_provider_context() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, extended: bool, supplier: bool, right_react: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut configuration = json!({
            "packages":["left","right"],
            "dedupePeers":false,
            "resolvePeersFromWorkspaceRoot":false
        });
        if extended {
            configuration["packageExtensions"] =
                json!({"is-odd@0.1.2":{"peerDependencies":{"react-dom":"18.2.0"}}});
        }
        let mut manifests =
            BTreeMap::from([(".".to_owned(), json!({"private":true,"pnpm":configuration}))]);
        if supplier {
            manifests.get_mut(".").unwrap()["dependencies"] =
                json!({"is-odd":"0.1.2","react-dom":"18.2.0","react":"18.2.0"});
        } else {
            for (id, react) in [("left", "18.2.0"), ("right", right_react)] {
                manifests.insert(id.to_owned(), json!({"name":id,"private":true,"dependencies":{"is-even":"1.0.0","react":react}}));
            }
        }
        for (id, manifest) in &manifests {
            fs::create_dir_all(dir.join(id)).unwrap();
            fs::write(dir.join(id).join("package.json"), manifest.to_string()).unwrap();
        }
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&configuration).unwrap(),
        )
        .unwrap();
        (dir, manifests, cfg(&configuration))
    };
    let (base, _, before) = prepare("base", false, false, "18.2.0");
    let (ours, _, after) = prepare("ours", true, true, "18.2.0");
    let (theirs, _, _) = prepare("theirs", false, false, "18.3.1");
    let (expected_dir, _, _) = prepare("expected", true, false, "18.3.1");
    let locks = [&base, &ours, &theirs, &expected_dir].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifests, _) = prepare("merged", true, false, "18.3.1");
    let output = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    for id in ["left", "right"] {
        assert_eq!(
            output.project().unwrap()["importers"][id]["dependencies"]["is-even"],
            locks[3].project().unwrap()["importers"][id]["dependencies"]["is-even"]
        );
    }
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let installed = Command::new("node").args(["-e", r#"
        const fs = require('node:fs');
        const {createRequire} = require('node:module');
        console.log(JSON.stringify(['left', 'right'].map(id => {
            const even = createRequire(fs.realpathSync(process.argv[1] + '/' + id + '/node_modules/is-even/package.json'));
            const odd = createRequire(even.resolve('is-odd/package.json'));
            const dom = createRequire(odd.resolve('react-dom/package.json'));
            return dom('react/package.json').version;
        })));
    "#]).arg(&dir).output().unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&installed.stdout).unwrap(),
        json!(["18.2.0", "18.3.1"])
    );
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn reconstructed_opaque_peer_context_installs_the_selected_provider() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, react: &str, dom: bool| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = json!({"name":"peer-reconstruction-test","private":true,"dependencies":{"react":react}});
        if dom {
            manifest["dependencies"]["react-dom"] = json!("18.2.0");
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("pnpm-workspace.yaml"), "packages: []\n").unwrap();
        (dir, manifest)
    };
    let (base_dir, _) = prepare("base", "18.2.0", true);
    let (ours_dir, _) = prepare("ours", "18.3.1", false);
    install(&base_dir, &store, false);
    install(&ours_dir, &store, false);
    let base =
        Lockfile::parse(&fs::read_to_string(base_dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let mut opaque = base.project().unwrap().clone();
    let reference = opaque["importers"]["."]["dependencies"]["react-dom"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = opaque["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&format!("react-dom@{reference}"))
        .unwrap();
    let reference = "18.2.0(ffffffffffffffffffffffffffffffff)";
    opaque["snapshots"][format!("react-dom@{reference}")] = body;
    opaque["importers"]["."]["dependencies"]["react-dom"]["version"] = json!(reference);
    let opaque = Lockfile::parse(&opaque.to_string()).unwrap();
    let ours =
        Lockfile::parse(&fs::read_to_string(ours_dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let (dir, manifest) = prepare("merged", "18.3.1", true);
    let config = WorkspaceConfig::default();
    let output = merge(
        &opaque,
        &ours,
        &opaque,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let data = output.project().unwrap();
    let selected = data["importers"]["."]["dependencies"]["react-dom"]["version"]
        .as_str()
        .unwrap();
    assert_ne!(selected, reference);
    assert_eq!(
        data["snapshots"][format!("react-dom@{selected}")]["dependencies"]["react"],
        "18.3.1"
    );
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let dom = fs::canonicalize(dir.join("node_modules/react-dom")).unwrap();
    let installed: Value = serde_json::from_str(
        &fs::read_to_string(dom.parent().unwrap().join("react/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(installed["version"], "18.3.1");
}

fn check_independent_peer_upgrades(max_suffix: Option<usize>) {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let write = |name: &str, number: &str, buffer: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(dir.join("app")).unwrap();
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("package.json"), "{\"private\":true}").unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            "packages:\n  - app\n  - lib\n",
        )
        .unwrap();
        if let Some(limit) = max_suffix {
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                format!("packages:\n  - app\n  - lib\npeersSuffixMaxLength: {limit}\n"),
            )
            .unwrap();
        }
        fs::write(
            dir.join(".npmrc"),
            format!(
                "dedupe-injected-deps=false\n{}",
                max_suffix.map_or(String::new(), |limit| format!(
                    "peers-suffix-max-length={limit}\n"
                ))
            ),
        )
        .unwrap();
        fs::write(dir.join("app/package.json"),json!({"name":"app","private":true,"dependencies":{"lib":"workspace:*","is-number":number,"is-buffer":buffer},"dependenciesMeta":{"lib":{"injected":true}}}).to_string()).unwrap();
        fs::write(dir.join("lib/package.json"),json!({"name":"lib","version":"1.0.0","peerDependencies":{"is-number":"*","is-buffer":"*"}}).to_string()).unwrap();
        dir
    };
    let generate = |name: &str, number: &str, buffer: &str| {
        let dir = write(name, number, buffer);
        install(&dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    };
    let base = generate("base", "6.0.0", "1.1.6");
    let ours = generate("ours", "7.0.0", "1.1.6");
    let theirs = generate("theirs", "6.0.0", "2.0.5");
    let output = locksmith::merge(&base, &ours, &theirs, None).unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let result = write("result", "7.0.0", "2.0.5");
    fs::write(
        result.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&result, &store, true);
    let resolved=Command::new("node").args(["-e",r#"
        const fs=require('node:fs'); const {createRequire}=require('node:module');
        const req=createRequire(fs.realpathSync(process.argv[1]+'/app/node_modules/lib/package.json'));
        console.log(JSON.stringify([req('is-number/package.json').version,req('is-buffer/package.json').version]));
    "#]).arg(&result).output().unwrap();
    assert!(
        resolved.status.success(),
        "{}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&resolved.stdout).unwrap(),
        json!(["7.0.0", "2.0.5"])
    );
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn independent_peer_upgrades_merge_into_a_new_installed_instance() {
    check_independent_peer_upgrades(None);
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn hashed_peer_upgrades_merge_into_a_new_installed_instance() {
    check_independent_peer_upgrades(Some(10));
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn package_upgrade_and_peer_upgrade_preserve_the_new_release_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let write = |name: &str, dom: &str, react: &str| {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("package.json"),json!({"name":"react-peer-merge","private":true,"dependencies":{"react-dom":dom,"react":react}}).to_string()).unwrap();
        dir
    };
    let generate = |name: &str, dom: &str, react: &str| {
        let dir = write(name, dom, react);
        install(&dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    };
    let base = generate("base", "18.2.0", "18.2.0");
    let ours = generate("ours", "18.3.1", "18.2.0");
    let theirs = generate("theirs", "18.2.0", "18.3.1");
    let output = locksmith::merge(&base, &ours, &theirs, None).unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let dir = write("merged", "18.3.1", "18.3.1");
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let p=Command::new("node").args(["-e",r#"
        const fs=require('node:fs');const {createRequire}=require('node:module');
        const req=createRequire(fs.realpathSync(process.argv[1]+'/node_modules/react-dom/package.json'));
        console.log(JSON.stringify([req('./package.json').version,req('react/package.json').version,req('scheduler/package.json').version]));
    "#]).arg(dir).output().unwrap();
    assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
    assert_eq!(
        serde_json::from_slice::<Value>(&p.stdout).unwrap(),
        json!(["18.3.1", "18.3.1", "0.23.2"])
    );
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn deduplicated_descendant_peers_keep_the_ancestor_identity() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    for optional in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("store");
        let configuration = json!({
            "packages":["app","other","wrapper","child"],
            "autoInstallPeers":false,"dedupePeerDependents":true,"dedupePeers":true,
            "peersSuffixMaxLength":10
        });
        let prepare = |name: &str, a: &str, b: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(".npmrc"), "auto-install-peers=false\ndedupe-peer-dependents=true\ndedupe-peers=true\npeers-suffix-max-length=10\n").unwrap();
            let manifests = BTreeMap::from([
                (".".to_owned(), json!({"private":true,"pnpm":configuration})),
                (
                    "app".to_owned(),
                    json!({
                        "name":"app","private":true,
                        "dependencies":{"wrapper":"workspace:*","a":format!("npm:is-buffer@{a}"),"b":format!("npm:is-number@{b}")},
                        "dependenciesMeta":{"wrapper":{"injected":true}}
                    }),
                ),
                (
                    "other".to_owned(),
                    json!({
                        "name":"other","private":true,
                        "dependencies":{"wrapper":"workspace:*","a":"npm:is-buffer@2.0.5","b":"npm:is-number@7.0.0","x":"npm:is-odd@3.0.1"},
                        "dependenciesMeta":{"wrapper":{"injected":true}}
                    }),
                ),
                (
                    "wrapper".to_owned(),
                    json!({
                        "name":"wrapper","version":"1.0.0","dependencies":{"child":"workspace:*"},
                        "dependenciesMeta":{"child":{"injected":true}},"peerDependencies":{"a":"*","b":"*"}
                    }),
                ),
                (
                    "child".to_owned(),
                    json!({
                        "name":"child","version":"1.0.0","peerDependencies":{"x":"*"},
                        "peerDependenciesMeta":{"x":{"optional":optional}}
                    }),
                ),
            ]);
            for (id, manifest) in &manifests {
                fs::create_dir_all(dir.join(id)).unwrap();
                fs::write(dir.join(id).join("package.json"), manifest.to_string()).unwrap();
            }
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&configuration).unwrap(),
            )
            .unwrap();
            (dir, manifests)
        };
        let mut locks = Vec::new();
        for (name, a, b) in [
            ("base", "1.1.6", "4.0.0"),
            ("ours", "2.0.5", "4.0.0"),
            ("theirs", "1.1.6", "5.0.0"),
        ] {
            let (dir, _) = prepare(name, a, b);
            install(&dir, &store, false);
            locks.push(
                Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap(),
            );
        }
        let (dir, manifests) = prepare("result", "2.0.5", "5.0.0");
        let (expected_dir, _) = prepare("expected", "2.0.5", "5.0.0");
        install(&expected_dir, &store, false);
        let expected =
            Lockfile::parse(&fs::read_to_string(expected_dir.join("pnpm-lock.yaml")).unwrap())
                .unwrap();
        let configuration = cfg(&configuration);
        let result = merge(
            &locks[0],
            &locks[1],
            &locks[2],
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&configuration; 3],
                configuration: &configuration,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["app"]["dependencies"]["wrapper"],
            expected.project().unwrap()["importers"]["app"]["dependencies"]["wrapper"]
        );
        fs::write(
            dir.join("pnpm-lock.yaml"),
            result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
        let p = Command::new("node").args(["-e", r#"
            const fs = require('node:fs');
            const {createRequire} = require('node:module');
            const wrapper = createRequire(fs.realpathSync(process.argv[1] + '/app/node_modules/wrapper/package.json'));
            const child = createRequire(wrapper.resolve('child/package.json'));
            console.log(JSON.stringify([wrapper('a/package.json').version, wrapper('b/package.json').version, child('x/package.json').version]));
        "#]).arg(&dir).output().unwrap();
        assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
        assert_eq!(
            serde_json::from_slice::<Value>(&p.stdout).unwrap(),
            json!(["2.0.5", "5.0.0", "3.0.1"])
        );
    }
}
