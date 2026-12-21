use super::{change, documents, parse};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use locksmith::{
    ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, WorkspaceConfig, converge,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

fn integrity(name: &str, version: &str) -> String {
    format!(
        "sha512-{}",
        STANDARD.encode(Sha512::digest(format!("{name}@{version}")))
    )
}

fn with_readers(old_pins: [&str; 2]) -> [Lockfile; 2] {
    let [base, native] = documents("16 || 18 || 20");
    let with = |lock: Lockfile, sibling: &str, pins: [&str; 2]| {
        let mut doc = lock.project().unwrap().clone();
        let mut direct = json!({});
        for (reader, pin) in ["first-reader", "second-reader"].into_iter().zip(pins) {
            let key = format!("{reader}@1.0.0");
            direct[reader] = "1.0.0".into();
            doc["packages"][&key] = json!({"resolution":{"integrity":integrity(reader,"1.0.0")}});
            doc["snapshots"][key] = json!({"dependencies":{"ordinary-child":pin}});
            let key = format!("ordinary-child@{pin}");
            doc["packages"][&key] =
                json!({"resolution":{"integrity":integrity("ordinary-child",pin)}});
            doc["snapshots"][key] = json!({});
        }
        doc["snapshots"][sibling] = json!({"dependencies":direct});
        parse(doc)
    };
    [
        with(base, "sibling@1.0.0", old_pins),
        with(native, "sibling@1.0.1", ["1.1.0"; 2]),
    ]
}

fn publications(old_pins: [&str; 2], child_node: Option<&str>) -> RegistryMetadata {
    let mut registry = RegistryMetadata::default();
    let mut add = |name: &str, v: &str, deps: Value, node: Option<&str>| {
        let mut raw = json!({"name":name,"version":v,"dependencies":deps,"dist":{
            "tarball":format!("https://registry.npmjs.org/{name}/-/{name}-{v}.tgz"),
            "integrity":integrity(name,v)
        }});
        if let Some(range) = node {
            raw["engines"] = json!({"node":range});
        }
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: name.into(),
                    version: v.into(),
                },
                raw,
                "https://registry.npmjs.org/",
                false,
            )
            .unwrap();
    };
    for reader in ["first-reader", "second-reader"] {
        add(reader, "1.0.0", json!({"ordinary-child":"^1.0.0"}), None);
    }
    for version in std::collections::BTreeSet::from(old_pins) {
        add("ordinary-child", version, json!({}), child_node);
    }
    registry
}

fn run(locks: &[Lockfile; 2], registry: Option<&RegistryMetadata>) -> Lockfile {
    let root = json!({"engines":{"node":">=18.18.0"}});
    let database =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    let before = json!({"dependencies":{"suite":"1.0.0"}});
    let after = json!({"dependencies":{"suite":"2.0.0"}});
    converge(
        &locks[0],
        &locks[1],
        &[
            change(".", &root, &root),
            change("database", &database, &database),
            change("service", &before, &after),
        ],
        ConvergeOptions {
            configuration: Some(&WorkspaceConfig::default()),
            registry,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn independent_published_sources_preserve_the_installed_driver_and_all_readers() {
    let pins = ["1.0.0"; 2];
    let locks = with_readers(pins);
    assert!(run(&locks, None).documents_equal(&locks[1]));
    let out = run(&locks, Some(&publications(pins, None)));
    let doc = out.project().unwrap();
    for reader in ["first-reader@1.0.0", "second-reader@1.0.0"] {
        assert_eq!(
            doc["snapshots"][reader]["dependencies"]["ordinary-child"],
            "1.0.0"
        );
    }
    assert_eq!(
        doc["snapshots"]["driver@1.0.0"],
        locks[1].project().unwrap()["snapshots"]["driver@1.0.0"]
    );
    assert!(doc["snapshots"].get("ordinary-child@1.1.0").is_none());
}

#[test]
fn historical_readers_with_two_valid_targets_cannot_split_one_native_instance() {
    let pins = ["1.0.0", "1.0.1"];
    let locks = with_readers(pins);
    assert!(run(&locks, Some(&publications(pins, None))).documents_equal(&locks[1]));
}

#[test]
fn all_historical_readers_agreeing_on_an_out_of_range_release_still_keep_the_native_target() {
    let pins = ["0.9.0"; 2];
    let locks = with_readers(pins);
    assert!(run(&locks, Some(&publications(pins, None))).documents_equal(&locks[1]));
}

#[test]
fn an_independent_published_replacement_must_still_support_its_project_node_versions() {
    let pins = ["1.0.0"; 2];
    let [base, native] = with_readers(pins);
    let mut doc = base.project().unwrap().clone();
    let old_node = "16 || 18 || 20";
    doc["packages"]["ordinary-child@1.0.0"]["engines"] = json!({"node":old_node});
    let locks = [parse(doc), native];
    let registry = publications(pins, Some(old_node));
    assert!(run(&locks, Some(&registry)).documents_equal(&locks[1]));
}
