use super::{change, fixture, lock, parse};
use locksmith::{Lockfile, LockfileError, ManifestChange, converge};
use serde_json::{Value, json};

#[test]
fn convergence_rejects_a_reachable_snapshot_with_an_undeclared_patch() {
    let base = lock(json!({".":{}}), json!({}));
    let candidate = lock(
        json!({".":{"dependencies":{"foo":{"specifier":"1.0.0","version":"1.0.0(patch_hash=h)"}}}}),
        json!({"foo@1.0.0(patch_hash=h)":{}}),
    );
    let result = converge(
        &base,
        &candidate,
        &[change(
            ".",
            &json!({}),
            &json!({"dependencies":{"foo":"1.0.0"}}),
        )],
        Default::default(),
    );
    assert!(matches!(result, Err(LockfileError::InvalidGraph(issues))
        if issues.iter().any(|issue| issue.path == ["snapshots", "foo@1.0.0(patch_hash=h)"])));
}

#[test]
fn unchanged_pnpm_configuration_can_be_supplied_once() {
    let input = lock(json!({".": {}}), json!({}));
    let before = json!({"packageManager":"pnpm@12.21.0"});
    let after =
        json!({"packageManager":"pnpm@12.21.0","pnpm":{"ignoredBuiltDependencies":["tool"]}});
    let config = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"pmOnFail":"ignore"}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    for baseline_configuration in [None, Some(&config)] {
        let output = converge(
            &input,
            &input,
            &[change(".", &before, &after)],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                baseline_configuration,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
            input.to_yaml(locksmith::FormatOptions::default()).unwrap()
        );
    }
    let legacy =
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &"10.34.9".parse().unwrap())
            .unwrap();
    let result = converge(
        &input,
        &input,
        &[change(
            ".",
            &json!({}),
            &json!({"pnpm":{"overrides":{"lib":"1"}}}),
        )],
        locksmith::ConvergeOptions {
            configuration: Some(&legacy),
            ..Default::default()
        },
    );
    assert!(
        matches!(result, Err(LockfileError::GlobalConfigurationChanged{field,..}) if field=="pnpm")
    );
}

#[test]
fn recorded_and_authored_baselines_validate_their_own_specifiers() {
    let input = lock(
        json!({"app":{"dependencies":{"lib":{"specifier":"2.0.0","version":"2.0.0"}}}}),
        json!({"lib@2.0.0":{}}),
    );
    let mut doc = input.project().unwrap().clone();
    doc["overrides"] = json!({"lib@1.0.0":"2.0.0","lib@2.0.0":"3.0.0"});
    let lock = parse(doc);
    let authored = json!({"dependencies":{"lib":"1.0.0"}});
    let recorded = json!({"dependencies":{"lib":"2.0.0"}});
    let reconstructed = std::collections::BTreeSet::from(["app".to_owned()]);
    let check = |before: &Value, after: &Value| {
        locksmith::converge(
            &lock,
            &lock,
            &[change("app", before, after)],
            locksmith::ConvergeOptions {
                recorded_baselines: Some(&reconstructed),
                ..Default::default()
            },
        )
    };
    assert!(check(&recorded, &authored).is_ok());
    for (before, after, side) in [
        (&authored, &authored, "baseline"),
        (&recorded, &recorded, "candidate"),
    ] {
        assert!(
            matches!(check(before, after), Err(LockfileError::ManifestMismatch {side: actual,..}) if actual == side)
        );
    }
    assert!(matches!(
        converge(
            &lock,
            &lock,
            &[change("app", &recorded, &authored)],
            Default::default()
        ),
        Err(LockfileError::ManifestMismatch {
            side: "baseline",
            ..
        })
    ));
}

#[test]
fn unchanged_manifests_do_not_restore_a_broken_baseline_graph() {
    let manifests = json!({"dependencies":{"lib":"^1.0.0"}});
    let importers = json!({".":{"dependencies":{"lib":{"specifier":"^1.0.0","version":"1.0.0"}}}});
    let baseline = lock(
        importers.clone(),
        json!({"lib@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}),
    );
    let candidate = lock(
        importers,
        json!({"lib@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}),
    );
    assert!(matches!(
        converge(
            &baseline,
            &candidate,
            &[change(".", &manifests, &manifests)],
            Default::default()
        ),
        Err(LockfileError::InvalidGraph(_))
    ));
}

#[test]
fn converge_rejects_a_stale_baseline_even_when_the_candidate_settings_match() {
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let baseline = parse(doc.clone());
    let settings = json!({"addMissingPeerTypes":true});
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&settings, &"12.21.0".parse().unwrap())
            .unwrap();
    doc["settings"] = settings;
    let candidate = parse(doc);
    let before = json!({});
    let after = json!({"dependencies":{}});
    let declarations = [change(".", &before, &after)];
    for changes in [&[][..], &declarations[..]] {
        let result = converge(
            &baseline,
            &candidate,
            changes,
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        assert!(
            matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
            if path == ["settings", "addMissingPeerTypes"])
        );
    }
}

#[test]
fn stale_and_missing_candidates_are_errors() {
    let (base, _, before, after) = fixture();
    for donor in [&base, &lock(json!({}), json!({}))] {
        assert!(matches!(
            converge(
                &base,
                donor,
                &[change("app", &before, &after)],
                locksmith::ConvergeOptions::default()
            ),
            Err(LockfileError::ManifestMismatch {
                side: "candidate",
                ..
            })
        ));
    }
}

#[test]
fn declared_ranges_and_resolved_versions_must_agree() {
    let (base, donor, before, after) = fixture();
    let mut bad = donor.project().unwrap().clone();
    bad["importers"]["app"]["dependencies"]["foo"]["version"] = json!("1.0.0");
    assert!(matches!(
        converge(
            &base,
            &parse(bad),
            &[change("app", &before, &after)],
            locksmith::ConvergeOptions::default()
        ),
        Err(LockfileError::ManifestMismatch {
            side: "candidate",
            ..
        })
    ));
}

#[test]
fn convergence_keeps_a_workspace_project_order_shared_by_both_locks() {
    let make = |foo: &str, stable: &str, extra: bool| {
        let mut importers = json!({"z":{"dependencies":{"foo":{"specifier":foo,"version":foo}}}});
        if extra {
            importers["m"] = json!({});
        }
        importers["a"] = json!({"dependencies":{"stable":{"specifier":"^1","version":stable}}});
        lock(
            importers,
            json!({format!("foo@{foo}"): {},format!("stable@{stable}"): {}}),
        )
    };
    let base = make("1.0.0", "1.0.0", false);
    let before = json!({"dependencies":{"foo":"1.0.0"}});
    let after = json!({"dependencies":{"foo":"2.0.0"}});
    let added = json!({"name":"m"});
    for (pin, extra) in [("1.0.0", false), ("1.1.0", false), ("1.1.0", true)] {
        let mut changes = vec![change("z", &before, &after)];
        if extra {
            changes.push(ManifestChange {
                importer: "m",
                before: None,
                after: Some(&added),
            });
        }
        let installed = make("2.0.0", pin, extra);
        let result = converge(&base, &installed, &changes, Default::default()).unwrap();
        let raw = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
        let parsed = Lockfile::parse(&raw).unwrap();
        let importers = parsed.project().unwrap()["importers"].as_object().unwrap();
        let expected = if extra {
            &["z", "m", "a"][..]
        } else {
            &["z", "a"][..]
        };
        assert!(
            importers
                .keys()
                .map(String::as_str)
                .eq(expected.iter().copied())
        );
        assert_eq!(importers["a"]["dependencies"]["stable"]["version"], "1.0.0");
        assert_eq!(
            converge(&base, &parsed, &changes, Default::default())
                .unwrap()
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            raw
        );
    }
}
