use super::super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const PREVIOUS_PATCH: &str = "diff --git a/feature b/feature\n--- a/feature\n+++ b/feature\n@@ -1 +1 @@\n-disabled\n+old feature\n";
const CURRENT_PATCH: &str = "diff --git a/feature b/feature\n--- a/feature\n+++ b/feature\n@@ -1 +1 @@\n-disabled\n+new feature\n";

fn input(patch: &str, sibling: &str) -> Lockfile {
    let hash = format!("{:x}", Sha256::digest(patch.as_bytes()));
    let patched = format!("1.0.0(patch_hash={hash})");
    parse(json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "patchedDependencies":{"tool@1.0.0":hash},
        "importers":{".":{"dependencies":{
            "wrapper":{"specifier":"1.0.0","version":"1.0.0"},
            "sibling":{"specifier":"^1","version":sibling}
        }}},
        "packages":{
            "wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},
            "tool@1.0.0":{"resolution":{"integrity":"sha512-tool"}},
            format!("sibling@{sibling}"):{"resolution":{"integrity":format!("sha512-sibling-{sibling}")}}
        },
        "snapshots":{
            "wrapper@1.0.0":{"optionalDependencies":{"tool":patched}},
            format!("tool@{patched}"):{"optional":true},format!("sibling@{sibling}"):{}
        }
    }))
}

#[test]
fn pruning_an_unused_patch_preserves_the_installed_release_in_an_unchanged_range() {
    let runner = "12.31.0".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"unused":"prune","rules":{"lib@1.0.0":"lib.patch"}}}),
        &runner,
    )
    .unwrap();
    let after = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let hash = format!("{:x}", Sha256::digest(PREVIOUS_PATCH.as_bytes()));
    let make = |release: &str, pin: &str| {
        json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{
                ".":{"dependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}},
                "app":{"dependencies":{"lib":{"specifier":"^1.0.0","version":pin}}}
            },
            "packages":{
                "tool@1.0.0":{"resolution":{"integrity":"sha512-tool"}},
                format!("lib@{release}"):{"resolution":{"integrity":format!("sha512-lib-{release}")}}
            },
            "snapshots":{"tool@1.0.0":{},format!("lib@{pin}"):{}}
        })
    };
    let mut baseline = make("1.0.0", &format!("1.0.0(patch_hash={hash})"));
    baseline["patchedDependencies"] = json!({"lib@1.0.0":hash});
    let baseline = parse(baseline);
    let installed = parse(make("1.1.0", "1.1.0"));
    let app = json!({"dependencies":{"lib":"^1.0.0"}});
    let root = json!({"dependencies":{"tool":"1.0.0"}});
    let manifests = [change("app", &app, &app), change(".", &root, &root)];
    // The root importer is identical across both lockfiles. Its manifest is optional.
    assert!(!before.requires_bootstrap_reconciliation(&after, &baseline, &installed));
    for changes in [&manifests[..], &manifests[..1], &manifests[..0]] {
        let result = converge(
            &baseline,
            &installed,
            changes,
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["app"]["dependencies"]["lib"]["version"],
            "1.1.0"
        );
        assert!(result.documents_equal(&installed), "{:?}", result.project());
    }
    // With a simultaneous runner migration the solver must still refuse
    // to reintroduce a release which needed the deleted patch.
    let next = WorkspaceConfig::from_pnpm_version(&json!({}), &"12.31.1".parse().unwrap()).unwrap();
    let migrate = |base| {
        converge(
            base,
            &installed,
            &manifests,
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&next),
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert!(migrate(&baseline).documents_equal(&installed));

    // If the old rule was already unused, its removal must not prevent
    // reuse of a different, unpatched release of the same package.
    let mut unused = make("1.0.1", "1.0.1");
    unused["patchedDependencies"] = json!({"lib@1.0.0":hash});
    let expected = parse(make("1.0.1", "1.0.1"));
    assert!(migrate(&parse(unused)).documents_equal(&expected));
}

#[test]
fn pruning_a_transitive_patch_preserves_an_independent_baseline_pin() {
    let runner = "12.31.0".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"tool@1.0.0":{"path":"tool.patch","unused":"prune"}}}),
        &runner,
    )
    .unwrap();
    let after = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let baseline = input(PREVIOUS_PATCH, "1.0.0");
    let upgraded = |sibling| {
        let mut doc = input(PREVIOUS_PATCH, sibling).project().unwrap().clone();
        doc.as_object_mut().unwrap().remove("patchedDependencies");
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("tool@1.0.0");
        doc["packages"]["tool@1.1.0"] = json!({"resolution":{"integrity":"sha512-next"}});
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .retain(|k, _| !k.starts_with("tool@"));
        doc["snapshots"]["tool@1.1.0"] = json!({"optional":true});
        doc["snapshots"]["wrapper@1.0.0"]["optionalDependencies"]["tool"] = json!("1.1.0");
        parse(doc)
    };
    let candidate = upgraded("1.0.1");
    let expected = upgraded("1.0.0");
    let result = converge(
        &baseline,
        &candidate,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.documents_equal(&expected), "{:?}", result.project());
    let next = WorkspaceConfig::from_pnpm_version(&json!({}), &"12.31.1".parse().unwrap()).unwrap();
    let manifest = json!({"dependencies":{"wrapper":"1.0.0","sibling":"^1"}});
    let migrated = converge(
        &baseline,
        &candidate,
        &[change(".", &manifest, &manifest)],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&next),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        migrated.documents_equal(&expected),
        "{:?}",
        migrated.project()
    );
}

#[test]
fn pruning_an_unrelated_patch_does_not_undo_a_transitive_update() {
    let runner = "12.31.0".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"unused":"prune","rules":{"absent@1.0.0":"old.patch"}}}),
        &runner,
    )
    .unwrap();
    let after = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let graph = |leaf: &str| {
        json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{
                "wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},
                format!("leaf@{leaf}"):{"resolution":{"integrity":format!("sha512-{leaf}")}}
            },
            "snapshots":{"wrapper@1.0.0":{"dependencies":{"leaf":leaf}},format!("leaf@{leaf}"):{}}
        })
    };
    let installed = parse(graph("1.1.0"));
    let manifest = json!({"dependencies":{"wrapper":"1.0.0"}});
    for (config, prune) in [(&after, false), (&before, true)] {
        let mut old = graph("1.0.0");
        if prune {
            old["patchedDependencies"] =
                json!({"absent@1.0.0":format!("{:x}", Sha256::digest(PREVIOUS_PATCH.as_bytes()))});
        }
        let baseline = parse(old);
        let options = ConvergeOptions {
            baseline_configuration: Some(config),
            configuration: Some(&after),
            ..Default::default()
        };
        let changes = [change(".", &manifest, &manifest)];
        let result = converge(&baseline, &installed, &changes, options).unwrap();
        assert!(
            result.documents_equal(&installed),
            "prune={prune}: {:?}",
            result.project()
        );
    }
}

#[test]
fn unused_pruning_cannot_drop_replace_or_add_an_active_patch() {
    let runner = "12.31.0".parse().unwrap();
    let config = |value| WorkspaceConfig::from_pnpm_version(&value, &runner).unwrap();
    let enabled = config(
        json!({"patchedDependencies":{"unused":"prune","rules":{"tool@1.0.0":"tool.patch"}}}),
    );
    let other = config(
        json!({"patchedDependencies":{"unused":"prune","rules":{"tool@1.0.0":"new.patch"}}}),
    );
    let absent = config(json!({}));
    let patched = input(PREVIOUS_PATCH, "1.0.0");
    let mut unpatched = patched.project().unwrap().clone();
    unpatched
        .as_object_mut()
        .unwrap()
        .remove("patchedDependencies");
    unpatched["snapshots"]["wrapper@1.0.0"]["optionalDependencies"]["tool"] = "1.0.0".into();
    unpatched["snapshots"]
        .as_object_mut()
        .unwrap()
        .retain(|key, _| !key.starts_with("tool@"));
    unpatched["snapshots"]["tool@1.0.0"] = json!({"optional":true});
    let unpatched = parse(unpatched);
    let manifest = json!({"dependencies":{"wrapper":"1.0.0","sibling":"^1"}});
    let changes = [change(".", &manifest, &manifest)];
    let contents = BTreeMap::from([
        ("tool.patch".to_string(), PREVIOUS_PATCH.to_string()),
        ("new.patch".to_string(), CURRENT_PATCH.to_string()),
    ]);
    let changed = input(CURRENT_PATCH, "1.0.0");
    for (a, b, old, new) in [
        (&patched, &unpatched, &enabled, &absent),
        (&unpatched, &patched, &absent, &enabled),
        (&patched, &changed, &enabled, &other),
    ] {
        let result = converge(
            a,
            b,
            &changes,
            ConvergeOptions {
                baseline_configuration: Some(old),
                configuration: Some(new),
                patches: Some(&contents),
                ..Default::default()
            },
        );
        assert!(
            matches!(
                result,
                Err(locksmith::LockfileError::ResolutionRequired { .. })
            ),
            "{result:?}"
        );
    }
}

#[test]
fn a_patch_file_selects_its_correct_record_and_keeps_an_independent_baseline_pin() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"tool@1.0.0":"patches/tool.patch"}}),
        &"12.18.0".parse().unwrap(),
    )
    .unwrap();
    let manifest = json!({"dependencies":{"wrapper":"1.0.0","sibling":"^1"}});
    let manifests = BTreeMap::from([(".".into(), manifest.clone())]);
    let baseline = input(PREVIOUS_PATCH, "1.0.0");
    let installed = input(CURRENT_PATCH, "1.0.1");
    for (text, expected) in [
        (CURRENT_PATCH, input(CURRENT_PATCH, "1.0.0")),
        (PREVIOUS_PATCH, baseline.clone()),
    ] {
        let contents = BTreeMap::from([("patches/tool.patch".into(), text.into())]);
        for prune in [false, true] {
            let options = ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&contents),
                no_orphans: prune,
                ..Default::default()
            };
            let changes = [change(".", &manifest, &manifest)];
            let result = converge(&baseline, &installed, &changes, options).unwrap();
            result
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &contents,
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
            assert!(result.documents_equal(&expected));
            assert!(
                converge(&baseline, &result, &changes, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

// The native installation drops an optional renderer that the previous
// installation bound. Both use the same published wrapper and tool.
fn renderer_workspace(text: &str, previous_path: Option<&str>) -> Lockfile {
    let lock = input(text, "1.0.0");
    let mut doc = lock.project().unwrap().clone();
    doc["packages"]["tool@1.0.0"]["peerDependencies"] = json!({"renderer":"*"});
    doc["packages"]["tool@1.0.0"]["peerDependenciesMeta"] = json!({"renderer":{"optional":true}});
    doc["snapshots"]["wrapper@1.0.0"]["transitivePeerDependencies"] = json!(["renderer"]);
    if let Some(path) = previous_path {
        let record = &mut doc["patchedDependencies"]["tool@1.0.0"];
        let hash = record.as_str().unwrap().to_owned();
        *record = json!({"hash":hash,"path":path});
        let tool = format!("1.0.0(patch_hash={hash})");
        let bound = format!("{tool}(renderer@1.0.0)");
        let wrapper = "1.0.0(renderer@1.0.0)";
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let mut tool_body = snapshots.remove(&format!("tool@{tool}")).unwrap();
        tool_body["optionalDependencies"] = json!({"renderer":"1.0.0"});
        snapshots.insert(format!("tool@{bound}"), tool_body);
        let mut wrapper_body = snapshots.remove("wrapper@1.0.0").unwrap();
        wrapper_body["optionalDependencies"]["tool"] = bound.into();
        snapshots.insert(format!("wrapper@{wrapper}"), wrapper_body);
        snapshots.insert("renderer@1.0.0".into(), json!({"optional":true}));
        doc["packages"]["renderer@1.0.0"] = json!({"resolution":{"integrity":"sha512-renderer"}});
        doc["importers"]["."]["dependencies"]["wrapper"]["version"] = wrapper.into();
    }
    parse(doc)
}

#[test]
fn a_legacy_sha256_patch_record_keeps_its_binding_when_only_the_record_format_changes() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"tool@1.0.0":"patches/tool.patch"}}),
        &"12.26.0".parse().unwrap(),
    )
    .unwrap();
    let manifest = json!({"dependencies":{"wrapper":"1.0.0","sibling":"^1"}});
    let manifests = BTreeMap::from([(".".into(), manifest.clone())]);
    let contents = BTreeMap::from([("patches/tool.patch".into(), CURRENT_PATCH.into())]);
    let native = renderer_workspace(CURRENT_PATCH, None);
    for (text, path, renderer) in [
        (CURRENT_PATCH, "./patches/tool.patch", Some("1.0.0")),
        (PREVIOUS_PATCH, "patches/tool.patch", None),
        (CURRENT_PATCH, "patches/other.patch", None),
    ] {
        let baseline = renderer_workspace(text, Some(path));
        let changes = [change(".", &manifest, &manifest)];
        let options = ConvergeOptions {
            configuration: Some(&config),
            patches: Some(&contents),
            ..Default::default()
        };
        let result = converge(&baseline, &native, &changes, options).unwrap();
        // Supplying the same workspace on both sides must preserve the
        // binding decision even when pnpm rewrites the patch header.
        let explicit = ConvergeOptions {
            baseline_configuration: Some(&config),
            ..options
        };
        let checked = converge(&baseline, &native, &changes, explicit).unwrap();
        assert!(checked.documents_equal(&result));
        result
            .validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &contents,
                Default::default(),
                |_| Ok(None),
            )
            .unwrap();
        let doc = result.project().unwrap();
        let wrapper = doc["importers"]["."]["dependencies"]["wrapper"]["version"]
            .as_str()
            .unwrap();
        let tool = doc["snapshots"][format!("wrapper@{wrapper}")]["optionalDependencies"]["tool"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("tool@{tool}")]["optionalDependencies"]["renderer"].as_str(),
            renderer
        );
        assert_eq!(
            doc["patchedDependencies"],
            native.project().unwrap()["patchedDependencies"]
        );
        assert!(
            converge(&baseline, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_shared_ordinary_child_during_patch_reencoding_uses_only_an_approved_reader() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use locksmith::{RegistryMetadata, RegistryRequest};
    use sha2::Sha512;

    let integrity = format!(
        "sha512-{}",
        STANDARD.encode(Sha512::digest(b"published linter 1"))
    );
    let source = |installed: bool, console: bool| {
        let previous = (!installed).then_some("patches/tool.patch");
        let lock = renderer_workspace(CURRENT_PATCH, previous);
        let mut doc = lock.project().unwrap().clone();
        let parser = if installed { "2.0.0" } else { "1.0.0" };
        let linter = if installed && console {
            "1.0.0(console@1.0.0)"
        } else {
            "1.0.0"
        };
        let roots = &mut doc["importers"]["."]["dependencies"];
        roots["parser"] = json!({"specifier":parser,"version":parser});
        roots["linter"] = json!({"specifier":"1.0.0","version":linter});
        roots["formatter"] = json!({"specifier":"1.0.0","version":linter});
        doc["packages"][format!("parser@{parser}")] =
            json!({"resolution":{"integrity":format!("sha512-parser-{parser}")}});
        doc["packages"]["linter@1.0.0"] = json!({"resolution":{"integrity":integrity},"peerDependencies":{"console":"*"},"peerDependenciesMeta":{"console":{"optional":true}}});
        doc["snapshots"][format!("parser@{parser}")] = json!({});
        let linter_key = format!("linter@{linter}");
        doc["snapshots"][&linter_key] = json!({"dependencies":{"parser":parser,"logger":linter}});
        // Both applications load the same logger in each installation. Its
        // optional console provider changes its instance without a release edit.
        doc["packages"]["logger@1.0.0"] = json!({"resolution":{"integrity":"sha512-logger"},
            "peerDependencies":{"console":"*"},"peerDependenciesMeta":{"console":{"optional":true}}});
        doc["packages"]["formatter@1.0.0"] = json!({"resolution":{"integrity":"sha512-formatter"}});
        doc["snapshots"][format!("logger@{linter}")] = json!({});
        doc["snapshots"][format!("formatter@{linter}")] =
            json!({"dependencies":{"logger":linter},"transitivePeerDependencies":["console"]});
        if installed && console {
            doc["snapshots"][format!("logger@{linter}")]["optionalDependencies"] =
                json!({"console":"1.0.0"});
            doc["packages"]["console@1.0.0"] = json!({"resolution":{"integrity":"sha512-console"}});
            doc["snapshots"]["console@1.0.0"] = json!({"optional":true});
            doc["snapshots"][&linter_key]["optionalDependencies"] = json!({"console":"1.0.0"});
        }
        let manifest = json!({"dependencies":{"wrapper":"1.0.0","sibling":"^1","linter":"1.0.0","formatter":"1.0.0","parser":parser}});
        (parse(doc), manifest)
    };
    let (baseline, before) = source(false, true);
    let (candidate, after) = source(true, true);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{"tool@1.0.0":"patches/tool.patch"}}),
        &"12.26.0".parse().unwrap(),
    )
    .unwrap();
    let patches = BTreeMap::from([("patches/tool.patch".into(), CURRENT_PATCH.into())]);
    let changes = [change(".", &before, &after)];
    for (published_range, expected_parser, native_console) in [
        (None, "2.0.0", true),
        (Some(">=1 <3"), "2.0.0", false),
        (Some("^1"), "1.0.0", false),
    ] {
        let mut registry = RegistryMetadata::default();
        if let Some(range) = published_range {
            registry.insert(&RegistryRequest::Manifest{name:"linter".into(),version:"1.0.0".into()},
                json!({"name":"linter","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://registry.npmjs.org/linter/-/linter-1.0.0.tgz"},
                       "dependencies":{"parser":range,"logger":"1.0.0"},"peerDependencies":{"console":"*"},"peerDependenciesMeta":{"console":{"optional":true}}}),
                "https://registry.npmjs.org/",false).unwrap();
        }
        let options = ConvergeOptions {
            configuration: Some(&config),
            patches: Some(&patches),
            registry: published_range.map(|_| &registry),
            ..Default::default()
        };
        let result = converge(&baseline, &candidate, &changes, options).unwrap();
        let doc = result.project().unwrap();
        let roots = &doc["importers"]["."]["dependencies"];
        assert_eq!(roots["parser"]["version"], "2.0.0");
        let linter = roots["linter"]["version"].as_str().unwrap();
        let body = &doc["snapshots"][format!("linter@{linter}")];
        assert_eq!(
            body["dependencies"]["parser"], expected_parser,
            "{published_range:?}"
        );
        assert_eq!(
            body["optionalDependencies"]["console"].as_str(),
            native_console.then_some("1.0.0"),
            "{published_range:?}"
        );
        let formatter = roots["formatter"]["version"].as_str().unwrap();
        assert_eq!(
            body["dependencies"]["logger"],
            doc["snapshots"][format!("formatter@{formatter}")]["dependencies"]["logger"],
            "{published_range:?}"
        );
        let wrapper = roots["wrapper"]["version"].as_str().unwrap();
        let tool = doc["snapshots"][format!("wrapper@{wrapper}")]["optionalDependencies"]["tool"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("tool@{tool}")]["optionalDependencies"]["renderer"],
            "1.0.0"
        );
        assert!(
            converge(&baseline, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
    // Without the formatter, restoring the native linter cannot split the
    // logger. An unrelated release still stays at its original compatible pin.
    for formatter in [false, true] {
        let [(base, old), (native, new)] = [false, true].map(|fresh| {
            let (lock, mut manifest) = source(fresh, true);
            let mut doc = lock.project().unwrap().clone();
            let deps = &mut doc["importers"]["."]["dependencies"];
            deps["local"] = json!({"specifier":"link:vendor/local","version":"link:vendor/local"});
            manifest["dependencies"]["local"] = "link:vendor/local".into();
            if !formatter {
                deps.as_object_mut().unwrap().remove("formatter");
                manifest["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("formatter");
            }
            if fresh {
                deps["sibling"]["version"] = "1.0.1".into();
                doc["packages"]["sibling@1.0.1"] =
                    json!({"resolution":{"integrity":"sha512-sibling-1.0.1"}});
                doc["snapshots"]["sibling@1.0.1"] = json!({});
            }
            (parse(doc), manifest)
        });
        let result = converge(
            &base,
            &native,
            &[change(".", &old, &new)],
            ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&patches),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = result.project().unwrap();
        let deps = &doc["importers"]["."]["dependencies"];
        assert_eq!(deps["sibling"]["version"], "1.0.0");
        assert_eq!(deps["local"]["version"], "link:vendor/local");
        let linter = format!("linter@{}", deps["linter"]["version"].as_str().unwrap());
        assert_eq!(
            doc["snapshots"][linter]["dependencies"]["parser"],
            deps["parser"]["version"]
        );
    }
    // With the same reader identity the checked installation keeps the old
    // ordinary pin too. The patch header cannot supply the missing range.
    let (same_reader, _) = source(true, false);
    let result = converge(
        &baseline,
        &same_reader,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            patches: Some(&patches),
            ..Default::default()
        },
    );
    assert!(
        matches!(&result, Err(locksmith::LockfileError::ResolutionRequired {path, request: Some(request), ..})
        if path == &["snapshots", "linter@1.0.0", "dependencies", "parser"]
        && matches!(request.as_ref(), RegistryRequest::Manifest {name,version} if name=="linter" && version=="1.0.0")),
        "{result:?}"
    );
}
