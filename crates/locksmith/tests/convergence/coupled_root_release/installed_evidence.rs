use super::{Lockfile, LockfileError, Value, change, converge, fixture, json, parse};

fn inherited(host: &str, suite: &str) -> (Value, Value) {
    let (lock, _) = fixture(host, suite, host, "1.0.0");
    let mut doc = lock.project().unwrap().clone();
    let provider = doc["importers"]["app"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host")
        .unwrap();
    doc["importers"]["."]["dependencies"]["host"] = provider;
    doc["importers"]["tools"] = json!({});
    (doc, json!({"dependencies":{"host":host}}))
}

fn move_host(edit_installed: impl FnOnce(&mut Value)) -> Result<Lockfile, LockfileError> {
    let (base, before) = inherited("1.0.0", "1.0.0");
    let (mut installed, after) = inherited("2.0.0", "1.1.0");
    edit_installed(&mut installed);
    converge(
        &parse(base),
        &parse(installed),
        &[change(".", &before, &after)],
        Default::default(),
    )
}

#[test]
fn an_unedited_member_retains_its_suite_when_the_installed_release_has_no_matching_evidence() {
    let changed_declaration = move_host(|doc| {
        doc["importers"]["app"]["dependencies"]["suite"]["specifier"] = "^1.1".into();
    });
    let missing_snapshot = move_host(|doc| {
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("suite@1.1.0(host@2.0.0)")
            .unwrap();
    });
    for output in [changed_declaration, missing_snapshot] {
        let lock = output.unwrap();
        lock.validate(Default::default()).unwrap();
        let doc = lock.project().unwrap();
        let suite = &doc["importers"]["app"]["dependencies"]["suite"];
        assert_eq!(suite["specifier"], "^1");
        assert_eq!(suite["version"], "1.0.0(host@2.0.0)");
        assert_eq!(
            doc["snapshots"]["suite@1.0.0(host@2.0.0)"]["dependencies"]["host"],
            "2.0.0"
        );
    }
}

#[test]
fn adopting_the_installed_suite_preserves_workspace_links_and_requires_consistent_peer_edges() {
    let suite = "suite@1.1.0(host@2.0.0)";
    let reader = "reader@1.0.0(adapter@1.0.0(host@2.0.0))";
    let link = move_host(|doc| {
        doc["snapshots"][suite]["dependencies"]["tools"] = "link:tools".into();
    })
    .unwrap();
    link.validate(Default::default()).unwrap();
    assert!(link.project().unwrap()["importers"].get("tools").is_some());
    assert_eq!(
        link.project().unwrap()["snapshots"][suite]["dependencies"]["tools"],
        "link:tools"
    );

    let malformed = move_host(|doc| {
        doc["snapshots"][suite]["dependencies"]["tools"] = json!(3);
    });
    let stale_peer = move_host(|doc| {
        let (base, _) = inherited("1.0.0", "1.0.0");
        for key in ["host@1.0.0", "adapter@1.0.0(host@1.0.0)"] {
            doc["snapshots"][key] = base["snapshots"][key].clone();
        }
        doc["packages"]["host@1.0.0"] = base["packages"]["host@1.0.0"].clone();
        doc["snapshots"][reader]["dependencies"]["adapter"] = "1.0.0(host@1.0.0)".into();
    });
    for output in [malformed, stale_peer] {
        assert!(matches!(
            output,
            Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["importers", "app", "dependencies", "suite"]
        ));
    }
}
