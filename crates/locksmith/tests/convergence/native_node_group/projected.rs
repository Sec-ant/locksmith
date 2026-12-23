use super::{change, parse};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::{Value, json};

/// The stable query package is rebound to an explicitly upgraded SQL dialect.
/// Its driver peer is still supplied by the original importer declaration.
fn wire(fresh: bool, below: bool) -> Value {
    let dialect = if fresh { "2.0.0" } else { "1.0.0" };
    let bridge = if fresh { "1.0.1" } else { "1.0.0" };
    let allowed = if fresh { ">=16" } else { "16 || 18 || 20" };
    let mut wire = json!({
        "lockfileVersion":"13.0",
        "projects":{".":{},"service":{"dependencies":{"dialect":dialect,"query":"1.0.0","mock":"1.0.0"},
            "optionalDependencies":{"driver":"1.0.0"}}},
        "packages":{
            format!("dialect@{dialect}"):{"integrity":format!("sha512-dialect-{dialect}")},
            "mock@1.0.0":{"integrity":"sha512-mock","peerDependencies":{"query":{"specifier":"*","version":"1.0.0"}}},
            "query@1.0.0":{"integrity":"sha512-query","peerDependencies":{
                "dialect":{"specifier":"*","version":dialect},
                "driver":{"specifier":"*","version":"1.0.0"}
            }},
            "driver@1.0.0":{"integrity":"sha512-driver","engines":{"node":">=18"},
                "dependencies":{"bridge":bridge},"unboundPeerDependencies":["color"]},
            format!("bridge@{bridge}"):{"integrity":format!("sha512-bridge-{bridge}"),
                "dependencies":{"colors":"1.0.0","runtime":bridge},"unboundPeerDependencies":["color"]},
            format!("runtime@{bridge}"):{"integrity":format!("sha512-terminal-{bridge}"),"engines":{"node":allowed}},
            "colors@1.0.0":{"integrity":"sha512-colors","peerDependencies":{"color":{"specifier":"*","optional":true}}}
        }
    });
    if below {
        // The ordinary local implementation supplies this peer to a nested
        // reader. The identical version text does not make it a direct root.
        wire["packages"]["query@1.0.0"]["dependencies"] =
            json!({"dialect":dialect,"reader":"1.0.0"});
        wire["packages"]["reader@1.0.0"] = json!({"integrity":"sha512-reader","peerDependencies":{"dialect":{"specifier":"*","version":dialect}}});
        wire["packages"]["query@1.0.0"]["peerDependencies"]["dialect"]["below"] = true.into();
    }
    wire
}

fn v13(fresh: bool, below: bool) -> locksmith::Lockfile {
    parse(wire(fresh, below))
}

fn inputs(
    base: &locksmith::Lockfile,
    native: &locksmith::Lockfile,
) -> Result<locksmith::Lockfile, locksmith::LockfileError> {
    let root = json!({"engines":{"node":">=18.18.0"}});
    let manifest = |lock: &locksmith::Lockfile| {
        let importer = &lock.project().unwrap()["importers"]["service"];
        let mut service = json!({});
        for group in ["dependencies", "optionalDependencies"] {
            for (name, entry) in importer[group].as_object().into_iter().flatten() {
                service[group][name] = entry["specifier"].clone();
            }
        }
        service
    };
    let (before, after) = (manifest(base), manifest(native));
    let inputs = [
        change(".", &root, &root),
        change("service", &before, &after),
    ];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..ConvergeOptions::default()
    };
    converge(base, native, &inputs, options)
}
#[test]
fn v13_rebound_importer_witnesses_the_complete_driver() {
    let (base, native) = (v13(false, false), v13(true, false));
    let result = inputs(&base, &native).unwrap();
    assert!(result.documents_equal(&native));
    let wire = result.to_yaml(Default::default()).unwrap();
    let reloaded = locksmith::Lockfile::parse(&wire).unwrap();
    assert!(native.documents_equal(&reloaded));
    assert!(inputs(&base, &reloaded).unwrap().documents_equal(&reloaded));
}

#[test]
fn a_peer_supplied_below_the_root_is_not_a_direct_importer_witness() {
    assert!(inputs(&v13(false, true), &v13(true, true)).is_err());
}

#[test]
fn a_newly_declared_query_can_adopt_the_installed_driver() {
    let mut before = wire(false, false);
    before["projects"]["service"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("query");
    let native = v13(true, false);
    let output = inputs(&parse(before), &native).unwrap();
    assert!(output.documents_equal(&native));
}

#[test]
fn an_unchanged_driver_pin_with_a_different_v13_peer_role_cannot_witness_the_rebound_query() {
    let query = |fresh, below| {
        let mut doc = wire(fresh, false);
        let query = &mut doc["packages"]["query@1.0.0"];
        query["dependencies"] = json!({"driver":"1.0.0","observer":"1.0.0"});
        if below {
            query["peerDependencies"]["driver"]["below"] = true.into();
        }
        doc["packages"]["observer@1.0.0"] = json!({
            "integrity":"sha512-observer","peerDependencies":{"driver":{"specifier":"*","version":"1.0.0"}}
        });
        parse(doc)
    };
    for below in [false, true] {
        assert!(matches!(inputs(&query(false,below), &query(true,!below)),
            Err(locksmith::LockfileError::Conflicts(conflicts))
                if conflicts.iter().any(|c| c.path == ["snapshots","driver@1.0.0"])));
    }
}
