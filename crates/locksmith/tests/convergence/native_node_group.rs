use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

mod cycle_representation;
mod installation_scope;
mod projected;
mod published_recovery;
mod published_recovery_subtrees;

fn documents(old_nodes: &str) -> [Lockfile; 2] {
    [false, true].map(|fresh| {
        let patch = if fresh { "1.0.1" } else { "1.0.0" };
        let suite = if fresh { "2.0.0" } else { "1.0.0" };
        let nodes = if fresh { ">=16" } else { old_nodes };
        let mut doc = json!({
            "lockfileVersion": "9.0",
            "importers": {
                ".": {},
                "database": {
                    "dependencies":{"sibling":{"specifier":"^1.0.0","version":patch}},
                    "optionalDependencies":{"driver":{"specifier":"1.0.0","version":"1.0.0"}}
                },
                "service": {"dependencies":{"suite":{"specifier":suite,"version":suite}}}
            },
            "packages": {
                "driver@1.0.0":{"resolution":{"integrity":"sha512-driver"},"engines":{"node":">=18"}},
                format!("sibling@{patch}"):{"resolution":{"integrity":format!("sha512-sibling-{patch}")}},
                format!("bridge@{patch}"):{"resolution":{"integrity":format!("sha512-bridge-{patch}")}},
                format!("runtime@{patch}"):{"resolution":{"integrity":format!("sha512-runtime-{patch}")},"engines":{"node":nodes}},
                "colors@1.0.0":{"resolution":{"integrity":"sha512-colors"},"peerDependencies":{"color":"*"},"peerDependenciesMeta":{"color":{"optional":true}}},
                format!("suite@{suite}"):{"resolution":{"integrity":format!("sha512-suite-{suite}")}}
            },
            "snapshots": {
                "driver@1.0.0":{"dependencies":{"bridge":patch},"transitivePeerDependencies":["color"]},
                format!("bridge@{patch}"):{"dependencies":{"colors":"1.0.0","runtime":patch},"transitivePeerDependencies":["color"]},
                format!("runtime@{patch}"):{},"colors@1.0.0":{},format!("sibling@{patch}"): {},
                format!("suite@{suite}"): {}
            }
        });
        if fresh {
            doc["snapshots"]["suite@2.0.0"] = json!({"dependencies":{"driver":"1.0.0"},"transitivePeerDependencies":["color"]});
        }
        parse(doc)
    })
}

fn run(locks: [&Lockfile; 2], node: &str) -> Result<Lockfile, locksmith::LockfileError> {
    run_with_options(
        locks,
        node,
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}}),
        false,
    )
}

fn run_with_options(
    locks: [&Lockfile; 2],
    node: &str,
    keeper: Value,
    no_orphans: bool,
) -> Result<Lockfile, locksmith::LockfileError> {
    run_with_service(
        locks,
        node,
        keeper,
        no_orphans,
        |suite| json!({"dependencies":{"suite":suite}}),
    )
}

fn run_with_service(
    locks: [&Lockfile; 2],
    node: &str,
    keeper: Value,
    no_orphans: bool,
    service: impl Fn(&str) -> Value,
) -> Result<Lockfile, locksmith::LockfileError> {
    let root = json!({"engines":{"node":node}});
    let before = service("1.0.0");
    let after = service("2.0.0");
    let inputs = [
        change(".", &root, &root),
        change("database", &keeper, &keeper),
        change("service", &before, &after),
    ];
    converge(
        locks[0],
        locks[1],
        &inputs,
        ConvergeOptions {
            no_orphans,
            configuration: Some(&WorkspaceConfig::default()),
            ..ConvergeOptions::default()
        },
    )
}

#[test]
fn an_installed_shared_driver_keeps_the_node_versions_of_the_project_adopting_it() {
    let [base, native] = documents("16 || 18 || 20");
    let result = run([&base, &native], ">=18.18.0").unwrap();
    assert!(result.documents_equal(&native));
    assert!(
        run([&base, &result], ">=18.18.0")
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn an_uninterpretable_engine_declaration_cannot_authorize_switching_a_shared_driver() {
    let [base, native] = documents("unpublished");
    assert!(run([&base, &native], ">=18.18.0").is_err());
}

#[test]
fn a_transitive_coincidence_does_not_witness_the_retained_project_supply() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut d = lock.project().unwrap().clone();
        d["importers"]["database"]["optionalDependencies"] =
            json!({"wrapper":{"specifier":"1.0.0","version":"1.0.0"}});
        d["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
        d["snapshots"]["wrapper@1.0.0"] =
            json!({"dependencies":{"driver":"1.0.0"},"transitivePeerDependencies":["color"]});
        parse(d)
    });
    let keeper =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"wrapper":"1.0.0"}});
    assert!(run_with_options([&base, &native], ">=18.18.0", keeper, false).is_err());
}

#[test]
fn a_changed_shared_package_artifact_cannot_authorize_a_node_recovery() {
    let [base, native] = documents("16 || 18 || 20");
    let mut d = native.project().unwrap().clone();
    d["packages"]["driver@1.0.0"]["resolution"]["integrity"] = json!("sha512-replaced");
    assert!(run([&base, &parse(d)], ">=18.18.0").is_err());
}

#[test]
fn an_unverified_required_descendant_cannot_establish_the_group_engine_evidence() {
    let [base, native] = documents("16 || 18 || 20");
    let mut d = native.project().unwrap().clone();
    d["packages"]["runtime@1.0.1"]["resolution"] =
        json!({"tarball":"https://packages.example/runtime.tgz"});
    assert!(run([&base, &parse(d)], ">=18.18.0").is_err());
}

#[test]
fn linked_workspace_projects_constrain_the_adopting_installation_even_in_a_cycle() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut d = lock.project().unwrap().clone();
        d["importers"]["service"]["dependencies"]["local"] =
            json!({"specifier":"workspace:*","version":"link:../local"});
        d["importers"]["local"] = json!({"dependencies":{
            "service":{"specifier":"workspace:*","version":"link:../service"}
        }});
        parse(d)
    });
    let root = json!({"engines":{"node":">=18.18.0"}});
    let keeper =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    let service = |v| json!({"name":"service","version":"1.0.0","dependencies":{"suite":v,"local":"workspace:*"}});
    let (before, after) = (service("1.0.0"), service("2.0.0"));
    let config = WorkspaceConfig::default();
    for (node, can_recover) in [
        (json!(">=18"), true),
        (json!("20"), false),
        (json!("14"), false),
        (json!(22), false),
    ] {
        let local = json!({"name":"local","version":"1.0.0","engines":{"node":node},
            "dependencies":{"service":"workspace:*"}});
        let inputs = [
            change(".", &root, &root),
            change("database", &keeper, &keeper),
            change("local", &local, &local),
            change("service", &before, &after),
        ];
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..ConvergeOptions::default()
        };
        let result = converge(&base, &native, &inputs, options);
        if can_recover {
            let result = result.unwrap();
            assert!(result.documents_equal(&native));
            assert!(
                converge(&base, &result, &inputs, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        } else {
            assert!(
                matches!(result, Err(locksmith::LockfileError::Conflicts(_))),
                "local Node {node}"
            );
        }
    }
}

#[test]
fn gaining_a_node_version_cannot_remove_a_platform_supported_by_a_retained_project() {
    let [base, native] = documents("16 || 18 || 20");
    let mut d = native.project().unwrap().clone();
    d["packages"]["runtime@1.0.1"]["os"] = json!(["linux"]);
    assert!(run([&base, &parse(d)], ">=18.18.0").is_err());
}

#[test]
fn a_node_version_excluded_by_the_adopting_root_is_not_a_witness() {
    let [base, native] = documents("16 || 18 || 20");
    let mut d = native.project().unwrap().clone();
    d["packages"]["suite@2.0.0"]["engines"] = json!({"node":"20"});
    let result = run([&base, &parse(d)], ">=18.18.0").unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["driver@1.0.0"]["dependencies"]["bridge"],
        base.project().unwrap()["snapshots"]["driver@1.0.0"]["dependencies"]["bridge"]
    );
}

#[test]
fn the_development_installation_can_witness_a_node_version_excluded_in_production() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut doc = lock.project().unwrap().clone();
        let suite = doc["importers"]["service"]["dependencies"]["suite"].take();
        doc["importers"]["service"]["devDependencies"] = json!({"suite":suite});
        doc["importers"]["service"]["dependencies"] =
            json!({"server":{"specifier":"1.0.0","version":"1.0.0"}});
        doc["packages"]["server@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-server"},"engines":{"node":"20"}});
        doc["snapshots"]["server@1.0.0"] = json!({});
        parse(doc)
    });
    let root = json!({"engines":{"node":">=18.18.0"}});
    let database =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    let service = |v| json!({"dependencies":{"server":"1.0.0"},"devDependencies":{"suite":v}});
    let (before, after) = (service("1.0.0"), service("2.0.0"));
    let changes = [
        change(".", &root, &root),
        change("database", &database, &database),
        change("service", &before, &after),
    ];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..ConvergeOptions::default()
    };
    let result = converge(&base, &native, &changes, options).unwrap();
    assert!(result.documents_equal(&native));
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn preserving_node_support_keeps_the_requested_orphan_policy() {
    let [base, native] = documents("16 || 18 || 20");
    let mut old = base.project().unwrap().clone();
    old["packages"]["archived@1.0.0"] = json!({"resolution":{"integrity":"sha512-archived"}});
    old["snapshots"]["archived@1.0.0"] = json!({});
    let base = parse(old);
    let keeper =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    for prune in [false, true] {
        let result =
            run_with_options([&base, &native], ">=18.18.0", keeper.clone(), prune).unwrap();
        let doc = result.project().unwrap();
        assert_eq!(doc["snapshots"].get("archived@1.0.0").is_none(), prune);
        assert_eq!(
            doc["snapshots"]["driver@1.0.0"],
            native.project().unwrap()["snapshots"]["driver@1.0.0"]
        );
        assert!(
            run_with_options([&base, &result], ">=18.18.0", keeper.clone(), prune)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn another_reachable_root_cannot_replace_a_missing_retained_consumer_path() {
    let [base, native] = documents("16 || 18 || 20");
    let make = |lock: &Lockfile, prior: bool| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["database"]["dependencies"]["viewer"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["viewer@1.0.0"] = json!({"resolution":{"integrity":"sha512-viewer"}});
        doc["snapshots"]["viewer@1.0.0"] = if prior {
            json!({"dependencies":{"driver":"1.0.0"},"transitivePeerDependencies":["color"]})
        } else {
            json!({})
        };
        parse(doc)
    };
    let keeper = json!({"dependencies":{"sibling":"^1.0.0","viewer":"1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    assert!(
        run_with_options(
            [&make(&base, true), &make(&native, false)],
            ">=18.18.0",
            keeper,
            false
        )
        .is_err()
    );
}

#[test]
fn both_retained_aliases_must_trace_the_same_installations_to_the_driver() {
    let [base, native] = documents("16 || 18 || 20");
    let routed = |lock: &Lockfile, second: &str, driver: &str| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["database"]["dependencies"]["viewer"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["viewer@1.0.0"] = json!({"resolution":{"integrity":"sha512-viewer"}});
        doc["snapshots"]["viewer@1.0.0"] = json!({"dependencies":{
            "primary":"relay@1.0.0","secondary":format!("relay@{second}")
        },"transitivePeerDependencies":["color"]});
        for version in ["1.0.0", second] {
            let k = format!("relay@{version}");
            doc["packages"][&k] =
                json!({"resolution":{"integrity":format!("sha512-relay-{version}")}});
            doc["snapshots"][&k] =
                json!({"dependencies":{"driver":driver},"transitivePeerDependencies":["color"]});
        }
        if driver != "1.0.0" {
            let k = format!("driver@{driver}");
            doc["packages"][&k] =
                json!({"resolution":{"integrity":format!("sha512-driver-{driver}")}});
            doc["snapshots"][&k] = json!({});
        }
        parse(doc)
    };
    let baseline = routed(&base, "1.0.0", "1.0.0");
    let keeper = json!({"dependencies":{"sibling":"^1.0.0","viewer":"1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    let same = routed(&native, "1.0.0", "1.0.0");
    assert!(
        run_with_options([&baseline, &same], ">=18.18.0", keeper.clone(), false)
            .unwrap()
            .documents_equal(&same)
    );
    for (relay, driver) in [("2.0.0", "1.0.0"), ("1.0.0", "2.0.0")] {
        let changed = routed(&native, relay, driver);
        assert!(matches!(
            run_with_options([&baseline, &changed], ">=18.18.0", keeper.clone(), false),
            Err(locksmith::LockfileError::Conflicts(_))
        ));
    }
}
