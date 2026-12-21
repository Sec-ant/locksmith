use crate::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

// pnpm 12.29 resolves host@1's engine override to the workspace and host@2's
// ordinary engine to the registry. Both engines have version 1.0.0.
#[test]
fn only_adopters_sharing_the_registry_engine_keep_the_new_host() {
    let base = Lockfile::parse(include_str!("../../fixtures/scoped-engine-base.yaml")).unwrap();
    let config = WorkspaceConfig::from_pnpm(&json!({
        "overrides":{"host@1>engine":"link:packages/engine"}
    }))
    .unwrap();
    let before = json!({"dependencies":{"engine":"1.0.0"}});
    let after = json!({"dependencies":{"engine":"1.0.0","alpha":"1.0.0"}});
    let empty = json!({});
    let adds_bravo = json!({"dependencies":{"bravo":"1.0.0"}});
    let engine = json!({"name":"engine","version":"1.0.0"});
    for add_independent in [false, true] {
        let mut installed = base.project().unwrap().clone();
        let mut add = |id: &str, package: &str| {
            let version = "1.0.0(host@2.0.0)";
            installed["importers"][id]["dependencies"][package] =
                json!({"specifier":"1.0.0","version":version});
            installed["snapshots"][format!("{package}@{version}")] =
                json!({"dependencies":{"host":"2.0.0"}});
        };
        add("feature", "alpha");
        let mut changes = vec![
            change("feature", &before, &after),
            change("packages/engine", &engine, &engine),
        ];
        if add_independent {
            add("free", "bravo");
            changes.push(change("free", &empty, &adds_bravo));
        }
        let output = converge(
            &base,
            &parse(installed),
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        output.validate(Default::default()).unwrap();
        let doc = output.project().unwrap();
        let widget_engine = |id: &str, package: &str| -> &Value {
            let deps = |name: &str, pin: &Value| {
                &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
            };
            let pin = &doc["importers"][id]["dependencies"][package]["version"];
            let host = &deps(package, pin)["host"];
            let widget = &deps("host", host)["widget"];
            &deps("widget", widget)["engine"]
        };
        assert_eq!(widget_engine("feature", "alpha"), "1.0.0");
        if add_independent {
            assert_eq!(widget_engine("free", "bravo"), "link:packages/engine");
        }
    }
}
