use super::*;
use locksmith::{ConvergeOptions, LockfileError, RegistryMetadata, WorkspaceConfig, converge};

mod patch_records;

#[test]
fn a_noop_registry_rule_does_not_revalidate_unchanged_directory_ancestors() {
    let base = lock(
        json!({".":{"dependencies":{"wrapper":{"specifier":"file:wrapper","version":"file:wrapper"}}}}),
        json!({"wrapper@file:wrapper":{"dependencies":{"host":"host@1.0.0"}},
            "host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}),
    );
    let mut original = base.project().unwrap().clone();
    original["packages"]["wrapper@file:wrapper"]["resolution"] =
        json!({"type":"directory","directory":"wrapper"});
    let base = parse(original.clone());
    let before = WorkspaceConfig::default();
    let registry = RegistryMetadata::default();
    for (rules, leaf) in [
        (json!({"host>leaf@^1":"^1"}), "1.0.0"),
        (json!({"wrapper>host@^1":"^1"}), "1.0.0"),
        (json!({"host>leaf":"2.0.0"}), "2.0.0"),
    ] {
        let mut installed = original.clone();
        installed["overrides"] = rules.clone();
        installed["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = leaf.into();
        installed["snapshots"][format!("leaf@{leaf}")] = json!({});
        installed["packages"][format!("leaf@{leaf}")] =
            json!({"resolution":{"integrity":"sha512-test"}});
        let candidate = parse(installed.clone());
        let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
        let out = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: Some(&registry),
                ..Default::default()
            },
        )
        .unwrap();
        let project = out.project().unwrap();
        assert_eq!(project["overrides"], installed["overrides"]);
        assert_eq!(
            project["packages"]["wrapper@file:wrapper"],
            original["packages"]["wrapper@file:wrapper"]
        );
        assert_eq!(
            project["snapshots"]["wrapper@file:wrapper"],
            original["snapshots"]["wrapper@file:wrapper"]
        );
        assert_eq!(
            project["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
            leaf
        );
        out.validate(Default::default()).unwrap();
    }

    // The equal pin of a different directory cannot independently witness
    // a rule applied to the retained package.
    let rules = json!({"wrapper>host@^1":"^1"});
    let mut unrelated = original.clone();
    unrelated["overrides"] = rules.clone();
    unrelated["packages"]["wrapper@file:wrapper"]["resolution"]["directory"] = "other".into();
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
    let err = converge(
        &base,
        &parse(unrelated),
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            registry: Some(&registry),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err,LockfileError::ResolutionRequired {path,..}
        if path.as_slice() == ["packages","wrapper@file:wrapper"]));

    // A direct rewrite of a directory package's own dependency still needs
    // verified artifact evidence; no-op ancestors are the safe exception.
    let rules = json!({"wrapper>host":"2.0.0"});
    let mut installed = original;
    installed["overrides"] = rules.clone();
    installed["snapshots"]["wrapper@file:wrapper"]["dependencies"]["host"] = "2.0.0".into();
    installed["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
    installed["snapshots"]["host@2.0.0"] = json!({"dependencies":{"leaf":"1.0.0"}});
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
    let err = converge(
        &base,
        &parse(installed),
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            registry: Some(&registry),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err,LockfileError::ResolutionRequired {ref path,..}
        if path.as_slice() == ["packages","wrapper@file:wrapper"]));
}

#[test]
fn a_directory_ancestor_that_needs_a_new_peer_identity_still_requires_artifact_evidence() {
    let make = |pin: &str, rules: Value| {
        let suffix = format!("(leaf@{pin})");
        let wrapper = format!("file:wrapper{suffix}");
        let host = format!("1.0.0{suffix}");
        let mut doc = lock(
            json!({".":{"dependencies":{"wrapper":{"specifier":"file:wrapper","version":wrapper}}}}),
            json!({
                (format!("wrapper@{wrapper}")):{"dependencies":{"host":host},"transitivePeerDependencies":["leaf"]},
                (format!("host@{host}")):{"dependencies":{"leaf":pin}},
                (format!("leaf@{pin}")):{}
            }),
        ).project().unwrap().clone();
        doc["packages"]["wrapper@file:wrapper"]["resolution"] =
            json!({"directory":"wrapper","type":"directory"});
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"leaf":"*"});
        if !rules.as_object().unwrap().is_empty() {
            doc["overrides"] = rules;
        }
        parse(doc)
    };
    let before = WorkspaceConfig::default();
    let rules = json!({"host>leaf":"2.0.0"});
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
    let base = make("1.0.0", json!({}));
    let candidate = make("2.0.0", rules);
    let err = converge(
        &base,
        &candidate,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err,LockfileError::ResolutionRequired {ref path,..}
        if path.as_slice() == ["packages","wrapper@file:wrapper"]),
        "{err:?}"
    );
}
