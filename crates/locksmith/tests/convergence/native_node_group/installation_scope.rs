use super::{documents, parse, run, run_with_options, run_with_service};
use locksmith::{ConflictKind, Lockfile, LockfileError};
use serde_json::{Value, json};

const NODE: &str = ">=18.18.0";
const DRIVER: &str = "driver@1.0.0";

fn database(driver: &str) -> Value {
    json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":driver}})
}

fn assert_conflict(result: Result<Lockfile, LockfileError>, key: &str) {
    assert!(
        matches!(result, Err(LockfileError::Conflicts(ref conflicts))
        if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", key])),
        "{result:?}"
    );
}

#[test]
fn switching_the_retained_driver_to_a_workspace_link_retires_its_node_witness() {
    let [base, native] = documents("16 || 18 || 20");
    let with_local = |lock: &Lockfile, linked| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["local-driver"] = json!({});
        if linked {
            doc["importers"]["database"]["optionalDependencies"]["driver"]["version"] =
                "link:../local-driver".into();
        }
        parse(doc)
    };
    assert_conflict(
        run(
            [&with_local(&base, false), &with_local(&native, true)],
            NODE,
        ),
        DRIVER,
    );
}

#[test]
fn a_source_tarball_does_not_witness_registry_release_compatibility() {
    for (source, key) in [
        (
            "https://packages.example/driver.tgz",
            "https://packages.example/driver.tgz",
        ),
        ("file:assets/driver.tgz", "driver@file:assets/driver.tgz"),
    ] {
        let [base, native] = documents("16 || 18 || 20").map(|lock| {
            let mut doc = lock.project().unwrap().clone();
            for section in ["packages", "snapshots"] {
                let record = doc[section]
                    .as_object_mut()
                    .unwrap()
                    .remove(DRIVER)
                    .unwrap();
                doc[section][key] = record;
            }
            doc["packages"][key]["resolution"]["tarball"] = source.into();
            doc["packages"][key]["version"] = "1.0.0".into();
            doc["importers"]["database"]["optionalDependencies"]["driver"] =
                json!({"specifier":source,"version":source});
            if let Some(suite) = doc["snapshots"].get_mut("suite@2.0.0") {
                suite["dependencies"]["driver"] = source.into();
            }
            parse(doc)
        });
        assert_conflict(
            run_with_options([&base, &native], NODE, database(source), false),
            key,
        );
    }
}

#[test]
fn a_required_platform_specific_sibling_limits_the_node_installation() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["service"]["dependencies"]["native-addon"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["native-addon@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-addon"},"cpu":["x64"]});
        doc["snapshots"]["native-addon@1.0.0"] = json!({});
        parse(doc)
    });
    let result = run_with_service(
        [&base, &native],
        NODE,
        database("1.0.0"),
        false,
        |suite| json!({"dependencies":{"suite":suite,"native-addon":"1.0.0"}}),
    );
    assert_conflict(result, DRIVER);
}

#[test]
fn the_exit_from_an_optional_cycle_only_witnesses_platforms_supported_by_its_path() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut doc = lock.project().unwrap().clone();
        let service = doc["importers"]["service"].as_object_mut().unwrap();
        let dependencies = service.remove("dependencies").unwrap();
        service.insert("optionalDependencies".into(), dependencies);
        if let Some(suite) = doc["snapshots"].get_mut("suite@2.0.0") {
            suite["dependencies"] = json!({"relay":"1.0.0"});
            doc["packages"]["relay@1.0.0"] = json!({"resolution":{"integrity":"sha512-relay"}});
            doc["snapshots"]["relay@1.0.0"] =
                json!({"dependencies":{"driver":"1.0.0","suite":"2.0.0"}});
        }
        parse(doc)
    });
    let resolve = |candidate: &Lockfile| {
        run_with_service(
            [&base, candidate],
            NODE,
            database("1.0.0"),
            false,
            |suite| json!({"optionalDependencies":{"suite":suite}}),
        )
    };
    let result = resolve(&native).unwrap();
    assert!(result.documents_equal(&native));
    assert!(resolve(&result).unwrap().documents_equal(&result));
    let mut linux = native.project().unwrap().clone();
    linux["packages"]["relay@1.0.0"]["os"] = json!(["linux"]);
    assert_conflict(resolve(&parse(linux)), DRIVER);
}

#[test]
fn an_independent_ordinary_pin_does_not_change_the_selected_path_to_the_driver() {
    let [base, native] = documents("16 || 18 || 20").map(|lock| {
        let mut doc = lock.project().unwrap().clone();
        let (suite, helper) = if doc["snapshots"].get("suite@2.0.0").is_some() {
            ("suite@2.0.0", "1.0.1")
        } else {
            ("suite@1.0.0", "1.0.0")
        };
        let key = format!("helper@{helper}");
        doc["packages"][&key] =
            json!({"resolution":{"integrity":format!("sha512-helper-{helper}")}});
        doc["snapshots"][key] = json!({});
        doc["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
        doc["snapshots"]["wrapper@1.0.0"] = json!({
            "dependencies":{"driver":"1.0.0","helper":helper},"transitivePeerDependencies":["color"]
        });
        doc["snapshots"][suite] =
            json!({"dependencies":{"wrapper":"1.0.0"},"transitivePeerDependencies":["color"]});
        parse(doc)
    });
    let result = run([&base, &native], NODE).unwrap();
    assert!(result.documents_equal(&native));
    assert!(
        run([&base, &result], NODE)
            .unwrap()
            .documents_equal(&result)
    );
}
