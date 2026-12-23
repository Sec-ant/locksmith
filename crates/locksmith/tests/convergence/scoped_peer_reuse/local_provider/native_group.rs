use super::{BTreeMap, json, parse, required_protocol_workspace};

mod owners;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Native,
    SharedImporter,
    UnchangedSigner,
    NewlyExposedSigner,
    OtherSignerRelease,
    ChangedReaderArtifact,
    UnverifiedReaderArtifact,
    ChangedReaderDependency,
    DisplacedLocalPeer,
}

#[test]
fn incomparable_peer_assignments_follow_the_only_source_that_supplied_the_adopter() {
    let reader = "reader@1.0.0(host@1.0.0)";
    for case in [
        Case::Native,
        Case::SharedImporter,
        Case::UnchangedSigner,
        Case::NewlyExposedSigner,
        Case::OtherSignerRelease,
        Case::ChangedReaderArtifact,
        Case::UnverifiedReaderArtifact,
        Case::ChangedReaderDependency,
        Case::DisplacedLocalPeer,
    ] {
        let adapter = matches!(
            case,
            Case::UnchangedSigner | Case::NewlyExposedSigner | Case::OtherSignerRelease
        );
        let make = |suite| {
            let (lock, mut manifest) = required_protocol_workspace(suite);
            let mut doc = lock.project().unwrap().clone();
            // Each context satisfies a different required peer.
            doc["packages"]["host@1.0.0"]["peerDependencies"]["engine"] = "2.0.0".into();
            if adapter {
                // A bad signer can survive only on the same unchanged path.
                // Switching the reader cannot expose it for the first time.
                let publication = doc["packages"]["engine@1.0.0"].clone();
                let adapter = "adapter@1.0.0(signer@1.0.0)";
                doc["packages"]["adapter@1.0.0"] = publication.clone();
                doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"signer":"1.0.0"});
                doc["packages"]["signer@1.0.0"] = publication;
                doc["packages"]["signer@1.0.0"]["peerDependencies"] = json!({"engine":"1.0.0"});
                let installed = if suite == "2.0.0" { "1.0.0" } else { "2.0.0" };
                doc["snapshots"][adapter] =
                    json!({"dependencies":{"signer":format!("1.0.0(engine@{installed})")}});
                for v in ["1.0.0", "2.0.0"] {
                    let pkg = format!("engine@{v}");
                    doc["packages"][&pkg] = doc["packages"]["engine@1.0.0"].clone();
                    doc["snapshots"][pkg] = json!({});
                    doc["snapshots"][format!("signer@1.0.0(engine@{v})")] =
                        json!({"dependencies":{"engine":v}});
                }
                for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
                    if key.starts_with("host@1.0.0(")
                        && (case == Case::UnchangedSigner
                            || record["dependencies"]["engine"] == "2.0.0")
                    {
                        record["dependencies"]["adapter"] = "1.0.0(signer@1.0.0)".into();
                    }
                }
            }
            match case {
                Case::Native => {
                    doc["importers"]["helper"] = json!({});
                    doc["importers"]["."]["dependencies"]["helper"] =
                        json!({"specifier":"workspace:*","version":"link:helper"});
                    manifest["dependencies"]["helper"] = "workspace:*".into();
                    let relay = format!("relay@{suite}");
                    doc["packages"][&relay] = doc["packages"][format!("suite@{suite}")].clone();
                    doc["snapshots"][&relay] = json!({"dependencies":{"suite":suite}});
                    doc["snapshots"][format!("suite@{suite}")]["dependencies"]["relay"] =
                        suite.into();
                    doc["packages"]["host@1.0.0"]["peerDependencies"]["absent"] = "*".into();
                    for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
                        if key.starts_with("host@1.0.0(") {
                            record["dependencies"]["helper"] = "link:helper".into();
                        }
                    }
                }
                Case::OtherSignerRelease => {
                    let release = "signer@2.0.0";
                    doc["packages"]["adapter@1.0.0"]["peerDependencies"]["signer"] = "*".into();
                    doc["packages"][release] = doc["packages"]["signer@1.0.0"].clone();
                    doc["snapshots"]["signer@2.0.0(engine@2.0.0)"] =
                        json!({"dependencies":{"engine":"2.0.0"}});
                    if suite == "1.0.0" {
                        doc["snapshots"]["adapter@1.0.0(signer@1.0.0)"]["dependencies"]["signer"] =
                            "2.0.0(engine@2.0.0)".into();
                    }
                }
                Case::ChangedReaderArtifact if suite == "2.0.0" => {
                    doc["packages"]["reader@1.0.0"]["resolution"]["integrity"] =
                        "sha512-another-reader".into();
                }
                Case::UnverifiedReaderArtifact => {
                    doc["packages"]["reader@1.0.0"]["resolution"] =
                        json!({"tarball":"https://registry.example/reader/-/reader-1.0.0.tgz"});
                }
                Case::ChangedReaderDependency => {
                    for version in ["1.0.0", "2.0.0"] {
                        let key = format!("marker@{version}");
                        doc["packages"][&key] = doc["packages"]["engine@1.0.0"].clone();
                        doc["snapshots"][key] = json!({});
                    }
                    doc["snapshots"][reader]["dependencies"]["marker"] = suite.into();
                }
                Case::DisplacedLocalPeer => {
                    doc["packages"]["host@1.0.0"]["peerDependencies"]["local"] = "*".into();
                    for id in ["local-v1", "local-v2"] {
                        doc["importers"][id] = json!({});
                    }
                    for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
                        if key.starts_with("host@1.0.0(") {
                            record["dependencies"]["local"] =
                                if record["dependencies"]["engine"] == "1.0.0" {
                                    "link:local-v1".into()
                                } else {
                                    "link:local-v2".into()
                                };
                        }
                    }
                }
                _ => {}
            }
            if case == Case::SharedImporter {
                doc["importers"]["mirror"] = json!({"dependencies":{"reader":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}});
            }
            (parse(doc), manifest)
        };
        let (baseline, _) = make("1.0.0");
        let (native, after) = make("2.0.0");
        let mut mixed = native.project().unwrap().clone();
        mixed["snapshots"][reader] = baseline.project().unwrap()["snapshots"][reader].clone();
        if case == Case::ChangedReaderArtifact {
            mixed["packages"]["reader@1.0.0"] =
                baseline.project().unwrap()["packages"]["reader@1.0.0"].clone();
        }
        if adapter {
            let adapter = "adapter@1.0.0(signer@1.0.0)";
            mixed["snapshots"][adapter] = baseline.project().unwrap()["snapshots"][adapter].clone();
        }
        let mixed = parse(mixed);
        let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
        let mut manifests = BTreeMap::from([
            (".".into(), after),
            (
                "other".into(),
                json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
            ),
        ]);
        if case == Case::SharedImporter {
            manifests.insert("mirror".into(), json!({"dependencies":{"reader":"1.0.0"}}));
        }
        if case == Case::Native {
            manifests.insert("helper".into(), json!({"name":"helper","version":"1.0.0"}));
        }
        if case == Case::DisplacedLocalPeer {
            for id in ["local-v1", "local-v2"] {
                manifests.insert(id.into(), json!({"name":"local","version":"1.0.0"}));
            }
        }
        let context = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            configuration: &config,
            configurations: [&config; 3],
            manifests: &manifests,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let result = context
            .resolve_candidate(&mixed, [&baseline, &baseline, &native], |_| Ok(None))
            .unwrap()
            .unwrap();
        let snaps = &result.project().unwrap()["snapshots"];
        let chosen = &snaps[reader]["dependencies"]["host"];
        let source = if matches!(case, Case::Native | Case::UnchangedSigner) {
            &native
        } else {
            &baseline
        };
        assert_eq!(
            chosen,
            &source.project().unwrap()["snapshots"][reader]["dependencies"]["host"],
            "{case:?}"
        );
        assert_eq!(
            snaps["suite@2.0.0"]["dependencies"]["host"],
            native.project().unwrap()["snapshots"]["suite@2.0.0"]["dependencies"]["host"]
        );
        assert_eq!(
            result.project().unwrap()["importers"]["other"],
            native.project().unwrap()["importers"]["other"]
        );
    }
}

#[test]
fn a_native_group_retains_the_concrete_provider_of_a_v13_below_peer() {
    let material = |suite: &str, reader_engine: &str| {
        let host =
            |version: &str| json!({"version":"1.0.0","with":{"engine":version,"protocol":version}});
        let mut doc = json!({
        "lockfileVersion":"13.0","settings":{"dedupePeers":true},
        "projects":{
            ".":{"dependencies":{"suite":suite,"engine":"3.0.0"}},
            "other":{"dependencies":{"host":{"specifier":"1.0.0","with":{"engine":"1.0.0","protocol":"1.0.0"}},"engine":"1.0.0"}}
        },
        "packages":{
            format!("suite@{suite}"):{"integrity":"sha512-suite","dependencies":{"reader":"1.0.0","host":host(suite),"engine":suite,"protocol":suite}},
            "host@1.0.0":{"integrity":"sha512-host","dependencies":{"forwarder":"1.0.0"},"peerDependencies":{"engine":"2.0.0","protocol":"1.0.0"}},
            "reader@1.0.0":{"integrity":"sha512-reader","peerDependencies":{"host":{"specifier":"^1","version":"1.0.0","with":{"engine":reader_engine,"protocol":reader_engine}}}},
            "forwarder@1.0.0":{"integrity":"sha512-forwarder","dependencies":{"leaf":"1.0.0"},"peerDependencies":{"across":{"version":"1.0.0","below":true}}},
            "leaf@1.0.0":{"integrity":"sha512-leaf","peerDependencies":{"across":{"specifier":"*","version":"1.0.0"}}},
            "across@1.0.0":{"integrity":"sha512-across"},
            "engine@1.0.0":{"integrity":"sha512-engine1"},"engine@2.0.0":{"integrity":"sha512-engine2"},"engine@3.0.0":{"integrity":"sha512-engine3"},
            "protocol@1.0.0":{"integrity":"sha512-protocol1"},"protocol@2.0.0":{"integrity":"sha512-protocol2"}
        }});
        doc["packages"]["host@1.0.0"]["snapshots"] = json!([
            {"peerDependencies":{"engine":{"version":"1.0.0"},"protocol":{"version":"1.0.0"}}},
            {"peerDependencies":{"engine":{"version":"2.0.0"},"protocol":{"version":"2.0.0"}}}
        ]);
        parse(doc)
    };
    let baseline = material("1.0.0", "1.0.0");
    let native = material("2.0.0", "2.0.0");
    let mixed = material("2.0.0", "1.0.0");
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"suite":"2.0.0","engine":"3.0.0"}}),
        ),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let restored = ctx
        .resolve_candidate(&mixed, [&baseline, &baseline, &native], |_| Ok(None))
        .unwrap()
        .unwrap();
    assert!(
        restored.documents_equal(&native),
        "actual {}",
        restored.project().unwrap()["snapshots"]
    );
    let text = restored.to_yaml(Default::default()).unwrap();
    assert!(
        locksmith::Lockfile::parse(&text)
            .unwrap()
            .documents_equal(&native)
    );
}
