use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, Value, WorkspaceConfig, converge};
use serde_json::json;

// pnpm 12.30 installs paint for host 1. Both the adapter and the plugin can
// then use that optional peer. Host 2 does not supply it. The tool must use
// the same plugin instance as its sibling even though its own key stays flat.
fn workspace(host: &str, leaf: &str) -> (Value, Value) {
    let painted = host == "1.0.0";
    let suffix = if painted { "(paint@1.0.0)" } else { "" };
    let provider = format!("{host}{suffix}");
    let adapter = format!("1.0.0{suffix}");
    let plugin = format!("1.0.0(host@{host}){suffix}");
    let suite = format!("1.0.0(adapter@1.0.0)(host@{host}){suffix}");
    let tool = "1.0.0(plugin@1.0.0)";
    let manifest = json!({"dependencies":{"host":host,"suite":"1.0.0","leaf":"^1"}});
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{
            "host":{"specifier":host,"version":provider},
            "suite":{"specifier":"1.0.0","version":suite},
            "leaf":{"specifier":"^1","version":leaf}
        }}},
        "packages":{
            format!("host@{host}"):{"resolution":{"integrity":format!("sha512-host-{host}")}},
            format!("leaf@{leaf}"):{"resolution":{"integrity":format!("sha512-leaf-{leaf}")}},
            "adapter@1.0.0":{"resolution":{"integrity":"sha512-adapter"},
                "peerDependencies":{"paint":"*"},"peerDependenciesMeta":{"paint":{"optional":true}}},
            "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},
                "peerDependencies":{"host":"*","paint":"*"},"peerDependenciesMeta":{"paint":{"optional":true}}},
            "tool@1.0.0":{"resolution":{"integrity":"sha512-tool"},"peerDependencies":{"plugin":"^1"}},
            "suite@1.0.0":{"resolution":{"integrity":"sha512-suite"},"peerDependencies":{"adapter":"^1"}}
        },
        "snapshots":{
            format!("host@{provider}"): {},
            format!("leaf@{leaf}"): {},
            format!("adapter@{adapter}"): {},
            format!("plugin@{plugin}"): {"dependencies":{"host":provider}},
            format!("tool@{tool}"): {"dependencies":{"plugin":plugin}},
            format!("suite@{suite}"): {"dependencies":{"adapter":adapter,"plugin":plugin,"tool":tool},
                "transitivePeerDependencies":["host","paint"]}
        }
    });
    if painted {
        doc["packages"]["paint@1.0.0"] = json!({"resolution":{"integrity":"sha512-paint"}});
        doc["snapshots"]["paint@1.0.0"] = json!({});
        doc["packages"][format!("host@{host}")]["peerDependencies"] = json!({"paint":"1.0.0"});
        doc["snapshots"][format!("host@{provider}")]["dependencies"] = json!({"paint":"1.0.0"});
        for key in [format!("adapter@{adapter}"), format!("plugin@{plugin}")] {
            doc["snapshots"][key]["optionalDependencies"] = json!({"paint":"1.0.0"});
        }
    }
    (doc, manifest)
}

fn config() -> WorkspaceConfig {
    WorkspaceConfig::from_pnpm_version(&json!({"dedupePeers":true}), &"12.30.1".parse().unwrap())
        .unwrap()
}

fn check_rejection(error: LockfileError) {
    let LockfileError::ResolutionRequired { path, message, .. } = error else {
        panic!("expected unresolved peers, got {error}");
    };
    assert_eq!(path, ["importers", ".", "dependencies", "suite"]);
    assert!(message.contains("paint"), "{message}");
}

#[test]
fn a_changed_automatic_peer_set_moves_the_plugin_and_its_reader_together() {
    let config = config();
    for (old, new) in [("1.0.0", "2.0.0"), ("2.0.0", "1.0.0")] {
        let (base, before) = workspace(old, "1.0.0");
        let (installed, after) = workspace(new, "1.1.0");
        let base = parse(base);
        let edits = [change(".", &before, &after)];
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let out = converge(&base, &parse(installed.clone()), &edits, options).unwrap();
        let (expected, _) = workspace(new, "1.0.0");
        assert!(out.documents_equal(&parse(expected)));
        let again = converge(&base, &out, &edits, options).unwrap();
        assert!(out.documents_equal(&again));

        let mut changed = installed;
        changed["packages"]["plugin@1.0.0"]["resolution"]["integrity"] = "sha512-replaced".into();
        check_rejection(converge(&base, &parse(changed), &edits, options).unwrap_err());
    }
}

#[test]
fn unresolved_peer_diagnostics_bound_the_displayed_name() {
    let config = config();
    let (base, before) = workspace("1.0.0", "1.0.0");
    let (mut installed, after) = workspace("2.0.0", "1.1.0");
    installed["packages"]["plugin@1.0.0"]["resolution"]["integrity"] = "sha512-replaced".into();
    for (name, display) in [
        ("p".repeat(214), true),
        ("p".repeat(215), false),
        ("https://example.invalid/private".into(), false),
    ] {
        let renamed =
            |doc: &Value| Lockfile::parse(&doc.to_string().replace("paint", &name)).unwrap();
        let error = converge(
            &renamed(&base),
            &renamed(&installed),
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap_err();
        let LockfileError::ResolutionRequired { path, message, .. } = error else {
            panic!("expected unresolved peers, got {error}");
        };
        assert_eq!(path, ["importers", ".", "dependencies", "suite"]);
        assert_eq!(message.contains(&name), display);
    }
}

fn suite(doc: &mut Value) -> &mut Value {
    let version = doc["importers"]["."]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    let key = format!("suite@{version}");
    &mut doc["snapshots"][key]["dependencies"]
}

#[test]
fn an_installed_group_keeps_a_private_host_below_an_ordinary_child() {
    let make = |host| {
        let (mut doc, manifest) = workspace(host, "1.0.0");
        suite(&mut doc)["private"] = "1.0.0".into();
        for name in ["private@1.0.0", "reader@1.0.0", "host@3.0.0"] {
            doc["packages"][name] = json!({"resolution":{"integrity":format!("sha512-{name}")}});
        }
        doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"host":"^3"});
        doc["snapshots"]["private@1.0.0"] = json!({"dependencies":{
            "host":"3.0.0", "reader":"1.0.0(host@3.0.0)"
        }});
        doc["snapshots"]["reader@1.0.0(host@3.0.0)"] = json!({"dependencies":{"host":"3.0.0"}});
        doc["snapshots"]["host@3.0.0"] = json!({});
        (parse(doc), manifest)
    };
    let (base, before) = make("1.0.0");
    let (native, after) = make("2.0.0");
    let out = converge(
        &base,
        &native,
        &[change(".", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.documents_equal(&native));
    let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(parsed.documents_equal(&native));
}

#[test]
fn the_installed_adapter_cannot_override_a_retained_importer_peer() {
    let make = |host, leaf| {
        let (mut doc, manifest) = workspace(host, leaf);
        let deps = suite(&mut doc);
        let original = deps["adapter"].as_str().unwrap();
        let version = format!("1.0.0(leaf@{leaf}){}", &original["1.0.0".len()..]);
        let key = format!("adapter@{original}");
        deps["adapter"] = version.clone().into();
        doc["packages"]["adapter@1.0.0"]["peerDependencies"]["leaf"] = "^1".into();
        let records = doc["snapshots"].as_object_mut().unwrap();
        let mut adapter = records.remove(&key).unwrap();
        adapter["dependencies"] = json!({"leaf":leaf});
        records.insert(format!("adapter@{version}"), adapter);
        (parse(doc), manifest)
    };
    let (base, before) = make("1.0.0", "1.0.0");
    let (native, after) = make("2.0.0", "1.1.0");
    check_rejection(
        converge(
            &base,
            &native,
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config()),
                ..Default::default()
            },
        )
        .unwrap_err(),
    );
}
