mod baseline_inputs;
#[path = "../support/bounded.rs"]
mod bounded;
mod bounded_contracts;
mod catalog_projection;
mod configuration_projection;
mod extension_rule_evidence;
mod nested_peer_contract;
mod ordinary_closures;
mod peer_witnesses;
mod provider_changes;
mod retained_pins;

use locksmith::{Lockfile, ManifestChange};
use serde_json::{Value, json};

fn lock(importers: Value, snapshots: Value) -> Lockfile {
    let mut packages = json!({});
    for key in snapshots.as_object().unwrap().keys() {
        packages[key.split('(').next().unwrap()] =
            json!({"resolution":{"integrity":"sha512-test"}});
    }
    parse(
        json!({"lockfileVersion":"9.0","importers":importers,"packages":packages,"snapshots":snapshots}),
    )
}

fn parse(value: Value) -> Lockfile {
    Lockfile::parse(&value.to_string()).unwrap()
}

fn change<'a>(id: &'a str, before: &'a Value, after: &'a Value) -> ManifestChange<'a> {
    ManifestChange {
        importer: id,
        before: Some(before),
        after: Some(after),
    }
}

fn fixture() -> (Lockfile, Lockfile, Value, Value) {
    let before = json!({"dependencies":{"foo":"1.0.0","bar":"^1.0.0"}});
    let after = json!({"dependencies":{"foo":"2.0.0","bar":"^1.0.0"}});
    let make = |primary: &str, sibling: &str| {
        lock(
            json!({"app":{"dependencies":{"foo":{"specifier":primary,"version":primary},"bar":{"specifier":"^1.0.0","version":sibling}}}}),
            json!({format!("foo@{primary}"):{"dependencies":{"leaf":primary}},format!("leaf@{primary}"):{},format!("bar@{sibling}"):{}}),
        )
    };
    (
        make("1.0.0", "1.0.0"),
        make("2.0.0", "1.1.0"),
        before,
        after,
    )
}
