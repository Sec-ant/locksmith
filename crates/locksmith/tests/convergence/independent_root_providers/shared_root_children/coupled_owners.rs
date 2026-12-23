use super::{FIRST, NEXT, change};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

fn snapshot<'a>(doc: &'a Value, name: &str, reference: &Value) -> &'a Value {
    &doc["snapshots"][format!("{name}@{}", reference.as_str().unwrap())]
}

#[test]
fn removing_a_transitive_reader_keeps_the_provider_pairs_in_both_workspaces() {
    // Stock pnpm 10.33.2. The old adapter made apps/screen another owner of
    // apps/build's reader. Adapter 1.1.0 no longer loads that package.
    let base = Lockfile::parse(include_str!(
        "../../../fixtures/coupled-peer-owners/baseline.yaml"
    ))
    .unwrap();
    let installed = Lockfile::parse(include_str!(
        "../../../fixtures/coupled-peer-owners/installed.yaml"
    ))
    .unwrap();
    let manifests = |release| {
        [
            json!({"dependencies":{"compiler":release,"activation":release,"plugin":release}}),
            json!({"dependencies":{"bridge-compiler":release,"bridge-activation":release,"bridge-plugin":release,"bridge-marker":FIRST,"marker":FIRST}}),
        ]
    };
    let before = manifests(FIRST);
    let after = manifests(NEXT);
    let changes = [
        change("apps/build", &before[0], &after[0]),
        change("apps/screen", &before[1], &after[1]),
    ];
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"overrides":{"compiler@2.0.0>seed":NEXT,"bridge-compiler@2.0.0>bridge-seed":NEXT}}),
        &"10.33.2".parse().unwrap(),
    ).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&cfg),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    result.validate(Default::default()).unwrap();
    let doc = result.project().unwrap();
    for (id, prefix) in [("apps/build", ""), ("apps/screen", "bridge-")] {
        let roots = &doc["importers"][id]["dependencies"];
        let root = |name: &str| {
            let qualified = format!("{prefix}{name}");
            snapshot(doc, &qualified, &roots[&qualified]["version"])
        };
        let reader_name = format!("{prefix}reader");
        let plugin_deps = &root("plugin")["dependencies"];
        let reader_pin = &plugin_deps[&reader_name];
        let reader = snapshot(doc, &reader_name, reader_pin);
        let host = format!("{prefix}host");
        let compiler_host = &root("compiler")["dependencies"][&host];
        assert_eq!(compiler_host, &reader["dependencies"][&host]);
        let deps = &snapshot(doc, &host, compiler_host)["dependencies"];
        assert_eq!(deps[format!("{prefix}seed")], NEXT);
        if id == "apps/build" {
            let tools = snapshot(doc, "reader-tools", &plugin_deps["reader-tools"]);
            assert_eq!(&tools["dependencies"]["reader"], reader_pin);
        } else {
            assert_eq!(deps["adapter"], "1.1.0");
            assert!(
                snapshot(doc, "adapter", &deps["adapter"])["dependencies"]
                    .get("reader")
                    .is_none()
            );
        }
    }
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}
