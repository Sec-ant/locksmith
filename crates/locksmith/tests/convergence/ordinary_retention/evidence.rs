use super::{INTEGRITY, change, document, parse, upgrade};
use locksmith::{ValidateOptions, converge};
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn a_remote_tarball_without_a_registry_name_keeps_its_installed_child() {
    let tarball = "https://packages.example/kit.tgz";
    let manifest = |version| json!({"dependencies":{"entry":version}});
    let source = |version: &str| {
        let registry = json!({"resolution":{"integrity":INTEGRITY}});
        parse(json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"entry":{"specifier":version,"version":version}}}},
            "packages":{
                format!("entry@{version}"):registry, format!("reader@{version}"):registry,
                tarball:{"resolution":{"tarball":tarball,"integrity":INTEGRITY}}
            },
            "snapshots":{
                format!("entry@{version}"):{"dependencies":{"kit":tarball}},
                tarball:{"dependencies":{"reader":version}},format!("reader@{version}"):{}
            }
        }))
    };
    let baseline = source("1.0.0");
    let installed = source("2.0.0");
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let output = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    assert_eq!(
        output.project().unwrap()["snapshots"][tarball]["dependencies"]["reader"],
        "2.0.0"
    );
}

#[test]
fn an_unpatched_child_cannot_be_folded_to_a_release_with_a_different_patch() {
    let mut old = document("1.0.0", "1.0.0", "1.0.0", false);
    let mut new = document("2.0.0", "1.1.0", "1.0.0", false);
    let patches = json!({"adapter@1.0.0":{"path":"adapter.patch","hash":"abc"}});
    old["patchedDependencies"] = patches.clone();
    new["patchedDependencies"] = patches;
    let patched = "1.0.0(patch_hash=abc)(host@1.0.0)";
    let body = old["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("adapter@1.0.0(host@1.0.0)")
        .unwrap();
    old["snapshots"][format!("adapter@{patched}")] = body;
    old["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"] = patched.into();
    let installed = parse(new);
    let output = upgrade(
        &parse(old),
        &installed,
        Some(json!({"dependencies":{"host":"^1","adapter":"^1"}})),
    );
    assert!(output.documents_equal(&installed));
}

#[test]
fn a_published_range_can_restore_only_the_dependency_role_it_declares() {
    let old = parse(document("1.0.0", "1.0.0", "1.0.0", false));
    let installed = parse(document("2.0.0", "1.1.0", "1.0.0", false));
    for (manifest, expected) in [
        (
            json!({"dependencies":{"host":"^1","adapter":"^1"}}),
            "1.0.0(host@1.0.0)",
        ),
        (
            json!({"dependencies":{"host":"^1"},"optionalDependencies":{"adapter":"^1"}}),
            "1.1.0(host@1.0.0)",
        ),
        (json!({"dependencies":{"host":"^1"}}), "1.1.0(host@1.0.0)"),
    ] {
        let output = upgrade(&old, &installed, Some(manifest));
        assert_eq!(
            output.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
            expected
        );
    }
}

#[test]
fn a_registry_release_cannot_replace_a_local_source_in_a_shared_provider_group() {
    let workspace = |entry: &str, host: &str, tool: &str| {
        let mut doc = document("1.0.0", "1.0.0", host, false);
        doc["importers"]["."]["dependencies"] =
            json!({"entry":{"specifier":entry,"version":entry}});
        doc["importers"]["packages/tool"] = json!({});
        doc["packages"][format!("entry@{entry}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
        doc["snapshots"]["parent@1.0.0"]["dependencies"]["tool"] = tool.into();
        if !tool.starts_with("link:") {
            let key = format!("tool@{tool}");
            doc["packages"][&key] = json!({"resolution":{"integrity":INTEGRITY}});
            if tool.starts_with("file:") {
                doc["packages"][&key]["resolution"]["tarball"] = tool.into();
                doc["packages"][&key]["version"] = "1.0.0".into();
            }
            doc["snapshots"][&key] = json!({});
        }
        parse(doc)
    };
    let before = json!({"dependencies":{"entry":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    let old = workspace("1.0.0", "1.0.0", "1.0.0");
    for tool in ["link:packages/tool", "file:vendor/tool.tgz"] {
        let installed = workspace("2.0.0", "1.1.0", tool);
        let output = converge(&old, &installed, &changes, Default::default()).unwrap();
        assert!(output.documents_equal(&installed), "{tool}");
        output
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&old, &output, &changes, Default::default())
                .unwrap()
                .documents_equal(&output)
        );
    }
}

#[test]
fn an_absent_optional_peer_does_not_require_a_provider_when_its_range_changes() {
    for optional in [true, false] {
        let mut old = document("1.0.0", "1.0.0", "1.0.0", false);
        let mut new = document("2.0.0", "1.1.0", "1.0.0", false);
        for (doc, release, range, optional) in [
            (&mut old, "adapter@1.0.0", "^1", optional),
            (&mut new, "adapter@1.1.0", "^2", true),
        ] {
            doc["settings"] = json!({"autoInstallPeers":false,"excludeLinksFromLockfile":false});
            doc["packages"][release]["peerDependencies"]["tracer"] = range.into();
            if optional {
                doc["packages"][release]["peerDependenciesMeta"] =
                    json!({"tracer":{"optional":true}});
            }
        }
        let output = upgrade(
            &parse(old),
            &parse(new),
            Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
        );
        let expected = if optional {
            "1.0.0(host@1.0.0)"
        } else {
            "1.1.0(host@1.0.0)"
        };
        assert_eq!(
            output.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
            expected
        );
    }
}

#[test]
fn restoring_a_pin_requires_agreement_between_historical_instances_of_the_same_parent() {
    // The explicit, flattened and hashed keys all resolve the same host.
    // Only the recorded ordinary child can distinguish the two historical choices.
    let host = "1.0.0(seed@1.0.0)";
    let full = format!("1.0.0(host@{host})");
    let flat = "1.0.0(host@1.0.0)";
    let hash = format!("{:x}", Sha256::digest(format!("host@{host}")));
    let hashed = format!("1.0.0({})", &hash[..32]);
    let pin = |version: &str| json!({"specifier":"1.0.0","version":version});
    for other in ["1.0.0", "1.1.0", "1.2.0"] {
        let mut base = json!({"lockfileVersion":"9.0","importers":{
            ".":{},"stable":{"dependencies":{"parent":pin(&full)}},"other":{"dependencies":{"parent":pin(flat)}},"feature":{}},
            "packages":{},"snapshots":{}});
        let metadata = json!({"resolution":{"integrity":INTEGRITY}});
        for name in ["parent@1.0.0", "host@1.0.0", "seed@1.0.0"] {
            base["packages"][name] = metadata.clone();
        }
        base["packages"]["parent@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
        base["packages"]["host@1.0.0"]["peerDependencies"] = json!({"seed":"^1"});
        base["snapshots"][format!("host@{host}")] = json!({"dependencies":{"seed":"1.0.0"}});
        base["snapshots"]["seed@1.0.0"] = json!({});
        for (parent, leaf) in [(full.as_str(), "1.0.0"), (flat, other)] {
            base["packages"][format!("leaf@{leaf}")] = metadata.clone();
            base["snapshots"][format!("leaf@{leaf}")] = json!({});
            base["snapshots"][format!("parent@{parent}")] =
                json!({"dependencies":{"host":host,"leaf":leaf}});
        }
        let mut installed = base.clone();
        installed["importers"]["feature"] = json!({"dependencies":{"parent":pin(&hashed)}});
        installed["packages"]["leaf@1.2.0"] = metadata.clone();
        installed["snapshots"]["leaf@1.2.0"] = json!({});
        installed["snapshots"][format!("parent@{hashed}")] =
            json!({"dependencies":{"host":host,"leaf":"1.2.0"}});
        let before = json!({});
        let after = json!({"dependencies":{"parent":"1.0.0"}});
        let changes = [change("feature", &before, &after)];
        let (base, installed) = (parse(base), parse(installed));
        let result = converge(&base, &installed, &changes, Default::default()).unwrap();
        let doc = result.project().unwrap();
        let selected = doc["importers"]["feature"]["dependencies"]["parent"]["version"]
            .as_str()
            .unwrap();
        let expected = if other == "1.0.0" { "1.0.0" } else { "1.2.0" };
        assert_eq!(
            doc["snapshots"][format!("parent@{selected}")]["dependencies"]["leaf"],
            expected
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
fn a_published_range_can_select_a_child_when_the_baseline_has_only_the_parents_metadata() {
    let mut base = document("1.0.0", "1.0.0", "1.0.0", false);
    let installed = document("2.0.0", "1.1.0", "1.0.0", false);
    base["packages"]["parent@2.0.0"] = installed["packages"]["parent@2.0.0"].clone();
    let (base, installed) = (parse(base), parse(installed));
    base.validate(Default::default()).unwrap();
    let declaration = json!({"dependencies":{"adapter":"^1","host":"^1"}});
    let result = upgrade(&base, &installed, Some(declaration));
    assert_eq!(
        result.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
        base.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"]
    );
}
