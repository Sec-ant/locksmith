use super::{cfg, install};
use locksmith::{Lockfile, PeerRules, PeerVersionMatching, inspect_peers};
use serde_json::{Value, json};
use std::process::Command;
use std::{env, fs};

fn check_contextual_alias_peers(max_suffix: Option<usize>, duplicate_aliases: bool) {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let mut lib =
        json!({"name":"lib","version":"1.0.0","peerDependencies":{"is-odd":"*","is-buffer":"*"}});
    if duplicate_aliases {
        lib["peerDependencies"]["is-number"] = json!("*");
    }
    let config = if let Some(limit) = max_suffix {
        json!({"packages":["app","lib"],"dedupeInjectedDeps":false,"peersSuffixMaxLength":limit})
    } else {
        json!({"packages":["app","lib"],"dedupeInjectedDeps":false})
    };
    let direct_number = if max_suffix.is_some() {
        "7.0.0"
    } else {
        "6.0.0"
    };
    let write = |name: &str, number: &str, buffer: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(dir.join("app")).unwrap();
        fs::create_dir_all(dir.join("lib")).unwrap();
        let mut app = json!({"name":"app","private":true,"dependencies":{"lib":"workspace:*","is-odd":format!("npm:is-number@{number}"),"is-buffer":buffer},"dependenciesMeta":{"lib":{"injected":true}}});
        if duplicate_aliases {
            app["dependencies"]["is-number"] = json!(if matches!(name, "ours" | "result") {
                direct_number
            } else {
                "5.0.0"
            });
        }
        fs::write(dir.join("package.json"), "{\"private\":true}").unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&config).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!(
                "dedupe-injected-deps=false\n{}",
                max_suffix.map_or(String::new(), |n| format!("peers-suffix-max-length={n}\n"))
            ),
        )
        .unwrap();
        fs::write(dir.join("app/package.json"), app.to_string()).unwrap();
        fs::write(dir.join("lib/package.json"), lib.to_string()).unwrap();
        (dir, app)
    };
    let generate = |name, number, buffer| {
        let (dir, _) = write(name, number, buffer);
        install(&dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    };
    let base = generate("base", "5.0.0", "1.1.6");
    let ours = generate("ours", "6.0.0", "2.0.5");
    let theirs = generate("theirs", "7.0.0", "1.1.6");
    let number = if max_suffix.is_some() { "6.0.0" } else { "*" };
    let (result, app) = write("result", number, "2.0.5");
    let manifests = BTreeMap::from([
        (".".into(), json!({"private":true})),
        ("app".into(), app),
        ("lib".into(), lib.clone()),
    ]);
    let patches = BTreeMap::new();
    let output = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&config); 3],
            configuration: &cfg(&config),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let rendered = output.to_yaml(locksmith::FormatOptions::default()).unwrap();
    fs::write(result.join("pnpm-lock.yaml"), &rendered).unwrap();
    install(&result, &store, true);
    assert_eq!(
        fs::read_to_string(result.join("pnpm-lock.yaml")).unwrap(),
        rendered
    );
    let resolved=Command::new("node").args(["-e",r#"
        const fs=require('node:fs'); const {createRequire}=require('node:module');
        const req=createRequire(fs.realpathSync(process.argv[1]+'/app/node_modules/lib/package.json'));
        const alias=req('is-odd/package.json');
        const result=[alias.name,alias.version,req('is-buffer/package.json').version];
        if(process.argv[2]==='true') result.push(req('is-number/package.json').version);
        console.log(JSON.stringify(result));
    "#]).arg(&result).arg(duplicate_aliases.to_string()).output().unwrap();
    assert!(
        resolved.status.success(),
        "{}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    let mut expected = json!([
        "is-number",
        if max_suffix.is_some() {
            "6.0.0"
        } else {
            "7.0.0"
        },
        "2.0.5"
    ]);
    if duplicate_aliases {
        expected.as_array_mut().unwrap().push(json!(direct_number));
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&resolved.stdout).unwrap(),
        expected
    );
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn contextual_merge_installs_competing_alias_peers_from_final_manifest() {
    check_contextual_alias_peers(None, false);
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn contextual_merge_installs_hashed_alias_peers_from_final_manifest() {
    check_contextual_alias_peers(Some(10), false);
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn aliases_of_the_same_peer_install_their_independently_selected_versions() {
    check_contextual_alias_peers(None, true);
    check_contextual_alias_peers(Some(10), true);
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and tar; uses a loopback npm registry"]
fn contextual_peer_prereleases_follow_the_package_manager_policy() {
    let root = tempfile::tempdir().unwrap();
    super::generated_installs::with_registry(
        vec![
            json!({"name":"react","version":"19.0.0-rc.1"}),
            json!({"name":"react","version":"19.0.0"}),
        ],
        root.path(),
        |registry| check_contextual_peer_prereleases(root.path(), registry),
    );
}

fn check_contextual_peer_prereleases(root: &std::path::Path, registry: &str) {
    use super::generated_installs::native_install;
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let legacy = super::pnpm_version().major() < 12;
    let root_manifest = json!({"private":true});
    let dir = root.join("workspace");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    let app = json!({"name":"app","private":true,"dependencies":{"lib":"workspace:*","react":"19.0.0-rc.1"},"dependenciesMeta":{"lib":{"injected":true}}});
    let lib = json!({"name":"lib","version":"1.0.0","peerDependencies":{"react":"^19"}});
    let before = json!({"packages":["app","lib"],"dedupeInjectedDeps":false,"strictPeerDependencies":false,"minimumReleaseAge":0});
    let config = json!({"packages":["app","lib"],"dedupeInjectedDeps":false,"strictPeerDependencies":true,"minimumReleaseAge":0});
    fs::write(dir.join("package.json"), root_manifest.to_string()).unwrap();
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(&before).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join(".npmrc"),
        "strict-peer-dependencies=false\ndedupe-injected-deps=false\n",
    )
    .unwrap();
    fs::write(dir.join("app/package.json"), app.to_string()).unwrap();
    fs::write(dir.join("lib/package.json"), lib.to_string()).unwrap();
    let store = root.join("store");
    let input = native_install(&dir, &store, registry, false);
    let manifests = BTreeMap::from([
        (".".into(), root_manifest),
        ("app".into(), app),
        ("lib".into(), lib),
    ]);
    let patches = BTreeMap::new();
    let output = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before); 3],
            configuration: &cfg(&config),
            patches: &patches,
            registry: None,
        }),
    );
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(&config).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join(".npmrc"),
        "strict-peer-dependencies=true\ndedupe-injected-deps=false\n",
    )
    .unwrap();
    // A fresh install exercises peer resolution. Reusing a lock can skip
    // peer checks even when strict mode has changed.
    let strict_dir = root.join("strict");
    for (id, manifest) in &manifests {
        let folder = if id == "." {
            strict_dir.clone()
        } else {
            strict_dir.join(id)
        };
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("package.json"), manifest.to_string()).unwrap();
    }
    fs::write(
        strict_dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(&config).unwrap(),
    )
    .unwrap();
    fs::write(
        strict_dir.join(".npmrc"),
        "strict-peer-dependencies=true\ndedupe-injected-deps=false\n",
    )
    .unwrap();
    let strict_install = Command::new(env::var_os("PNPM_BIN").unwrap())
        .current_dir(&strict_dir)
        .env("CI", "true")
        .env("NO_PROXY", "127.0.0.1")
        .env("XDG_CACHE_HOME", store.join("cache"))
        .arg(format!("--registry={registry}"))
        .args([
            "install",
            "--no-frozen-lockfile",
            "--ignore-scripts",
            "--config.manage-package-manager-versions=false",
            "--store-dir",
        ])
        .arg(&store)
        .output()
        .unwrap();
    if !legacy {
        let output = output.unwrap();
        let rules = PeerRules {
            version_matching: PeerVersionMatching::Pnpm12,
            ..PeerRules::default()
        };
        let project = output.project().unwrap();
        let reference = project["importers"]["app"]["dependencies"]["lib"]["version"]
            .as_str()
            .unwrap();
        let snapshot = format!("lib@{reference}");
        assert_eq!(
            project["snapshots"][&snapshot]["dependencies"]["react"],
            "19.0.0-rc.1"
        );
        let report = locksmith::inspect(&output, &rules, None).unwrap();
        assert!(
            report.peers.iter().any(|group| {
                let p = &group.requirement;
                p.requester == "lib@file:lib"
                    && p.peer == "react"
                    && p.provider == "react"
                    && p.wanted == "^19"
                    && p.resolved_version.as_deref() == Some("19.0.0-rc.1")
                    && p.status == locksmith::PeerStatus::OutOfRange
                    && p.disposition == locksmith::Disposition::Rejected
                    && group.bindings.iter().any(|binding| {
                        binding.snapshot == snapshot
                            && binding.reference.as_deref() == Some("19.0.0-rc.1")
                    })
            }),
            "{report:?}"
        );
        assert!(!strict_install.status.success());
        let log = format!(
            "{}\n{}",
            String::from_utf8_lossy(&strict_install.stdout),
            String::from_utf8_lossy(&strict_install.stderr)
        );
        assert!(log.contains("ERR_PNPM_PEER_DEP_ISSUES"), "{log}");
        return;
    }
    super::assert_success(strict_install);
    let output = output.unwrap();
    let rules = PeerRules {
        version_matching: PeerVersionMatching::Pnpm10,
        ..PeerRules::default()
    };
    assert!(inspect_peers(&output, &rules, None).is_empty());
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    let lock_before = fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap();
    native_install(&dir, &store, registry, true);
    assert_eq!(
        fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap(),
        lock_before
    );
    let resolved=Command::new("node").args(["-e",r#"
        const fs=require('node:fs');const {createRequire}=require('node:module');
        const req=createRequire(fs.realpathSync(process.argv[1]+'/app/node_modules/lib/package.json'));
        console.log(req('react/package.json').version);
    "#]).arg(&dir).output().unwrap();
    assert!(
        resolved.status.success(),
        "{}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    assert_eq!(
        String::from_utf8(resolved.stdout).unwrap().trim(),
        "19.0.0-rc.1"
    );
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn peer_inspection_neutral_wildcards_match_native_peer_check() {
    use std::collections::BTreeSet;

    let runner = super::pnpm_version();
    if runner.major() != 12 {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    // Generate composed comparator sets, including disjoint bounds, from
    // ordinary valid ranges. The native runner itself decides acceptance.
    let mut terms = vec![
        "*", "x", ">*", "<*", "<=*", ">=*", "0.x", "1.x", "^1", "~1", ">=1", "<1", ">=2", "<2",
        "1.2.3", ">1.2", "<=1.2",
    ];
    if runner >= &node_semver::Version::from((12, 28, 0)) {
        terms.push("^*");
    }
    let mut ranges: BTreeSet<String> = terms.iter().map(|term| (*term).to_owned()).collect();
    for first in &terms {
        for second in &terms {
            ranges.insert(format!("{first} {second}"));
        }
    }
    ranges.extend(
        [
            "X",
            "*.*",
            "*.0",
            "x.1.2",
            ">x.1.2",
            "<x.1.2",
            "workspace:*",
            "^2 || *",
            "* <1.0.0",
            "* 0 - 1",
            "*.* - 1",
            "*.0 - 1",
            "x.1.2 - 1",
            ">=0.0.0-0",
            "^0.0.0",
            ">=0.0.0",
            "* >=0.0.0",
            "* ^0",
            "* ^0.0",
            "* ^0.x",
            "* ^0.X.0",
            "* ~0",
            ">x",
            ">X",
            ">*.*",
            "> *",
            ">* || ^1",
            "<=x",
            "<= *",
            "1.0.0 - 2.0.0",
            ">=2.0.0 <1.0.0",
            ">= 2.0.0 < 1.0.0 || ^4",
            ">=2.0.0 <1.0.0 || ^4",
        ]
        .map(str::to_owned),
    );
    if runner >= &node_semver::Version::from((12, 28, 0)) {
        // Older native parsers panic on a spaced double equals sign.
        ranges.extend(["^v*", "~v*", "= =*"].map(str::to_owned));
        for prefix in ["^", "~"] {
            for major in ["0", "1", "2"] {
                for wildcard in ["x", "X", "*"] {
                    let term = format!("{prefix}{major}.{wildcard}.3");
                    ranges.insert(term.clone());
                    ranges.insert(format!("* {term}"));
                }
            }
        }
    }
    if runner >= &(12, 22, 0).into() {
        ranges.extend(
            [
                "==*",
                "1.2+build",
                "npm:host@1.2+build",
                "1.2.3 - 2.3.4 +build",
                "1.0.900719925474100",
                "1.0.9007199254740991",
                ">=2.0.0 <2.0.9007199254740991",
            ]
            .map(str::to_owned),
        );
    }
    let ranges: Vec<_> = ranges.into_iter().collect();
    for version in [
        "0.0.0-alpha.1",
        "0.0.0",
        "0.1.0-beta.1",
        "0.1.0",
        "0.8.0",
        "1.0.0-rc.1",
        "1.0.0",
        "1.2.3-rc.0",
        "1.2.3",
        "1.3.0-alpha.1",
        "2.0.0-beta.1",
        "2.0.0",
        "2.1.0",
        "4.1.0",
    ] {
        let host = format!("host@{version}");
        let mut manifest = json!({"private":true,"name":"fixture","dependencies":{"host":version}});
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"host":{"specifier":version,"version":version}}}},
            "packages":{(&host):{"resolution":{"integrity":"sha512-x"}}},
            "snapshots":{(&host):{}}
        });
        for (index, wanted) in ranges.iter().enumerate() {
            let name = format!("consumer-{index}");
            let reference = format!("1.0.0(host@{version})");
            manifest["dependencies"][&name] = "1.0.0".into();
            doc["importers"]["."]["dependencies"][&name] =
                json!({"specifier":"1.0.0","version":reference});
            doc["packages"][format!("{name}@1.0.0")] =
                json!({"resolution":{"integrity":"sha512-x"},"peerDependencies":{"host":wanted}});
            doc["snapshots"][format!("{name}@{reference}")] =
                json!({"dependencies":{"host":version}});
        }
        fs::write(root.path().join("package.json"), manifest.to_string()).unwrap();
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        fs::write(
            root.path().join("pnpm-lock.yaml"),
            lock.to_yaml(Default::default()).unwrap(),
        )
        .unwrap();
        let output = Command::new(env::var_os("PNPM_BIN").unwrap())
            .current_dir(root.path())
            .env("CI", "true")
            .args(["peers", "check", "--json"])
            .output()
            .unwrap();
        let native: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "invalid native peer report: {err}, {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert!(
            matches!(output.status.code(), Some(0 | 1)),
            "{version}: {native}"
        );
        assert!(native.get("error").is_none(), "{version}: {native}");
        let mut native_bad = BTreeSet::new();
        for member in native.as_object().unwrap().values() {
            if let Some(findings) = member["bad"].get("host") {
                for issue in findings.as_array().unwrap() {
                    let name = issue["parents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|parent| parent["name"].as_str())
                        .find(|name| name.starts_with("consumer-"))
                        .expect("native requester");
                    native_bad.insert(name);
                }
            }
        }
        let report = locksmith::inspect(
            &lock,
            &PeerRules {
                version_matching: PeerVersionMatching::for_pnpm(Some(runner)),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let actual: BTreeSet<_> = report
            .peers
            .iter()
            .filter(|group| group.requirement.disposition == locksmith::Disposition::Rejected)
            .map(|group| group.requirement.requester.split('@').next().unwrap())
            .collect();
        let diagnostics: BTreeSet<_> = report
            .peers
            .iter()
            .map(|group| group.requirement.requester.split('@').next().unwrap())
            .collect();
        for (index, wanted) in ranges.iter().enumerate() {
            let name = format!("consumer-{index}");
            assert_eq!(
                actual.contains(name.as_str()),
                native_bad.contains(name.as_str()),
                "pnpm {runner}, {version}, {wanted}"
            );
            if matches!(wanted.as_str(), "^v*" | "~v*") {
                assert_eq!(
                    diagnostics.contains(name.as_str()),
                    native_bad.contains(name.as_str()),
                    "pnpm {runner}, {version}, {wanted}"
                );
            }
        }
    }
}
