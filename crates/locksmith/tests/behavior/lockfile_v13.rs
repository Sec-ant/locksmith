//! Contracts for pnpm's v13 lockfile, independent of the installed runner.
mod peers;
mod workspace;

use super::{Lockfile, json, lock};
use locksmith::{FormatOptions, ValidateOptions, WorkspaceConfig, merge};
use std::collections::BTreeMap;

fn roundtrip(input: &Lockfile) -> String {
    input
        .validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let text = input
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let parsed = Lockfile::parse(&text).unwrap();
    assert_eq!(parsed.environment(), input.environment());
    assert_eq!(parsed.project(), input.project());
    parsed
        .validate(ValidateOptions {
            canonical: true,
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    text
}

#[test]
fn v9_bootstrap_and_v13_project_preserve_layout_or_render_each_in_its_own_format() {
    let source = concat!(
        "# bootstrap\nlockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\n---\n",
        "{\n\t\"lockfileVersion\": \"13.0\",\n\t\"projects\": {\".\": {},},\n}\n"
    );
    let input = Lockfile::parse(source).unwrap();
    assert_eq!(input.to_yaml(FormatOptions::default()).unwrap(), source);
    assert_eq!(input.environment().unwrap()["lockfileVersion"], "9.0");
    assert_eq!(input.project().unwrap()["lockfileVersion"], "13.0");
    let text = roundtrip(&input);
    assert!(text.contains("lockfileVersion: '9.0'"));
    assert!(text.contains("\t\"projects\": {"));
    let both=Lockfile::parse("lockfileVersion: 13.0\nprojects: {.: {configDependencies: {}, packageManagerDependencies: {pnpm: '14.0.0'}}}\npackages: {pnpm@14.0.0: {integrity: sha512-pnpm}}\n---\nlockfileVersion: '13.0'\nprojects: {.: {}}\n").unwrap();
    assert_eq!(both.recorded_pnpm_version().unwrap().major(), 14);
    roundtrip(&both);
}

#[test]
fn three_way_merge_keeps_both_additions_in_a_compact_document() {
    let base = lock(json!({"lockfileVersion":"13.0","projects":{".":{}}}));
    let branch = |name: &str| {
        lock(
            json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{name:"1.0.0"}}},
        "packages":{format!("{name}@1.0.0"):{"integrity":format!("sha512-{name}")}}}),
        )
    };
    let result = merge(&base, &branch("a"), &branch("b"), None).unwrap();
    let canonical = roundtrip(&result);
    let text = result.to_yaml(FormatOptions::default()).unwrap();
    assert_eq!(text, canonical);
    assert!(text.contains(r#""a": "1.0.0""#) && text.contains(r#""b": "1.0.0""#));
    assert!(!text.contains("importers") && !text.contains("snapshots"));
}

#[test]
fn a_link_only_catalog_can_use_the_older_pnpm_shorthand() {
    let old = "12.29.0".parse().unwrap();
    let current = "12.30.1".parse().unwrap();
    let manager = json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{
        "pnpm":{"specifier":"12.29.0","version":"12.29.0"}
    }}},"packages":{"pnpm@12.29.0":{"resolution":{}}},"snapshots":{"pnpm@12.29.0":{}}});
    for spec in ["latest", "^1", "*"] {
        let mut project = json!({"lockfileVersion":"13.0",
            "settings":{"catalogs":{"tools":{"lib":spec}}},
            "projects":{".":{"dependencies":{"lib":"link:lib"}},"lib":{},"app":{"optionalDependencies":{"lib":{
                "specifier":"catalog:tools","version":"link:../lib"
            }}}}
        });
        // Patch overrides can rekey a v13 snapshot without changing the YAML
        // patch declaration. Its catalog still needs the destination spelling.
        if spec == "^1" {
            project["settings"]["patchedDependencies"] = json!({"leaf@1.0.0":"patched"});
            project["packages"] = json!({"leaf@1.0.0":{"integrity":"sha512-leaf"}});
            project["projects"]["."]["dependencies"]["leaf"] = json!("1.0.0");
        }
        let input = format!("---\n{manager}\n---\n{project}\n");
        let legacy = Lockfile::parse(&input).unwrap();
        let standalone = Lockfile::parse_for_pnpm(project.to_string(), Some(&old)).unwrap();
        assert_eq!(standalone.project(), legacy.project());
        assert_eq!(
            legacy.project().unwrap()["catalogs"]["tools"]["lib"]["version"],
            spec
        );
        let canonical = roundtrip(&legacy);
        // Normalized documents compare equal across these versions, but the
        // older source spelling is invalid for the target reader.
        let upgraded = legacy.clone().with_pnpm_version(&current).unwrap();
        legacy.check_source_catalogs(&old).unwrap();
        let error = legacy.check_source_catalogs(&current).unwrap_err();
        assert_eq!(
            error.to_string(),
            Lockfile::parse_for_pnpm(&input, Some(&current))
                .unwrap_err()
                .to_string()
        );
        let baseline = Lockfile::parse_convergence_baseline(&input, &current).unwrap();
        let parsed = legacy.clone().with_baseline_pnpm_version(&current).unwrap();
        assert!(parsed.documents_equal(&baseline));
        // Switching readers changes derived patch keys, not the catalog bytes
        // supplied by the caller. Only serialization produces a new encoding.
        let switched = standalone.with_pnpm_version(&current).unwrap();
        assert!(switched.check_source_catalogs(&current).is_err());
        let rendered = switched.to_yaml(Default::default()).unwrap();
        Lockfile::parse_for_pnpm(rendered, Some(&current))
            .unwrap()
            .check_source_catalogs(&current)
            .unwrap();
        assert!(switched.with_baseline_pnpm_version(&current).is_err());
        assert!(baseline.documents_equal(&upgraded));
        for canonical in [false, true] {
            let options = FormatOptions {
                canonical,
                ..Default::default()
            };
            let rendered = upgraded.to_yaml(options).unwrap();
            assert_eq!(baseline.to_yaml(options).unwrap(), rendered);
            let reread = Lockfile::parse_for_pnpm(rendered, Some(&current)).unwrap();
            assert!(reread.documents_equal(&legacy));
        }
        assert!(Lockfile::parse_for_pnpm(&canonical, Some(&current)).is_err());
        assert!(Lockfile::parse_convergence_baseline(project.to_string(), &current).is_err());
        let new_pin = input.replace("12.29.0", "12.30.1");
        assert!(Lockfile::parse_convergence_baseline(&new_pin, &current).is_err());
        let forced = Lockfile::parse_for_pnpm(new_pin, Some(&old)).unwrap();
        assert!(forced.with_baseline_pnpm_version(&current).is_err());
        // An implicit registry consumer would have no concrete release.
        project["projects"]["other"] = json!({"dependencies":{"lib":"catalog:tools"}});
        assert!(Lockfile::parse_for_pnpm(project.to_string(), Some(&old)).is_err());
        let mixed = format!("---\n{manager}\n---\n{project}\n");
        assert!(Lockfile::parse_convergence_baseline(mixed, &current).is_err());
        project["projects"].as_object_mut().unwrap().remove("other");
        project["settings"]["catalogs"]["tools"]["lib"] = json!({"specifier":spec,"version":spec});
        let explicit = Lockfile::parse_for_pnpm(project.to_string(), Some(&current)).unwrap();
        explicit.check_source_catalogs(&current).unwrap();
        assert_eq!(explicit.project(), legacy.project());
    }
}

#[test]
fn editing_a_rekeyed_project_preserves_its_compact_bootstrap_and_updates_catalog_encoding() {
    use locksmith::{ManifestChange, converge};
    let old = "12.29.0".parse().unwrap();
    let current = "12.30.1".parse().unwrap();
    let bootstrap = json!({"lockfileVersion":"13.0","projects":{".":{"configDependencies":{}}}});
    let before = json!({"dependencies":{"lib":"catalog:","leaf":"1.0.0"}});
    let after = json!({"dependencies":{"lib":"catalog:","leaf":"1.0.0","added":"1.0.0"}});
    let mut project = json!({"lockfileVersion":"13.0",
        "settings":{"patchedDependencies":{"leaf@1.0.0":"patched"},"catalogs":{"default":{"lib":"^1"}}},
        "projects":{".":{"dependencies":{"lib":{"specifier":"catalog:","version":"link:lib"},"leaf":"1.0.0"}},"lib":{}},
        "packages":{"leaf@1.0.0":{"integrity":"sha512-leaf"}}});
    let source = |project: &serde_json::Value, version| {
        Lockfile::parse_for_pnpm(format!("---\n{bootstrap}\n---\n{project}\n"), Some(version))
            .unwrap()
    };
    let base = source(&project, &old).with_pnpm_version(&current).unwrap();
    assert!(base.check_source_catalogs(&current).is_err());
    project["projects"]["."]["dependencies"]["added"] = json!("1.0.0");
    project["packages"]["added@1.0.0"] = json!({"integrity":"sha512-added"});
    project["settings"]["catalogs"]["default"]["lib"] = json!({"specifier":"^1","version":"^1"});
    let candidate = source(&project, &current);
    let result = converge(
        &base,
        &candidate,
        &[ManifestChange {
            importer: ".",
            before: Some(&before),
            after: Some(&after),
        }],
        Default::default(),
    )
    .unwrap();
    assert_eq!(result.environment(), base.environment());
    result.check_source_catalogs(&current).unwrap();
    let rendered = result.to_yaml(Default::default()).unwrap();
    let parsed = Lockfile::parse_for_pnpm(rendered, Some(&current)).unwrap();
    assert!(parsed.documents_equal(&candidate));
}

#[test]
fn runner_migration_keeps_local_catalog_pins_readable_by_the_destination() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    for spec in ["latest", "^1"] {
        let settings = json!({"linkWorkspacePackages":true,"lockfile":{"format":"v13"},
            "supportedArchitectures":{"resolve":["linux-x64"]},"catalog":{"lib":spec}});
        let inputs = ["12.29.0","12.30.1"].map(|v| {
            let config = WorkspaceConfig::from_pnpm_version(&settings,&v.parse().unwrap()).unwrap();
            let manager=json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{
                "pnpm":{"specifier":v,"version":v}
            }}},"packages":{format!("pnpm@{v}"):{"resolution":{}}},"snapshots":{format!("pnpm@{v}"): {}}});
            let entry=if v=="12.29.0" {json!(spec)} else {json!({"specifier":spec,"version":spec})};
            let project=json!({"lockfileVersion":"13.0","settings":{
                "autoInstallPeers":true,"excludeLinksFromLockfile":false,"resolvePlatforms":["linux-x64"],
                "catalogs":{"default":{"lib":entry}}
            },"projects":{".":{},"lib":{},"app":{"optionalDependencies":{"lib":{
                "specifier":"catalog:","version":"link:../lib"
            }}}}});
            let lock = Lockfile::parse(&format!("---\n{manager}\n---\n{project}\n")).unwrap();
            (lock,config,json!({"packageManager":format!("pnpm@{v}")}))
        });
        let app = json!({"optionalDependencies":{"lib":"catalog:"}});
        let member = json!({"name":"lib","version":"1.2.0"});
        for (old, new) in [(&inputs[0], &inputs[1]), (&inputs[1], &inputs[0])] {
            let changes = [
                ManifestChange {
                    importer: ".",
                    before: Some(&old.2),
                    after: Some(&new.2),
                },
                ManifestChange {
                    importer: "app",
                    before: Some(&app),
                    after: Some(&app),
                },
                ManifestChange {
                    importer: "lib",
                    before: Some(&member),
                    after: Some(&member),
                },
            ];
            let options = ConvergeOptions {
                baseline_configuration: Some(&old.1),
                configuration: Some(&new.1),
                ..Default::default()
            };
            let result = converge(&old.0, &new.0, &changes, options).unwrap();
            assert!(result.documents_equal(&new.0));
            for canonical in [true, false] {
                let output = result
                    .to_yaml(FormatOptions {
                        canonical,
                        ..Default::default()
                    })
                    .unwrap();
                let read = Lockfile::parse_for_pnpm(output, new.1.pnpm_version.as_ref()).unwrap();
                assert!(read.documents_equal(&new.0));
            }
        }
    }
}

#[test]
fn a_merge_witness_does_not_change_the_runner_for_compact_repair() {
    use locksmith::{MergeContext, MergeTarget, RepairInput};
    let raw = json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":true,
        "catalogs":{"default":{"lib":"^1"}}
    },"projects":{".":{"dependencies":{"lib":{"specifier":"catalog:","version":"link:lib"}}},"lib":{}}}).to_string();
    let version = "12.29.0".parse().unwrap();
    let input = Lockfile::parse_for_pnpm(&raw, Some(&version)).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"lib":"catalog:"}})),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
    ]);
    let mut settings =
        json!({"linkWorkspacePackages":true,"catalog":{"lib":"^1"},"lockfile":{"format":"v13"}});
    for global_hook in [false, true] {
        if global_hook {
            settings["globalPnpmfile"] = "policy.cjs".into();
        }
        let config = WorkspaceConfig::from_pnpm_version(&settings, &version).unwrap();
        let patches = BTreeMap::new();
        let merge = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        RepairInput::parse_with_merge_witness(&raw, [&input; 3], &merge).unwrap();
    }
}

#[test]
fn rejects_malformed_compact_records_instead_of_dropping_information() {
    for mut invalid in [
        json!({"importers":{}}),
        json!({"snapshots":{}}),
        json!({"projects":[]}),
        json!({"projects":{".":{"dependencies":{"dep":"^1.0.0"}}}}),
        json!({"projects":{".":{"dependencies":{"dep":"latest"}}}}),
        json!({"projects":{".":{"dependencies":{"dep":"npm:other@^2"}}}}),
        json!({"settings":{"catalogs":{"default":{"dep":"latest"}}}}),
        json!({"settings":{"catalogs":{"default":{"dep":"npm:other@^2"}}}}),
        json!({"settings":{"catalogs":[]}}),
        json!({"settings":{"catalogs":{"default":[]}}}),
        json!({"settings":{"catalogs":{"default":{"alias":"npm:no-version"}}}}),
        json!({"settings":{"catalogs":{"default":{"lib":{"version":"1.0.0"}}}}}),
        json!({"projects":{".":false}}),
        json!({"projects":{".":{"dependenciesMeta":false}}}),
        json!({"projects":{".":{"peerDependencies":{}}}}),
        json!({"projects":{".":{"dependencies":[]}}}),
        json!({"projects":{".":{"dependencies":{"a":"1.0.0"},"optionalDependencies":{"a":"2.0.0"}}},
            "packages":{"a@1.0.0":{"integrity":"sha512-a"},"a@2.0.0":{"integrity":"sha512-b"}}}),
        json!({"projects":{".":{"dependencies":{"a":"link:lib"},"devDependencies":{"a":"2.0.0"}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","dependencies":{"b":"1.0.0"},"optionalDependencies":{"b":"2.0.0"}}}}),
        json!({"projects":{".":{"dependencies":{"x":{"version":"1.0.0"}}}}}),
        json!({"projects":{".":{"dependencies":{"x":{"specifier":"*","version":false}}}}}),
        json!({"projects":{".":{"dependencies":{"x":{"specifier":"*","injected":"yes"}}}}}),
        json!({"projects":{".":{"dependencies":{"x":{"specifier":"*","with":"bad"}}}}}),
        json!({"projects":{".":{"dependencies":{"x":{"specifier":"*","with":{"leaf":{"version":"1.0.0","with":{"host":null}}}}}}}}),
        json!({"projects":{".":{"dependencies":{"x":"workspace:*"}},"a":{"name":"x"},"b":{"name":"x"}}}),
        json!({"projects":{".":{"dependencies":{"x":"catalog:unknown"}}}}),
        json!({"settings":{"patchedDependencies":{"a@>=1 <3":"first","a@>=2 <4":"second"}},
              "packages":{"a@2.0.0":{"integrity":"sha512-a"}}}),
        json!({"packages":{"bad":{}}}),
        json!({"packages":{"a@1.0.0":{}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","resolution":{"integrity":"sha512-b"}}}}),
        json!({"packages":{"a@1.0.0":{"resolution":{"type":"variations","variants":[{"integrity":"a","resolution":{"integrity":"b"}}]}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","dependencies":{"b":{"specifier":"~2","version":"2.0.0"}}}}}),
        json!({"packages":{"a@file:local":{"dependencies":{"b":{"specifier":42}}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","peerDependenciesMeta":{}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","specifiers":{}}}}),
        json!({"packages":{"a@file:a":{"specifiers":{"manifestSource":"unknown"}}}}),
        json!({"packages":{"a@file:a(copy)":{},"a@file:a(copy)/":{}}}),
        json!({"packages":{"a@file:a":{"specifiers":{"dependencies":{"child":42}}}}}),
        json!({"packages":{"a@file:a":{"specifiers":{"injected":["child"]}}}}),
        json!({"packages":{"a@file:a":{"specifiers":{},"dependencies":{"a":{"specifier":"^1"}}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","snapshots":{}}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","snapshots":[]}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","snapshots":[{},{}]}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","snapshots":[{"snapshots":false}]}}}),
        json!({"packages":{"a@1.0.0":{"integrity":"sha512-a","unboundPeerDependencies":42}}}),
    ] {
        invalid["lockfileVersion"] = "13.0".into();
        assert!(
            Lockfile::parse(&invalid.to_string()).is_err(),
            "accepted {invalid}"
        );
    }
    let duplicate =
        "{\n\t\"lockfileVersion\": \"13.0\",\n\t\"projects\": {\".\": {}, \".\": {}},\n}\n";
    assert!(Lockfile::parse(duplicate).is_err());
}

#[test]
fn compact_layout_escapes_yaml_strings_and_preserves_override_precedence() {
    let input = lock(json!({"lockfileVersion":"13.0","projects":{".":{}},
        "settings":{"overrides":{"z":"file:./vendor/\"z\"","a":"link:lib\\a"}},
        "x-extension":{"note":"tabs\tnewlines\ncr\rcontrol\u{1}"},
        "time":{"a@1.0.0":"2026-01-01T00:00:00Z"}}));
    let rendered = roundtrip(&input);
    assert!(rendered.find("\"z\":").unwrap() < rendered.find("\"a\":").unwrap());
    // YAML folding and unsupported controls bypass the compact scanner.
    let prefix = "{\n\t\"lockfileVersion\": \"13.0\",\n";
    let folded = Lockfile::parse(&format!(
        "{prefix}\t\"projects\": {{\".\": {{}}}}, \"note\": \"first\n second\",\n}}\n"
    ))
    .unwrap();
    assert_eq!(folded.project().unwrap()["note"], "first second");
    assert!(
        Lockfile::parse(&format!(
            "{prefix}\t\"projects\": {{\".\": {{}}}}, \"note\": \"bad\u{1}\",\n}}\n"
        ))
        .is_err()
    );
}

#[test]
fn patch_selectors_and_runtime_variants_keep_their_integrity_and_identity() {
    let hash = "8bb148fc50176f63276ffcd127c5377ca047ee96d9bd71532f12ba3f8a550284";
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"patchedDependencies":{"a@1":hash}},
        "projects":{".":{"dependencies":{"a":"1.0.0","runtime":"1.0.0","tool":"crate:tool@1.0.0"}}},
        "packages":{
            "a@1.0.0":{"integrity":"sha512-a","resolution":{"tarball":"https://example.org/a.tgz"}},
            "runtime@1.0.0":{"resolution":{"type":"variations","variants":[
                {"os":"linux","cpu":"x64","resolution":{"tarball":"https://example.org/one","integrity":"sha512-one"}},
                {"os":"darwin","cpu":"arm64","integrity":"sha512-two","resolution":{"tarball":"https://example.org/two"}}
            ]}},
            "tool@crate:tool@1.0.0":{"integrity":"sha512-tool"}
        }}),
    );
    assert_eq!(
        input.project().unwrap()["importers"]["."]["dependencies"]["a"]["version"],
        format!("1.0.0(patch_hash={hash})")
    );
    roundtrip(&input);
}

#[test]
fn merge_with_bootstrap_preserves_both_document_boundaries_and_recovers_a_missing_package() {
    let bootstrap = "---\nlockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\n---\n";
    let project = json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}}});
    let broken = format!("{bootstrap}{project}");
    let mut fixed = project;
    fixed["packages"] = json!({"a@1.0.0":{"integrity":"sha512-a"}});
    let parent = Lockfile::parse(&format!("{bootstrap}{fixed}")).unwrap();
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.21.0".parse().unwrap()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"~1.0"}}))]);
    let repaired = locksmith::repair(
        &broken,
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let text = repaired.to_yaml(Default::default()).unwrap();
    let parsed = Lockfile::parse(&text).unwrap();
    assert_eq!(parsed.environment(), parent.environment());
    assert_eq!(
        parsed.project().unwrap()["importers"]["."]["dependencies"]["a"]["specifier"],
        "~1.0"
    );
    assert_eq!(
        parsed.project().unwrap()["packages"]["a@1.0.0"]["resolution"]["integrity"],
        "sha512-a"
    );
    roundtrip(&parsed);
}

#[test]
fn an_unknown_project_pin_field_cannot_be_silently_discarded_by_formatting() {
    let text=json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a":{"specifier":"1.0.0","extra":"preserve"}}}},
            "packages":{"a@1.0.0":{"integrity":"sha512-a"}}}).to_string();
    let input = Lockfile::parse(&text).unwrap();
    assert_eq!(input.to_yaml(Default::default()).unwrap(), text);
    assert!(matches!(
        input.to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        }),
        Err(locksmith::LockfileError::OutputMismatch)
    ));
}

#[test]
fn canonical_flow_escapes_yaml_control_characters() {
    let input = Lockfile::parse(
        r#"{"lockfileVersion":"13.0","projects":{".":{}},"note":"\u007f\u0080\u0085\u009f\ufffe\uffff"}"#,
    )
    .unwrap();
    let text = roundtrip(&input);
    assert!(!text.contains([
        '\u{7f}', '\u{80}', '\u{85}', '\u{9f}', '\u{fffe}', '\u{ffff}'
    ]));
}

#[test]
fn pruning_only_the_bootstrap_keeps_the_project_source() {
    let project =
        "# workspace pins\n{\n\t\"lockfileVersion\": \"13.0\",\n\t\"projects\": {\".\": {}},\n}\n";
    for (marker, ending) in [
        ("--- # project", "\n"),
        ("---", "\n"),
        ("---  ", "\r\n"),
        ("--- # project", "\r"),
        ("---", "\r\n"),
    ] {
        let original = format!("{marker}\n{project}").replace('\n', ending);
        let source = format!(
            "---\nlockfileVersion: '9.0'\nimporters: {{.: {{configDependencies: {{}}}}}}\npackages:\n  stale@1.0.0:\n    resolution: {{integrity: sha512-stale}}\nsnapshots:\n  stale@1.0.0: {{}}\n{original}"
        );
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"12.21.0".parse().unwrap()).unwrap();
        let repaired = locksmith::repair(
            &source,
            &locksmith::RepairContext {
                manifests: &BTreeMap::from([(".".into(), json!({}))]),
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        let text = repaired.to_yaml(Default::default()).unwrap();
        assert!(text.ends_with(&original), "{text:?}");
        assert_eq!(text.matches("---").count(), 2);
        assert!(!text.contains("stale@"));
        let parsed = Lockfile::parse(&text).unwrap();
        assert_eq!(parsed.project(), repaired.project());
    }
}

#[test]
fn merging_the_removal_of_the_last_dependency_writes_an_empty_graph() {
    let old = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a":"1.0.0"}}},
        "packages":{"a@1.0.0":{"integrity":"sha512-a"}}}),
    );
    let empty = lock(json!({"lockfileVersion":"13.0","projects":{".":{}}}));
    let merged = merge(&old, &old, &empty, None).unwrap();
    let parsed = Lockfile::parse(&merged.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(parsed.project(), empty.project());
    roundtrip(&merged);
}

#[test]
fn literal_parentheses_in_a_directory_do_not_become_peer_suffixes() {
    let input = lock(json!({"lockfileVersion":"13.0",
        "projects":{".":{"dependencies":{"host":"1.0.0","lib":"file:lib(copy)","alias":{"specifier":"file:lib(copy)","version":"lib@file:lib(copy)"}}}},
        "packages":{"lib@file:lib(copy)":{"peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},"host@1.0.0":{"integrity":"sha512-host"}}
    }));
    let graph = input.project().unwrap();
    assert_eq!(
        graph["packages"]["lib@file:lib(copy)/"]["resolution"]["directory"],
        "lib(copy)"
    );
    let pins = &graph["importers"]["."]["dependencies"];
    assert_eq!(pins["lib"]["version"], "file:lib(copy)/(host@1.0.0)");
    assert_eq!(pins["alias"]["version"], "lib@file:lib(copy)/(host@1.0.0)");
    roundtrip(&input);
}

#[test]
fn a_format_change_to_v9_does_not_reuse_compact_package_fields_or_entries() {
    let base = "lockfileVersion: '13.0'\nprojects:\n  .: {}\n";
    let added = "lockfileVersion: '13.0'\nprojects:\n  .:\n    dependencies:\n      b: 1.0.0\npackages:\n  b@1.0.0:\n    integrity: sha512-b\n";
    for converted in [
        "lockfileVersion: '9.0'\nimporters:\n  .: {}\n",
        "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      c: {specifier: 1.0.0, version: 1.0.0}\npackages:\n  c@1.0.0:\n    resolution: {integrity: sha512-c}\nsnapshots:\n  c@1.0.0: {}\n",
    ] {
        let merged = merge(base, added, converted, None).unwrap();
        let text = merged.to_yaml(Default::default()).unwrap();
        let output = Lockfile::parse(&text).unwrap();
        assert_eq!(output.project().unwrap()["lockfileVersion"], "9.0");
        assert_eq!(
            output.project().unwrap()["packages"]["b@1.0.0"]["resolution"]["integrity"],
            "sha512-b"
        );
        assert_eq!(output.project(), merged.project());
    }
}

#[test]
fn composing_a_project_with_directives_ends_the_preceding_document() {
    let env = "lockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\n";
    let base = format!("{env}---\nlockfileVersion: '13.0'\nprojects: {{.: {{}}}}\n");
    let project = format!(
        "{env}...\n%YAML 1.2\n---\nlockfileVersion: '13.0'\nprojects: {{.: {{}}, app: {{}}}}\n"
    );
    let bare_cr = project
        .replace("%YAML", "# preamble\n%YAML")
        .replace('\n', "\r");
    for project in [project, bare_cr] {
        for end in ["", "... # done\n"] {
            let changed = format!(
                "{env}extra: 1\n{end}---\nlockfileVersion: '13.0'\nprojects: {{.: {{}}}}\n"
            );
            let merged = merge(base.as_str(), changed.as_str(), project.as_str(), None).unwrap();
            let text = merged.to_yaml(Default::default()).unwrap();
            let reparsed = Lockfile::parse(&text).unwrap();
            assert_eq!(reparsed.project(), merged.project());
            assert_eq!(reparsed.environment(), merged.environment());
            assert_eq!(
                text.split(['\r', '\n'])
                    .filter(|line| line.starts_with("..."))
                    .count(),
                1,
                "{text}"
            );
        }
    }
}

#[test]
fn duplicate_bootstrap_recovery_preserves_a_directive_led_project() {
    let clean = "---\nlockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\npackages:\n  a@1.0.0: {resolution: {integrity: sha512-a}}\nsnapshots:\n  a@1.0.0: {}\n...\n%YAML 1.2\n--- # project\nlockfileVersion: '13.0'\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false}\nprojects: {.: {}}\n";
    let duplicate = clean.replace(
        "  a@1.0.0: {}\n",
        "  a@1.0.0: {}\n  a@1.0.0: {optional: true}\n",
    );
    assert!(Lockfile::parse(&duplicate).is_err());
    let config = WorkspaceConfig::default();
    let result = merge(
        duplicate.as_str(),
        clean,
        clean,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), json!({}))]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let rendered = result.to_yaml(Default::default()).unwrap();
    assert_eq!(
        rendered.lines().filter(|l| l.starts_with("---")).count(),
        2,
        "{rendered}"
    );
    assert!(
        rendered.contains("%YAML 1.2\n--- # project\n"),
        "{rendered}"
    );
    let restored = Lockfile::parse(&rendered).unwrap();
    assert_eq!(restored.environment(), result.environment());
    assert_eq!(restored.project(), result.project());
}

#[test]
fn compact_resolutions_keep_fields_that_are_not_implied_by_the_locator() {
    let input = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"lib":"file:lib","demo":"crate:demo","tool":"crate:tool"}}},
       "packages":{"lib@file:lib":{"resolution":{"type":"directory","directory":"lib","integrity":"sha512-local"}},
        "demo@crate:demo":{"resolution":{"integrity":"sha512-demo"}},
        "tool@crate:tool":{"resolution":{"integrity":"sha512-tool","revision":"abc"}}}}),
    );
    let text = roundtrip(&input);
    let result = Lockfile::parse(&text).unwrap();
    assert_eq!(
        result.project().unwrap()["packages"]["lib@file:lib"]["resolution"]["integrity"],
        "sha512-local"
    );
}

#[test]
fn shared_snapshot_expansion_is_bounded_across_packages() {
    let shared = "x".repeat(35 * 1024);
    let variants: Vec<_> = (0..1024)
        .map(|i| json!({"peerDependencies":{"host":{"version":format!("1.0.{i}")}}}))
        .collect();
    let record = json!({"integrity":"sha512-local","dependencies":{"child":"1.0.0"},"id":shared,"unboundPeerDependencies":["outside"],
       "peerDependencies":{"host":"*"},"snapshots":variants});
    let input = json!({"lockfileVersion":"13.0","projects":{".":{}},
       "packages":{"a@1.0.0":record,"b@1.0.0":record}});
    let error = Lockfile::parse(&input.to_string()).unwrap_err();
    assert!(error.to_string().contains("expansion"), "{error}");
}

#[test]
fn a_revision_can_be_the_only_recorded_resolution_field() {
    let input = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a":"1.0.0"}}},
            "packages":{"a@1.0.0":{"resolution":{"revision":"abc"}}}
        }),
    );
    let output = Lockfile::parse(&roundtrip(&input)).unwrap();
    assert_eq!(
        output.project().unwrap()["packages"]["a@1.0.0"]["resolution"],
        json!({"revision":"abc"})
    );
}

#[test]
fn a_chain_of_distinct_unbound_peers_has_a_document_wide_budget() {
    let mut file = json!({"lockfileVersion":"13.0","projects":{".":{}}});
    // Materializing a 384-byte name on each ancestor would exceed 64 MiB.
    for i in 0..600 {
        let name = format!("optional-{i}-{}", "p".repeat(384));
        let mut record = json!({"integrity":"sha512-lib","peerDependencies":{name:{"specifier":"*","optional":true}}});
        if i > 0 {
            record["dependencies"][format!("lib{}", i - 1)] = "1.0.0".into();
        }
        file["packages"][format!("lib{i}@1.0.0")] = record;
    }
    let err = Lockfile::parse(&file.to_string()).unwrap_err();
    assert!(
        err.to_string().contains("transitive peer expansion"),
        "{err}"
    );
}

#[test]
fn bootstrap_recovery_retains_separate_directory_specifiers() {
    let duplicate = concat!(
        "lockfileVersion: '9.0'\nimporters: {.: {configDependencies: {}}}\n",
        "packages:\n  a@1.0.0: {resolution: {integrity: sha512-a}}\n",
        "snapshots:\n  a@1.0.0: {}\n  a@1.0.0: {}\n",
        "---\nlockfileVersion: '13.0'\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false}\n",
        "projects: {.: {dependencies: {lib: 'file:lib'}}}\n",
        "packages:\n  lib@file:lib:\n    specifiers: {dependencies: {a: '^1'}}\n",
        "    dependencies: {a: 1.0.0}\n  a@1.0.0: {integrity: sha512-a}\n"
    );
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    let base = "lockfileVersion: '13.0'\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false}\nprojects: {.: {}}\n";
    let result = merge(
        base,
        duplicate,
        base,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"file:lib"}}))]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let text = result
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let project: serde_json::Value =
        serde_saphyr::from_str(text.rsplit("---\n").next().unwrap()).unwrap();
    assert_eq!(
        project["packages"]["lib@file:lib"]["specifiers"]["dependencies"]["a"],
        "^1"
    );
}

#[test]
fn transitive_peer_unions_count_distinct_children_before_deduplication() {
    let mut doc = json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"top":"1.0.0"}}},
        "packages":{"leaf@1.0.0":{"integrity":"sha512-leaf"},"top@1.0.0":{"integrity":"sha512-top"}}});
    for i in 0..64 {
        let peer = format!("peer-{i}-{}", "x".repeat(180));
        doc["packages"]["leaf@1.0.0"]["peerDependencies"][peer] =
            json!({"specifier":"*","optional":true});
    }
    // Repeated aliases of one child contribute its peer set once.
    for i in 0..6400 {
        doc["packages"]["top@1.0.0"]["dependencies"][format!("alias-{i}")] = "leaf@1.0.0".into();
    }
    Lockfile::parse(&doc.to_string()).unwrap();
    // The same number of edges between distinct nodes repeatedly visit
    // the same names, even though each final set contains only 64 peers.
    for i in 0..80 {
        doc["packages"][format!("child{i}@1.0.0")] =
            json!({"integrity":"sha512-child","dependencies":{"leaf":"1.0.0"}});
        let mut parent = json!({"integrity":"sha512-parent"});
        for j in 0..80 {
            parent["dependencies"][format!("child{j}")] = "1.0.0".into();
        }
        doc["packages"][format!("parent{i}@1.0.0")] = parent;
        doc["projects"]["."]["dependencies"][format!("parent{i}")] = "1.0.0".into();
    }
    let err = Lockfile::parse(&doc.to_string()).unwrap_err();
    assert!(err.to_string().contains("transitive peer unions"), "{err}");
}

#[test]
fn old_catalog_shorthand_requires_explicit_local_consumers() {
    for (runner, separate) in [("12.21.0", true), ("12.29.0", false)] {
        let old = runner.parse().unwrap();
        let mut doc = json!({
            "lockfileVersion":"13.0",
            "settings":{"catalogs":{"default":{"lib":"^1"}}},
            "projects":{".":{}, "lib":{}, "app":{"dependencies":{
                "lib":{"specifier":"catalog:","version":"file:lib"}
            }}},
            "packages":{"lib@file:lib":{}}
        });
        assert!(Lockfile::parse_for_pnpm(doc.to_string(), Some(&old)).is_err());
        let app = &mut doc["projects"]["app"];
        if separate {
            app["dependenciesMeta"]["lib"]["injected"] = true.into();
        } else {
            app["dependencies"]["lib"]["injected"] = true.into();
        }
        let legacy = Lockfile::parse_for_pnpm(doc.to_string(), Some(&old)).unwrap();
        assert_eq!(
            legacy.project().unwrap()["catalogs"]["default"]["lib"]["version"],
            "^1"
        );
        assert!(
            Lockfile::parse_for_pnpm(doc.to_string(), Some(&"12.30.1".parse().unwrap())).is_err()
        );
        doc["projects"]["other"] = json!({"dependencies":{"lib":"catalog:"}});
        assert!(Lockfile::parse_for_pnpm(doc.to_string(), Some(&old)).is_err());
    }
}
