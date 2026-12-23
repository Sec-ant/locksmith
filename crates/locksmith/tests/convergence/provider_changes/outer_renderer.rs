use super::super::{change, lock, parse};
use locksmith::{
    ConvergeOptions, Lockfile, MergeContext, MergeTarget, WorkspaceConfig, converge, merge,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const FEATURE: &str = "apps/feature";
const STABLE: &str = "apps/aaa-stable";

#[derive(Clone, Copy)]
struct RendererLayout {
    feature_engine: Option<u8>,
    stable_engine: u8,
    direct_renderer: bool,
    release: &'static str,
    card_alias: &'static str,
    host_range: &'static str,
}

fn workspace(flat: bool, added: bool, layout: RendererLayout) -> Lockfile {
    // pnpm 10.33.2 gives card its own renderer(engine@4). The feature
    // importer can also supply an independent renderer(engine@3).
    let renderer = |engine| format!("{}(engine@{engine}.0.0)", layout.release);
    let host = |version: u8, engine| {
        let peer = if flat {
            layout.release.to_owned()
        } else {
            renderer(engine)
        };
        format!("{version}.0.0(renderer@{peer})")
    };
    let plugin = |version: u8, engine| {
        let peer = if flat {
            format!("{version}.0.0")
        } else {
            host(version, engine)
        };
        format!("1.0.0(host@{peer})")
    };
    let mut projects = json!({".":{},STABLE:{},FEATURE:{},"apps/guard":{}});
    let mut root = |id: &str, name: &str, spec: &str, pin: String| {
        projects[id]["dependencies"][name] = json!({"specifier":spec,"version":pin});
    };
    let stable = layout.stable_engine;
    let stable_version = format!("{stable}.0.0");
    root(STABLE, "engine", &stable_version, stable_version.clone());
    root(STABLE, "renderer", layout.release, renderer(stable));
    root(STABLE, "host", "1.0.0", host(1, stable));
    root(STABLE, "plugin", "1.0.0", plugin(1, stable));
    if let Some(engine) = layout.feature_engine {
        let version = format!("{engine}.0.0");
        root(FEATURE, "engine", &version, version.clone());
        if layout.direct_renderer {
            root(FEATURE, "renderer", layout.release, renderer(engine));
        }
    }
    root("apps/guard", "engine", "2.0.0", "2.0.0".into());
    let seen = layout.feature_engine.unwrap_or(4);
    if added {
        root(FEATURE, "card", "1.0.0", plugin(2, seen));
    }
    let mut records = json!({
        "engine@2.0.0":{}, format!("engine@{stable_version}"): {},
        format!("renderer@{}",renderer(stable)):{"dependencies":{"engine":stable_version}},
        format!("host@{}",host(1,stable)):{"dependencies":{"renderer":renderer(stable)}},
        format!("plugin@{}",plugin(1,stable)):{"dependencies":{"host":host(1,stable)}}
    });
    if let Some(engine) = layout.feature_engine {
        let version = format!("{engine}.0.0");
        records[format!("engine@{version}")] = json!({});
        if layout.direct_renderer || added {
            records[format!("renderer@{}", renderer(engine))] =
                json!({"dependencies":{"engine":version}});
        }
    }
    if added {
        records["engine@4.0.0"] = json!({});
        records[format!("renderer@{}", renderer(4))] = json!({"dependencies":{"engine":"4.0.0"}});
        records[format!("host@{}", host(2, seen))] =
            json!({"dependencies":{"renderer":renderer(seen)}});
        records[format!("plugin@{}", plugin(2, seen))] =
            json!({"dependencies":{"host":host(2,seen)}});
        let card_pin = if layout.card_alias == "renderer" {
            renderer(4)
        } else {
            format!("renderer@{}", renderer(4))
        };
        records[format!("card@{}", plugin(2, seen))] = json!({"dependencies":{"engine":"4.0.0",layout.card_alias:card_pin,"plugin":plugin(2,seen)},"transitivePeerDependencies":["host"]});
    }
    let mut doc = lock(projects, records).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    if flat {
        doc["settings"]["dedupePeers"] = true.into();
    }
    for host in ["host@1.0.0", "host@2.0.0"] {
        if let Some(pkg) = doc["packages"].get_mut(host) {
            pkg["peerDependencies"] = json!({"renderer":layout.host_range});
        }
    }
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"][format!("renderer@{}", layout.release)]["peerDependencies"] =
        json!({"engine":"*"});
    parse(doc)
}

fn manifests(lock: &Lockfile) -> BTreeMap<String, Value> {
    lock.project().unwrap()["importers"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, project)| {
            let mut manifest = json!({});
            for (name, pin) in project["dependencies"].as_object().into_iter().flatten() {
                manifest["dependencies"][name] = pin["specifier"].clone();
            }
            (id.clone(), manifest)
        })
        .collect()
}

fn with_intermediate_renderer(lock: Lockfile) -> Lockfile {
    let mut doc = lock.project().unwrap().clone();
    let deps = doc["importers"][FEATURE]["dependencies"]
        .as_object_mut()
        .unwrap();
    let card = deps.remove("card").unwrap();
    let instance = card["version"].as_str().unwrap().to_owned();
    deps.insert("shell".into(), card);
    doc["packages"]["shell@1.0.0"] = json!({"resolution":{"integrity":"sha512-shell"}});
    doc["packages"]["renderer@2.0.0"] =
        json!({"resolution":{"integrity":"sha512-renderer2"},"peerDependencies":{"engine":"*"}});
    doc["snapshots"]["renderer@2.0.0(engine@2.0.0)"] = json!({"dependencies":{"engine":"2.0.0"}});
    doc["snapshots"][format!("shell@{instance}")] = json!({
        "dependencies":{"card":instance,"renderer":"2.0.0(engine@2.0.0)","engine":"2.0.0"},
        "transitivePeerDependencies":["host"]
    });
    parse(doc)
}

fn reference<'a>(dependency: &str, pin: &'a Value) -> &'a str {
    let raw = pin.as_str().unwrap();
    raw.strip_prefix(dependency)
        .and_then(|pin| pin.strip_prefix('@'))
        .unwrap_or(raw)
}

#[test]
fn an_auto_host_uses_its_installing_workspaces_renderer_when_a_card_has_its_own_renderer() {
    // The pnpm 13 donor keeps the native snapshot selectors from a full host
    // installation. Removing its direct host pin left a valid frozen graph.
    let native = |text| Lockfile::parse(text).unwrap();
    let outer = RendererLayout {
        feature_engine: Some(3),
        stable_engine: 4,
        direct_renderer: true,
        release: "1.0.0",
        card_alias: "renderer",
        host_range: "1",
    };
    let only_engine = RendererLayout {
        direct_renderer: false,
        release: "2.0.0",
        host_range: "*",
        ..outer
    };
    let v9 = |flat, layout| {
        (
            "10.33.2",
            flat,
            workspace(flat, false, layout),
            workspace(flat, true, layout),
        )
    };
    for (version, flat, base, donor) in [
        v9(false, outer),
        v9(true, outer),
        v9(
            false,
            RendererLayout {
                feature_engine: None,
                direct_renderer: false,
                ..outer
            },
        ),
        v9(false, only_engine),
        v9(
            false,
            RendererLayout {
                card_alias: "inside",
                ..only_engine
            },
        ),
        v9(
            false,
            RendererLayout {
                card_alias: "inside",
                stable_engine: 3,
                ..only_engine
            },
        ),
        v9(
            false,
            RendererLayout {
                card_alias: "inside",
                feature_engine: None,
                ..only_engine
            },
        ),
        (
            "10.33.2",
            false,
            workspace(false, false, outer),
            with_intermediate_renderer(workspace(false, true, outer)),
        ),
        (
            "13.0.0-alpha.0",
            false,
            native(include_str!("../../fixtures/outer-renderer/v13-base.yaml")),
            native(include_str!(
                "../../fixtures/outer-renderer/v13-installed.yaml"
            )),
        ),
    ] {
        let before = manifests(&base);
        let after = manifests(&donor);
        let input = donor.project().unwrap();
        let declared = &input["importers"][FEATURE]["dependencies"];
        let direct_renderer = declared.get("renderer");
        // The host takes the feature's direct renderer unless dedupePeers
        // flattens the host or the feature supplies only an engine.
        let release = if let Some(pin) = direct_renderer.filter(|_| !flat) {
            pin["specifier"].as_str().unwrap()
        } else {
            let card = reference("card", &declared["card"]["version"]);
            let deps = &input["snapshots"][format!("card@{card}")]["dependencies"];
            let local = deps.get("renderer").or_else(|| deps.get("inside")).unwrap();
            reference("renderer", local).split_once('(').unwrap().0
        };
        let mut settings = json!({"resolvePeersFromWorkspaceRoot":false});
        if flat {
            settings["dedupePeers"] = true.into();
        }
        let cfg = WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let changes = [change(FEATURE, &before[FEATURE], &after[FEATURE])];
        let options = ConvergeOptions {
            configuration: Some(&cfg),
            no_orphans: true,
            ..Default::default()
        };
        let converged = converge(&base, &donor, &changes, options).unwrap();
        let merged = merge(
            &base,
            &base,
            &donor,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &after,
                configurations: [&cfg; 3],
                configuration: &cfg,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        for (name, result) in [("converge", &converged), ("merge", &merged)] {
            let restored = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
            let graph = restored.project().unwrap();
            let feature = &graph["importers"][FEATURE]["dependencies"];
            let edges = |name: &str, pin: &Value| {
                &graph["snapshots"][format!("{name}@{}", reference(name, pin))]["dependencies"]
            };
            // The intervening shell supplies renderer@2, while both card and
            // feature still own distinct concrete instances of renderer@1.
            let card_pin = if let Some(shell) = feature.get("shell") {
                let shell = edges("shell", &shell["version"]);
                assert_eq!(shell["renderer"], "2.0.0(engine@2.0.0)");
                assert_eq!(edges("renderer", &shell["renderer"])["engine"], "2.0.0");
                &shell["card"]
            } else {
                &feature["card"]["version"]
            };
            let card = edges("card", card_pin);
            let plugin = edges("plugin", &card["plugin"]);
            let owner = edges("host", &plugin["host"]);
            let local = card.get("renderer").or_else(|| card.get("inside")).unwrap();
            assert_eq!(edges("renderer", local)["engine"], "4.0.0");
            let outer = feature.get("renderer").map(|entry| &entry["version"]);
            assert_eq!(
                outer.map(|pin| reference("renderer", pin)),
                direct_renderer.map(|entry| reference("renderer", &entry["version"]))
            );
            if let Some(pin) = outer {
                assert_eq!(edges("renderer", pin)["engine"], "3.0.0");
            }
            // An importer can supply only engine@3. The renderer used by the
            // auto host must then load that engine even when card installs the
            // same renderer release (directly or as an npm alias) with engine@4.
            let feature_engine = after[FEATURE]["dependencies"]
                .get("engine")
                .and_then(Value::as_str);
            assert_eq!(
                feature
                    .get("engine")
                    .and_then(|entry| entry["version"].as_str()),
                feature_engine
            );
            let expected_engine = if flat {
                "4.0.0"
            } else {
                feature_engine.unwrap_or("4.0.0")
            };
            assert_eq!(
                reference("renderer", &owner["renderer"]),
                format!("{release}(engine@{expected_engine})"),
                "{name}, pnpm {version}, dedupePeers={flat}, feature={feature}"
            );
            assert_eq!(
                edges("renderer", &owner["renderer"])["engine"],
                expected_engine
            );
            let stable_host = &graph["importers"][STABLE]["dependencies"]["host"]["version"];
            let target = base.project().unwrap();
            assert_eq!(graph["importers"][STABLE], target["importers"][STABLE]);
            let stable_key = format!("host@{}", reference("host", stable_host));
            assert_eq!(
                edges("host", stable_host)["renderer"],
                target["snapshots"][stable_key]["dependencies"]["renderer"]
            );
            if edges("host", stable_host)["renderer"] == owner["renderer"] {
                assert_eq!(plugin["host"], *stable_host);
            }
        }
    }
}
