mod provider_chains;

use super::{ADDED, BASE, installed_graph, json, lock, pin};
use serde_json::Value;

fn workspace(incoming: bool, supplied: Option<&str>, flat: bool, plugin_palette: bool) -> Value {
    let renderer = "1.0.0(palette@4.0.0)";
    let host = if flat {
        "1.0.0(renderer@1.0.0)".into()
    } else {
        format!("1.0.0(renderer@{renderer})")
    };
    let stable = if flat {
        "1.0.0(host@1.0.0)".into()
    } else {
        format!("1.0.0(host@{host})")
    };
    let mut roots = json!({".":{}, "feature":{}, "stable":{"dependencies":{
        "palette":pin("4.0.0","4.0.0"),"plugin":pin(BASE,&stable),"renderer":pin(BASE,renderer),"host":pin(BASE,&host)
    }}});
    let mut snapshots = json!({"palette@4.0.0":{}, format!("renderer@{renderer}"):{"dependencies":{"palette":"4.0.0"}},
        format!("host@{host}"):{"dependencies":{"renderer":renderer}}, format!("plugin@{stable}"):{"dependencies":{"host":host}}});
    if let Some(version) = supplied {
        roots["feature"]["dependencies"]["palette"] = pin(version, version);
        snapshots[format!("palette@{version}")] = json!({});
    }
    if incoming {
        let host = "2.0.0(renderer@2.0.0)";
        let plugin = if flat {
            "1.0.0(host@2.0.0)".into()
        } else {
            format!("1.0.0(host@{host})")
        };
        roots["feature"]["dependencies"]["plugin"] = pin(BASE, &plugin);
        snapshots[format!("plugin@{plugin}")] = json!({"dependencies":{"host":host}});
        snapshots[format!("host@{host}")] = json!({"dependencies":{"renderer":ADDED}});
        snapshots["renderer@2.0.0"] = json!({});
    }
    if plugin_palette {
        for (key, record) in snapshots.as_object_mut().unwrap() {
            if key.starts_with("plugin@") {
                record["dependencies"]["palette"] = "4.0.0".into();
            }
        }
    }
    let mut doc = lock(roots, snapshots).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    if flat {
        doc["settings"]["dedupePeers"] = true.into();
    }
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"renderer":"^1"});
    doc["packages"]["renderer@1.0.0"]["peerDependencies"] = json!({"palette":"*"});
    if incoming {
        doc["packages"]["host@2.0.0"]["peerDependencies"] = json!({"renderer":"^2"});
    }
    doc
}

#[test]
fn an_older_renderer_that_starts_reading_palette_must_use_the_adopters_palette() {
    for flat in [false, true] {
        for (supplied, plugin_palette) in [
            (Some("3.0.0"), false),
            (Some("3.0.0"), true),
            (Some("4.0.0"), false),
            (None, false),
        ] {
            let out = installed_graph(
                &workspace(false, supplied, flat, plugin_palette),
                &workspace(true, supplied, flat, plugin_palette),
            );
            let doc = out.project().unwrap();
            let plugin = doc["importers"]["feature"]["dependencies"]["plugin"]["version"]
                .as_str()
                .unwrap();
            let host = doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"]
                .as_str()
                .unwrap();
            let renderer = doc["snapshots"][format!("host@{host}")]["dependencies"]["renderer"]
                .as_str()
                .unwrap();
            if renderer == ADDED {
                // Neither input has the older renderer instantiated with palette@3.
                assert_eq!(supplied, Some("3.0.0"));
            } else {
                assert_eq!(
                    doc["snapshots"][format!("renderer@{renderer}")]["dependencies"]["palette"],
                    supplied.unwrap_or("4.0.0")
                );
            }
        }
    }
}

#[test]
fn a_wrappers_ordinary_palette_does_not_supply_an_auto_installed_hosts_peer_chain() {
    let initial = workspace(false, Some("3.0.0"), false, false);
    let mut installed = workspace(true, Some("3.0.0"), false, false);
    let deps = installed["importers"]["feature"]["dependencies"]
        .as_object_mut()
        .unwrap();
    let plugin = deps.remove("plugin").unwrap();
    let instance = plugin["version"].as_str().unwrap().to_owned();
    deps.insert("shell".into(), plugin);
    installed["packages"]["shell@1.0.0"] = json!({"resolution":{"integrity":"sha512-shell"}});
    installed["snapshots"][format!("shell@{instance}")] = json!({"dependencies":{"palette":"4.0.0", "plugin":instance}, "transitivePeerDependencies":["host"]});
    let output = installed_graph(&initial, &installed);
    let doc = output.project().unwrap();
    let child = |name: &str, reference: &str, alias: &str| {
        doc["snapshots"][format!("{name}@{reference}")]["dependencies"][alias]
            .as_str()
            .unwrap()
    };
    let shell = doc["importers"]["feature"]["dependencies"]["shell"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(child("shell", shell, "palette"), "4.0.0");
    let plugin = child("shell", shell, "plugin");
    let host = child("plugin", plugin, "host");
    let renderer = child("host", host, "renderer");
    if renderer != ADDED {
        assert_eq!(child("renderer", renderer, "palette"), "3.0.0");
    }
}
