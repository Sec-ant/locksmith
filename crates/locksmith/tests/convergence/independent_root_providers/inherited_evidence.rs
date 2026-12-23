use super::{Lockfile, change, converge, json, lock, parse};
use locksmith::LockfileError;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn member(host: &str, kit: &str) -> Value {
    let adapter = format!("1.0.0(host@{host})");
    let importers = json!({
        ".":{"dependencies":{"host":{"specifier":host,"version":host}}},
        "app":{"dependencies":{"kit":{"specifier":"1","version":kit}}}
    });
    let snapshots = json!({
        format!("host@{host}"): {},
        format!("adapter@{adapter}"): {"dependencies":{"host":host}},
        format!("kit@{kit}"): {"dependencies":{"adapter":adapter}}
    });
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"]["kit@1.0.0"]["peerDependencies"] = json!({"adapter":"1"});
    doc
}

fn move_host(base: &Value, installed: Value) -> Result<Lockfile, LockfileError> {
    let before = json!({"dependencies":{"host":"1.0.0"}});
    let after = json!({"dependencies":{"host":"2.0.0"}});
    let (base, installed) = (parse(base.clone()), parse(installed));
    for source in [&base, &installed] {
        source.validate(Default::default()).unwrap();
    }
    converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
}

#[test]
fn an_unrecoverable_old_identity_requires_resolution_only_for_a_direct_provider_change() {
    // The old suffix describes a previous host assignment, whose evidence is gone.
    let digest = format!("{:x}", Sha256::digest("adapter@1.0.0(host@0.9.0)"));
    let opaque = format!("1.0.0({})", &digest[..32]);
    let base = member("1.0.0", &opaque);
    let installed = member("2.0.0", "1.0.0(adapter@1.0.0(host@2.0.0))");
    let output = move_host(&base, installed).unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["app"],
        base["importers"]["app"]
    );

    let direct = |host: &str, kit: &str| {
        let mut doc = member(host, kit);
        doc["packages"]["kit@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["snapshots"][format!("kit@{kit}")]["dependencies"]["host"] = host.into();
        doc
    };
    assert!(matches!(
        move_host(&direct("1.0.0", &opaque), direct("2.0.0", "1.0.0(host@2.0.0)")),
        Err(LockfileError::ResolutionRequired { path, .. })
            if path == ["importers", "app", "dependencies", "kit"]
    ));
}

#[test]
fn an_extra_optional_peer_in_the_installed_kit_keeps_the_members_original_assignment() {
    let kit = |host: &str, theme: bool| {
        let suffix = if theme { "(theme@1.0.0)" } else { "" };
        let reference = format!("1.0.0(adapter@1.0.0(host@{host})){suffix}");
        let mut doc = member(host, &reference);
        let package = &mut doc["packages"]["kit@1.0.0"];
        package["peerDependencies"]["theme"] = "1".into();
        package["peerDependenciesMeta"] = json!({"theme":{"optional":true}});
        if theme {
            doc["importers"]["app"]["dependencies"]["theme"] =
                json!({"specifier":"1","version":"1.0.0"});
            doc["packages"]["theme@1.0.0"] = json!({"resolution":{"integrity":"sha512-theme"}});
            doc["snapshots"]["theme@1.0.0"] = json!({});
            doc["snapshots"][format!("kit@{reference}")]["optionalDependencies"]["theme"] =
                "1.0.0".into();
        }
        doc
    };
    let base = kit("1.0.0", false);
    let compatible = kit("2.0.0", false);
    assert!(
        move_host(&base, compatible.clone())
            .unwrap()
            .documents_equal(&parse(compatible))
    );
    let out = move_host(&base, kit("2.0.0", true)).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(doc["importers"]["app"], base["importers"]["app"]);
    assert_eq!(
        doc["importers"]["."]["dependencies"]["host"]["version"],
        "2.0.0"
    );
}

#[test]
fn an_indirect_host_move_cannot_borrow_a_different_release_of_an_ordinary_peer_consumer() {
    let kit = |host: &str, reader: &str| {
        let reference = format!("1.0.0(adapter@1.0.0(host@{host}))");
        let reader_pin = format!("{reader}(host@{host})");
        let mut doc = member(host, &reference);
        doc["snapshots"][format!("kit@{reference}")]["dependencies"]["reader"] =
            reader_pin.clone().into();
        doc["packages"][format!("reader@{reader}")] = json!({
            "resolution":{"integrity":format!("sha512-reader-{reader}")},"peerDependencies":{"host":"*"}
        });
        doc["snapshots"][format!("reader@{reader_pin}")] = json!({"dependencies":{"host":host}});
        doc
    };
    let base = kit("1.0.0", "1.0.0");
    let out = move_host(&base, kit("2.0.0", "2.0.0")).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(doc["importers"]["app"], base["importers"]["app"]);
    assert_eq!(
        doc["snapshots"]["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"],
        "1.0.0"
    );
    assert_eq!(
        doc["importers"]["."]["dependencies"]["host"]["version"],
        "2.0.0"
    );
}
