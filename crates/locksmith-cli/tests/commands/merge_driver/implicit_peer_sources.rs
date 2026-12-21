use super::*;

fn source(host: &str, shell: &str, plugin: &str) -> Value {
    let shell_pin = format!("{shell}(host@{host})(plugin@{plugin})");
    json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "importers":{".":{"devDependencies":{
            "host":{"specifier":host,"version":host},
            "shell":{"specifier":shell,"version":shell_pin}
        }}},
        "packages":{
            format!("host@{host}"):{"resolution":{"integrity":"sha512-host"}},
            format!("shell@{shell}"):{"resolution":{"integrity":"sha512-shell"},
                "peerDependencies":{"host":"*","plugin":"*"}},
            "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"}}
        },
        "snapshots":{
            format!("host@{host}"): {},
            format!("shell@{shell_pin}"):{"dependencies":{"host":host,"plugin":plugin}}
        }
    })
}

// Each consumer needs a distinct x peer for the same provider release.
fn split_consumers(doc: &mut Value) -> Value {
    doc["packages"]["provider@1.0.0"] = json!({
        "resolution":{"integrity":"sha512-provider"},"peerDependencies":{"x":"*"}
    });
    let mut dependencies = json!({});
    for (name, version) in [("left", "1.0.0"), ("right", "2.0.0")] {
        let provider = format!("1.0.0(x@{version})");
        let pin = format!("1.0.0(provider@{provider})");
        doc["packages"][format!("x@{version}")] = json!({"resolution":{"integrity":"sha512-x"}});
        doc["snapshots"][format!("x@{version}")] = json!({});
        doc["snapshots"][format!("provider@{provider}")] = json!({"dependencies":{"x":version}});
        doc["packages"][format!("{name}@1.0.0")] = json!({
            "resolution":{"integrity":format!("sha512-{name}")},"peerDependencies":{"provider":"*"}
        });
        doc["snapshots"][format!("{name}@{pin}")] = json!({"dependencies":{"provider":provider}});
        dependencies[name] = json!(pin);
    }
    dependencies
}

const CYCLIC_PLUGIN: &str = "1.0.0(runner@1.0.0)";

fn runner_cycle(host: &str, shell: &str, runner: &str) -> Value {
    let mut doc = source(host, shell, CYCLIC_PLUGIN);
    doc["packages"]["runner@1.0.0"] = json!({
        "resolution":{"integrity":"sha512-runner"},"peerDependencies":{"plugin":"*"}
    });
    doc["snapshots"][format!("runner@{runner}")] = json!({"dependencies":{"plugin":CYCLIC_PLUGIN}});
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"runner":"*"});
    doc["snapshots"][format!("plugin@{CYCLIC_PLUGIN}")] = json!({"dependencies":{"runner":runner}});
    let shell = doc["importers"]["."]["devDependencies"]["shell"]["version"]
        .as_str()
        .unwrap();
    let key = format!("shell@{shell}");
    doc["snapshots"][key]["dependencies"]["runner"] = json!(runner);
    doc
}

fn merge_sources(make: impl Fn(&str, &str) -> Value) -> Output {
    let repo = Repo::new();
    for (path, host, shell) in [
        ("base.yaml", "1.0.0", "1.0.0"),
        ("ours.yaml", "2.0.0", "1.0.0"),
        ("theirs.yaml", "1.0.0", "2.0.0"),
    ] {
        repo.write(path, &make(host, shell).to_string());
    }
    let config = json!({"autoInstallPeers":false});
    let context = json!({
        "target":"ours","configuration":config,"configurations":[config,config,config],
        "manifests":{".":{"devDependencies":{"host":"2.0.0","shell":"2.0.0"}}},"patches":{}
    });
    repo.write("context.json", &context.to_string());
    repo.cmd(
        CLI,
        &[
            "merge",
            "--context",
            "context.json",
            "base.yaml",
            "ours.yaml",
            "theirs.yaml",
        ],
    )
}

#[test]
fn an_implicit_peer_keeps_both_concrete_providers_under_a_version_only_or_unknown_hash() {
    // The first is pnpm's truncated SHA-256 of "provider@1.0.0".
    for hash in [
        "0ade5b35832fcd78ee60fda41a6bd468",
        "ffffffffffffffffffffffffffffffff",
    ] {
        let plugin = format!("1.0.0({hash})");
        let result = merge_sources(|host, shell| {
            let mut doc = source(host, shell, &plugin);
            let consumers = split_consumers(&mut doc);
            doc["snapshots"][format!("plugin@{plugin}")] = json!({
                "dependencies":consumers,"transitivePeerDependencies":["provider"]
            });
            doc
        });
        assert!(result.status.success(), "{}", report(&result));
        let doc = graph(&result.stdout);
        let roots = &doc["importers"]["."]["devDependencies"];
        assert_eq!(roots["host"]["version"], "2.0.0");
        let shell = roots["shell"]["version"].as_str().unwrap();
        let snapshots = &doc["snapshots"];
        assert_eq!(
            snapshots[format!("shell@{shell}")]["dependencies"]["plugin"],
            plugin
        );
        let children = &snapshots[format!("plugin@{plugin}")]["dependencies"];
        for (name, version) in [("left", "1.0.0"), ("right", "2.0.0")] {
            let pin = children[name].as_str().unwrap();
            let provider = snapshots[format!("{name}@{pin}")]["dependencies"]["provider"]
                .as_str()
                .unwrap();
            assert_eq!(
                snapshots[format!("provider@{provider}")]["dependencies"]["x"],
                version
            );
        }
    }
}

#[test]
fn changing_the_host_of_a_cyclic_provider_requires_its_concrete_bindings() {
    let runner = "1.0.0(ffffffffffffffffffffffffffffffff)";
    let result = merge_sources(|host, shell| {
        let mut doc = runner_cycle(host, shell, runner);
        let mut deps = split_consumers(&mut doc);
        deps["host"] = json!(host);
        deps["plugin"] = json!(CYCLIC_PLUGIN);
        doc["packages"]["runner@1.0.0"]["peerDependencies"]["host"] = json!("*");
        doc["snapshots"][format!("runner@{runner}")] =
            json!({"dependencies":deps,"transitivePeerDependencies":["provider"]});
        doc
    });
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains("importers / . / shell"), "{diagnostic}");
    assert!(
        diagnostic.contains("peer bindings cannot be rebuilt"),
        "{diagnostic}"
    );
}

#[test]
fn an_independent_peer_cycle_survives_a_host_upgrade() {
    let runner = "1.0.0(plugin@1.0.0)";
    let result = merge_sources(|host, shell| runner_cycle(host, shell, runner));
    assert!(result.status.success(), "{}", report(&result));
    let doc = graph(&result.stdout);
    let root = &doc["importers"]["."]["devDependencies"];
    let shell = root["shell"]["version"].as_str().unwrap();
    let snapshots = &doc["snapshots"];
    let deps = &snapshots[format!("shell@{shell}")]["dependencies"];
    assert_eq!(deps["host"], "2.0.0");
    assert_eq!(deps["runner"], runner);
    assert_eq!(deps["plugin"], CYCLIC_PLUGIN);
    assert_eq!(
        snapshots[format!("runner@{runner}")]["dependencies"]["plugin"],
        CYCLIC_PLUGIN
    );
    assert_eq!(
        snapshots[format!("plugin@{CYCLIC_PLUGIN}")]["dependencies"]["runner"],
        runner
    );
}
