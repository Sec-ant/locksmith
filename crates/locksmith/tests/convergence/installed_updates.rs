use super::*;
use locksmith::{ConvergeStrategy, Convergence, LockfileError};

#[test]
fn a_lockfile_only_transitive_fix_survives_convergence_and_an_explicit_keep() {
    // pnpm/pnpm#19322: the root range is unchanged. The first release of
    // the intermediate package that accepts the patched parser is 2.1.0.
    let make = |fixed: bool, other: &str| {
        let (html, parser) = if fixed {
            ("2.1.0", "8.1.1")
        } else {
            ("2.0.3", "7.3.0")
        };
        lock(
            json!({".":{"dependencies":{
                "rehype-parse":{"specifier":"^9.0.1","version":"9.0.1"},
                "other":{"specifier":"^1","version":other}
            }}}),
            json!({
                "rehype-parse@9.0.1":{"dependencies":{"hast-util-from-html":html}},
                format!("hast-util-from-html@{html}"):{"dependencies":{"parse5":parser}},
                format!("parse5@{parser}"): {},
                format!("other@{other}"): {}
            }),
        )
    };
    let manifest = json!({"dependencies":{"rehype-parse":"^9.0.1","other":"^1"}});
    let changes = [change(".", &manifest, &manifest)];
    let base = make(false, "1.0.0");
    let fixed = make(true, "1.0.0");
    let mixed = make(true, "1.1.0");
    // The same dangling branch can be ignored only while no importer reaches it.
    let mut dangling = fixed.project().unwrap().clone();
    dangling["packages"]["retired@1.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
    dangling["snapshots"]["retired@1.0.0"] = json!({"dependencies":{"missing":"1.0.0"}});
    let orphan = parse(dangling.clone());
    dangling["snapshots"]["parse5@8.1.1"]["dependencies"] = json!({"retired":"1.0.0"});
    let live = parse(dangling);
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let request = |candidate, keep| {
            let request =
                Convergence::new(&base, candidate, &changes, Default::default()).strategy(strategy);
            if keep {
                request.keep_installed(".", "rehype-parse")
            } else {
                request
            }
        };
        for (candidate, keep, added) in [
            (&fixed, false, 2),
            (&fixed, true, 2),
            (&mixed, true, 3),
            (&orphan, false, 3),
            (&orphan, true, 3),
        ] {
            let plan = request(candidate, keep).plan().unwrap();
            assert!(
                request(candidate, keep)
                    .resolve()
                    .unwrap()
                    .documents_equal(&plan.lockfile)
            );
            assert!(
                plan.lockfile.documents_equal(&fixed),
                "{:?}",
                plan.lockfile.project()
            );
            assert_eq!(plan.report.installed.snapshots_added, added);
            assert_eq!(plan.report.converged.snapshots_added, 2);
            assert_eq!(plan.report.converged.version_changes, 2);
            assert!(
                plan.report
                    .groups
                    .iter()
                    .flat_map(|g| &g.decisions)
                    .any(|d| d.converged.as_deref() == Some("parse5@8.1.1")
                        && d.kind == locksmith::DecisionKind::Choice)
            );
        }
        for keep in [false, true] {
            for error in [
                request(&live, keep).plan().unwrap_err(),
                request(&live, keep).resolve().unwrap_err(),
            ] {
                assert!(matches!(error, LockfileError::InvalidGraph(issues)
                    if issues.iter().any(|i| i.path == ["snapshots", "retired@1.0.0", "missing"])));
            }
        }
    }
}

#[test]
fn keeping_a_workspace_link_follows_runtime_dependencies_across_a_cycle() {
    let make = |other: &str, wrapper: &str, leaf: &str, dev: &str| {
        let input = lock(
            json!({
                "app":{"dependencies":{
                    "member":{"specifier":"workspace:*","version":"link:../member"},
                    "other":{"specifier":other,"version":other}
                }},
                "member":{"dependencies":{
                    "wrapper":{"specifier":"^1","version":wrapper},
                    "nested":{"specifier":"workspace:*","version":"link:../nested"}
                },"devDependencies":{"dev":{"specifier":"^1","version":dev}}},
                "nested":{"optionalDependencies":{
                    "member":{"specifier":"workspace:*","version":"link:../member"},
                    "helper":{"specifier":"1","version":"1.0.0"}
                }}
            }),
            json!({
                format!("other@{other}"): {},
                format!("wrapper@{wrapper}"): {"dependencies":{"leaf":leaf}},
                "helper@1.0.0":{"optional":true,"dependencies":{"child":leaf}},
                format!("child@{leaf}"): {"optional":true},
                format!("leaf@{leaf}"): {},format!("dev@{dev}"): {}
            }),
        );
        let mut doc = input.project().unwrap().clone();
        doc["time"] = json!({
            format!("wrapper@{wrapper}"): "2024-03-01T00:00:00.000Z",
            format!("dev@{dev}"): "2024-03-02T00:00:00.000Z"
        });
        parse(doc)
    };
    let app = |v: &str| json!({"dependencies":{"member":"workspace:*","other":v}});
    let (old, new) = (app("1.0.0"), app("2.0.0"));
    let member = json!({"name":"member","dependencies":{"wrapper":"^1","nested":"workspace:*"},
        "devDependencies":{"dev":"^1"}});
    let nested =
        json!({"name":"nested","optionalDependencies":{"member":"workspace:*","helper":"1"}});
    let changes = [
        change("app", &old, &new),
        change("member", &member, &member),
        change("nested", &nested, &nested),
    ];
    let base = make("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    for wrapper in ["1.0.0", "1.1.0"] {
        let installed = make("2.0.0", wrapper, "1.1.0", "1.1.0");
        let expected = make("2.0.0", wrapper, "1.1.0", "1.0.0");
        for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
            let result = Convergence::new(&base, &installed, &changes, Default::default())
                .strategy(strategy)
                .keep_installed("app", "member")
                .resolve()
                .unwrap();
            assert!(result.documents_equal(&expected), "{:?}", result.project());
        }
    }
}

#[test]
fn keeping_a_linked_runtime_update_requires_consent_from_other_direct_owners() {
    let make = |version: &str| {
        lock(
            json!({
                "app":{"dependencies":{"member":{"specifier":"workspace:*","version":"link:../member"}}},
                "member":{"dependencies":{"shared":{"specifier":"^1","version":version}}},
                "tests":{"devDependencies":{"shared":{"specifier":"^1","version":version}}}
            }),
            json!({format!("shared@{version}"): {}}),
        )
    };
    let app = json!({"dependencies":{"member":"workspace:*"}});
    let member = json!({"name":"member","dependencies":{"shared":"^1"}});
    let tests = json!({"devDependencies":{"shared":"^1"}});
    let changes = [
        change("app", &app, &app),
        change("member", &member, &member),
        change("tests", &tests, &tests),
    ];
    let base = make("1.0.0");
    let installed = make("1.1.0");
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let request = || {
            Convergence::new(&base, &installed, &changes, Default::default())
                .strategy(strategy)
                .keep_installed("app", "member")
        };
        for error in [
            request().resolve().unwrap_err(),
            request().plan().unwrap_err(),
        ] {
            assert!(matches!(
                error,
                LockfileError::ResolutionRequired {path,..}
                    if path == ["importers", "tests", "devDependencies", "shared", "version"]
            ));
        }
        let both = request()
            .keep_installed("tests", "shared")
            .resolve()
            .unwrap();
        assert!(both.documents_equal(&installed));
    }
}

fn check_auto_dedupe(
    manifest: &Value,
    base: Lockfile,
    native: Lockfile,
    expected: Lockfile,
    keep_a: bool,
) {
    let changes = [change(".", manifest, manifest)];
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"autoDedupe":true})).unwrap();
    let options = locksmith::ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let resolve = |input: &Lockfile| {
            let request = || {
                let request = Convergence::new(&base, input, &changes, options).strategy(strategy);
                if keep_a {
                    request.keep_installed(".", "a")
                } else {
                    request
                }
            };
            let result = request().resolve().unwrap();
            assert!(request().plan().unwrap().lockfile.documents_equal(&result));
            result
        };
        let result = resolve(&native);
        assert!(
            result.documents_equal(&expected),
            "{:?} vs {:?}",
            result.project(),
            expected.project()
        );
        assert!(resolve(&result).documents_equal(&result));
    }
}

#[test]
fn auto_dedupe_requires_a_split_that_survives_restoring_the_other_pins() {
    let make = |versions: [u8; 4]| {
        let mut deps = json!({});
        let mut snapshots = json!({});
        for (alias, minor) in ["a", "b", "c", "d"].into_iter().zip(versions) {
            let version = format!("leaf@1.{minor}.0");
            deps[alias] = json!({"specifier":"npm:leaf@^1","version":version});
            snapshots[version] = json!({});
        }
        lock(json!({".":{"dependencies":deps}}), snapshots)
    };
    let manifest = json!({"dependencies":{
        "a":"npm:leaf@^1","b":"npm:leaf@^1","c":"npm:leaf@^1","d":"npm:leaf@^1"
    }});
    // Only a is requested. Moving b or c can eliminate their old release
    // only if both share a's installed release. d stays independent.
    for b in 0..=2 {
        for c in 0..=2 {
            let expected = if b == 1 && c == 1 {
                [1, 1, 1, 3]
            } else {
                [1, 0, 0, 3]
            };
            check_auto_dedupe(
                &manifest,
                make([0, 0, 0, 3]),
                make([1, b, c, 3]),
                make(expected),
                true,
            );
        }
    }
    // Two installed releases can share readers of the same proposed
    // release. One independent reader can also veto a whole chain.
    for (before, after, expected) in [
        ([0, 2, 0, 3], [1, 1, 0, 3], [0, 2, 0, 3]),
        ([0, 2, 0, 3], [1, 1, 1, 3], [1, 1, 1, 3]),
        ([0, 2, 0, 3], [1, 1, 4, 4], [1, 1, 4, 4]),
        ([0, 2, 0, 3], [1, 1, 4, 3], [0, 2, 0, 3]),
        ([1, 2, 0, 0], [1, 2, 1, 2], [1, 2, 1, 2]),
    ] {
        check_auto_dedupe(&manifest, make(before), make(after), make(expected), false);
    }
}

#[test]
fn auto_dedupe_counts_readers_on_unaligned_paths() {
    let make = |a: &str, b: &str, wrapper: &str, child: Option<&str>| {
        let mut snapshots = json!({
            format!("leaf@{a}"): {}, format!("leaf@{b}"): {}, format!("wrapper@{wrapper}"): {}
        });
        if let Some(alias) = child {
            snapshots[format!("wrapper@{wrapper}")]["dependencies"][alias] = "leaf@1.0.0".into();
            snapshots["leaf@1.0.0"] = json!({});
        }
        lock(
            json!({".":{"dependencies":{
                "a":{"specifier":"npm:leaf@^1","version":format!("leaf@{a}")},
                "b":{"specifier":"npm:leaf@^1","version":format!("leaf@{b}")},
                "wrapper":{"specifier":"^1","version":wrapper}
            }}}),
            snapshots,
        )
    };
    let manifest = json!({"dependencies":{"a":"npm:leaf@^1","b":"npm:leaf@^1","wrapper":"^1"}});
    for (before, after) in [
        (Some("old"), None),
        (Some("old"), Some("new")),
        (None, Some("new")),
    ] {
        let base = make("1.0.0", "1.0.0", "1.0.0", before);
        let native = make("1.1.0", "1.1.0", "1.1.0", after);
        let expected = make("1.1.0", "1.0.0", "1.0.0", before);
        check_auto_dedupe(&manifest, base, native, expected, true);
    }
    // A physical package record without any readers must not veto dedupe.
    let base = make("1.0.0", "1.0.0", "1.0.0", None);
    let native = make("1.1.0", "1.1.0", "1.1.0", None);
    let mut doc = native.project().unwrap().clone();
    doc["packages"]["leaf@1.0.0"] = base.project().unwrap()["packages"]["leaf@1.0.0"].clone();
    doc["snapshots"]["leaf@1.0.0"] = json!({});
    let expected = make("1.1.0", "1.1.0", "1.0.0", None);
    check_auto_dedupe(&manifest, base, parse(doc), expected, true);
}

#[test]
fn auto_dedupe_does_not_count_a_directory_as_a_registry_split() {
    let make = |a: &str, wrapper: &str, leaf: &str| {
        let mut doc = lock(
            json!({".":{"dependencies":{
                "a":{"specifier":"npm:leaf@^1","version":format!("leaf@{a}")},
                "wrapper":{"specifier":"^1","version":wrapper}
            }}}),
            json!({
                format!("leaf@{a}"): {}, format!("leaf@{leaf}"): {},
                format!("wrapper@{wrapper}"): {"dependencies":{"leaf":leaf}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        if leaf == "file:local" {
            doc["packages"]["leaf@file:local"] =
                json!({"version":"1.0.0","resolution":{"type":"directory","directory":"local"}});
        }
        parse(doc)
    };
    let manifest = json!({"dependencies":{"a":"npm:leaf@^1","wrapper":"^1"}});
    let base = make("1.0.0", "1.0.0", "file:local");
    let native = make("1.1.0", "1.1.0", "1.1.0");
    let expected = make("1.1.0", "1.0.0", "file:local");
    check_auto_dedupe(&manifest, base, native, expected, true);
}

#[test]
fn auto_dedupe_keeps_the_installed_shared_child_but_restores_independent_drift() {
    let make = |new: bool, leaf: &str, drift: &str, independent: &str| {
        let bumper = if new { "2.0.0" } else { "1.0.0" };
        let required = if new { "1.1.0" } else { "1.0.0" };
        let mut snapshots = json!({
            "plugin@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{"dependencies":{"wrapper":"1.0.0"}},
            "wrapper@1.0.0":{"dependencies":{"leaf":leaf, "sibling":drift}},
            format!("leaf@{leaf}"): {},
            format!("leaf@{independent}"): {},
            format!("sibling@{drift}"): {},
            format!("bumper@{bumper}"):{"dependencies":{"leaf":required}},
            format!("other@{drift}"): {}
        });
        snapshots[format!("leaf@{required}")] = json!({});
        let mut doc = lock(
            json!({
                "a":{"dependencies":{
                    "plugin":{"specifier":"1.0.0","version":"1.0.0(engine@1.0.0)"},
                    "other":{"specifier":"^1","version":drift}
                }},
                "b":{"dependencies":{"bumper":{"specifier":bumper,"version":bumper}}},
                "c":{"dependencies":{"leaf":{"specifier":"^2","version":independent}}}
            }),
            snapshots,
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"engine":"^1"});
        parse(doc)
    };
    let a = json!({"dependencies":{"plugin":"1.0.0","other":"^1"}});
    let old = json!({"dependencies":{"bumper":"1.0.0"}});
    let new = json!({"dependencies":{"bumper":"2.0.0"}});
    let c = json!({"dependencies":{"leaf":"^2"}});
    let changes = [
        change("a", &a, &a),
        change("b", &old, &new),
        change("c", &c, &c),
    ];
    let base = make(false, "1.0.0", "1.0.0", "2.0.0");
    let native = make(true, "1.1.0", "1.2.0", "2.1.0");
    for enabled in [true, false] {
        let config = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"autoDedupe":enabled}),
            &"12.31.0".parse().unwrap(),
        )
        .unwrap();
        let opts = locksmith::ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let expected = make(
            true,
            if enabled { "1.1.0" } else { "1.0.0" },
            "1.0.0",
            "2.0.0",
        );
        for candidate in [&native, &expected] {
            let result = locksmith::converge(&base, candidate, &changes, opts).unwrap();
            assert!(
                result.documents_equal(&expected),
                "{enabled}: {:?}",
                result.project()
            );
        }
    }
}

#[test]
fn keeping_one_tree_preserves_its_shared_indirect_update_for_both_readers() {
    let make = |second: &str, leaf: &str, other: &str| {
        lock(
            json!({".":{"dependencies":{
                "first":{"specifier":"1","version":"1.0.0"},
                "second":{"specifier":"1","version":second},
                "other":{"specifier":"1","version":other}
            }}}),
            json!({
                "first@1.0.0":{"dependencies":{"leaf":leaf}},
                format!("second@{second}"):{"dependencies":{"alias":format!("leaf@{leaf}")}},
                format!("leaf@{leaf}"): {},format!("other@{other}"): {}
            }),
        )
    };
    let base = make("1.0.0", "1.0.0", "1.0.0");
    let installed = make("1.0.0", "1.1.0", "1.1.0");
    let manifest = json!({"dependencies":{"first":"1","second":"1","other":"1"}});
    let changes = [change(".", &manifest, &manifest)];
    let result = Convergence::new(&base, &installed, &changes, Default::default())
        .keep_installed(".", "first")
        .resolve()
        .unwrap();
    assert!(result.documents_equal(&make("1.0.0", "1.1.0", "1.0.0")));

    // Only second@1.1.0 was observed with the new leaf. The old release
    // could require an exact version of the leaf.
    let changed = make("1.1.0", "1.1.0", "1.1.0");
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let request = || {
            Convergence::new(&base, &changed, &changes, Default::default())
                .strategy(strategy)
                .keep_installed(".", "first")
        };
        assert!(matches!(
            request().resolve(),
            Err(LockfileError::ResolutionRequired {path,..})
                if path == ["importers", ".", "dependencies", "second", "version"]
        ));
        let both = request().keep_installed(".", "second").resolve().unwrap();
        assert!(both.documents_equal(&make("1.1.0", "1.1.0", "1.0.0")));
    }
}

#[test]
fn an_unrelated_forwarded_peer_and_a_local_copy_do_not_hide_a_transitive_update() {
    let make = |version: &str| {
        let mut doc = lock(
            json!({".":{"dependencies":{
                "wrapper":{"specifier":"1","version":"1.0.0"},
                "local":{"specifier":"file:local","version":"leaf@file:local"}
            }}}),
            json!({
                "wrapper@1.0.0":{"dependencies":{"leaf":version,"plugin":"1.0.0"},"transitivePeerDependencies":["host"]},
                "plugin@1.0.0":{}, "leaf@file:local":{}, format!("leaf@{version}"):{}
            })
        ).project().unwrap().clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["plugin@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
        doc["packages"]["leaf@file:local"] =
            json!({"version":"1.0.0","resolution":{"type":"directory","directory":"local"}});
        parse(doc)
    };
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"autoDedupe":true})).unwrap();
    let old = make("1.0.0");
    let fixed = make("1.0.1");
    let result = locksmith::converge(
        &old,
        &fixed,
        &[],
        locksmith::ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.documents_equal(&fixed));
}

#[test]
fn an_explicit_tree_cannot_silently_diverge_from_the_direct_provider() {
    for peer in [false, true] {
        let make = |v: &str| {
            let mut doc = lock(
                json!({".":{"dependencies":{
                    "top":{"specifier":"1","version":"1.0.0"},
                    "host":{"specifier":"1","version":v}
                }}}),
                json!({
                    "top@1.0.0":{"dependencies":{"child":v}},
                    format!("child@{v}"):{"dependencies":{"host":v}},
                    format!("host@{v}"): {}
                }),
            )
            .project()
            .unwrap()
            .clone();
            if peer {
                doc["packages"][format!("child@{v}")]["peerDependencies"] = json!({"host":"^1"});
            }
            parse(doc)
        };
        let base = make("1.0.0");
        let installed = make("1.1.0");
        let manifest = json!({"dependencies":{"top":"1","host":"1"}});
        let changes = [change(".", &manifest, &manifest)];
        let request = || {
            Convergence::new(&base, &installed, &changes, Default::default())
                .keep_installed(".", "top")
        };
        assert!(matches!(
            request().resolve(),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        let kept = request().keep_installed(".", "host").resolve().unwrap();
        assert!(kept.documents_equal(&installed));
    }
}

#[test]
fn auto_dedupe_keeps_a_provider_and_its_peer_consumer_on_the_same_release() {
    let make = |v: &str, noise: &str| {
        let plugin = format!("1.0.0(leaf@{v})");
        let mut doc = lock(
            json!({".":{"dependencies":{
                "shared":{"specifier":"1.0.0","version":"1.0.0"},
                "leaf":{"specifier":"^1","version":v},
                "bumper":{"specifier":v,"version":v}
            }}}),
            json!({
                "shared@1.0.0":{"dependencies":{"plugin":plugin,"leaf":v,"noise":noise}},
                format!("noise@{noise}"): {},
                format!("plugin@{plugin}"):{"dependencies":{"leaf":v,"inner":noise}},
                format!("inner@{noise}"): {},
                format!("bumper@{v}"):{"dependencies":{"leaf":v}},
                format!("leaf@{v}"): {}
            }),
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"leaf":"^1"});
        parse(doc)
    };
    let base = make("1.0.0", "1.0.0");
    let installed = make("1.1.0", "1.1.0");
    let manifest = |v: &str| json!({"dependencies":{"shared":"1.0.0","leaf":"^1","bumper":v}});
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"autoDedupe":true})).unwrap();
    let (before, after) = (manifest("1.0.0"), manifest("1.1.0"));
    let edits = [change(".", &before, &after)];
    let opts = locksmith::ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    // The shared parent and its peer-qualified child both have an unrelated
    // ordinary dependency. Only keeping the whole tree requests those updates.
    let expected = make("1.1.0", "1.0.0");
    let request = || Convergence::new(&base, &installed, &edits, opts);
    let plan = request().plan().unwrap();
    assert!(
        plan.lockfile.documents_equal(&expected),
        "{:?}",
        plan.lockfile.project()
    );
    for candidate in [&installed, &plan.lockfile] {
        let result = Convergence::new(&base, candidate, &edits, opts)
            .resolve()
            .unwrap();
        assert!(result.documents_equal(&expected));
    }
    let kept = request().keep_installed(".", "shared").resolve().unwrap();
    assert!(kept.documents_equal(&installed));
    assert!(
        plan.report
            .groups
            .iter()
            .flat_map(|g| &g.decisions)
            .any(
                |d| d.path == ["importers", ".", "dependencies", "leaf", "version"]
                    && d.kind == locksmith::DecisionKind::Choice
            )
    );
}

#[test]
fn a_required_peer_repaired_behind_a_cycle_stays_bound() {
    let build = |bound: bool, optional: bool, drift: &str, leaf: &str| {
        let suffix = if bound { "(host@1.0.0)" } else { "" };
        let a = format!("1.0.0{suffix}");
        let mut snaps = json!({
            format!("a@{a}"):{"dependencies":{"b":a,"leaf":leaf,"tool":"1.0.0"}},
            format!("b@{a}"):{"dependencies":{"a":a}},
            format!("leaf@{leaf}"): {},
            "tool@1.0.0":{"dependencies":{"alias":format!("nested@{leaf}")}},
            format!("nested@{leaf}"): {},
            format!("other@{drift}"): {"dependencies":{"noise":drift}},
            format!("noise@{drift}"): {}
        });
        if bound {
            snaps["host@1.0.0"] = json!({});
            snaps[format!("a@{a}")]["transitivePeerDependencies"] = json!(["host"]);
            snaps[format!("b@{a}")]["dependencies"]["host"] = json!("1.0.0");
        }
        let mut doc = lock(
            json!({".":{"dependencies":{"a":{"specifier":"1.0.0","version":a},
            "other":{"specifier":"^1","version":drift}}}}),
            snaps,
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["b@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
        if optional {
            doc["packages"]["b@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
        }
        parse(doc)
    };
    let manifest = json!({"dependencies":{"a":"1.0.0","other":"^1"}});
    let edits = [change(".", &manifest, &manifest)];
    for optional in [false, true] {
        let old = build(false, optional, "1.0.0", "1.0.0");
        let fixed = build(true, optional, "1.1.0", "1.1.0");
        let expected = build(!optional, optional, "1.0.0", "1.0.0");
        let plan = Convergence::new(&old, &fixed, &edits, Default::default())
            .plan()
            .unwrap();
        let result = plan.lockfile;
        assert!(
            result.documents_equal(&expected),
            "{optional}: {:?}",
            result.project()
        );
        for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
            for input in [&fixed, &result] {
                let actual = Convergence::new(&old, input, &edits, Default::default())
                    .strategy(strategy)
                    .resolve()
                    .unwrap();
                assert!(actual.documents_equal(&expected));
            }
            let kept = Convergence::new(&old, &fixed, &edits, Default::default())
                .strategy(strategy)
                .keep_installed(".", "a")
                .resolve()
                .unwrap();
            assert!(kept.documents_equal(&build(true, optional, "1.0.0", "1.1.0")));
        }
        if !optional {
            assert!(
                plan.report
                    .groups
                    .iter()
                    .flat_map(|g| &g.decisions)
                    .any(|d| d.converged.as_deref() == Some("host@1.0.0")
                        && d.kind == locksmith::DecisionKind::Required)
            );
        }
    }
}

#[test]
fn repairing_a_required_peer_keeps_its_local_supplier_in_sync() {
    let make = |bound: bool, drift: &str| {
        let (host, plugin) = if bound {
            ("1.1.0", "1.0.0(host@1.1.0)")
        } else {
            ("1.0.0", "1.0.0")
        };
        let mut doc = lock(
            json!({".":{"dependencies":{
                "top":{"specifier":"1","version":"1.0.0"},
                "other":{"specifier":"^1","version":drift}
            }}}),
            json!({
                "top@1.0.0":{"dependencies":{"host":host,"plugin":plugin}},
                format!("host@{host}"): {}, format!("plugin@{plugin}"): {},
                format!("other@{drift}"): {}
            }),
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
        if bound {
            doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"] = host.into();
        }
        parse(doc)
    };
    let manifest = json!({"dependencies":{"top":"1","other":"^1"}});
    let edits = [change(".", &manifest, &manifest)];
    let old = make(false, "1.0.0");
    let fixed = make(true, "1.1.0");
    let expected = make(true, "1.0.0");
    let result = Convergence::new(&old, &fixed, &edits, Default::default())
        .resolve()
        .unwrap();
    assert!(result.documents_equal(&expected), "{:?}", result.project());
}

#[test]
fn an_explicit_update_preserves_the_provider_and_rebinds_its_consumers_only() {
    let make = |host: &str, drift: &str| {
        let instance = format!("1.0.0(host@{host})");
        let mut lock = lock(
            json!({"app":{"dependencies":{
                "host":{"specifier":"^1","version":host},
                "plugin":{"specifier":"1.0.0","version":instance},
                "leaf":{"specifier":"^1","version":drift}
            }}}),
            json!({
                format!("host@{host}"): {},
                format!("leaf@{drift}"): {},
                format!("plugin@{instance}"): {"dependencies":{"host":host}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        lock["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        parse(lock)
    };
    let baseline = make("1.0.0", "1.0.0");
    let candidate = make("1.1.0", "1.2.0");
    let manifest = json!({"dependencies":{"host":"^1","plugin":"1.0.0","leaf":"^1"}});
    let changes = [change("app", &manifest, &manifest)];
    let request = || Convergence::new(&baseline, &candidate, &changes, Default::default());
    assert!(request().resolve().unwrap().documents_equal(&baseline));
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let plan = request()
            .strategy(strategy)
            .keep_installed("app", "host")
            .plan()
            .unwrap();
        let output = plan.lockfile;
        assert!(output.documents_equal(&make("1.1.0", "1.0.0")));
        let replay = Convergence::new(&baseline, &output, &changes, Default::default())
            .strategy(strategy)
            .keep_installed("app", "host")
            .resolve()
            .unwrap();
        assert!(replay.documents_equal(&output));
    }
    // Keeping only the consumer cannot silently replace its installed host
    // when the unprotected provider is restored to its baseline.
    assert!(matches!(request().keep_installed("app","plugin").resolve(),
        Err(LockfileError::ResolutionRequired{path,..}) if path.last().is_some_and(|s|s=="plugin")));
    for (id, dep) in [("missing", "host"), ("app", "typo")] {
        let error = request().keep_installed(id, dep).resolve().unwrap_err();
        assert!(matches!(error, LockfileError::ManifestMismatch { .. }));
    }
}

#[test]
fn a_runner_migration_keeps_only_the_requested_update_and_its_peer_consumers() {
    let [earlier, current] = ["11.7.0", "11.28.5"].map(|v| {
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &v.parse().unwrap()).unwrap()
    });
    let options = locksmith::ConvergeOptions {
        baseline_configuration: Some(&earlier),
        configuration: Some(&current),
        no_orphans: true,
        ..Default::default()
    };
    for owner in ["app", "."] {
        let make = |host: &str, drift: &str| {
            let mut importers = json!({".":{},"app":{},"other":{}});
            let mut snapshots = json!({});
            for (id, provider, pin) in [("app", owner, host), ("other", "other", drift)] {
                let instance = format!("1.0.0(host@{pin})");
                importers[provider]["dependencies"]["host"] =
                    json!({"specifier":"^1","version":pin});
                importers[id]["dependencies"]["plugin"] =
                    json!({"specifier":"1.0.0","version":instance});
                snapshots[format!("host@{pin}")] = json!({});
                snapshots[format!("plugin@{instance}")] = json!({"dependencies":{"host":pin}});
            }
            importers[owner]["dependencies"]["leaf"] = json!({"specifier":"^1","version":drift});
            snapshots[format!("leaf@{drift}")] = json!({});
            let mut doc = lock(importers, snapshots).project().unwrap().clone();
            // Both projects are direct readers, including any old host
            // release that survives the owner's requested update.
            for version in [host, drift] {
                doc["time"][format!("host@{version}")] = "2024-01-01T00:00:00.000Z".into();
            }
            doc["time"][format!("leaf@{drift}")] = "2024-02-01T00:00:00.000Z".into();
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            parse(doc)
        };
        let (base, candidate) = (make("1.0.0", "1.0.0"), make("1.1.0", "1.2.0"));
        let mut root = json!({});
        let mut app = json!({"dependencies":{"plugin":"1.0.0"}});
        let project = if owner == "app" { &mut app } else { &mut root };
        project["dependencies"]["host"] = "^1".into();
        project["dependencies"]["leaf"] = "^1".into();
        let [before, after] = ["11.7.0", "11.28.5"].map(|v| {
            let mut manifest = root.clone();
            manifest["packageManager"] = format!("pnpm@{v}").into();
            manifest
        });
        let other = json!({"dependencies":{"host":"^1","plugin":"1.0.0"}});
        let edits = [
            change(".", &before, &after),
            change("app", &app, &app),
            change("other", &other, &other),
        ];
        let request = || Convergence::new(&base, &candidate, &edits, options);
        let original = request().resolve().unwrap();
        assert_eq!(
            original.project().unwrap()["importers"],
            base.project().unwrap()["importers"]
        );
        for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
            let plan = request()
                .strategy(strategy)
                .keep_installed(owner, "host")
                .plan()
                .unwrap();
            let selected = plan.lockfile;
            let expected = make("1.1.0", "1.0.0");
            for table in ["importers", "packages", "snapshots", "time"] {
                assert_eq!(
                    selected.project().unwrap()[table],
                    expected.project().unwrap()[table],
                    "{owner}, {strategy:?}, {table}"
                );
            }
            let again = Convergence::new(&base, &selected, &edits, options)
                .strategy(strategy)
                .keep_installed(owner, "host")
                .resolve()
                .unwrap();
            assert!(selected.documents_equal(&again));
        }
    }
}

#[test]
fn a_format_migration_splits_shared_peer_chains_only_for_the_requested_project() {
    fn graph(compact: bool, host: &str) -> Lockfile {
        let member = json!({"dependencies":{
            "host":{"specifier":"^1.0.0","version":host},
            "wrapper":"1.0.0"
        }});
        let mut projects = json!({".":{},"a":member,"b":member});
        if compact {
            return parse(json!({
                "lockfileVersion":"13.0",
                "settings":{"autoDedupe":false,"autoInstallPeers":true,
                    "dedupeInjectedDeps":true,"dedupePeerDependents":true,
                    "excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
                "projects":projects,
                "packages":{
                    format!("host@{host}"):{"integrity":"sha512-test"},
                    "plugin@1.0.0":{"integrity":"sha512-test",
                        "peerDependencies":{"host":{"specifier":"*","version":host}}},
                    "wrapper@1.0.0":{"integrity":"sha512-test","dependencies":{"plugin":"1.0.0"},
                        "peerDependencies":{"host":{"version":host,"below":true}}}
                }
            }));
        }
        let context = format!("1.0.0(host@{host})");
        for id in ["a", "b"] {
            projects[id]["dependencies"]["wrapper"] =
                json!({"specifier":"1.0.0","version":context});
        }
        let mut doc = lock(projects,json!({
            format!("host@{host}"):{},
            format!("wrapper@{context}"):{"dependencies":{"plugin":context},"transitivePeerDependencies":["host"]},
            format!("plugin@{context}"):{"dependencies":{"host":host}}
        })).project().unwrap().clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        parse(doc)
    }
    let config = locksmith::WorkspaceConfig::default();
    let options = locksmith::ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let root = json!({});
    let member = json!({"dependencies":{"host":"^1.0.0","wrapper":"1.0.0"}});
    let edits = [
        change(".", &root, &root),
        change("a", &member, &member),
        change("b", &member, &member),
    ];
    for compact in [true, false] {
        let base = graph(!compact, "1.0.0");
        let installed = graph(compact, "1.1.0");
        let request =
            || Convergence::new(&base, &installed, &edits, options).keep_installed("a", "host");
        let result = request().resolve().unwrap();
        // Keeping the consumer as well must preserve its forwarded peer
        // without forcing the provider in the other workspace.
        let both = request().keep_installed("a", "wrapper").resolve().unwrap();
        assert!(both.documents_equal(&result));
        let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        assert!(parsed.documents_equal(&result));
        let doc = parsed.project().unwrap();
        assert_eq!(
            doc["lockfileVersion"],
            installed.project().unwrap()["lockfileVersion"]
        );
        for (id, version) in [("a", "1.1.0"), ("b", "1.0.0")] {
            let edges = &doc["importers"][id]["dependencies"];
            let wrapper = edges["wrapper"]["version"].as_str().unwrap();
            let plugin = doc["snapshots"][format!("wrapper@{wrapper}")]["dependencies"]["plugin"]
                .as_str()
                .unwrap();
            assert_eq!(edges["host"]["version"], version);
            assert_eq!(
                doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"],
                version
            );
        }
    }
}

#[test]
fn explicit_updates_keep_their_catalog_release_and_only_couple_consumers_that_require_it() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    for (runner, alias, shared) in [
        ("11.28.5", false, true),
        ("11.28.5", true, false),
        ("12.30.1", true, true),
        ("12.30.1", false, true),
    ] {
        let target = if alias { "@scope/real" } else { "tool" };
        let range = if alias { "npm:@scope/real@^1" } else { "^1" };
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{"tool":range},"catalogs":{"independent":{"tool":range}}}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let shared_manifest = json!({"dependencies":{"tool":"catalog:"}});
        let other_manifest = json!({"devDependencies":{"tool":"catalog:independent"}});
        let changes = [
            change(".", &shared_manifest, &shared_manifest),
            change("app", &shared_manifest, &shared_manifest),
            change("other", &other_manifest, &other_manifest),
        ];
        let pin = |v: &str| {
            if alias {
                format!("{target}@{v}")
            } else {
                v.into()
            }
        };
        let make = |version: &str| {
            let record = json!({"specifier":range,"version":version});
            let consumer = json!({"specifier":"catalog:","version":pin(version)});
            parse(json!({
                "lockfileVersion":"9.0",
                "catalogs":{"default":{"tool":record},"independent":{"tool":record}},
                "importers":{
                    ".":{"dependencies":{"tool":consumer}},
                    "app":{"dependencies":{"tool":consumer}},
                    "other":{"devDependencies":{"tool":{"specifier":"catalog:independent","version":pin(version)}}}
                },
                "packages":{format!("{target}@{version}"):{"resolution":{"integrity":format!("sha512-{version}")}}},
                "snapshots":{format!("{target}@{version}"):{}}
            }))
        };
        let base = make("1.0.0");
        let installed = make("1.1.0");
        let solve = |input: &Lockfile| {
            Convergence::new(&base, input, &changes, options)
                .keep_installed(".", "tool")
                .resolve()
                .unwrap()
        };
        let normal = Convergence::new(&base, &installed, &changes, options)
            .resolve()
            .unwrap();
        assert_eq!(
            normal.project().unwrap()["catalogs"],
            base.project().unwrap()["catalogs"]
        );
        let plan = Convergence::new(&base, &installed, &changes, options)
            .keep_installed(".", "tool")
            .plan()
            .unwrap();
        assert_eq!(plan.report.converged.catalog_changes, 1);
        assert!(
            plan.report
                .groups
                .iter()
                .flat_map(|group| &group.decisions)
                .any(|d| d.path == ["catalogs", "default", "tool", "version"]
                    && d.kind == locksmith::DecisionKind::Choice)
        );
        let chosen = plan.lockfile;

        let doc = chosen.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["tool"]["version"],
            pin("1.1.0")
        );
        assert_eq!(
            doc["catalogs"]["default"]["tool"]["version"], "1.1.0",
            "{runner} {range}"
        );
        let sibling = if shared { "1.1.0" } else { "1.0.0" };
        assert_eq!(
            doc["importers"]["app"]["dependencies"]["tool"]["version"],
            pin(sibling),
            "{runner} {range}"
        );
        assert_eq!(doc["catalogs"]["independent"]["tool"]["version"], "1.0.0");
        assert_eq!(
            doc["importers"]["other"]["devDependencies"]["tool"]["version"],
            pin("1.0.0")
        );
        assert!(solve(&chosen).documents_equal(&chosen));
    }
}
