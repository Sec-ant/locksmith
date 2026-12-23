use super::{
    ConvergeOptions, Lockfile, OLD, RENAMED, WorkspaceConfig, change, documents, parse, project,
};
use locksmith::{ConflictKind, LockfileError, ManifestChange, converge};
use serde_json::{Value, json};

fn locks(edit: impl Fn(&mut Value, bool)) -> [Lockfile; 2] {
    let [base, installed] = documents(true, true, true);
    [(base, false), (installed, true)].map(|(lock, native)| {
        let mut doc = lock.project().unwrap().clone();
        edit(&mut doc, native);
        parse(doc)
    })
}

fn rejects_parent(result: Result<Lockfile, LockfileError>) {
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected a shared parent conflict, got {result:?}");
    };
    assert!(
        conflicts.iter().any(|conflict| {
            conflict.kind == ConflictKind::SharedDependency
                && conflict.path == ["snapshots", "parent@1.0.0"]
        }),
        "{conflicts:?}"
    );
}

#[test]
fn dropping_an_importer_and_preserving_a_workspace_link_keeps_the_witness() {
    let [base, native] = locks(|doc, native| {
        doc["importers"]["member"] = json!({});
        doc["importers"]["other"]["dependencies"]["member"] =
            json!({"specifier":"workspace:*","version":"link:../member"});
        if !native {
            doc["importers"]["retired"] = doc["importers"]["stable"].clone();
        }
    });
    let empty = json!({});
    let owner = json!({"dependencies":{"parent":"1.0.0"}});
    let changes = [
        change("added", &empty, &owner),
        ManifestChange {
            importer: "retired",
            before: Some(&owner),
            after: None,
        },
    ];
    let config = WorkspaceConfig::default();
    let opts = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let out = converge(&base, &native, &changes, opts).unwrap();
    let doc = out.project().unwrap();
    assert!(doc["importers"].get("retired").is_none());
    assert_eq!(
        doc["importers"]["other"]["dependencies"]["member"]["version"],
        "link:../member"
    );
    assert_eq!(
        doc["snapshots"]["nightly@1.0.0"]["dependencies"]["helper"],
        RENAMED
    );
    assert!(
        converge(&base, &out, &changes, opts)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn the_parent_must_have_the_same_pin_in_every_retained_importer() {
    let [base, native] = locks(|doc, native| {
        doc["importers"]["stable"]["dependencies"]["parent"]["specifier"] = "^1".into();
        if native {
            doc["importers"]["stable"]["dependencies"]["parent"]["version"] = "1.1.0".into();
            doc["packages"]["parent@1.1.0"] = doc["packages"]["parent@1.0.0"].clone();
            doc["snapshots"]["parent@1.1.0"] = doc["snapshots"]["parent@1.0.0"].clone();
        }
    });
    rejects_parent(project(&base, &native, false));
}

#[test]
fn a_transitive_consumer_of_the_shared_parent_keeps_its_assignment_in_conflict() {
    let [base, native] = locks(|doc, _| {
        doc["snapshots"]["nightly@1.0.0"]["dependencies"]["parent"] = "1.0.0".into();
    });
    rejects_parent(project(&base, &native, false));
}

#[test]
fn a_consumer_requiring_the_old_helper_as_a_peer_cannot_rename_it_as_an_ordinary_dependency() {
    let [base, native] = locks(|doc, _| {
        doc["packages"]["nightly@1.0.0"]["peerDependencies"] = json!({"helper":"^1.1.0"});
        let key = "nightly@1.0.0(helper@1.1.0)";
        doc["snapshots"][key] = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("nightly@1.0.0")
            .unwrap();
        doc["importers"]["other"]["dependencies"]["nightly"]["version"] =
            "1.0.0(helper@1.1.0)".into();
    });
    rejects_parent(project(&base, &native, false));
}

#[test]
fn an_unreferenced_native_record_cannot_justify_renaming_the_last_retained_release() {
    let [base, native] = locks(|doc, _| {
        doc["importers"].as_object_mut().unwrap().remove("other");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("nightly@1.0.0");
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("nightly@1.0.0");
    });
    rejects_parent(project(&base, &native, false));
}

#[test]
fn two_already_recorded_peer_spellings_must_agree_on_the_old_helpers_dependencies() {
    for (conflicting, optional) in [(false, false), (false, true), (true, false)] {
        let [base, native] = locks(|doc, native| {
            let raw = format!("helper@{RENAMED}");
            if optional {
                for key in ["parent@1.0.0", "nightly@1.0.0"] {
                    let owner = &mut doc["snapshots"][key];
                    let helper = owner["dependencies"]
                        .as_object_mut()
                        .unwrap()
                        .remove("helper")
                        .unwrap();
                    owner["optionalDependencies"] = json!({"helper":helper});
                }
                let old = if native { RENAMED } else { OLD };
                doc["snapshots"][format!("helper@{old}")]["optional"] = true.into();
            }
            doc["importers"]["legacy"] =
                json!({"optionalDependencies":{"helper":{"specifier":"1.1.0","version":RENAMED}}});
            if !native {
                let mut body = doc["snapshots"][format!("helper@{OLD}")].clone();
                body["optional"] = true.into();
                if conflicting {
                    body["dependencies"]["addon"] = "1.0.0".into();
                    doc["packages"]["addon@1.0.0"] = doc["packages"]["parent@1.0.0"].clone();
                    doc["snapshots"]["addon@1.0.0"] = json!({"optional":true});
                }
                doc["snapshots"][raw] = body;
            }
        });
        let r = project(&base, &native, false);
        if conflicting {
            rejects_parent(r);
        } else {
            let out = r.unwrap();
            let doc = out.project().unwrap();
            let group = if optional {
                "optionalDependencies"
            } else {
                "dependencies"
            };
            assert_eq!(doc["snapshots"]["nightly@1.0.0"][group]["helper"], RENAMED);
            assert_eq!(
                doc["snapshots"][format!("helper@{RENAMED}")]["optional"]
                    .as_bool()
                    .unwrap_or(false),
                optional
            );
            assert!(project(&base, &out, false).unwrap().documents_equal(&out));
        }
    }
}

#[test]
fn changing_the_parents_resolution_rules_rechecks_its_direct_witness() {
    use md5::{Digest, Md5};
    let extensions = json!({"parent@1":{"dependencies":{"audit":"1.0.0"}}});
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":extensions})).unwrap();
    let [base, native] = locks(|doc, installed| {
        if installed {
            doc["packageExtensionsChecksum"] =
                format!("{:x}", Md5::digest(extensions.to_string())).into();
            doc["packages"]["audit@1.0.0"] = doc["packages"]["side@1.0.1"].clone();
            doc["snapshots"]["audit@1.0.0"] = json!({});
            doc["snapshots"]["parent@1.0.0"]["dependencies"]["audit"] = "1.0.0".into();
        }
    });
    let empty = json!({});
    let added = json!({"dependencies":{"parent":"1.0.0"}});
    let changes = [change("added", &empty, &added)];
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let out = converge(&base, &native, &changes, options).unwrap();
    assert_eq!(
        out.project().unwrap()["snapshots"]["parent@1.0.0"],
        native.project().unwrap()["snapshots"]["parent@1.0.0"]
    );
    assert!(
        converge(&base, &out, &changes, options)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn an_importer_alias_can_witness_its_old_pin_if_the_hook_processed_range_is_unchanged() {
    use locksmith::{FileRoots, converge_in_with_read_package};
    // A readPackage hook can derive this range from the added workspace dependency.
    // pnpm records the effective alias range even when both installs select the same release.
    let empty = json!({});
    let added = json!({"dependencies":{"parent":"1.0.0"}});
    let changes = [change("added", &empty, &added)];
    let config = WorkspaceConfig::default();
    for range in ["npm:helper@^1.1", "npm:helper@~1.1"] {
        let [base, native] = locks(|doc, installed| {
            let (reference, specifier) = if installed {
                (RENAMED, range)
            } else {
                (OLD, "npm:helper@^1.1")
            };
            doc["importers"]["other"]["dependencies"]["legacy-helper"] = json!({
                "specifier":specifier,"version":format!("helper@{reference}")
            });
        });
        let result = converge_in_with_read_package(
            FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            &native,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        if range == "npm:helper@^1.1" {
            let out = result.unwrap();
            assert_eq!(
                out.project().unwrap()["importers"]["other"]["dependencies"]["legacy-helper"],
                native.project().unwrap()["importers"]["other"]["dependencies"]["legacy-helper"]
            );
        } else {
            rejects_parent(result);
        }
    }
}
