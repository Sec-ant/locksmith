use super::{cfg, lock};
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn overlapping_wide_patch_ranges_cannot_silently_choose_a_published_artifact() {
    use locksmith::{LockfileError, RegistryMetadata, RegistryRequest};
    let empty = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}\n").unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{
            "leaf@^1.0.900719925474100":"first.patch",
            "leaf@>=1.1.0 <1.2":"second.patch"
        }}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Version {
                name: "leaf".into(),
                selector: "1.1.0".into(),
            },
            json!({"name":"leaf","version":"1.1.0","dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":"https://example.org/leaf/-/leaf-1.1.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let result = merge(
        &empty,
        &empty,
        &empty,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"leaf":"1.1.0"}}))]),
            configurations: [&WorkspaceConfig::default(); 3],
            configuration: &config,
            patches: &BTreeMap::from([
                ("first.patch".into(), "first".into()),
                ("second.patch".into(), "second".into()),
            ]),
            registry: Some(&registry),
        }),
    );
    assert!(
        matches!(&result,Err(LockfileError::ResolutionRequired{path,..}) if path==&["patchedDependencies","leaf@1.1.0"]),
        "{result:?}"
    );
}

#[test]
fn final_patch_contents_select_the_matching_instance_for_an_unversioned_selector() {
    let make = |hash: &str| {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        let old = "lib@1.0.0(a@1.0.0)(b@1.0.0)";
        let body = data["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(old)
            .unwrap();
        data["snapshots"][format!("lib@1.0.0(patch_hash={hash})(a@1.0.0)(b@1.0.0)")] = body;
        data["importers"]["."]["dependencies"]["lib"]["version"] =
            json!(format!("1.0.0(patch_hash={hash})(a@1.0.0)(b@1.0.0)"));
        data["patchedDependencies"] = json!({"lib":{"path":"patches/lib.patch","hash":hash}});
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let old = make("01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee");
    let new = make("7aa7a5359173d05b63cfd682e3c38487f3cb4f7f1d60659fe59fab1505977d4c");
    // One side replaces the patch while the other removes it. Their identical
    // peer pins do not select a compatible artifact without the final workspace.
    let unpatched = lock(1, 1, false);
    let Err(locksmith::LockfileError::Conflicts(conflicts)) = merge(&old, &new, &unpatched, None)
    else {
        panic!("competing patched and unpatched importer pins must conflict");
    };
    assert!(
        conflicts
            .iter()
            .any(|c| c.path == ["importers", ".", "dependencies", "lib"])
    );
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"*","b":"*","lib":"1.0.0"}}),
    )]);
    let config = json!({"patchedDependencies":{"lib":"patches/lib.patch"}});
    let patches = BTreeMap::from([("patches/lib.patch".into(), "new\r\n".into())]);
    let normalized_config = cfg(&config);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_config; 3],
        configuration: &normalized_config,
        patches: &patches,
        registry: None,
    };
    let output = merge(&old, &new, &old, Some(&context)).unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."],
        new.project().unwrap()["importers"]["."]
    );
    assert_eq!(
        output.project().unwrap()["patchedDependencies"],
        new.project().unwrap()["patchedDependencies"]
    );
    let renamed = json!({"patchedDependencies":{"lib":"patches/renamed.patch"}});
    let contents = BTreeMap::from([("patches/renamed.patch".into(), "new\n".into())]);
    let normalized_renamed = cfg(&renamed);
    let renamed_context = MergeContext {
        configuration: &normalized_renamed,
        patches: &contents,
        registry: None,
        ..context
    };
    let result = merge(&old, &new, &old, Some(&renamed_context)).unwrap();
    assert_eq!(
        result.project().unwrap()["patchedDependencies"]["lib"]["path"],
        "patches/renamed.patch"
    );
    assert_eq!(
        result.project().unwrap()["importers"],
        output.project().unwrap()["importers"]
    );
}

#[test]
fn patched_peer_identity_and_removal_preserve_the_consumer_graph() {
    use sha2::{Digest, Sha256};
    let contents = "peer patch\n";
    let hash = format!("{:x}", Sha256::digest(contents.as_bytes()));
    let provider = format!("1.0.0(patch_hash={hash})");
    let consumer = format!("1.0.0(a@{provider})(b@1.0.0)");
    let mut data = lock(1, 1, false).project().unwrap().clone();
    data["snapshots"].as_object_mut().unwrap().remove("a@1.0.0");
    data["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("lib@1.0.0(a@1.0.0)(b@1.0.0)");
    data["snapshots"][format!("a@{provider}")] = json!({});
    data["snapshots"][format!("lib@{consumer}")] =
        json!({"dependencies":{"a":provider,"b":"1.0.0"}});
    data["importers"]["."]["dependencies"]["a"]["version"] = json!(provider);
    data["importers"]["."]["dependencies"]["lib"]["version"] = json!(consumer);
    data["patchedDependencies"] = json!({"a":{"path":"a.patch","hash":hash}});
    let input = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"*","b":"*","lib":"1.0.0"}}),
    )]);
    let config = cfg(&json!({"patchedDependencies":{"a":"a.patch"}}));
    let patches = BTreeMap::from([("a.patch".into(), contents.into())]);
    let output = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(output.project(), input.project());

    data["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
    data["snapshots"]["wrapper@1.0.0"] =
        json!({"dependencies":{"a":provider,"b":"1.0.0","lib":consumer}});
    data["importers"] =
        json!({".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0"}}}});
    let wrapped = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"1.0.0"}}))]);
    let final_config = WorkspaceConfig::default();
    let output = merge(
        &wrapped,
        &wrapped,
        &wrapped,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &final_config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["snapshots"]["wrapper@1.0.0"]["dependencies"]["a"],
        "1.0.0"
    );
    assert_eq!(
        doc["snapshots"]["wrapper@1.0.0"]["dependencies"]["lib"],
        "1.0.0(a@1.0.0)(b@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["a"],
        "1.0.0"
    );
}

#[test]
fn new_and_changed_patches_rebuild_direct_and_transitive_peer_instances() {
    use sha2::{Digest, Sha256};
    for wrapped in [false, true] {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        let manifests = if wrapped {
            data["packages"]["wrapper@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-wrapper"}});
            data["snapshots"]["wrapper@1.0.0"] =
                json!({"dependencies":{"a":"1.0.0","b":"1.0.0","lib":"1.0.0(a@1.0.0)(b@1.0.0)"}});
            data["importers"] =
                json!({".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0"}}}});
            BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"1.0.0"}}))])
        } else {
            BTreeMap::from([(
                ".".into(),
                json!({"dependencies":{"a":"*","b":"*","lib":"1.0.0"}}),
            )])
        };
        let unpatched = Lockfile::parse(&data.to_string()).unwrap();
        let mut input = unpatched.clone();
        let mut before = WorkspaceConfig::default();
        for contents in [Some("first patch\r\n"), Some("updated patch\n"), None] {
            let config = match contents {
                Some(_) => {
                    cfg(&json!({"patchedDependencies":{"a":"a.patch","lib@1.0.0":"lib.patch"}}))
                }
                None => WorkspaceConfig::default(),
            };
            let patches = contents
                .map(|text| {
                    BTreeMap::from([
                        ("a.patch".into(), text.into()),
                        ("lib.patch".into(), text.into()),
                    ])
                })
                .unwrap_or_default();
            let result = merge(
                &input,
                &input,
                &input,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&before; 3],
                    configuration: &config,
                    patches: &patches,
                    registry: None,
                }),
            )
            .unwrap();
            result
                .validate(locksmith::ValidateOptions::default())
                .unwrap();
            let doc = result.project().unwrap();
            let suffix = contents
                .map(|text| {
                    format!(
                        "(patch_hash={:x})",
                        Sha256::digest(text.replace("\r\n", "\n").as_bytes())
                    )
                })
                .unwrap_or_default();
            let provider = format!("1.0.0{suffix}");
            let consumer = format!("1.0.0{suffix}(a@{provider})(b@1.0.0)");
            let dependencies = if wrapped {
                &doc["snapshots"]["wrapper@1.0.0"]["dependencies"]
            } else {
                &doc["importers"]["."]["dependencies"]
            };
            let version = |name: &str| {
                if wrapped {
                    dependencies[name].as_str().unwrap()
                } else {
                    dependencies[name]["version"].as_str().unwrap()
                }
            };
            assert_eq!(version("a"), provider);
            assert_eq!(version("lib"), consumer);
            assert_eq!(
                doc["snapshots"][format!("lib@{consumer}")]["dependencies"]["a"],
                provider
            );
            assert_eq!(doc["packages"], unpatched.project().unwrap()["packages"]);
            if contents.is_none() {
                assert_eq!(doc["snapshots"], unpatched.project().unwrap()["snapshots"]);
                assert_eq!(doc["importers"], unpatched.project().unwrap()["importers"]);
            }
            input = result;
            before = config;
        }
    }
}

#[test]
fn newly_created_patches_follow_exact_range_and_name_selector_precedence() {
    use sha2::{Digest, Sha256};
    let mut data = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},"importers":{".":{"dependencies":{}}},"packages":{},"snapshots":{}});
    let mut manifest = json!({"dependencies":{}});
    for major in 1..=3 {
        let name = format!("alias{major}");
        let specifier = format!("npm:a@{major}.0.0");
        let key = format!("a@{major}.0.0");
        data["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-a{major}")}});
        data["snapshots"][&key] = json!({});
        data["importers"]["."]["dependencies"][&name] =
            json!({"specifier":specifier,"version":key});
        manifest["dependencies"][name] = json!(specifier);
    }
    let input = Lockfile::parse(&data.to_string()).unwrap();
    let config = cfg(
        &json!({"patchedDependencies":{"a":"all.patch","a@>=2":"range.patch","a@3.0.0":"exact.patch"}}),
    );
    let patches = BTreeMap::from([
        ("all.patch".into(), "all\n".into()),
        ("range.patch".into(), "range\n".into()),
        ("exact.patch".into(), "exact\n".into()),
    ]);
    let result = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&WorkspaceConfig::default(); 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    for (major, contents) in [(1, "all\n"), (2, "range\n"), (3, "exact\n")] {
        let hash = format!("{:x}", Sha256::digest(contents.as_bytes()));
        assert_eq!(
            result.project().unwrap()["importers"]["."]["dependencies"][format!("alias{major}")]["version"],
            format!("a@{major}.0.0(patch_hash={hash})")
        );
    }
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

fn transitive_patch_graph(patched: bool) -> serde_json::Value {
    use sha2::{Digest, Sha256};
    let suffix = if patched {
        format!("(patch_hash={:x})", Sha256::digest(b"present\n"))
    } else {
        String::new()
    };
    let leaf = if patched { 2 } else { 1 };
    let mut doc = json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},"lib@1.0.0":{"resolution":{"integrity":"sha512-lib"}},format!("leaf@{leaf}.0.0"):{"resolution":{"integrity":format!("sha512-leaf{leaf}")}}},
        "snapshots":{"wrapper@1.0.0":{"dependencies":{"lib":format!("1.0.0{suffix}")}},format!("lib@1.0.0{suffix}"):{"dependencies":{"leaf":format!("{leaf}.0.0")}},format!("leaf@{leaf}.0.0"):{}}
    });
    if patched {
        doc["patchedDependencies"] = json!({"lib@1.0.0":{"hash":format!("{:x}",Sha256::digest(b"present\n")),"path":"lib.patch"}});
    }
    doc
}

#[test]
fn contextual_merge_emits_the_patch_record_used_by_the_selected_pnpm_prerelease() {
    let document = transitive_patch_graph(true);
    let record = &document["patchedDependencies"]["lib@1.0.0"];
    let lock = Lockfile::parse(&document.to_string()).unwrap();
    let settings = json!({"patchedDependencies":{"lib@1.0.0":"lib.patch"}});
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"1.0.0"}}))]);
    let patches = BTreeMap::from([("lib.patch".into(), "present\n".into())]);
    for (version, expected) in [
        ("11.0.0-alpha.3", record),
        ("11.0.0-alpha.13", record),
        ("11.0.0-alpha.14", &record["hash"]),
        ("11.0.0-dev.1005", record),
    ] {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let result = merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            &result.project().unwrap()["patchedDependencies"]["lib@1.0.0"],
            expected,
            "{version}"
        );
    }
}

#[test]
fn transitive_patch_changes_prefer_an_existing_final_patch_graph() {
    use sha2::{Digest, Sha256};
    let raw = Lockfile::parse(&transitive_patch_graph(false).to_string()).unwrap();
    let patched = Lockfile::parse(&transitive_patch_graph(true).to_string()).unwrap();
    let empty = WorkspaceConfig::default();
    let config = cfg(&json!({"patchedDependencies":{"lib@1.0.0":"lib.patch"}}));
    for (contents, leaf) in [("present\n", 2), ("new\n", 1)] {
        let output = merge(
            &raw,
            &raw,
            &patched,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &BTreeMap::from([(
                    ".".into(),
                    json!({"dependencies":{"wrapper":"1.0.0"}}),
                )]),
                configurations: [&empty, &empty, &config],
                configuration: &config,
                patches: &BTreeMap::from([("lib.patch".into(), contents.into())]),
                registry: None,
            }),
        )
        .unwrap();
        let key = format!(
            "lib@1.0.0(patch_hash={:x})",
            Sha256::digest(contents.as_bytes())
        );
        assert_eq!(
            output.project().unwrap()["snapshots"][key]["dependencies"]["leaf"],
            format!("{leaf}.0.0")
        );
        output
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
    }
}

#[test]
fn upgrade_convergence_rehashes_patches_without_updating_their_dependencies() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    use sha2::{Digest, Sha256};

    let baseline =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"10.33.2".parse().unwrap()).unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"lib@1.0.0":"lib.patch"}}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    let hash = format!("{:x}", Sha256::digest(b"present\n"));
    let key = format!("lib@1.0.0(patch_hash={hash})");
    for direct in [false, true] {
        let mut old = transitive_patch_graph(false);
        let mut installed = transitive_patch_graph(true);
        installed["patchedDependencies"]["lib@1.0.0"] = json!(hash);
        let mut manifest = json!({"dependencies":{"wrapper":"1.0.0"}});
        if direct {
            manifest["dependencies"]["lib"] = json!("1.0.0");
            for doc in [&mut old, &mut installed] {
                let pin = doc["snapshots"]["wrapper@1.0.0"]["dependencies"]["lib"].clone();
                doc["importers"]["."]["dependencies"]["lib"] =
                    json!({"specifier":"1.0.0","version":pin});
            }
        }
        let result = converge(
            &Lockfile::parse(&old.to_string()).unwrap(),
            &Lockfile::parse(&installed.to_string()).unwrap(),
            &[ManifestChange {
                importer: ".",
                before: Some(&manifest),
                after: Some(&manifest),
            }],
            ConvergeOptions {
                baseline_configuration: Some(&baseline),
                configuration: Some(&config),
                patches: Some(&BTreeMap::from([("lib.patch".into(), "present\n".into())])),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"][&key]["dependencies"]["leaf"],
            "1.0.0"
        );
    }
}

#[test]
fn patch_selectors_use_the_release_version_recorded_for_a_tarball() {
    use sha2::{Digest, Sha256};
    let url = "https://example.org/project.tgz";
    let hash = format!("{:x}", Sha256::digest(b"patch\n"));
    let reference = format!("{url}(patch_hash={hash})");
    let doc = json!({
        "lockfileVersion":"9.0","patchedDependencies":{"project@1.2.0":hash},
        "importers":{".":{"devDependencies":{"project":{"specifier":url,"version":reference}}}},
        "packages":{format!("project@{url}"):{"resolution":{"tarball":url},"version":"1.2.0"}},
        "snapshots":{format!("project@{reference}"):{}}
    });
    let lock = Lockfile::parse(&doc.to_string()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"devDependencies":{"project":url}}))]);
    let mut config = cfg(&json!({"patchedDependencies":{"project@1.2.0":"project.patch"}}));
    config.patch_encoding = locksmith::PatchEncoding::Sha256;
    let patches = BTreeMap::from([("project.patch".into(), "patch\n".into())]);
    let output = merge(
        &lock,
        &lock,
        &lock,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."]["devDependencies"]["project"]["version"],
        reference
    );
}

const HOST_PATCH: &str =
    "diff --git a/file.js b/file.js\n--- a/file.js\n+++ b/file.js\n@@ -1 +1 @@\n-old\n+new\n";

fn patched_host_config(rule: &str) -> WorkspaceConfig {
    WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":{rule:"1.66.0"},"patchedDependencies":{"host@1.69.0":"host.patch"}}),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap()
}

fn patched_host_document(rule: &str, colors: &[&str], patch_hash: &str) -> serde_json::Value {
    let mut doc = json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "overrides":{rule:"1.66.0"},"patchedDependencies":{"host@1.69.0":{"path":"host.patch","hash":patch_hash}},
        "importers":{".":{}},"packages":{},"snapshots":{}
    });
    for color in colors {
        let context = format!("1.69.0(patch_hash={patch_hash})(flavor@{color})(widget@1.66.0)");
        doc["importers"][format!("apps/{color}")] = json!({"dependencies":{
            "host":{"specifier":"1.69.0","version":context},
            "flavor":{"specifier":color,"version":color}}});
        doc["snapshots"][format!("host@{context}")] =
            json!({"dependencies":{"flavor":color,"widget":"1.66.0"}});
        doc["snapshots"][format!("flavor@{color}")] = json!({});
        doc["snapshots"]["widget@1.66.0"] = json!({});
        doc["packages"][format!("flavor@{color}")] =
            json!({"resolution":{"integrity":"sha512-flavor"}});
        doc["packages"]["widget@1.66.0"] = json!({"resolution":{"integrity":"sha512-widget"}});
        doc["packages"]["host@1.69.0"] = json!({"resolution":{"integrity":"sha512-host"},"peerDependencies":{"flavor":"*","widget":"1.66.0"}});
    }
    doc
}

#[test]
fn a_patched_peer_declaration_retains_its_own_consumer_binding() {
    use sha2::{Digest, Sha256};

    let patch = HOST_PATCH;
    let hash = format!("{:x}", Sha256::digest(patch));
    let other_hash = format!("{:x}", Sha256::digest(patch.replace("+new", "+other")));
    let settings = |rule: &str, colors: &[&str], hash: &str| {
        Lockfile::parse(&patched_host_document(rule, colors, hash).to_string()).unwrap()
    };
    let before = patched_host_config("widget");
    let after = patched_host_config("widget@1");
    let base = settings("widget", &["1.0.0"], &hash);
    let theirs = settings("widget", &["1.0.0", "2.0.0"], &hash);
    let mut manifests = BTreeMap::from([(".".into(), json!({"private":true}))]);
    for color in ["1.0.0", "2.0.0"] {
        manifests.insert(
            format!("apps/{color}"),
            json!({"dependencies":{"host":"1.69.0","flavor":color}}),
        );
    }
    let patches = BTreeMap::from([("host.patch".into(), patch.into())]);
    for witness in [Some(hash.as_str()), None, Some(other_hash.as_str())] {
        let ours = settings(
            "widget@1",
            if witness.is_some() { &["1.0.0"] } else { &[] },
            witness.unwrap_or(&hash),
        );
        let result = merge(
            &base,
            &ours,
            &theirs,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                configuration: &after,
                configurations: [&before, &after, &before],
                manifests: &manifests,
                patches: &patches,
                registry: None,
            }),
        );
        if witness == Some(hash.as_str()) {
            let merged = result.unwrap();
            let snapshot = format!("host@1.69.0(patch_hash={hash})(flavor@2.0.0)(widget@1.66.0)");
            assert_eq!(
                merged.project().unwrap()["snapshots"][snapshot]["dependencies"],
                json!({"flavor":"2.0.0","widget":"1.66.0"})
            );
        } else {
            assert!(matches!(
                result,
                Err(locksmith::LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn sibling_declarations_require_agreeing_independent_sources() {
    use locksmith::{LockfileError, RegistryRequest, RepairInput};
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(HOST_PATCH));
    let before = patched_host_config("widget");
    let after = patched_host_config("widget@1");
    let final_donor = patched_host_document("widget@1", &["1.0.0"], &hash);
    let ours = Lockfile::parse(&final_donor.to_string()).unwrap();
    let old = patched_host_document("widget", &["1.0.0", "2.0.0"], &hash);
    let theirs = Lockfile::parse(&old.to_string()).unwrap();
    let mut conflicting = final_donor;
    conflicting["packages"]["host@1.69.0"]["peerDependencies"]["widget"] = json!("2.0.0");
    let base = Lockfile::parse(&conflicting.to_string()).unwrap();
    let mut manifests = BTreeMap::from([(".".into(), json!({"private":true}))]);
    for color in ["1.0.0", "2.0.0"] {
        manifests.insert(
            format!("apps/{color}"),
            json!({"dependencies":{"host":"1.69.0","flavor":color}}),
        );
    }
    let patches = BTreeMap::from([("host.patch".into(), HOST_PATCH.into())]);
    let original_request = |error: LockfileError| {
        matches!(error,
            LockfileError::ResolutionRequired{request:Some(request), ..} if matches!(request.as_ref(),
                RegistryRequest::Manifest{name,version} if name=="host" && version=="1.69.0"
            )
        )
    };
    let result = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&after, &after, &before],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    );
    assert!(original_request(result.unwrap_err()));

    // The target parent contains one sibling, but neither independent source
    // confirms the final declaration needed to disambiguate the damaged lock.
    let previous = patched_host_document("widget", &["1.0.0"], &hash);
    let previous = Lockfile::parse(&previous.to_string()).unwrap();
    let damaged = "lockfileVersion: '9.0'\nsnapshots:\n  flavor@2.0.0: {}\n  flavor@2.0.0: {optional: true}\n";
    let result = RepairInput::parse_with_merge_witness(
        damaged,
        [&previous, &ours, &theirs],
        &MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &patches,
            registry: None,
        },
    );
    assert!(original_request(result.unwrap_err()));
}

#[test]
fn an_exact_consumer_resolution_precedes_a_sibling_peer_declaration() {
    use sha2::{Digest, Sha256};

    let hash = format!("{:x}", Sha256::digest(HOST_PATCH));
    let make = |rule, installs_host| {
        let mut doc = patched_host_document(rule, &["2.0.0"], &hash);
        let donor = &mut doc["importers"]["apps/2.0.0"]["dependencies"];
        donor["flavor"]["specifier"] = json!("*");
        let main = if installs_host {
            donor.clone()
        } else {
            doc["packages"]["flavor@1.0.0"] = json!({"resolution":{"integrity":"sha512-one"}});
            doc["snapshots"]["flavor@1.0.0"] = json!({});
            json!({"flavor":{"specifier":"*","version":"1.0.0"}})
        };
        doc["importers"]["apps/main"] = json!({"dependencies":main});
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let base = make("widget", false);
    let ours = make("widget@1", false);
    let theirs = make("widget", true);
    let before = patched_host_config("widget");
    let after = patched_host_config("widget@1");
    let app = json!({"dependencies":{"host":"1.69.0","flavor":"*"}});
    let manifests = BTreeMap::from([
        (".".into(), json!({"private":true})),
        ("apps/2.0.0".into(), app.clone()),
        ("apps/main".into(), app),
    ]);
    let patches = BTreeMap::from([("host.patch".into(), HOST_PATCH.into())]);
    let result = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            configuration: &after,
            configurations: [&before, &after, &before],
            manifests: &manifests,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    // This input already witnessed a complete main consumer with the exact
    // provider. Another compatible flavor would construct a new host instance.
    let edges =
        |lock: &Lockfile| lock.project().unwrap()["importers"]["apps/main"]["dependencies"].clone();
    assert_eq!(edges(&result), edges(&theirs));
}
