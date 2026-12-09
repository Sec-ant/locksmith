use super::{cfg, install, pnpm_version};
use locksmith::{Lockfile, PeerRules, PeerVersionMatching, inspect_peers};
use serde_json::{Value, json};
use std::process::Command;
use std::{env, fs};

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn linked_workspace_peers_install_after_a_provider_move() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let paths = [
        "providers/@scope/new".to_owned(),
        "providers/nested++name".to_owned(),
        format!("providers/{}{}", "x".repeat(50), "😀".repeat(45)),
    ];
    for (max_suffix, new_path) in [None, Some(10)]
        .into_iter()
        .flat_map(|limit| paths.iter().map(move |path| (limit, path)))
    {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("store");
        let mut config = json!({"packages":["app","lib","providers/**"]});
        if let Some(limit) = max_suffix {
            config["peersSuffixMaxLength"] = json!(limit);
        }
        let prepare = |name: &str, provider_path: &str, buffer: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            let manifests = BTreeMap::from([
                (
                    ".".to_owned(),
                    json!({"private":true,"dependencies":{"provider":"workspace:*"},"pnpm":config}),
                ),
                (
                    "app".to_owned(),
                    json!({"name":"app","private":true,"dependencies":{"lib":"workspace:*","provider":"workspace:*","is-buffer":buffer},"dependenciesMeta":{"lib":{"injected":true}}}),
                ),
                (
                    "lib".to_owned(),
                    json!({"name":"lib","version":"1.0.0","peerDependencies":{"provider":"*","is-buffer":"*"}}),
                ),
                (
                    provider_path.to_owned(),
                    json!({"name":"provider","version":"1.0.0","main":"index.js"}),
                ),
            ]);
            for (id, manifest) in &manifests {
                fs::create_dir_all(dir.join(id)).unwrap();
                fs::write(dir.join(id).join("package.json"), manifest.to_string()).unwrap();
            }
            fs::write(
                dir.join(provider_path).join("index.js"),
                format!("module.exports = {};", json!(provider_path)),
            )
            .unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&config).unwrap(),
            )
            .unwrap();
            if pnpm_version() < &node_semver::Version::from((10, 6, 0))
                && let Some(limit) = max_suffix
            {
                fs::write(
                    dir.join(".npmrc"),
                    format!("peers-suffix-max-length={limit}\n"),
                )
                .unwrap();
            }
            (dir, manifests)
        };
        let mut locks = Vec::new();
        for (name, path, buffer) in [
            ("base", "providers/old", "1.1.6"),
            ("ours", "providers/old", "2.0.5"),
            ("theirs", new_path.as_str(), "1.1.6"),
        ] {
            let (dir, _) = prepare(name, path, buffer);
            install(&dir, &store, false);
            locks.push(
                Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap(),
            );
        }
        let (dir, manifests) = prepare("result", new_path, "2.0.5");
        let (expected_dir, _) = prepare("expected", new_path, "2.0.5");
        install(&expected_dir, &store, false);
        let expected =
            Lockfile::parse(&fs::read_to_string(expected_dir.join("pnpm-lock.yaml")).unwrap())
                .unwrap();
        let config = cfg(&config);
        let output = merge(
            &locks[0],
            &locks[1],
            &locks[2],
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            output.project().unwrap()["importers"]["app"]["dependencies"]["lib"]["version"],
            expected.project().unwrap()["importers"]["app"]["dependencies"]["lib"]["version"]
        );
        assert!(inspect_peers(&output, &PeerRules::default(), Some(&manifests)).is_empty());
        fs::write(
            dir.join("pnpm-lock.yaml"),
            output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
        let p = Command::new("node").args(["-e", r#"
            const fs = require('node:fs');
            const {createRequire} = require('node:module');
            const req = createRequire(fs.realpathSync(process.argv[1] + '/app/node_modules/lib/package.json'));
            console.log(JSON.stringify([req('provider'), req('is-buffer/package.json').version]));
        "#]).arg(&dir).output().unwrap();
        assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
        assert_eq!(
            serde_json::from_slice::<Value>(&p.stdout).unwrap(),
            json!([new_path, "2.0.5"])
        );
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn newly_introduced_optional_peers_follow_workspace_sharing_settings() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    for (dedupe, scoped) in [(true, false), (false, false), (true, true)] {
        if scoped && pnpm_version() < &node_semver::Version::from((12, 19, 0)) {
            continue; // projectScopedOptionalPeers was added in pnpm 12.19.
        }
        let prepare = |name: &str, zustand: &str, wrapper: bool| {
            let dir = root.path().join(format!("{dedupe}-{scoped}-{name}"));
            fs::create_dir_all(dir.join("packages/types")).unwrap();
            fs::write(
                dir.join(".npmrc"),
                format!("dedupe-injected-deps=false\ndedupe-peer-dependents={dedupe}\n"),
            )
            .unwrap();
            let config = json!({"packages":["packages/*"],"dedupeInjectedDeps":false,
                "dedupePeerDependents":dedupe,"projectScopedOptionalPeers":scoped,"overrides":{"zustand":zustand}});
            let mut manifest = json!({"private":true,"dependencies":{"react":"18.2.0","immer":"10.1.1"},"pnpm":config});
            let types = json!({"name":"locksmith-types","version":"1.0.0","dependencies":{"@types/react":"18.0.26"}});
            fs::write(dir.join("packages/types/package.json"), types.to_string()).unwrap();
            let mut manifests = BTreeMap::from([("packages/types".into(), types)]);
            if wrapper {
                manifest["dependencies"]["locksmith-wrapper"] = json!("workspace:*");
                manifest["dependenciesMeta"] = json!({"locksmith-wrapper":{"injected":true}});
                let package = json!({"name":"locksmith-wrapper","version":"1.0.0","dependencies":{"zustand":"4.3.8"}});
                fs::create_dir_all(dir.join("packages/wrapper")).unwrap();
                fs::write(
                    dir.join("packages/wrapper/package.json"),
                    package.to_string(),
                )
                .unwrap();
                manifests.insert("packages/wrapper".into(), package);
            } else {
                manifest["dependencies"]["zustand"] = json!(zustand);
                manifest["dependencies"]["@types/react"] = json!("18.0.26");
            }
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&config).unwrap(),
            )
            .unwrap();
            manifests.insert(".".into(), manifest);
            (dir, manifests, cfg(&config))
        };
        let (base, _, before) = prepare("base", "4.3.8", true);
        let (ours, _, after) = prepare("ours", "4.5.7", false);
        let (theirs, _, _) = prepare("theirs", "4.3.8", true);
        let (expected, _, _) = prepare("expected", "4.5.7", true);
        let locks = [&base, &ours, &theirs, &expected].map(|dir| {
            install(dir, &store, false);
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
        });
        let (dir, manifests, _) = prepare("merged", "4.5.7", true);
        let patches = BTreeMap::new();
        let output = merge(
            &locks[0],
            &locks[1],
            &locks[2],
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&before, &after, &before],
                configuration: &after,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        let actual = output.project().unwrap();
        let expected = locks[3].project().unwrap();
        assert_eq!(
            actual["settings"], expected["settings"],
            "dedupe={dedupe}, scoped={scoped}"
        );
        for id in [".", "packages/wrapper"] {
            assert_eq!(
                actual["importers"][id], expected["importers"][id],
                "{id}, dedupe={dedupe}, scoped={scoped}"
            );
        }
        for (key, body) in expected["snapshots"].as_object().unwrap() {
            if key.starts_with("zustand@") || key.contains("locksmith-wrapper") {
                assert_eq!(
                    actual["snapshots"][key], *body,
                    "{key}, dedupe={dedupe}, scoped={scoped}"
                );
            }
        }
        fs::write(
            dir.join("pnpm-lock.yaml"),
            output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
    }
}

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn inspection_agrees_with_fresh_strict_installs_of_local_tarballs() {
    use locksmith::{Disposition, inspect};

    let sandbox = tempfile::tempdir().unwrap();
    let store = sandbox.path().join("store");
    let source = sandbox.path().join("package");
    fs::create_dir(&source).unwrap();
    let pnpm = env::var_os("PNPM_BIN").unwrap();
    let rules = PeerRules::from_pnpm(
        &json!({}),
        PeerVersionMatching::for_pnpm(Some(pnpm_version())),
    )
    .unwrap();
    for (i, (range, version)) in [
        (">=0.11 <=15", "15.8.0"),
        (">=0.26 <=0.34", "0.34.33"),
        ("19.0.0-rc.7", "19.0.0-rc.4"),
        ("^1", "1.4.0-rc.1"),
        ("^1", "1.0.0-rc.1"),
        ("^1", "2.0.0"),
        (">1.0.0-rc.1", "1.0.0-rc.2"),
        ("<1", "1.0.0-rc.1"),
        ("<1.0.0", "1.0.0-rc.1"),
        ("^1 || workspace:^2", "2.0.0"),
        (">=2.0.0 <3.0.0", "2.1.0"),
        ("latest", "2.0.0"),
    ]
    .into_iter()
    .enumerate()
    {
        let project = sandbox.path().join(format!("project-{i}"));
        let strict = sandbox.path().join(format!("strict-{i}"));
        fs::create_dir(&project).unwrap();
        fs::create_dir(&strict).unwrap();
        for (file, manifest) in [
            ("host", json!({"name":"host","version":version})),
            (
                "plugin",
                json!({"name":"plugin","version":"1.0.0","peerDependencies":{"host":range}}),
            ),
        ] {
            fs::write(source.join("package.json"), manifest.to_string()).unwrap();
            super::assert_success(
                Command::new("tar")
                    .arg("-czf")
                    .arg(project.join(format!("{file}.tgz")))
                    .arg("-C")
                    .arg(sandbox.path())
                    .arg("package")
                    .output()
                    .expect("tar is required to create local package archives"),
            );
        }
        fs::write(project.join("package.json"), json!({"private":true,"dependencies":{"host":"file:host.tgz","plugin":"file:plugin.tgz"}}).to_string()).unwrap();
        fs::write(
            project.join("pnpm-workspace.yaml"),
            "packages: []\nautoInstallPeers: false\nminimumReleaseAge: 0\n",
        )
        .unwrap();
        fs::write(
            project.join(".npmrc"),
            "auto-install-peers=false\nmanage-package-manager-versions=false\n",
        )
        .unwrap();
        super::copy_project(&project, &strict, &store);
        let resolve = |dir: &std::path::Path, policy: &str| {
            Command::new(&pnpm)
                .current_dir(dir)
                .env("CI", "true")
                .args([
                    "install",
                    "--lockfile-only",
                    "--no-frozen-lockfile",
                    "--offline",
                    "--ignore-scripts",
                    "--reporter=ndjson",
                    policy,
                    "--store-dir",
                ])
                .arg(&store)
                .output()
                .unwrap()
        };
        super::assert_success(resolve(&project, "--strict-peer-dependencies=false"));
        let lock = Lockfile::try_from(fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap())
            .unwrap();
        let diagnostic = inspect(&lock, &rules, None).unwrap();
        assert!(
            diagnostic
                .peers
                .iter()
                .all(|p| p.requirement.disposition != Disposition::Unknown),
            "unknown verdict for local tarballs: {range} with {version}"
        );
        let rejected = diagnostic
            .peers
            .iter()
            .any(|p| p.requirement.disposition == Disposition::Rejected);
        let oracle = resolve(&strict, "--strict-peer-dependencies");
        if !oracle.status.success() {
            let logs = format!(
                "{}{}",
                String::from_utf8_lossy(&oracle.stdout),
                String::from_utf8_lossy(&oracle.stderr)
            );
            assert!(logs.contains("ERR_PNPM_PEER_DEP_ISSUES"), "{logs}");
        }
        // The native resolver tolerates a prerelease via its stable core,
        // but the explicit peer report compares the actual bounds. A
        // registry/tarball-only fresh install may thus succeed where the
        // report correctly identifies an unmet peer requirement.
        let report_failed =
            if pnpm_version().major() >= 12 && (range, version) == ("^1", "1.0.0-rc.1") {
                let check = Command::new(&pnpm)
                    .current_dir(&project)
                    .args(["peers", "check"])
                    .output()
                    .unwrap();
                assert!(
                    !check.status.success(),
                    "peer check must report the lower-bound prerelease"
                );
                let log = format!(
                    "{}{}",
                    String::from_utf8_lossy(&check.stdout),
                    String::from_utf8_lossy(&check.stderr)
                );
                assert!(log.contains("unmet peer host"), "{log}");
                !check.status.success()
            } else {
                !oracle.status.success()
            };
        assert_eq!(
            rejected,
            report_failed,
            "pnpm {}: {range} with {version}",
            pnpm_version()
        );
    }
}
