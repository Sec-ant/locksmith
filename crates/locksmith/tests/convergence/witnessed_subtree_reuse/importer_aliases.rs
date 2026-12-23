use super::{ADDED, BASE, installed_graph, installed_locks, json, lock, pin};
use locksmith::Lockfile;
use serde_json::Value;

const OUTER: &str = "3.0.0";
const LOCAL: &str = "4.0.0";

#[derive(Clone, Copy)]
enum Suppliers {
    WorkspaceAlias,
    WorkspaceAliasAndNamedCard,
    NamedWorkspaceAndCardAlias,
}

// The plugin's automatic host has its own renderer peer. The workspace and
// the card can supply different renderer releases with different engines.
fn graph(added: bool, suppliers: Suppliers) -> Value {
    let named_card = matches!(suppliers, Suppliers::WorkspaceAliasAndNamedCard);
    let workspace_alias = !matches!(suppliers, Suppliers::NamedWorkspaceAndCardAlias);
    let release = if named_card { ADDED } else { BASE };
    let historical_engine = if named_card { LOCAL } else { OUTER };
    let renderer = |release, engine| format!("{release}(engine@{engine})");
    let host = |version, engine| format!("{version}(renderer@{})", renderer(release, engine));
    let plugin = |host: &str| format!("{BASE}(host@{host})");
    let retained = host(BASE, historical_engine);
    let installed = host(ADDED, ADDED);
    let outer = renderer(BASE, OUTER);
    let mut feature = json!({"engine":pin(OUTER, OUTER)});
    if workspace_alias {
        feature["outside"] = pin("npm:renderer@1.0.0", &format!("renderer@{outer}"));
    } else {
        feature["renderer"] = pin(BASE, &outer);
    }
    let mut roots = json!({".":{}, "archive":{"dependencies":{
        "engine": pin(historical_engine, historical_engine), "host":pin(BASE,&retained),
        "plugin":pin(BASE,&plugin(&retained)), "renderer":pin(release,&renderer(release,historical_engine))
    }}, "feature":{"dependencies":feature},"tools":{"dependencies":{"engine":pin(ADDED,ADDED)}}});
    let mut records = json!({
        format!("engine@{OUTER}"): {}, format!("engine@{ADDED}"): {}, format!("engine@{historical_engine}"): {},
        format!("renderer@{outer}"):{"dependencies":{"engine":OUTER}},
        format!("renderer@{}",renderer(release,historical_engine)):{"dependencies":{"engine":historical_engine}},
        format!("host@{retained}"):{"dependencies":{"renderer":renderer(release,historical_engine)}},
        format!("plugin@{}",plugin(&retained)):{"dependencies":{"host":retained}}
    });
    if added {
        let card = plugin(&installed);
        let mut deps = json!({"plugin":card,"engine":LOCAL});
        if !matches!(suppliers, Suppliers::WorkspaceAlias) {
            let local = renderer(ADDED, LOCAL);
            if named_card {
                deps["renderer"] = local.clone().into();
            } else {
                deps["inside"] = format!("renderer@{local}").into();
            }
            records[format!("renderer@{local}")] = json!({"dependencies":{"engine":LOCAL}});
        }
        roots["feature"]["dependencies"]["card"] = pin(BASE, &card);
        records[format!("engine@{LOCAL}")] = json!({});
        records[format!("renderer@{}", renderer(release, ADDED))] =
            json!({"dependencies":{"engine":ADDED}});
        records[format!("host@{installed}")] =
            json!({"dependencies":{"renderer":renderer(release,ADDED)}});
        records[format!("plugin@{card}")] = json!({"dependencies":{"host":installed}});
        records[format!("card@{card}")] =
            json!({"dependencies":deps,"transitivePeerDependencies":["host"]});
    }
    let mut doc = lock(roots, records).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    for (name, peer) in [
        ("renderer", "engine"),
        ("host", "renderer"),
        ("plugin", "host"),
    ] {
        for version in [BASE, ADDED] {
            if let Some(pkg) = doc["packages"].get_mut(format!("{name}@{version}")) {
                pkg["peerDependencies"] = json!({peer:"*"});
            }
        }
    }
    doc
}

#[test]
fn an_auto_hosts_renderer_respects_the_workspace_and_card_npm_aliases() {
    for suppliers in [
        Suppliers::WorkspaceAlias,
        Suppliers::WorkspaceAliasAndNamedCard,
        Suppliers::NamedWorkspaceAndCardAlias,
    ] {
        let target = graph(false, suppliers);
        let installed = graph(true, suppliers);
        let out = installed_graph(&target, &installed);
        let doc = out.project().unwrap();
        let root = &doc["importers"]["feature"]["dependencies"];
        let edges = |name: &str, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let card = edges("card", &root["card"]["version"]);
        let plugin = edges("plugin", &card["plugin"]);
        let selected = &edges("host", &plugin["host"])["renderer"];
        match suppliers {
            Suppliers::WorkspaceAlias | Suppliers::NamedWorkspaceAndCardAlias => {
                let binding = "1.0.0(engine@3.0.0)";
                assert_eq!(selected, binding);
                assert_eq!(
                    plugin["host"],
                    doc["importers"]["archive"]["dependencies"]["host"]["version"]
                );
                if matches!(suppliers, Suppliers::NamedWorkspaceAndCardAlias) {
                    assert_eq!(card["inside"], "renderer@2.0.0(engine@4.0.0)");
                } else {
                    assert_eq!(root["outside"]["version"], format!("renderer@{binding}"));
                }
            }
            Suppliers::WorkspaceAliasAndNamedCard => {
                assert_eq!(root["outside"]["version"], "renderer@1.0.0(engine@3.0.0)");
                assert_eq!(card["renderer"], "2.0.0(engine@4.0.0)");
                // The host keeps renderer@2. Its own automatic installation
                // can retain engine@2 or use the workspace's engine@3.
                assert!(matches!(
                    selected.as_str(),
                    Some("2.0.0(engine@2.0.0)" | "2.0.0(engine@3.0.0)")
                ));
            }
        }
    }
}

#[test]
fn a_v13_viewers_peer_and_a_cards_ordinary_dependency_keep_the_same_plugin() {
    let base = Lockfile::parse(include_str!(
        "../../fixtures/outer-renderer/v13-viewer-base.yaml"
    ))
    .unwrap();
    let input = Lockfile::parse(include_str!(
        "../../fixtures/outer-renderer/v13-viewer-installed.yaml"
    ))
    .unwrap();
    let result = installed_locks(&base, &input, &["apps/feature"]);
    // pnpm records the viewer's plugin as a below binding on lookout.
    // Both consumers resolve to one directory before and after convergence.
    for (lock, host, engine) in [(&input, ADDED, ADDED), (&result, BASE, OUTER)] {
        let doc = lock.project().unwrap();
        let root = &doc["importers"]["apps/feature"]["dependencies"];
        let edges = |name: &str, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let card = edges("card", &root["card"]["version"]);
        let lookout = edges("lookout", &root["lookout"]["version"]);
        let viewer = edges("viewer", &lookout["viewer"]);
        assert_eq!(card["plugin"], viewer["plugin"]);
        let plugin = edges("plugin", &viewer["plugin"]);
        assert_eq!(
            plugin["host"].as_str().unwrap().split('(').next(),
            Some(host)
        );
        let host_edges = edges("host", &plugin["host"]);
        assert_eq!(edges("renderer", &host_edges["renderer"])["engine"], engine);
    }
}

#[test]
fn a_renderer_can_supply_itself_to_a_peer_in_its_own_helper_subtree() {
    let base = Lockfile::parse(include_str!(
        "../../fixtures/outer-renderer/v9-self-renderer-base.yaml"
    ))
    .unwrap();
    let input = Lockfile::parse(include_str!(
        "../../fixtures/outer-renderer/v9-self-renderer-installed.yaml"
    ))
    .unwrap();
    let out = installed_locks(&base, &input, &["apps/feature"]);
    for lock in [&input, &out] {
        let doc = lock.project().unwrap();
        let root = &doc["importers"]["apps/feature"]["dependencies"];
        let edges = |name: &str, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let plugin = &edges("card", &root["card"]["version"])["plugin"];
        let host = &edges("plugin", plugin)["host"];
        let renderer = &edges("host", host)["renderer"];
        let helper = &edges("renderer", renderer)["helper"];
        assert_eq!(&edges("helper", helper)["plugin"], plugin);
        let outer = root["outside"]["version"].as_str().unwrap();
        assert_eq!(doc["snapshots"][outer]["dependencies"]["engine"], OUTER);
    }
}

#[test]
fn a_retained_orphan_can_share_a_live_kernel_without_losing_its_renderer_alias() {
    use locksmith::{ConvergeOptions, ValidateOptions, WorkspaceConfig, converge};
    let observer = "observer@1.0.0(plugin@1.0.0)";
    let cfg = WorkspaceConfig::from_pnpm(
        &json!({"dedupePeers":true,"resolvePeersFromWorkspaceRoot":false}),
    )
    .unwrap();
    let options = ConvergeOptions {
        configuration: Some(&cfg),
        ..Default::default()
    };
    for has_alias in [false, true] {
        let read = |text: &str| {
            let lock = Lockfile::parse(text).unwrap();
            if !has_alias {
                return lock;
            }
            let mut doc = lock.project().unwrap().clone();
            // In the second native registry, observer also installs renderer
            // under "inside". Its package still has no importer of its own.
            doc["packages"]["observer@1.0.0"]["resolution"]["integrity"]="sha512-1ZjaKTrX3yAiYB2oSazCz9j+UbaoAXNqTlF1ZOs4tJhusZXl3uGwGj4AYNkoItMlLWXsc6TUoFS85rvpDxTjXA==".into();
            doc["snapshots"][observer]["dependencies"]["inside"] =
                "renderer@1.0.0(engine@2.0.0)".into();
            doc["snapshots"][observer]["dependencies"]["engine"] = ADDED.into();
            doc["snapshots"]["renderer@1.0.0(engine@2.0.0)"] =
                json!({"dependencies":{"engine":ADDED}});
            super::parse(doc)
        };
        let base = read(include_str!(
            "../../fixtures/outer-renderer/v9-retained-observer-base.yaml"
        ));
        let input = read(include_str!(
            "../../fixtures/outer-renderer/v9-retained-observer-installed.yaml"
        ));
        let before = super::manifest(base.project().unwrap(), "apps/feature");
        let after = super::manifest(input.project().unwrap(), "apps/feature");
        let changes = [crate::change("apps/feature", &before, &after)];
        let out = converge(&base, &input, &changes, options).unwrap();
        let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
        parsed.validate(ValidateOptions::default()).unwrap();
        assert!(parsed.documents_equal(&out));
        let doc = parsed.project().unwrap();
        assert_eq!(
            doc["snapshots"][observer],
            base.project().unwrap()["snapshots"][observer]
        );
        let retained = &doc["snapshots"][observer]["dependencies"];
        let actual = &doc["importers"]["apps/feature"]["dependencies"];
        assert_eq!(retained["kernel"], actual["kernel"]["version"]);
        let kernel = retained["kernel"].as_str().unwrap();
        let plugin = &doc["snapshots"][format!("kernel@{kernel}")]["dependencies"]["plugin"];
        assert_eq!(*plugin, actual["plugin"]["version"]);
        let host = &doc["snapshots"][format!("plugin@{}", plugin.as_str().unwrap())]["dependencies"]
            ["host"];
        let renderer = &doc["snapshots"][format!("host@{}", host.as_str().unwrap())]["dependencies"]
            ["renderer"];
        if has_alias {
            assert_eq!(
                retained["inside"],
                format!("renderer@{}", renderer.as_str().unwrap())
            );
        } else {
            assert_eq!(
                *host,
                doc["importers"]["apps/aaa-stable"]["dependencies"]["host"]["version"]
            );
        }
        assert!(
            converge(&base, &parsed, &changes, options)
                .unwrap()
                .documents_equal(&parsed)
        );
    }
}
