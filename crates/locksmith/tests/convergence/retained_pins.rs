mod workspace_links;

use super::{change, fixture, lock, parse};
use locksmith::{Lockfile, LockfileError, ManifestChange, converge};
use serde_json::{Value, json};

fn with_times(lock: &Lockfile, times: Value) -> Lockfile {
    let mut doc = lock.project().unwrap().clone();
    doc["time"] = times;
    parse(doc)
}

#[test]
fn publication_times_follow_the_direct_versions_selected_from_both_lockfiles() {
    let (baseline, candidate, before, after) = fixture();
    let old = "2020-01-01T00:00:00.000Z";
    let new = "2024-01-01T00:00:00.000Z";
    for (version, prefix) in [("9.14.4", "/"), ("12.21.0", "")] {
        let config =
            locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &version.parse().unwrap())
                .unwrap();
        let old_foo = format!("{prefix}foo@1.0.0");
        let new_foo = format!("{prefix}foo@2.0.0");
        let kept_bar = format!("{prefix}bar@1.0.0");
        let drifted_bar = format!("{prefix}bar@1.1.0");
        let changes = [change("app", &before, &after)];
        let result = converge(
            &with_times(&baseline, json!({&old_foo:old, &kept_bar:old})),
            &with_times(&candidate, json!({&new_foo:new, drifted_bar:new})),
            &changes,
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["time"],
            json!({&kept_bar:old, &new_foo:new})
        );
    }
}

#[test]
fn a_dependency_that_becomes_transitive_loses_its_last_publication_time() {
    let (installed, _, after, _) = fixture();
    let mut before = after.clone();
    before["devDependencies"] = json!({"leaf":"1.0.0"});
    let mut base = installed.project().unwrap().clone();
    base["importers"]["app"]["devDependencies"] =
        json!({"leaf":{"specifier":"1.0.0","version":"1.0.0"}});
    base["time"] = json!({"/leaf@1.0.0":"2020-01-01T00:00:00.000Z"});
    let result = converge(
        &parse(base),
        &with_times(&installed, json!({})),
        &[change("app", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert_eq!(result.project().unwrap()["time"], json!({}));
}

#[test]
fn a_reinstall_that_only_adds_publication_times_keeps_the_original_lockfile() {
    let (baseline, _, _, _) = fixture();
    let candidate = with_times(&baseline, json!({"/foo@1.0.0":"2020-01-01T00:00:00.000Z"}));
    let result = converge(&baseline, &candidate, &[], Default::default()).unwrap();
    assert_eq!(
        result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        baseline
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap()
    );
}

#[test]
fn changed_dependency_adopts_its_closure_and_retains_unchanged_sibling() {
    let (base, donor, before, after) = fixture();
    let output = converge(
        &base,
        &donor,
        &[change("app", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    let p = output.project().unwrap();
    assert_eq!(
        p["importers"]["app"]["dependencies"]["bar"]["version"],
        "1.0.0"
    );
    assert!(p["snapshots"].get("leaf@2.0.0").is_some());
    assert!(p["snapshots"].get("leaf@1.0.0").is_none());
    assert!(p["snapshots"].get("bar@1.1.0").is_none());
    Lockfile::parse(&output.to_yaml(locksmith::FormatOptions::default()).unwrap())
        .unwrap()
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn an_unusable_publication_keeps_the_installed_child_of_an_adopted_parent() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest};
    let (base, donor, before, after) = fixture();
    let mut installed = donor.project().unwrap().clone();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    installed["packages"]["foo@2.0.0"]["resolution"]["integrity"] = integrity.into();
    let installed = parse(installed);
    for (optional, expected) in [(json!({}), "1.0.0"), (json!(false), "2.0.0")] {
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "foo".into(),
                    version: "2.0.0".into(),
                },
                json!({"name":"foo","version":"2.0.0","dependencies":{"leaf":"^1 || ^2"},
                "optionalDependencies":optional,
                "dist":{"integrity":integrity,"tarball":"https://example.org/foo.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let result = converge(
            &base,
            &installed,
            &[change("app", &before, &after)],
            ConvergeOptions {
                registry: Some(&registry),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["foo@2.0.0"]["dependencies"]["leaf"],
            expected
        );
    }
}

#[test]
fn convergence_preserves_the_original_yaml_for_an_untouched_package() {
    let (_, donor, before, after) = fixture();
    let original =
        "  bar@1.0.0:\n    resolution:\n      integrity: sha512-test # keep this annotation\n";
    let base = Lockfile::parse(&format!(
        "lockfileVersion: '9.0'\nimporters:\n  app:\n    dependencies:\n      foo: {{specifier: 1.0.0, version: 1.0.0}}\n      bar: {{specifier: ^1.0.0, version: 1.0.0}}\npackages:\n{original}  foo@1.0.0: {{resolution: {{integrity: sha512-test}}}}\nsnapshots:\n  bar@1.0.0: {{}}\n  foo@1.0.0: {{}}\n"
    )).unwrap();
    let result = converge(
        &base,
        &donor,
        &[change("app", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert!(
        result
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap()
            .contains(original)
    );
    assert_eq!(
        result.project().unwrap()["importers"]["app"]["dependencies"]["foo"]["version"],
        "2.0.0"
    );
}

#[test]
fn shared_dependency_is_required_if_any_final_path_requires_it() {
    let leaf = json!({"leaf":{"specifier":"1.0.0","version":"1.0.0"}});
    let optional = json!({"optionalDependencies":leaf});
    let make = |required: bool| {
        lock(
            json!({
                "one":optional,
                "two":if required { json!({"dependencies":leaf}) } else { json!({}) }
            }),
            json!({"leaf@1.0.0":if required { json!({}) } else { json!({"optional":true}) }}),
        )
    };
    let empty = json!({});
    let required = json!({"dependencies":{"leaf":"1.0.0"}});
    for (before, after, add) in [(&empty, &required, true), (&required, &empty, false)] {
        let installed = make(add);
        let out = converge(
            &make(!add),
            &installed,
            &[change("two", before, after)],
            Default::default(),
        )
        .unwrap();
        assert_eq!(out.project(), installed.project());
    }
}

#[test]
fn additions_and_deletions_follow_the_manifests() {
    let empty = lock(json!({}), json!({}));
    let manifest = json!({});
    let added = lock(json!({"app":{}}), json!({}));
    let add = ManifestChange {
        importer: "app",
        before: None,
        after: Some(&manifest),
    };
    assert_eq!(
        converge(
            &empty,
            &added,
            &[add],
            locksmith::ConvergeOptions::default()
        )
        .unwrap()
        .project(),
        added.project()
    );
    let delete = ManifestChange {
        importer: "app",
        before: Some(&manifest),
        after: None,
    };
    assert_eq!(
        converge(
            &added,
            &empty,
            &[delete],
            locksmith::ConvergeOptions::default()
        )
        .unwrap()
        .project(),
        empty.project()
    );
    assert!(matches!(
        converge(
            &added,
            &added,
            &[delete],
            locksmith::ConvergeOptions::default()
        ),
        Err(LockfileError::ManifestMismatch { .. })
    ));
}

#[test]
fn workspace_consumers_follow_changed_library_without_sibling_drift() {
    let make = |version: &str, sibling: &str| {
        lock(
            json!({
                "app":{"dependencies":{"lib":{"specifier":"workspace:*","version":"link:../lib"},"bar":{"specifier":"^1.0.0","version":sibling}}},
                "lib":{"dependencies":{"foo":{"specifier":version,"version":version}}}
            }),
            json!({format!("foo@{version}"):{},format!("bar@{sibling}"):{}}),
        )
    };
    let before = json!({"name":"lib","dependencies":{"foo":"1.0.0"}});
    let after = json!({"name":"lib","dependencies":{"foo":"2.0.0"}});
    let output = converge(
        &make("1.0.0", "1.0.0"),
        &make("2.0.0", "1.1.0"),
        &[change("lib", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let importers = &output.project().unwrap()["importers"];
    assert_eq!(importers["lib"]["dependencies"]["foo"]["version"], "2.0.0");
    assert_eq!(importers["app"]["dependencies"]["bar"]["version"], "1.0.0");
}

#[test]
fn file_workspace_consumers_use_the_new_local_package_snapshot() {
    let make = |version: &str| {
        let l = lock(
            json!({"app":{"dependencies":{"lib":{"specifier":"file:../lib","version":"file:lib"}}},"lib":{"dependencies":{"foo":{"specifier":version,"version":version}}}}),
            json!({"lib@file:lib":{"dependencies":{"foo":version}},format!("foo@{version}"):{}}),
        );
        let mut p = l.project().unwrap().clone();
        p["packages"]["lib@file:lib"]["resolution"] = json!({"type":"directory","directory":"lib"});
        parse(p)
    };
    let before = json!({"name":"lib","dependencies":{"foo":"1.0.0"}});
    let after = json!({"name":"lib","dependencies":{"foo":"2.0.0"}});
    let output = converge(
        &make("1.0.0"),
        &make("2.0.0"),
        &[change("lib", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["snapshots"]["lib@file:lib"]["dependencies"]["foo"],
        "2.0.0"
    );
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn a_range_edit_adopts_a_compatible_local_workspace_package_instead_of_the_registry_pin() {
    let base = lock(
        json!({"app":{"dependencies":{"lib":{"specifier":"1.0.0","version":"1.0.0"}}},"lib":{}}),
        json!({"lib@1.0.0":{}}),
    );
    let before = json!({"dependencies":{"lib":"1.0.0"}});
    let after = json!({"dependencies":{"lib":"^1"}});
    for reference in ["link:../lib", "file:lib", "lib@file:lib"] {
        let mut data = json!({"lockfileVersion":"9.0","importers":{
            "app":{"dependencies":{"lib":{"specifier":"^1","version":reference}}},"lib":{}
        }});
        if !reference.starts_with("link:") {
            data["packages"] = json!({"lib@file:lib":{"resolution":{"type":"directory","directory":"lib"},"version":"1.2.0"}});
            data["snapshots"] = json!({"lib@file:lib":{}});
        }
        let candidate = parse(data);
        let result = converge(
            &base,
            &candidate,
            &[change("app", &before, &after)],
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["importers"],
            candidate.project().unwrap()["importers"]
        );
        result
            .validate(locksmith::ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
    }
}

#[test]
fn optional_and_production_precedence_and_group_moves_match_pnpm() {
    let before = json!({"devDependencies":{"foo":"1.0.0"}});
    let after = json!({"devDependencies":{"foo":"1.0.0"},"dependencies":{"foo":"2.0.0"},"optionalDependencies":{"foo":"3.0.0"}});
    let base = lock(
        json!({"app":{"devDependencies":{"foo":{"specifier":"1.0.0","version":"1.0.0"}}}}),
        json!({"foo@1.0.0":{}}),
    );
    let donor = lock(
        json!({"app":{"optionalDependencies":{"foo":{"specifier":"3.0.0","version":"3.0.0"}}}}),
        json!({"foo@3.0.0":{"optional":true}}),
    );
    let output = converge(
        &base,
        &donor,
        &[change("app", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(output.project(), donor.project());
}

#[test]
fn package_version_change_does_not_upgrade_unchanged_dependencies() {
    let before = json!({"name":"app","version":"1.0.0","dependencies":{"bar":"^1.0.0"}});
    let after = json!({"name":"app","version":"2.0.0","dependencies":{"bar":"^1.0.0"}});
    let make = |version: &str| {
        lock(
            json!({"app":{"dependencies":{"bar":{"specifier":"^1.0.0","version":version}}}}),
            json!({format!("bar@{version}"):{}}),
        )
    };
    let base = make("1.0.0");
    let output = converge(
        &base,
        &make("1.1.0"),
        &[change("app", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(output.project(), base.project());
}

#[test]
fn edited_range_preserves_compatible_baseline_and_its_peer_consumer() {
    let make = |range: &str, host: &str, add: bool| {
        let widget = format!("1.0.0(host@{host})");
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
            "host":{"specifier":range,"version":host},"widget":{"specifier":"1.0.0","version":widget}
        }}},"packages":{format!("host@{host}"):{"resolution":{"integrity":"sha512-host"}},"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*"}}},
        "snapshots":{format!("host@{host}"): {}, format!("widget@{widget}"):{"dependencies":{"host":host}}}});
        if add {
            doc["importers"]["."]["dependencies"]["extra"] =
                json!({"specifier":"2.0.0","version":"2.0.0"});
            doc["packages"]["extra@2.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
            doc["snapshots"]["extra@2.0.0"] = json!({});
        }
        parse(doc)
    };
    let before = json!({"dependencies":{"host":"^1","widget":"1.0.0"}});
    let base = make("^1", "1.0.0", false);
    for mixed in [false, true] {
        let mut after = json!({"dependencies":{"host":">=1 <2","widget":"1.0.0"}});
        if mixed {
            after["dependencies"]["extra"] = "2.0.0".into();
        }
        let candidate = make(">=1 <2", "1.1.0", mixed);
        let result = converge(
            &base,
            &candidate,
            &[change(".", &before, &after)],
            locksmith::ConvergeOptions::default(),
        )
        .unwrap();
        assert_eq!(result.project(), make(">=1 <2", "1.0.0", mixed).project());
    }
}

#[test]
fn moving_a_compatible_dependency_keeps_the_pin_and_updates_optionality() {
    let base = lock(
        json!({"app":{"dependencies":{"foo":{"specifier":"^1","version":"1.0.0"}}}}),
        json!({"foo@1.0.0":{},"orphan@1.0.0":{}}),
    );
    let before = json!({"dependencies":{"foo":"^1"}});
    for group in ["devDependencies", "optionalDependencies"] {
        let after = json!({group:{"foo":"^1"}});
        let donor = lock(
            json!({"app":{group:{"foo":{"specifier":"^1","version":"1.1.0"}}}}),
            json!({"foo@1.1.0":{},"orphan@1.0.0":{}}),
        );
        let out = converge(
            &base,
            &donor,
            &[change("app", &before, &after)],
            Default::default(),
        )
        .unwrap();
        let doc = out.project().unwrap();
        assert_eq!(doc["importers"]["app"][group]["foo"]["version"], "1.0.0");
        assert!(doc["importers"]["app"].get("dependencies").is_none());
        assert_eq!(
            doc["snapshots"]["foo@1.0.0"]["optional"].as_bool(),
            (group == "optionalDependencies").then_some(true)
        );
        assert_eq!(doc["snapshots"]["orphan@1.0.0"], json!({}));
    }
}
#[test]
fn adding_a_project_to_a_lock_without_an_importer_section_keeps_snapshot_links() {
    let donor = lock(
        json!({"app":{"dependencies":{"pkg":{"specifier":"1.0.0","version":"1.0.0"}}}}),
        json!({"pkg@1.0.0":{"dependencies":{"external":"link:../external"}}}),
    );
    let manifest = json!({"dependencies":{"pkg":"1.0.0"}});
    for orphan in [false, true] {
        let mut base = json!({"lockfileVersion":"9.0"});
        if orphan {
            base["packages"]["retained@1.0.0"] = json!({"resolution":{}});
        }
        let base = parse(base);
        let result = converge(
            &base,
            &donor,
            &[ManifestChange {
                importer: "app",
                before: None,
                after: Some(&manifest),
            }],
            Default::default(),
        )
        .unwrap();
        let mut expected = donor.project().unwrap().clone();
        if orphan {
            // Scoped convergence retains package records that were already orphaned.
            expected["packages"]["retained@1.0.0"] = json!({"resolution":{}});
        }
        assert_eq!(result.project(), Some(&expected));
    }
}

#[test]
fn deleting_the_root_removes_its_dependencies_and_keeps_remaining_members() {
    let base = lock(
        json!({
            ".":{"dependencies":{"root-pkg":{"specifier":"1.0.0","version":"1.0.0"}}},
            "app":{"dependencies":{"member-pkg":{"specifier":"1.0.0","version":"1.0.0"}}}
        }),
        json!({"member-pkg@1.0.0":{},"root-pkg@1.0.0":{}}),
    );
    let donor = lock(
        json!({
            "app":{"dependencies":{"member-pkg":{"specifier":"1.0.0","version":"1.0.0"}}}
        }),
        json!({"member-pkg@1.0.0":{}}),
    );
    let manifest = json!({"dependencies":{"root-pkg":"1.0.0"}});
    let result = converge(
        &base,
        &donor,
        &[ManifestChange {
            importer: ".",
            before: Some(&manifest),
            after: None,
        }],
        Default::default(),
    )
    .unwrap();
    assert_eq!(result.project(), donor.project());
}

#[test]
fn an_orphan_adopted_by_an_optional_root_becomes_optional_with_its_children() {
    let tree = json!({"plugin@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}});
    let baseline = lock(json!({".":{}}), tree.clone());
    let mut installed = tree;
    for body in installed.as_object_mut().unwrap().values_mut() {
        body["optional"] = true.into();
    }
    let candidate = lock(
        json!({".":{"optionalDependencies":{
            "plugin":{"specifier":"1.0.0","version":"1.0.0"}
        }}}),
        installed,
    );
    let before = json!({});
    let after = json!({"optionalDependencies":{"plugin":"1.0.0"}});
    let changes = [change(".", &before, &after)];
    for no_orphans in [false, true] {
        let options = locksmith::ConvergeOptions {
            no_orphans,
            ..Default::default()
        };
        let result = converge(&baseline, &candidate, &changes, options).unwrap();
        let snapshots = &result.project().unwrap()["snapshots"];
        for key in ["plugin@1.0.0", "child@1.0.0"] {
            assert_eq!(snapshots[key]["optional"], true);
        }
        assert!(
            converge(&baseline, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}
