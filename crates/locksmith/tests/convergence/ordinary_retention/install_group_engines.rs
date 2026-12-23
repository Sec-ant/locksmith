use super::super::{change, lock, parse};
use locksmith::{ValidateOptions, converge};
use serde_json::{Value, json};

#[test]
fn a_bootstrap_root_cannot_borrow_the_runtime_groups_node_floor() {
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    // The public lock model also accepts bootstrap edges on a non-root importer.
    // Only the regular install group runs alongside the Node-24 tool.
    let pin = |spec: &str, version: &str| json!({"specifier":spec,"version":version});
    let digest = format!("{:x}", Sha256::digest("host@1.0.0"));
    let hashed = format!("1.0.0({})", &digest[..32]);
    let workspace = |release, child, compiler: &str, group: &str| {
        let mut importers = json!({
            ".":{"dependencies":{"entry":pin(release,release),"tool":pin("1","1.0.0")}},
            "tools":{"dependencies":{"tool":pin("1","1.0.0")}},
            "archive":{"dependencies":{"child":pin("1","1.0.0")}}
        });
        importers["tools"][group]["compiler"] = pin("1", compiler);
        let snapshots = json!({
            format!("entry@{release}"):{"dependencies":{"host":"1.0.0","compiler":compiler}},
            format!("compiler@{compiler}"):{"dependencies":{"host":"1.0.0","child":child}},
            "child@1.0.0":{},format!("child@{child}"):{},"host@1.0.0":{},"tool@1.0.0":{}
        });
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        doc["packages"]["compiler@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["child@1.0.0"]["engines"] = json!({"node":">=22"});
        doc["packages"]["tool@1.0.0"]["engines"] = json!({"node":">=24"});
        let input = parse(doc);
        input.validate(Default::default()).unwrap();
        input
    };
    let config = WorkspaceConfig::default();
    for group in [
        "dependencies",
        "configDependencies",
        "packageManagerDependencies",
    ] {
        let base = workspace("1.0.0", "1.0.0", "1.0.0(host@1.0.0)", group);
        let installed = workspace("2.0.0", "1.1.0", &hashed, group);
        let mut tools = json!({"dependencies":{"tool":"1"}});
        if group == "dependencies" {
            tools["dependencies"]["compiler"] = "1".into();
        }
        let manifests = BTreeMap::from([
            (
                ".".into(),
                json!({"dependencies":{"entry":"2.0.0","tool":"1"}}),
            ),
            ("archive".into(), json!({"dependencies":{"child":"1"}})),
            ("tools".into(), tools),
        ]);
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let out = context
            .resolve_candidate(&installed, [&base, &base, &installed], |_| Ok(None))
            .unwrap()
            .unwrap();
        let doc = out.project().unwrap();
        let compiler = doc["snapshots"]["entry@2.0.0"]["dependencies"]["compiler"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("compiler@{compiler}")]["dependencies"]["child"],
            if group == "dependencies" {
                "1.0.0"
            } else {
                "1.1.0"
            },
            "{group}"
        );
    }
}

fn workspace(
    entry: &str,
    child: &str,
    entry_group: &str,
    tool_group: &str,
    tool_version: &str,
    tool_platform: &Value,
    child_engine: &str,
) -> locksmith::Lockfile {
    let mut importer = json!({});
    importer[entry_group]["entry"] = json!({"specifier":entry,"version":entry});
    importer[tool_group]["tool"] = json!({"specifier":"^1","version":tool_version});
    let graph = lock(
        json!({".":importer}),
        json!({
            format!("entry@{entry}"):{"dependencies":{"compiler":"1.0.0"}},
            "compiler@1.0.0":{"dependencies":{"child":child,"transform":child}},
            format!("child@{child}"):{"dependencies":{"runtime":child}},
            format!("transform@{child}"):{"dependencies":{"runtime":child}},
            format!("runtime@{child}"): {},format!("tool@{tool_version}"): {}
        }),
    );
    let mut doc = graph.project().unwrap().clone();
    doc["packages"][format!("runtime@{child}")]["engines"] = json!({"node":child_engine});
    doc["packages"][format!("tool@{tool_version}")]
        .as_object_mut()
        .unwrap()
        .extend(tool_platform.as_object().unwrap().clone());
    parse(doc)
}

#[test]
fn a_required_direct_sibling_establishes_only_its_own_install_groups_node_floor() {
    for (entry_group, tool_group, tool, minimum, retain) in [
        (
            "devDependencies",
            "devDependencies",
            json!({"engines":{"node":">=20"}}),
            ">=18",
            true,
        ),
        (
            "dependencies",
            "dependencies",
            json!({"engines":{"node":">=24"}}),
            ">=22",
            true,
        ),
        (
            "devDependencies",
            "devDependencies",
            json!({"engines":{"node":">=20"}}),
            ">=22",
            false,
        ),
        (
            "devDependencies",
            "dependencies",
            json!({"engines":{"node":">=24"}}),
            ">=22",
            false,
        ),
        (
            "dependencies",
            "devDependencies",
            json!({"engines":{"node":">=24"}}),
            ">=22",
            false,
        ),
        (
            "dependencies",
            "optionalDependencies",
            json!({"engines":{"node":">=24"}}),
            ">=22",
            false,
        ),
        (
            "dependencies",
            "dependencies",
            json!({"engines":{"node":">=24"},"os":["linux"]}),
            ">=22",
            false,
        ),
        (
            "optionalDependencies",
            "dependencies",
            json!({"engines":{"node":">=24"}}),
            ">=22",
            true,
        ),
    ] {
        let base = workspace(
            "1.0.0",
            "1.0.0",
            entry_group,
            tool_group,
            "1.0.0",
            &tool,
            minimum,
        );
        let installed = workspace(
            "2.0.0",
            "1.1.0",
            entry_group,
            tool_group,
            "1.0.0",
            &tool,
            ">=16",
        );
        let manifest = |version: &str| {
            let mut m = json!({});
            m[entry_group]["entry"] = version.into();
            m[tool_group]["tool"] = "^1".into();
            m
        };
        let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
        let changes = [change(".", &before, &after)];
        let result = converge(&base, &installed, &changes, Default::default()).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["compiler@1.0.0"]["dependencies"]["child"],
            if retain { "1.0.0" } else { "1.1.0" },
            "{entry_group} with {tool_group} {tool}"
        );
        assert_eq!(
            result.project().unwrap()["snapshots"]["compiler@1.0.0"]["dependencies"]["transform"],
            if retain { "1.0.0" } else { "1.1.0" }
        );
        result
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&base, &result, &changes, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_discarded_tool_upgrade_cannot_establish_a_stricter_node_floor() {
    let base = workspace(
        "1.0.0",
        "1.0.0",
        "dependencies",
        "dependencies",
        "1.0.0",
        &json!({"engines":{"node":">=16"}}),
        ">=22",
    );
    let installed = workspace(
        "2.0.0",
        "1.1.0",
        "dependencies",
        "dependencies",
        "1.1.0",
        &json!({"engines":{"node":">=24"}}),
        ">=16",
    );
    let before = json!({"dependencies":{"entry":"1.0.0","tool":"^1"}});
    let after = json!({"dependencies":{"entry":"2.0.0","tool":"^1"}});
    let changes = [change(".", &before, &after)];
    let result = converge(&base, &installed, &changes, Default::default()).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["tool"]["version"],
        "1.0.0"
    );
    assert_eq!(
        doc["snapshots"]["compiler@1.0.0"]["dependencies"]["child"],
        "1.1.0"
    );
}

#[test]
fn every_new_install_group_reaching_the_shared_compiler_must_admit_its_runtime() {
    let tool = json!({"engines":{"node":">=22"}});
    let mut old = workspace(
        "1.0.0",
        "1.0.0",
        "devDependencies",
        "devDependencies",
        "1.0.0",
        &tool,
        ">=22",
    )
    .project()
    .unwrap()
    .clone();
    old["importers"]["feature"] = json!({});
    let old = parse(old);
    let before = json!({"devDependencies":{"entry":"1.0.0","tool":"^1"}});
    let after = json!({"devDependencies":{"entry":"2.0.0","tool":"^1"}});
    let empty = json!({});
    for (selected, declared, expected) in [
        ("entry", None, "1.1.0"),
        ("entry", Some(">=22"), "1.0.0"),
        ("unrelated", None, "1.0.0"),
    ] {
        let mut installed = workspace(
            "2.0.0",
            "1.1.0",
            "devDependencies",
            "devDependencies",
            "1.0.0",
            &tool,
            ">=16",
        )
        .project()
        .unwrap()
        .clone();
        installed["importers"]["feature"] =
            json!({"dependencies":{selected:{"specifier":"2.0.0","version":"2.0.0"}}});
        if selected == "unrelated" {
            installed["packages"]["unrelated@2.0.0"] = installed["packages"]["entry@2.0.0"].clone();
            installed["snapshots"]["unrelated@2.0.0"] = json!({});
        }
        let mut feature = json!({"dependencies":{selected:"2.0.0"}});
        if let Some(node) = declared {
            feature["engines"] = json!({"node":node});
        }
        let changes = [
            change(".", &before, &after),
            change("feature", &empty, &feature),
        ];
        let result = converge(&old, &parse(installed), &changes, Default::default()).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["compiler@1.0.0"]["dependencies"]["child"],
            expected
        );
    }
}

#[test]
fn merging_an_added_importer_uses_the_install_group_of_its_final_manifest() {
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;
    let importers = json!({".":{},"stable":{},"feature":{}});
    let settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    let ancestor =
        parse(json!({"lockfileVersion":"9.0","settings":settings,"importers":importers}));
    let branch = |id: &str, parent: &str, adapter: &str, tool_group: Option<&str>| {
        let mut doc = super::document(parent, adapter, "1.0.0", false);
        let selected = doc["importers"]["."].take();
        doc["importers"] = importers.clone();
        doc["importers"][id] = selected;
        doc["settings"] = settings.clone();
        if let Some(group) = tool_group {
            doc["importers"][id][group]["tool"] = json!({"specifier":"1.0.0","version":"1.0.0"});
            doc["packages"]["tool@1.0.0"] =
                json!({"resolution":{"integrity":super::INTEGRITY},"engines":{"node":">=24"}});
            doc["snapshots"]["tool@1.0.0"] = json!({});
        } else {
            doc["packages"]["adapter@1.0.0"]["engines"] = json!({"node":">=22"});
        }
        parse(doc)
    };
    let stable = branch("stable", "1.0.0", "1.0.0", None);
    let config = WorkspaceConfig::default();
    let registry = super::published(json!({"dependencies":{"adapter":"^1","host":"^1"}}));
    for (group, expected) in [
        ("dependencies", "1.0.0(host@1.0.0)"),
        ("devDependencies", "1.1.0(host@1.0.0)"),
    ] {
        let added = branch("feature", "2.0.0", "1.1.0", Some(group));
        let mut feature = json!({"dependencies":{"parent":"2.0.0"}});
        feature[group]["tool"] = "1.0.0".into();
        let manifests = BTreeMap::from([
            (".".into(), json!({})),
            ("stable".into(), json!({"dependencies":{"parent":"1.0.0"}})),
            ("feature".into(), feature),
        ]);
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &Default::default(),
            registry: Some(&registry),
        };
        let output = merge(&ancestor, &stable, &added, Some(&context)).unwrap();
        assert_eq!(
            output.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
            expected
        );
        assert!(
            merge(&ancestor, &stable, &output, Some(&context))
                .unwrap()
                .documents_equal(&output)
        );
    }
}

#[test]
fn a_v13_forwarded_compiler_must_support_the_linking_project() {
    let make = |fresh| {
        let entry = if fresh { "2.0.0" } else { "1.0.0" };
        let child = if fresh { "1.1.0" } else { "1.0.0" };
        let mut wire = json!({
            "lockfileVersion":"13.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{"dependencies":{"entry":entry}},"broad":{}},
            "packages":{
                format!("entry@{entry}"):{"integrity":"sha512-entry","dependencies":{"compiler":"1.0.0"}},
                "compiler@1.0.0":{"integrity":"sha512-compiler","dependencies":{"runtime":child}},
                format!("runtime@{child}"):{"integrity":"sha512-runtime","engines":{"node":if fresh {">=18"}else{">=22"}}}
            }
        });
        if fresh {
            wire["projects"]["broad"]["dependencies"] = json!({"bridge":"1.0.0"});
            wire["packages"]["bridge@1.0.0"] = json!({"integrity":"sha512-bridge",
                "peerDependencies":{"compiler":{"version":"1.0.0","below":true}}});
        }
        parse(wire)
    };
    let base = make(false);
    let native = make(true);
    let before = json!({"dependencies":{"entry":"1.0.0"},"engines":{"node":">=22"}});
    let after = json!({"dependencies":{"entry":"2.0.0"},"engines":{"node":">=22"}});
    for (node, expected) in [(">=18", "1.1.0"), (">=22", "1.0.0")] {
        let project = json!({"dependencies":{"bridge":"1.0.0"},"engines":{"node":node}});
        let empty = json!({});
        let changes = [
            change(".", &before, &after),
            change("broad", &empty, &project),
        ];
        let result = converge(&base, &native, &changes, Default::default()).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["compiler@1.0.0"]["dependencies"]["runtime"],
            expected
        );
    }
}
