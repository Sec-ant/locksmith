use super::{
    FIRST, Layout, NEXT, READER, config,
    merge_choices::{add_other_project, merge_branches},
    parse,
    source_changes::with_marker,
};
use serde_json::{Value, json};

fn assert_original_marker(change: impl Fn(&mut Value, &str)) {
    let branch = |release| {
        let (lock, manifests) = with_marker(release);
        let mut doc = lock.project().unwrap().clone();
        change(&mut doc, release);
        (parse(doc), manifests)
    };
    let (base, _) = branch(FIRST);
    let (installed, manifests) = branch(NEXT);
    let old = "1.0.0(tag@1.0.0)";
    let result = merge_branches(
        &base,
        add_other_project(&base, old),
        &installed,
        manifests,
        &config(Layout::Shared),
    );
    let doc = result.project().unwrap();
    for id in ["apps/build", "apps/other"] {
        assert_eq!(
            doc["importers"][id]["dependencies"]["marker"],
            json!({"specifier":FIRST,"version":old})
        );
    }
    assert_eq!(
        doc["snapshots"][format!("reader@{READER}")]["dependencies"]["marker"],
        old
    );
}

#[test]
fn a_different_source_declaration_does_not_reselect_the_final_importer_pin() {
    for move_group in [false, true] {
        assert_original_marker(|doc, release| {
            if release == NEXT {
                let importer = &mut doc["importers"]["apps/build"];
                if move_group {
                    let pin = importer["dependencies"]
                        .as_object_mut()
                        .unwrap()
                        .remove("marker")
                        .unwrap();
                    importer["optionalDependencies"]["marker"] = pin;
                } else {
                    importer["dependencies"]["marker"]["specifier"] = "^1.0.0".into();
                }
            }
        });
    }
}

#[test]
fn a_marker_used_only_by_the_source_importer_does_not_supply_the_source_reader() {
    assert_original_marker(|doc, release| {
        if release == NEXT {
            let (old, _) = with_marker(FIRST);
            let old = old.project().unwrap();
            for key in ["marker@1.0.0(tag@1.0.0)", "tag@1.0.0"] {
                doc["snapshots"][key] = old["snapshots"][key].clone();
            }
            doc["packages"]["tag@1.0.0"] = old["packages"]["tag@1.0.0"].clone();
            doc["snapshots"][format!("reader@{READER}")]["dependencies"]["marker"] =
                "1.0.0(tag@1.0.0)".into();
        }
    });
}

#[test]
fn a_shared_marker_cannot_replace_the_importers_ordinary_dependency_pins() {
    assert_original_marker(|doc, release| {
        let codec = if release == FIRST { "1.0.1" } else { "1.0.2" };
        let key = format!("codec@{codec}");
        doc["snapshots"][format!("marker@1.0.0(tag@{release})")]["dependencies"]["codec"] =
            codec.into();
        doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-codec-{codec}")}});
        doc["snapshots"][key] = json!({});
    });
}

#[test]
fn an_installation_with_another_reader_owner_cannot_replace_the_current_owners_pins() {
    assert_original_marker(|doc, release| {
        if release == NEXT {
            doc["importers"]["tools/extra"] =
                json!({"dependencies":{"reader":{"specifier":FIRST,"version":READER}}});
        }
    });
}

fn check_independent_workspaces(reader_uses_badge: bool) {
    let reader = if reader_uses_badge {
        "1.0.0(badge@1.0.0)(host@1.0.0)(marker@1.0.0)"
    } else {
        READER
    };
    let branch = |release: &str, theme: &str, other: Option<&str>| {
        let (lock, mut manifests) = with_marker(release);
        let mut doc = lock.project().unwrap().clone();
        let badge = format!("1.0.0(theme@{theme})");
        doc["packages"]["badge@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-badge"},"peerDependencies":{"theme":"*"}});
        doc["packages"][format!("theme@{theme}")] =
            json!({"resolution":{"integrity":format!("sha512-theme-{theme}")}});
        doc["snapshots"][format!("badge@{badge}")] = json!({"dependencies":{"theme":theme}});
        doc["snapshots"][format!("theme@{theme}")] = json!({});
        if reader_uses_badge {
            doc["packages"]["reader@1.0.0"]["peerDependencies"]["badge"] = "*".into();
            let records = doc["snapshots"].as_object_mut().unwrap();
            let mut body = records.remove(&format!("reader@{READER}")).unwrap();
            body["dependencies"]["badge"] = badge.clone().into();
            records.insert(format!("reader@{reader}"), body);
            let mut plugin = records.remove(&format!("plugin@{release}")).unwrap();
            plugin["dependencies"]["reader"] = reader.into();
            plugin["transitivePeerDependencies"] = json!(["badge", "host", "marker"]);
            let pin = format!("{release}(badge@1.0.0)(host@1.0.0)(marker@1.0.0)");
            records.insert(format!("plugin@{pin}"), plugin);
            doc["importers"]["apps/build"]["dependencies"]["plugin"]["version"] = pin.into();
        }
        doc["importers"]["apps/build"]["dependencies"]["badge"] =
            json!({"specifier":FIRST,"version":badge});
        manifests.get_mut("apps/build").unwrap()["dependencies"]["badge"] = FIRST.into();
        for id in ["apps/other", "tools/editor"] {
            doc["importers"][id] = json!({"devDependencies":{"local":{"specifier":"link:../local","version":"link:../local"}}});
            if let Some(alias) = other {
                doc["importers"][id]["dependencies"][alias] =
                    doc["importers"]["apps/build"]["dependencies"][alias].clone();
            }
            manifests.insert(
                id.into(),
                json!({"dependencies":{"badge":FIRST,"marker":FIRST}, "devDependencies":{"local":"link:../local"}}),
            );
        }
        (parse(doc), manifests)
    };
    let (base, _) = branch(FIRST, FIRST, None);
    let (other, _) = branch(FIRST, NEXT, Some("marker"));
    let (upgrade, manifests) = branch(NEXT, FIRST, Some("badge"));
    let cfg = config(Layout::Shared);
    let patches = Default::default();
    for (parents, target) in [
        ([&other, &upgrade], locksmith::MergeTarget::Ours),
        ([&upgrade, &other], locksmith::MergeTarget::Theirs),
    ] {
        let result = locksmith::merge(
            &base,
            parents[0],
            parents[1],
            Some(&locksmith::MergeContext {
                target,
                manifests: &manifests,
                configuration: &cfg,
                configurations: [&cfg; 3],
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        let doc = result.project().unwrap();
        for id in ["apps/other", "tools/editor"] {
            assert_eq!(
                doc["importers"][id]["dependencies"]["badge"]["version"],
                "1.0.0(theme@2.0.0)"
            );
            assert_eq!(
                doc["importers"][id]["dependencies"]["marker"]["version"],
                "1.0.0(tag@1.0.0)"
            );
        }
        assert_eq!(super::loaded_hosts(&result), ["1.0.0(seed@2.0.0)"; 2]);
        assert_eq!(
            doc["snapshots"][format!("reader@{reader}")]["dependencies"]["marker"],
            "1.0.0(tag@2.0.0)"
        );
        if reader_uses_badge {
            assert_eq!(
                doc["snapshots"][format!("reader@{reader}")]["dependencies"]["badge"],
                "1.0.0(theme@1.0.0)"
            );
            assert_eq!(
                doc["importers"]["apps/build"]["dependencies"]["badge"]["version"],
                "1.0.0(theme@1.0.0)"
            );
        }
        result.validate(Default::default()).unwrap();
    }
}

#[test]
fn a_joint_retry_retains_the_independent_peer_choices_already_made_in_other_workspaces() {
    check_independent_workspaces(false);
}

#[test]
fn a_readers_third_peer_preserves_the_record_still_needed_in_other_workspaces() {
    check_independent_workspaces(true);
}
