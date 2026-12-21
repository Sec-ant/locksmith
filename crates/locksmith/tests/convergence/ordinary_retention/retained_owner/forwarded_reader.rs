use super::{
    INTEGRITY, NEW_VISITOR, OLD_VISITOR, REWRITE, assert_transform_conflict, change, manifest,
    parse,
};
use locksmith::converge;
use serde_json::{Value, json};

fn project(upgrade: bool, forwarded: &str) -> Value {
    let (runner, visitor, optimise, syntax) = if upgrade {
        ("2.0.0", NEW_VISITOR, "7.24.7", "1.1.0")
    } else {
        ("1.0.0", OLD_VISITOR, "7.22.5", "1.0.0")
    };
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "projects":{".":{"dependencies":{"loader":"8.0.1","runner":runner,"typescript":"5.5.3"}}},
        "packages":{
            "loader@8.0.1":{"integrity":INTEGRITY,
                "peerDependencies":{"typescript":{"specifier":"^5","version":"5.5.3"}},
                "dependencies":{"core":"7.23.7","preset":"7.21.4"},"unboundPeerDependencies":["color"]},
            "preset@7.21.4":{"integrity":INTEGRITY,
                "peerDependencies":{"core":{"specifier":"^7","version":"7.23.7"}},
                "dependencies":{"class-transform":"7.23.8"},"unboundPeerDependencies":["color"]},
            "class-transform@7.23.8":{"integrity":INTEGRITY,
                "peerDependencies":{"core":{"specifier":"^7","version":"7.23.7"}},
                "dependencies":{"rewrite":"7.22.20"}},
            "rewrite@7.22.20":{"integrity":INTEGRITY,"peerDependencies":{"core":{"specifier":"^7","version":"7.23.7"}},
                "dependencies":{"visitor":visitor,"optimise":optimise}},
            "core@7.23.7":{"integrity":INTEGRITY,"unboundPeerDependencies":["color"],"dependencies":{"logger":"1.0.0"}},
            "logger@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"color":"^1"}},
            "typescript@5.5.3":{"integrity":INTEGRITY},
            format!("runner@{runner}"):{"integrity":INTEGRITY,"dependencies":{"loader":"8.0.1","reader":"1.0.0"}},
            "reader@1.0.0":{"integrity":INTEGRITY,"dependencies":{"viewer":runner},
                "peerDependencies":{"visitor":{"version":forwarded,"below":true}}},
            format!("viewer@{runner}"):{"integrity":INTEGRITY,
                "peerDependencies":{"visitor":{"version":forwarded,"specifier":"^7"}}},
            format!("visitor@{visitor}"):{"integrity":INTEGRITY,"dependencies":{"syntax":syntax}},
            format!("syntax@{syntax}"):{"integrity":INTEGRITY},
            format!("optimise@{optimise}"):{"integrity":INTEGRITY}
        }
    });
    let packages = &mut doc["packages"];
    if upgrade {
        for key in [
            format!("visitor@{visitor}"),
            "rewrite@7.22.20".into(),
            "class-transform@7.23.8".into(),
        ] {
            packages[key]["unboundPeerDependencies"] = json!(["color"]);
        }
        packages[format!("visitor@{visitor}")]["dependencies"]["logger"] = "1.0.0".into();
        if forwarded == OLD_VISITOR {
            packages[format!("visitor@{OLD_VISITOR}")] =
                json!({"integrity":INTEGRITY,"dependencies":{"syntax":"1.0.0"}});
            packages["syntax@1.0.0"] = json!({"integrity":INTEGRITY});
        }
    }
    doc
}

#[test]
fn a_v13_reader_that_forwards_a_peer_must_keep_the_transforms_visitor() {
    let base = parse(project(false, OLD_VISITOR));
    let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
    let changes = [change(".", &before, &after)];
    let aligned = converge(
        &base,
        &parse(project(true, OLD_VISITOR)),
        &changes,
        Default::default(),
    )
    .unwrap();
    let snapshots = &aligned.project().unwrap()["snapshots"];
    let transform_visitor = &snapshots[format!("rewrite@{REWRITE}")]["dependencies"]["visitor"];
    assert_eq!(transform_visitor, OLD_VISITOR);
    let reader = snapshots["runner@2.0.0"]["dependencies"]["reader"]
        .as_str()
        .unwrap();
    let viewer = snapshots[format!("reader@{reader}")]["dependencies"]["viewer"]
        .as_str()
        .unwrap();
    assert_eq!(
        &snapshots[format!("viewer@{viewer}")]["dependencies"]["visitor"],
        transform_visitor
    );
    assert_transform_conflict(converge(
        &base,
        &parse(project(true, NEW_VISITOR)),
        &changes,
        Default::default(),
    ));
}
