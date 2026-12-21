use super::{change, parse};
use locksmith::{Lockfile, converge};
use serde_json::{Value, json};

fn fixture(aliased: bool, parser_shares: bool) -> (Lockfile, Value) {
    let pin = |spec: &str, reference: &str| json!({"specifier":spec,"version":reference});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{},"packages":{
        "host@1.0.0":{"resolution":{"integrity":"sha512-host"}},
        "parser@1.0.0":{"resolution":{"integrity":"sha512-parser"},"peerDependencies":{"host":"^1"}},
        "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"^1","parser":"^1"}},
        "addon@1.0.0":{"resolution":{"integrity":"sha512-addon"},"peerDependencies":{"plugin":"^1"}}
    },"snapshots":{"host@1.0.0":{}}});
    let mut manifest = Value::Null;
    for (id, named) in [(".", false), ("app", aliased)] {
        let (spec, reference, token) = if named {
            (
                "npm:@vendor/host@1.0.0",
                "@vendor/host@1.0.0",
                "@vendor/host@1.0.0",
            )
        } else {
            ("1.0.0", "1.0.0", "host@1.0.0")
        };
        let (parser_token, parser_provider) = if parser_shares {
            (token, reference)
        } else {
            ("host@1.0.0", "1.0.0")
        };
        let parser = format!("1.0.0({parser_token})");
        let plugin = format!("1.0.0({token})(parser@{parser})");
        let addon = format!("1.0.0(plugin@{plugin})");
        doc["snapshots"][format!("parser@{parser}")] =
            json!({"dependencies":{"host":parser_provider}});
        doc["snapshots"][format!("plugin@{plugin}")] =
            json!({"dependencies":{"host":reference,"parser":parser}});
        doc["snapshots"][format!("addon@{addon}")] = json!({"dependencies":{"plugin":plugin}});
        doc["importers"][id] = json!({"dependencies":{
            "host":pin(spec,reference),"plugin":pin("1.0.0",&plugin),"addon":pin("1.0.0",&addon)
        }});
        if id == "app" {
            manifest = json!({"dependencies":{"host":spec,"plugin":"1.0.0","addon":"1.0.0"}});
        }
    }
    if aliased {
        doc["packages"]["@vendor/host@1.0.0"] = json!({"resolution":{"integrity":"sha512-vendor"}});
        doc["snapshots"]["@vendor/host@1.0.0"] = json!({});
        doc["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-other"}});
        doc["snapshots"]["host@2.0.0"] = json!({});
        doc["importers"]["app"]["dependencies"]["future"] = pin("npm:host@2.0.0", "host@2.0.0");
        manifest["dependencies"]["future"] = json!("npm:host@2.0.0");
    }
    (parse(doc), manifest)
}

#[test]
fn the_root_plugin_and_its_peer_parser_share_the_explicit_replacement_package() {
    let (baseline, before) = fixture(false, true);
    let (installed, after) = fixture(true, true);
    let changes = [change("app", &before, &after)];
    let result = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    let doc = result.project().unwrap();
    for id in [".", "app"] {
        let roots = &doc["importers"][id]["dependencies"];
        let plugin = roots["plugin"]["version"].as_str().unwrap();
        let deps = &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"];
        let parser = deps["parser"].as_str().unwrap();
        assert_eq!(deps["host"], roots["host"]["version"]);
        assert_eq!(
            doc["snapshots"][format!("parser@{parser}")]["dependencies"]["host"],
            deps["host"]
        );
        let addon = roots["addon"]["version"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][format!("addon@{addon}")]["dependencies"]["plugin"],
            plugin
        );
    }
    assert!(
        converge(&baseline, &result, &changes, Default::default())
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn the_parser_keeps_its_recorded_provider_when_its_sources_do_not_follow_the_alias() {
    let (baseline, before) = fixture(false, false);
    let (installed, after) = fixture(true, false);
    let changes = [change("app", &before, &after)];
    let result = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    let doc = result.project().unwrap();
    let plugin = doc["importers"]["app"]["dependencies"]["plugin"]["version"]
        .as_str()
        .unwrap();
    let deps = &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"];
    assert_eq!(deps["host"], "@vendor/host@1.0.0");
    let parser = deps["parser"].as_str().unwrap();
    assert_eq!(
        doc["snapshots"][format!("parser@{parser}")]["dependencies"]["host"],
        "1.0.0"
    );
}
