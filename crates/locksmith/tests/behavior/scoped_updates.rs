use super::{conflicts, dep, graph, lock};
use locksmith::{ConflictKind, Lockfile, LockfileError};
use serde_json::json;

#[test]
fn convergence_uses_manifest_changes_and_preserves_unrelated_candidate_drift() {
    use locksmith::{ManifestChange, converge};
    let baseline = lock(graph(
        json!({"app":{},"other":{}}),
        json!({"old-orphan@1.0.0":{}}),
    ));
    let candidate = lock(graph(
        json!({"app":{"dependencies":{"a":dep("1.0.0")}},"other":{"dependencies":{"b":dep("1.0.0")}}}),
        json!({"a@1.0.0":{},"b@1.0.0":{}}),
    ));
    let before = json!({"name":"app"});
    let after = json!({"name":"app","dependencies":{"a":"1.0.0"}});
    let output = converge(
        &baseline,
        &candidate,
        &[ManifestChange {
            importer: "app",
            before: Some(&before),
            after: Some(&after),
        }],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(output.project().unwrap()["importers"]["other"], json!({}));
    assert!(
        output.project().unwrap()["snapshots"]
            .get("a@1.0.0")
            .is_some()
    );
    assert!(
        output.project().unwrap()["snapshots"]
            .get("b@1.0.0")
            .is_none()
    );
    assert!(
        output.project().unwrap()["snapshots"]
            .get("old-orphan@1.0.0")
            .is_some()
    );
}

#[test]
fn script_only_changes_leave_the_lockfile_byte_identical() {
    use locksmith::{ManifestChange, converge};
    let baseline =
        Lockfile::parse("# keep this\nlockfileVersion: '9.0'\nimporters: {app: {}}\n").unwrap();
    let candidate = lock(graph(
        json!({"app":{"dependencies":{"unrelated":dep("1.0.0")}}}),
        json!({"unrelated@1.0.0":{}}),
    ));
    let before = json!({"scripts":{"test":"old"}});
    let after = json!({"scripts":{"test":"new"}});
    let result = converge(
        &baseline,
        &candidate,
        &[ManifestChange {
            importer: "app",
            before: Some(&before),
            after: Some(&after),
        }],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        baseline
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap()
    );
}

#[test]
fn only_the_workspace_root_selects_the_package_manager_for_convergence() {
    let source = lock(graph(json!({".": {}, "app": {}}), json!({})));
    let before = json!({});
    let after = json!({"packageManager": "pnpm@10.13.1"});
    let run = |importer| {
        locksmith::converge(
            &source,
            &source,
            &[locksmith::ManifestChange {
                importer,
                before: Some(&before),
                after: Some(&after),
            }],
            Default::default(),
        )
    };
    assert_eq!(
        run("app")
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        source.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );
    assert!(matches!(
        run("."),
        Err(LockfileError::GlobalConfigurationChanged { .. })
    ));
}

#[test]
fn global_manifest_configuration_requires_an_explicit_policy() {
    use locksmith::{ManifestChange, converge};
    let baseline = lock(graph(json!({".":{}}), json!({})));
    let before = json!({});
    let after = json!({"pnpm":{"overrides":{"pkg":"2"}}});
    assert!(matches!(
        converge(
            &baseline,
            &baseline,
            &[ManifestChange {
                importer: ".",
                before: Some(&before),
                after: Some(&after)
            }],
            locksmith::ConvergeOptions::default()
        ),
        Err(LockfileError::GlobalConfigurationChanged { .. })
    ));
}

#[test]
fn old_orphans_and_their_references_survive_a_scoped_dependency_removal() {
    let baseline = lock(graph(
        json!({"app":{"dependencies":{"old":dep("1.0.0")}}}),
        json!({"old@1.0.0":{},"orphan@1.0.0":{"dependencies":{"old":"1.0.0"}}}),
    ));
    let donor = lock(graph(json!({"app":{}}), json!({})));
    let output = locksmith::converge(
        &baseline,
        &donor,
        &[locksmith::ManifestChange {
            importer: "app",
            before: Some(&json!({"dependencies":{"old":"1.0.0"}})),
            after: Some(&json!({})),
        }],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["snapshots"],
        baseline.project().unwrap()["snapshots"]
    );
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn convergence_protects_records_used_by_unchanged_dependencies() {
    let base = graph(
        json!({"app":{},"other":{"dependencies":{"shared":dep("1.0.0")}}}),
        json!({"shared@1.0.0":{}}),
    );
    let before = json!({});
    let after = json!({"dependencies":{"shared":"1.0.0"}});
    for section in ["packages", "snapshots"] {
        let mut candidate = base.clone();
        candidate["importers"]["app"]["dependencies"] = json!({"shared":dep("1.0.0")});
        candidate[section]["shared@1.0.0"]["extra"] = json!(true);
        let error = locksmith::converge(
            &lock(base.clone()),
            &lock(candidate),
            &[locksmith::ManifestChange {
                importer: "app",
                before: Some(&before),
                after: Some(&after),
            }],
            locksmith::ConvergeOptions::default(),
        )
        .unwrap_err();
        assert!(conflicts(error).iter().any(
            |c| c.kind == ConflictKind::SharedDependency && c.path == [section, "shared@1.0.0"]
        ));
    }
}

#[test]
fn convergence_protects_release_metadata_across_distinct_peer_instances() {
    let base = graph(
        json!({"app":{}, "other":{"dependencies":{"ui":dep("1.0.0(react@19.0.0)")}}}),
        json!({"ui@1.0.0(react@19.0.0)":{}}),
    );
    let mut candidate = base.clone();
    candidate["importers"]["app"]["dependencies"] = json!({"ui":dep("1.0.0(react@18.0.0)")});
    candidate["snapshots"]["ui@1.0.0(react@18.0.0)"] = json!({});
    candidate["packages"]["ui@1.0.0"]["resolution"]["integrity"] = json!("sha512-changed");
    let error = locksmith::converge(
        &lock(base),
        &lock(candidate),
        &[locksmith::ManifestChange {
            importer: "app",
            before: Some(&json!({})),
            after: Some(&json!({"dependencies":{"ui":"1.0.0"}})),
        }],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap_err();
    assert!(conflicts(error).iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["packages", "ui@1.0.0"]));
}
