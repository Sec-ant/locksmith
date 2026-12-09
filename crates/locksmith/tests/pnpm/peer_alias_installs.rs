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
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn contextual_peer_prereleases_follow_the_package_manager_policy() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let version = Command::new(env::var_os("PNPM_BIN").unwrap())
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap().trim().to_owned();
    let legacy = version.split('.').next().unwrap().parse::<u32>().unwrap() < 12;
    let root_manifest = json!({"private":true,"packageManager":format!("pnpm@{version}")});
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("workspace");
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("lib")).unwrap();
    let app = json!({"name":"app","private":true,"dependencies":{"lib":"workspace:*","react":"19.0.0-rc.1"},"dependenciesMeta":{"lib":{"injected":true}}});
    let lib = json!({"name":"lib","version":"1.0.0","peerDependencies":{"react":"^19"}});
    let before =
        json!({"packages":["app","lib"],"dedupeInjectedDeps":false,"strictPeerDependencies":false});
    let config =
        json!({"packages":["app","lib"],"dedupeInjectedDeps":false,"strictPeerDependencies":true});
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
    let store = root.path().join("store");
    install(&dir, &store, false);
    let input = Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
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
    let strict_dir = root.path().join("strict");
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
        .args([
            "install",
            "--no-frozen-lockfile",
            "--ignore-scripts",
            "--registry=https://registry.npmjs.org",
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
        assert!(!inspect_peers(&output, &rules, None).is_empty());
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
    install(&dir, &store, true);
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
