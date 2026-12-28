use super::{change, parse};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use locksmith::{
    ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, WorkspaceConfig, converge,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

struct Sources {
    prior_reader: &'static str,
    installed_root: &'static str,
    has_root: bool,
    foreign: bool,
    declared_override: bool,
}
impl Default for Sources {
    fn default() -> Self {
        Self {
            prior_reader: "1.0.0",
            installed_root: "1.1.0",
            has_root: true,
            foreign: false,
            declared_override: false,
        }
    }
}
fn integrity(name: &str, version: &str) -> String {
    format!(
        "sha512-{}",
        STANDARD.encode(Sha512::digest(format!("{name}@{version}")))
    )
}
impl Sources {
    fn material(&self, installed: bool) -> (Lockfile, Value) {
        let root = if installed {
            self.installed_root
        } else {
            "1.0.0"
        };
        let reader = if installed { root } else { self.prior_reader };
        let mut settings = json!({"dependencies":{"reader":"1.0.0"}});
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"reader":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{},"snapshots":{"reader@1.0.0":{"dependencies":{"ordinary-child":reader}}}});
        if self.has_root {
            settings["dependencies"]["ordinary-child"] = root.into();
            doc["importers"]["."]["dependencies"]["ordinary-child"] =
                json!({"specifier":root,"version":root});
        }
        if self.foreign {
            doc["importers"]["another-project"] =
                json!({"dependencies":{"reader":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        if self.declared_override {
            doc["overrides"] = json!({"reader>ordinary-child":"^1.0.0"});
        }
        for (n, v) in [
            ("reader", "1.0.0"),
            ("ordinary-child", reader),
            ("ordinary-child", root),
        ] {
            let k = format!("{n}@{v}");
            doc["packages"][&k] = json!({"resolution":{"integrity":integrity(n,v)}});
            if n != "reader" {
                doc["snapshots"][k] = json!({});
            }
        }
        (parse(doc), settings)
    }
    fn run(&self, range: Option<&str>) -> Lockfile {
        self.try_run(range).unwrap()
    }
    fn try_run(&self, range: Option<&str>) -> Result<Lockfile, locksmith::LockfileError> {
        let [(base, before), (installed, after)] = [false, true].map(|fresh| self.material(fresh));
        let mut data = RegistryMetadata::default();
        if let Some(range) = range {
            data.insert(&RegistryRequest::Manifest{name:"reader".into(),version:"1.0.0".into()},json!({"name":"reader","version":"1.0.0","dist":{"integrity":integrity("reader","1.0.0"),"tarball":"https://registry.npmjs.org/reader/-/reader-1.0.0.tgz"},"dependencies":{"ordinary-child":range}}),"https://registry.npmjs.org/",false).unwrap();
        }
        let config = WorkspaceConfig::from_pnpm(&if self.declared_override {
            json!({"overrides":{"reader>ordinary-child":"^1.0.0"}})
        } else {
            json!({})
        })
        .unwrap();
        let member = json!({"dependencies":{"reader":"1.0.0"}});
        let mut changes = vec![change(".", &before, &after)];
        if self.foreign {
            changes.push(change("another-project", &member, &member))
        };
        converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                registry: range.map(|_| &data),
                ..Default::default()
            },
        )
    }
}
fn selected(output: &Lockfile) -> &str {
    output.project().unwrap()["snapshots"]["reader@1.0.0"]["dependencies"]["ordinary-child"]
        .as_str()
        .unwrap()
}

#[test]
fn a_published_range_can_keep_the_reader_on_its_explicitly_upgraded_root() {
    let input = Sources::default();
    assert_eq!(selected(&input.run(Some("^1.0.0"))), "1.1.0");
    let Err(locksmith::LockfileError::ResolutionRequired {
        path,
        message,
        request,
    }) = input.try_run(None)
    else {
        panic!("a shared changed root needs its reader declaration");
    };
    assert_eq!(
        path,
        [
            "snapshots",
            "reader@1.0.0",
            "dependencies",
            "ordinary-child"
        ]
    );
    assert!(message.contains("importer ."));
    assert!(
        matches!(request.as_deref(),Some(RegistryRequest::Manifest{name,version}) if name=="reader" && version=="1.0.0")
    );
    assert_eq!(selected(&input.run(Some("~1.0.0"))), "1.0.0");
}
#[test]
fn a_checked_unconditional_project_override_can_supply_the_reader_range_offline() {
    let input = Sources {
        declared_override: true,
        ..Default::default()
    };
    assert_eq!(selected(&input.run(None)), "1.1.0");
}

#[test]
fn an_independent_plugin_reuses_the_old_provider_only_if_another_root_keeps_it() {
    // pnpm 11 and 12 install the plugin with 1.2.0. The app and its reader
    // upgrade together to 2.0.0, so neither still supplies 1.0.0.
    let source = Sources {
        installed_root: "2.0.0",
        ..Default::default()
    };
    let overrides = json!({"reader>ordinary-child":">=1.0.0 <3.0.0"});
    let config = WorkspaceConfig::from_pnpm(&json!({
        "resolvePeersFromWorkspaceRoot":false, "overrides":overrides
    }))
    .unwrap();
    for (keep_old, expected) in [(false, "1.2.0"), (true, "1.0.0")] {
        let [(base, before), (installed, after)] = [false, true].map(|fresh| {
            let (lock, manifest) = source.material(fresh);
            let mut doc = lock.project().unwrap().clone();
            doc["overrides"] = overrides.clone();
            doc["importers"]["app"] = doc["importers"]["."].take();
            doc["importers"]["."] = json!({});
            doc["importers"]["feature"] = json!({});
            if keep_old {
                doc["importers"]["legacy"] = json!({"dependencies":{
                    "ordinary-child":{"specifier":"1.0.0","version":"1.0.0"}
                }});
                doc["packages"]["ordinary-child@1.0.0"] =
                    json!({"resolution":{"integrity":integrity("ordinary-child","1.0.0")}});
                doc["snapshots"]["ordinary-child@1.0.0"] = json!({});
            }
            if fresh {
                let plugin = "1.0.0(ordinary-child@1.2.0)";
                doc["importers"]["feature"]["dependencies"]["plugin"] =
                    json!({"specifier":"1.0.0","version":plugin});
                doc["packages"]["plugin@1.0.0"] = json!({
                    "resolution":{"integrity":integrity("plugin","1.0.0")},
                    "peerDependencies":{"ordinary-child":"^1.0.0"}
                });
                doc["packages"]["ordinary-child@1.2.0"] =
                    json!({"resolution":{"integrity":integrity("ordinary-child","1.2.0")}});
                doc["snapshots"]["ordinary-child@1.2.0"] = json!({});
                doc["snapshots"][format!("plugin@{plugin}")] =
                    json!({"dependencies":{"ordinary-child":"1.2.0"}});
            }
            (parse(doc), manifest)
        });
        let empty = json!({});
        let feature = json!({"dependencies":{"plugin":"1.0.0"}});
        let changes = [
            change("app", &before, &after),
            change("feature", &empty, &feature),
        ];
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let result = converge(&base, &installed, &changes, options).unwrap();
        let doc = result.project().unwrap();
        let plugin = doc["importers"]["feature"]["dependencies"]["plugin"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(selected(&result), "2.0.0");
        assert_eq!(plugin, format!("1.0.0(ordinary-child@{expected})"));
        assert_eq!(
            doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["ordinary-child"],
            expected
        );
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn an_independently_selected_reader_keeps_its_pin_during_a_direct_update() {
    let independent = Sources {
        prior_reader: "1.0.2",
        ..Default::default()
    };
    assert_eq!(selected(&independent.run(Some("^1.0.0"))), "1.0.2");
    assert_eq!(selected(&independent.run(None)), "1.0.2");
}

#[test]
fn a_pure_transitive_update_does_not_require_a_direct_supplier() {
    let unanchored = Sources {
        has_root: false,
        ..Default::default()
    };
    for declaration in [Some("^1.0.0"), None] {
        assert_eq!(
            selected(&unanchored.run(declaration)),
            unanchored.installed_root
        );
    }
}
#[test]
fn a_shared_reader_with_a_foreign_workspace_owner_cannot_be_redirected_by_one_root() {
    let input = Sources {
        foreign: true,
        ..Default::default()
    };
    assert_eq!(selected(&input.run(Some("^1.0.0"))), "1.0.0");
    assert_eq!(selected(&input.run(None)), "1.0.0");
}

#[test]
fn a_second_peer_context_keeps_its_own_ordinary_child() {
    let source = Sources {
        declared_override: true,
        ..Default::default()
    };
    let other = "reader@1.0.0(console@1.0.0)";
    let [(base, before), (installed, after)] = [false, true].map(|fresh| {
        let (lock, manifest) = source.material(fresh);
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["tools"] = json!({"dependencies":{
            "reader":{"specifier":"1.0.0","version":"1.0.0(console@1.0.0)"},
            "console":{"specifier":"1.0.0","version":"1.0.0"}
        }});
        let reader = &mut doc["packages"]["reader@1.0.0"];
        reader["peerDependencies"] = json!({"console":"*"});
        reader["peerDependenciesMeta"] = json!({"console":{"optional":true}});
        for name in ["console", "ordinary-child"] {
            let key = format!("{name}@1.0.0");
            doc["packages"][&key] = json!({"resolution":{"integrity":integrity(name,"1.0.0")}});
            doc["snapshots"][key] = json!({});
        }
        doc["snapshots"][other] = json!({
            "dependencies":{"ordinary-child":"1.0.0"},
            "optionalDependencies":{"console":"1.0.0"}
        });
        (parse(doc), manifest)
    });
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":{"reader>ordinary-child":"^1.0.0"}}))
            .unwrap();
    let tools = json!({"dependencies":{"reader":"1.0.0","console":"1.0.0"}});
    let result = converge(
        &base,
        &installed,
        &[
            change(".", &before, &after),
            change("tools", &tools, &tools),
        ],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(selected(&result), "1.1.0");
    assert_eq!(
        result.project().unwrap()["importers"]["tools"],
        base.project().unwrap()["importers"]["tools"]
    );
    assert_eq!(
        result.project().unwrap()["snapshots"][other],
        base.project().unwrap()["snapshots"][other]
    );
}

#[test]
fn upgrading_a_shared_root_preserves_the_complete_new_dependency_tree() {
    let source = Sources {
        declared_override: true,
        ..Default::default()
    };
    let [(base, before), (installed, after)] = [false, true].map(|upgrade| {
        let (lock, manifest) = source.material(upgrade);
        let mut doc = lock.project().unwrap().clone();
        let release = if upgrade { "1.1.0" } else { "1.0.0" };
        doc["snapshots"][format!("ordinary-child@{release}")] =
            json!({"dependencies":{"runtime":release}});
        doc["packages"][format!("runtime@{release}")] =
            json!({"resolution":{"integrity":integrity("runtime",release)}});
        doc["snapshots"][format!("runtime@{release}")] = json!({});
        (parse(doc), manifest)
    });
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":{"reader>ordinary-child":"^1.0.0"}}))
            .unwrap();
    let changes = [change(".", &before, &after)];
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let result = converge(&base, &installed, &changes, options).unwrap();
        assert_eq!(selected(&result), "1.1.0");
        assert_eq!(
            result.project().unwrap()["snapshots"]["ordinary-child@1.1.0"]["dependencies"]["runtime"],
            "1.1.0"
        );
        result.validate(Default::default()).unwrap();
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_retained_required_reader_keeps_its_recorded_optional_flag() {
    let inputs = Sources {
        has_root: false,
        ..Default::default()
    };
    let (base, before) = inputs.material(false);
    let mut doc = base.project().unwrap().clone();
    doc["snapshots"]["reader@1.0.0"]["optional"] = true.into();
    let base = parse(doc.clone());
    doc["snapshots"]["reader@1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("optional");
    doc["importers"]["."]["dependencies"]["extra"] = json!({"specifier":"1.0.0","version":"1.0.0"});
    doc["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":integrity("extra","1.0.0")}});
    doc["snapshots"]["extra@1.0.0"] = json!({});
    let mut after = before.clone();
    after["dependencies"]["extra"] = "1.0.0".into();
    let result = converge(
        &base,
        &parse(doc),
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["reader@1.0.0"]["optional"],
        true
    );
}

#[test]
fn a_shared_upgrade_preserves_an_independent_v13_forwarded_peer() {
    let material = |version: &str| {
        let mut wire: Value = serde_json::from_str(include_str!(
            "../fixtures/v13-retained-descendant/base.yaml"
        ))
        .unwrap();
        wire["projects"]["."]["dependencies"]["ordinary-child"] = version.into();
        wire["packages"]["reader@1.0.0"]["integrity"] = integrity("reader", "1.0.0").into();
        wire["packages"]["reader@1.0.0"]["dependencies"]["ordinary-child"] = version.into();
        wire["packages"][format!("ordinary-child@{version}")] =
            json!({"integrity":integrity("ordinary-child",version)});
        let manifest = wire["projects"]["."].clone();
        (parse(wire), manifest)
    };
    let (base, before) = material("1.0.0");
    let (installed, after) = material("1.1.0");
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest{name:"reader".into(),version:"1.0.0".into()},
        json!({"name":"reader","version":"1.0.0","dist":{"integrity":integrity("reader","1.0.0"),"tarball":"https://registry.npmjs.org/reader/-/reader-1.0.0.tgz"},"dependencies":{"bridge":"1.0.0","ordinary-child":"^1"}}),
        "https://registry.npmjs.org/",false).unwrap();
    let result = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        ConvergeOptions {
            registry: Some(&registry),
            ..Default::default()
        },
    )
    .unwrap();
    let wire: Value = serde_saphyr::from_str(&result.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(
        wire["packages"]["reader@1.0.0"]["peerDependencies"]["tag"]["below"],
        true
    );
    assert_eq!(
        wire["packages"]["reader@1.0.0"]["dependencies"]["ordinary-child"],
        "1.1.0"
    );
}

#[test]
fn a_shared_root_requests_missing_metadata_but_rejects_a_different_publication() {
    let source = Sources::default();
    let (base, before) = source.material(false);
    let (installed, after) = source.material(true);
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::default();
    let run = |registry: &RegistryMetadata| {
        converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                registry: Some(registry),
                ..Default::default()
            },
        )
    };
    // Unrelated patch metadata cannot witness an unverified range.
    assert!(matches!(
        converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&Default::default()),
                ..Default::default()
            }
        ),
        Err(locksmith::LockfileError::ResolutionRequired { .. })
    ));
    let request = RegistryRequest::Manifest {
        name: "reader".into(),
        version: "1.0.0".into(),
    };
    let mut registry = RegistryMetadata::default();
    assert!(
        matches!(run(&registry), Err(locksmith::LockfileError::ResolutionRequired{request:Some(wanted),..}) if *wanted == request)
    );
    registry.skip_manifest("reader", "1.0.0");
    assert!(matches!(
        run(&registry),
        Err(locksmith::LockfileError::ResolutionRequired { request: None, .. })
    ));
    for (hash, group) in [
        (integrity("reader", "1.0.0"), "optionalDependencies"),
        (integrity("reader", "2.0.0"), "dependencies"),
    ] {
        let mut registry = RegistryMetadata::default();
        registry.insert(&request, json!({"name":"reader","version":"1.0.0","dist":{"integrity":hash,"tarball":"https://registry.npmjs.org/reader/-/reader-1.0.0.tgz"},(group):{"ordinary-child":"^1"}}),
            "https://registry.npmjs.org/",false).unwrap();
        assert_eq!(selected(&run(&registry).unwrap()), "1.0.0");
    }
}

#[test]
fn permission_to_upgrade_one_child_does_not_replace_an_entire_reader() {
    let source = Sources {
        declared_override: true,
        ..Default::default()
    };
    for added in [false, true] {
        let [(base, before), (installed, after)] = [false, true].map(|fresh| {
            let (lock, manifest) = source.material(fresh);
            let mut doc = lock.project().unwrap().clone();
            if fresh || !added {
                let version = if fresh { "1.1.0" } else { "1.0.0" };
                doc["snapshots"]["reader@1.0.0"]["dependencies"]["helper"] = version.into();
                doc["packages"][format!("helper@{version}")] =
                    json!({"resolution":{"integrity":integrity("helper",version)}});
                doc["snapshots"][format!("helper@{version}")] = json!({});
            }
            (parse(doc), manifest)
        });
        let config =
            WorkspaceConfig::from_pnpm(&json!({"overrides":{"reader>ordinary-child":"^1.0.0"}}))
                .unwrap();
        let result = converge(
            &base,
            &installed,
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["reader@1.0.0"],
            base.project().unwrap()["snapshots"]["reader@1.0.0"]
        );
    }
}

#[test]
fn a_shared_upgrade_cannot_claim_the_contents_of_a_linked_reader_subtree() {
    let source = Sources {
        declared_override: true,
        ..Default::default()
    };
    let [(base, before), (installed, after)] = [false, true].map(|fresh| {
        let (lock, manifest) = source.material(fresh);
        let mut doc = lock.project().unwrap().clone();
        doc["snapshots"]["reader@1.0.0"]["dependencies"]["external"] = "link:../external".into();
        (parse(doc), manifest)
    });
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":{"reader>ordinary-child":"^1.0.0"}}))
            .unwrap();
    let result = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(selected(&result), "1.0.0");
    assert_eq!(
        result.project().unwrap()["snapshots"]["reader@1.0.0"]["dependencies"]["external"],
        "link:../external"
    );
}
