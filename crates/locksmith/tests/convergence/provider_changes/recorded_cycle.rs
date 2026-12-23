use super::{change, lock, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge,
};
use serde_json::json;

const OLD: &str = "6.0.2";
const NEW: &str = "7.0.2";

fn typescript_peer(version: &str) -> String {
    format!("1.0.0(typescript@{version})")
}

fn resolver(version: &str) -> String {
    format!("1.0.0(bridge@{})(plugin@1.0.0)", typescript_peer(version))
}

fn workspace(cli: &str, linter: &str) -> Lockfile {
    let catalog = if cli == OLD {
        "catalog:"
    } else {
        "catalog:typescript"
    };
    let pin = |spec: &str, raw: &str| json!({"specifier":spec,"version":raw});
    let importers = json!({
        ".":{"devDependencies":{"typescript":pin("catalog:",OLD)}},
        "node-cli":{"dependencies":{
            "bridge":pin("*",&typescript_peer(cli)), "resolver":pin("*",&resolver(cli)),
            "typescript":pin(catalog,cli)
        },"devDependencies":{"@n8n/typescript-config":pin("workspace:*","link:../typescript-config")}},
        "tools":{"dependencies":{"linter":pin("1.0.0","1.0.0")}},
        "typescript-config":{}
    });
    let mut snapshots = json!({
        format!("typescript@{OLD}"): {}, format!("typescript@{NEW}"): {},
        "linter@1.0.0":{"dependencies":{"resolver":resolver(NEW),"typescript":linter}}
    });
    // pnpm shortens the recursive resolver in the suffix. The utils snapshot
    // still points back to the full concrete resolver. Only TS7 has the parser.
    for version in [OLD, NEW].into_iter().filter(|v| *v == cli || *v == NEW) {
        let peer = typescript_peer(version);
        let cycle = resolver(version);
        let plugin = if version == NEW {
            format!("1.0.0(parser@{peer})(resolver@1.0.0)")
        } else {
            "1.0.0(resolver@1.0.0)".into()
        };
        snapshots[format!("bridge@{peer}")] = json!({"dependencies":{"typescript":version}});
        snapshots[format!("resolver@{cycle}")] =
            json!({"optionalDependencies":{"bridge":peer,"plugin":plugin}});
        let reader = format!("plugin@{plugin}");
        let utils = format!("utils@{plugin}");
        snapshots[&reader] = json!({"dependencies":{"utils":plugin},"transitivePeerDependencies":["resolver"],"optional":true});
        snapshots[&utils] = json!({"optionalDependencies":{"resolver":cycle},"optional":true});
        if version == NEW {
            snapshots[format!("parser@{peer}")] =
                json!({"dependencies":{"typescript":version},"optional":true});
            snapshots[&reader]["optionalDependencies"]["parser"] = peer.as_str().into();
            snapshots[&utils]["optionalDependencies"]["parser"] = peer.into();
        }
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    doc["catalogs"] =
        json!({"default":{"typescript":pin(OLD,OLD)},"typescript":{"typescript":pin(NEW,NEW)}});
    for (name, peers, optional) in [
        ("bridge", json!({"typescript":"*"}), false),
        ("parser", json!({"typescript":"*"}), false),
        ("resolver", json!({"bridge":"*","plugin":"*"}), true),
        ("plugin", json!({"parser":"*"}), true),
        ("utils", json!({"parser":"*","resolver":"*"}), true),
    ] {
        let pkg = &mut doc["packages"][format!("{name}@1.0.0")];
        if optional {
            for peer in peers.as_object().unwrap().keys() {
                pkg["peerDependenciesMeta"][peer] = json!({"optional":true});
            }
        }
        pkg["peerDependencies"] = peers;
    }
    parse(doc)
}

fn upgrade(base: &Lockfile, installed: &Lockfile) -> Result<Lockfile, LockfileError> {
    for source in [base, installed] {
        source.validate(Default::default()).unwrap();
    }
    let manifest = |catalog| {
        json!({
            "dependencies":{"bridge":"*","resolver":"*","typescript":catalog},
            "devDependencies":{"@n8n/typescript-config":"workspace:*"}
        })
    };
    let before = manifest("catalog:");
    let after = manifest("catalog:typescript");
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"catalog":{"typescript":OLD},"catalogs":{"typescript":{"typescript":NEW}}}),
        &"10.32.1".parse().unwrap(),
    )
    .unwrap();
    converge(
        base,
        installed,
        &[change("node-cli", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
}

#[test]
fn moving_to_the_installed_resolver_cycle_keeps_its_parser_and_concrete_back_edge() {
    let base = workspace(OLD, NEW);
    let installed = workspace(NEW, NEW);
    let result = upgrade(&base, &installed).unwrap();
    assert!(result.documents_equal(&installed));
    let doc = result.project().unwrap();
    let records = &doc["snapshots"];
    let pin = doc["importers"]["node-cli"]["dependencies"]["resolver"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(records["linter@1.0.0"]["dependencies"]["resolver"], pin);
    let plugin = records[format!("resolver@{pin}")]["optionalDependencies"]["plugin"]
        .as_str()
        .unwrap();
    let body = &records[format!("plugin@{plugin}")];
    let parser = body["optionalDependencies"]["parser"].as_str().unwrap();
    assert_eq!(
        records[format!("parser@{parser}")]["dependencies"]["typescript"],
        NEW
    );
    let utils = body["dependencies"]["utils"].as_str().unwrap();
    assert_eq!(
        records[format!("utils@{utils}")]["optionalDependencies"]["resolver"],
        pin
    );
    result.validate(Default::default()).unwrap();
    assert_eq!(
        upgrade(&base, &result)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        result.to_yaml(Default::default()).unwrap()
    );
}

#[test]
fn matching_resolver_records_do_not_authorize_a_cycle_under_a_different_typescript_supplier() {
    let base = workspace(OLD, OLD);
    let installed = workspace(NEW, NEW);
    let key = format!("resolver@{}", resolver(NEW));
    assert_eq!(
        base.project().unwrap()["snapshots"][&key],
        installed.project().unwrap()["snapshots"][&key]
    );
    // Keeping the unchanged linter declaration retains its previous TypeScript.
    // The installed linter only witnesses the resolver under the new supplier.
    let error = upgrade(&base, &installed).unwrap_err();
    assert!(
        matches!(error, LockfileError::Conflicts(conflicts) if conflicts.iter().any(
            |c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", key.as_str()]
        ))
    );
}
