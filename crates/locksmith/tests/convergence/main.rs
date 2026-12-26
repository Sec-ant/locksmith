mod adopted_engine_scope;
mod adopted_ordinary_root;
mod baseline_inputs;
mod catalog_peer_fallback;
mod catalog_projection;
mod configuration_projection;
mod configuration_provenance;
mod coupled_root_release;
mod decision_report;
mod direct_reader_roots;
mod extension_rule_evidence;
mod flattened_peer_ranges;
mod idempotent_peer_recovery;
mod independent_root_providers;
mod installed_updates;
mod local_peer_suppliers;
mod native_descendant_cases;
mod native_node_group;
mod nested_peer_contract;
mod new_root_peer_bindings;
mod ordinary_closures;
mod ordinary_retention;
mod peer_witnesses;
mod provider_changes;
mod retained_pins;
mod scoped_peer_reuse;
mod selection;
mod shared_subtree_inputs;
mod small_graph_oracle;
mod witnessed_subtree_reuse;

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
