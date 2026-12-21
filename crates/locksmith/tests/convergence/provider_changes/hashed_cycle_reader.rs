use super::super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn workspace(engine: &str, nested_engine: &str, leaf: &str) -> (Lockfile, Value) {
    let pin = |raw: &str| json!({"specifier":"1.0.0","version":raw});
    let reader = |runtime| format!("1.0.0(bridge@1.0.0(engine@{runtime}))");
    let bridge = |runtime| format!("1.0.0(engine@{runtime})");
    let bundler = "1.0.0(bundler-cli@1.0.0)";
    let cli = "1.0.0(bundler@1.0.0)";
    // pnpm shortens the cyclic bundler in this hash. The bridge still has its
    // complete engine binding, and the snapshot points to the concrete bundler.
    let suffix = format!("bridge@{})(bundler@1.0.0", bridge(nested_engine));
    let wrapper = format!("1.0.0({})", &format!("{:x}", Sha256::digest(suffix))[..32]);
    let manifest = json!({"dependencies":{"wrapper":"1.0.0","reader":"1.0.0","engine":engine}});
    let projects = json!({".":{"dependencies":{
        "wrapper":pin(&wrapper),"reader":pin(&reader(engine)),
        "engine":{"specifier":engine,"version":engine}
    }}});
    let mut snapshots = json!({
        format!("wrapper@{wrapper}"):{"dependencies":{"reader":reader(nested_engine),"bundler":bundler,"leaf":leaf},"transitivePeerDependencies":["bridge"]},
        format!("bundler@{bundler}"):{"dependencies":{"bundler-cli":cli}},
        format!("bundler-cli@{cli}"):{"dependencies":{"bundler":bundler}},
        format!("leaf@{leaf}"): {}
    });
    for runtime in [engine, nested_engine] {
        snapshots[format!("engine@{runtime}")] = json!({});
        snapshots[format!("bridge@{}", bridge(runtime))] =
            json!({"dependencies":{"engine":runtime}});
        snapshots[format!("reader@{}", reader(runtime))] =
            json!({"dependencies":{"bridge":bridge(runtime)}});
    }
    let mut doc = lock(projects, snapshots).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true, "excludeLinksFromLockfile":false,
                              "peersSuffixMaxLength":32});
    for (name, peer) in [
        ("wrapper", "bundler"),
        ("bundler", "bundler-cli"),
        ("bundler-cli", "bundler"),
        ("bridge", "engine"),
        ("reader", "bridge"),
    ] {
        doc["packages"][format!("{name}@1.0.0")]["peerDependencies"] = json!({peer:"*"});
    }
    (parse(doc), manifest)
}

#[test]
fn a_partially_shortened_hash_preserves_the_shared_reader_and_its_private_baseline_leaf() {
    for shared in [true, false] {
        let local = |engine| if shared { engine } else { "3.0.0" };
        let (base, before) = workspace("1.0.0", local("1.0.0"), "1.0.0");
        let (native, after) = workspace("2.0.0", local("2.0.0"), "1.1.0");
        let changes = [change(".", &before, &after)];
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"peersSuffixMaxLength":32}),
            &"11.22.0".parse().unwrap(),
        )
        .unwrap();
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let out = converge(&base, &native, &changes, options).unwrap();
        out.validate(Default::default()).unwrap();
        let doc = out.project().unwrap();
        let roots = &doc["importers"]["."]["dependencies"];
        let wrapper = &doc["snapshots"]
            [format!("wrapper@{}", roots["wrapper"]["version"].as_str().unwrap())]["dependencies"];
        let nested = wrapper["reader"].as_str().unwrap();
        assert_eq!(roots["reader"]["version"] == nested, shared);
        let bridge = doc["snapshots"][format!("reader@{nested}")]["dependencies"]["bridge"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["engine"],
            local("2.0.0")
        );
        assert_eq!(wrapper["leaf"], "1.0.0");
        assert!(
            converge(&base, &out, &changes, options)
                .unwrap()
                .documents_equal(&out)
        );
    }
}
