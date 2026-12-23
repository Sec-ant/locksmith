use super::{ADDED, BASE, WorkspaceConfig, check_paths, graph, json, manifest, parse};
use crate::change;
use locksmith::{ConvergeOptions, converge};

#[derive(Clone, Copy)]
enum Source {
    Tarball,
    Directory { member: bool },
}

fn check(source: Source, version: &str, range: &str, runner: &str, expected_host: &str) {
    let (locator, record) = match source {
        Source::Tarball => (
            "file:assets/engine.tgz",
            json!({"version":version,"resolution":{"integrity":"sha512-engine-file","tarball":"file:assets/engine.tgz"}}),
        ),
        Source::Directory { .. } => (
            "file:assets/engine",
            json!({"resolution":{"type":"directory","directory":"assets/engine"}}),
        ),
    };
    let member = matches!(source, Source::Directory { member: true });
    let rules = json!({"host@1.0.0>engine":locator});
    let make = |added: bool| {
        let mut doc = graph(true, added.then_some((BASE, ADDED, BASE)), ADDED);
        doc["overrides"] = rules.clone();
        let widget = format!("{BASE}(engine@{version})");
        doc["packages"]["widget@1.0.0"]["peerDependencies"]["engine"] = range.into();
        doc["snapshots"]["host@1.0.0"]["dependencies"] = json!({"widget":widget,"engine":locator});
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("widget@1.0.0(engine@2.0.0)");
        doc["snapshots"][format!("widget@{widget}")] = json!({"dependencies":{"engine":locator}});
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("engine@2.0.0");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("engine@2.0.0");
        doc["packages"][format!("engine@{locator}")] = record.clone();
        doc["snapshots"][format!("engine@{locator}")] = json!({});
        if member {
            doc["importers"]["assets/engine"] = json!({});
        }
        doc
    };
    let target = make(false);
    let input = make(true);
    let (before, after) = (manifest(&target, "apps/new"), manifest(&input, "apps/new"));
    let local = json!({"name":"engine","version":version});
    let mut changes = vec![change("apps/new", &before, &after)];
    if member {
        changes.push(change("assets/engine", &local, &local));
    }
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"overrides":rules}),
        &runner.parse().unwrap(),
    )
    .unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let (target, input) = (parse(target), parse(input));
    let result = converge(&target, &input, &changes, options).unwrap();
    check_paths(
        &result,
        locator,
        expected_host,
        if expected_host == BASE { locator } else { BASE },
    );
    assert!(
        converge(&target, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn an_adopted_file_tarball_must_satisfy_the_runner_peer_check() {
    check(Source::Tarball, "not-semver", "^1", "10.33.2", ADDED);
    check(Source::Tarball, "not-semver", "*", "10.33.2", ADDED);
    check(Source::Tarball, "not-semver", "*", "12.29.0", BASE);
    check(Source::Tarball, "1.1.0", "^1", "10.33.2", BASE);
    check(Source::Tarball, "1.1.0", "^1", "12.6.0", ADDED);
    check(Source::Tarball, "1.1.0", "^1", "12.7.0", BASE);
}

#[test]
fn a_file_directory_can_use_its_workspace_manifest_to_witness_a_new_peer() {
    check(
        Source::Directory { member: true },
        "1.1.0",
        "^1",
        "10.33.2",
        BASE,
    );
    check(
        Source::Directory { member: true },
        "not-semver",
        "^1",
        "10.33.2",
        ADDED,
    );
    // The same directory lock record can come from a valid or an invalid version.
    check(
        Source::Directory { member: false },
        "1.1.0",
        "^1",
        "10.33.2",
        ADDED,
    );
}
