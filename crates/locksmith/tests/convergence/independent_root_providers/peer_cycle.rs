use super::{Lockfile, converge, parse};
use locksmith::{ConvergeOptions, ManifestChange, WorkspaceConfig};
use serde_json::json;

const FIRST: &str = "1.0.0(panel@1.0.0)(types@1.0.0)";
const NEXT: &str = "1.0.0(panel@1.0.0)(types@2.0.0)";
const PLUGIN: &str = "1.0.0(engine@1.0.0)";
const COVERAGE: &str = "coverage@1.0.0(engine@1.0.0)";
const PANEL: &str = "panel@1.0.0(engine@1.0.0)";

#[derive(Clone, Copy)]
enum Layout {
    Closed,
    SplitInBaseline,
    SplitInBoth,
}

#[derive(Clone, Copy)]
enum AddedDependency {
    Engine,
    Coverage,
}

fn graph(installed: bool, layout: Layout, direct_panel: bool, added: AddedDependency) -> Lockfile {
    let pin = |version| json!({"specifier":"1.0.0","version":version});
    let mut importers = json!({
        ".":{},
        "api":{"devDependencies":{"coverage":pin(PLUGIN),"engine":pin(FIRST)}},
        "app":{"devDependencies":{"coverage":pin(PLUGIN),"engine":pin(NEXT)}}
    });
    if direct_panel {
        importers["api"]["devDependencies"]["panel"] = pin(PLUGIN);
    }
    if installed || matches!(added, AddedDependency::Coverage) {
        importers["integration"] = json!({"devDependencies":{"engine":pin(NEXT)}});
    }
    if installed && matches!(added, AddedDependency::Coverage) {
        importers["integration"]["devDependencies"]["coverage"] = pin(PLUGIN);
    }
    let selected = if installed && !matches!(layout, Layout::SplitInBoth) {
        NEXT
    } else {
        FIRST
    };
    let returned = if !installed && matches!(layout, Layout::Closed) {
        FIRST
    } else {
        NEXT
    };
    let mut doc = json!({
        "lockfileVersion":"9.0","importers":importers,
        "packages":{
            "coverage@1.0.0":{"resolution":{"integrity":"sha512-coverage"},"peerDependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-engine"},"peerDependencies":{"types":"*","panel":"1.0.0"},
                "peerDependenciesMeta":{"panel":{"optional":true}}},
            "panel@1.0.0":{"resolution":{"integrity":"sha512-panel"},"peerDependencies":{"engine":"1.0.0"}}
        },
        "snapshots":{
            COVERAGE:{"dependencies":{"engine":selected}},
            PANEL:{"dependencies":{"engine":returned}}
        }
    });
    for (host, types) in [(FIRST, "1.0.0"), (NEXT, "2.0.0")] {
        doc["packages"][format!("types@{types}")] =
            json!({"resolution":{"integrity":format!("sha512-types-{types}")}});
        doc["snapshots"][format!("types@{types}")] = json!({});
        doc["snapshots"][format!("engine@{host}")] =
            json!({"dependencies":{"types":types},"optionalDependencies":{"panel":PLUGIN}});
    }
    let lock = parse(doc);
    lock.validate(Default::default()).unwrap();
    lock
}

fn resolve(layout: Layout, direct_panel: bool, added: AddedDependency) -> Lockfile {
    let base = graph(false, layout, direct_panel, added);
    let native = graph(true, layout, direct_panel, added);
    let engine = json!({"devDependencies":{"engine":"1.0.0"}});
    let pair = json!({"devDependencies":{"engine":"1.0.0","coverage":"1.0.0"}});
    let (before, after) = match added {
        AddedDependency::Engine => (None, &engine),
        AddedDependency::Coverage => (Some(&engine), &pair),
    };
    let changes = [ManifestChange {
        importer: "integration",
        before,
        after: Some(after),
    }];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&base, &native, &changes, options).unwrap();
    result.validate(Default::default()).unwrap();
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
    let doc = result.project().unwrap();
    // Neither adding an importer nor keeping a peer cycle makes the two direct hosts interchangeable.
    assert_eq!(
        doc["importers"]["api"]["devDependencies"]["engine"]["version"],
        FIRST
    );
    assert_eq!(
        doc["importers"]["app"]["devDependencies"]["engine"]["version"],
        NEXT
    );
    result
}

#[test]
fn a_plugin_host_returns_through_its_bound_peer_to_the_same_instance_as_in_both_sources() {
    for (direct_panel, added) in [
        (false, AddedDependency::Engine),
        (false, AddedDependency::Coverage),
        (true, AddedDependency::Engine),
    ] {
        let result = resolve(Layout::Closed, direct_panel, added);
        let doc = result.project().unwrap();
        let host = doc["snapshots"][COVERAGE]["dependencies"]["engine"]
            .as_str()
            .unwrap();
        let panel = &doc["snapshots"][format!("engine@{host}")]["optionalDependencies"]["panel"];
        assert_eq!(panel, PLUGIN);
        assert_eq!(doc["snapshots"][PANEL]["dependencies"]["engine"], host);
    }
}

#[test]
fn a_cycle_in_only_one_or_neither_source_does_not_bind_independent_plugin_hosts_together() {
    for layout in [Layout::SplitInBaseline, Layout::SplitInBoth] {
        let result = resolve(layout, false, AddedDependency::Engine);
        let doc = result.project().unwrap();
        assert_eq!(doc["snapshots"][COVERAGE]["dependencies"]["engine"], FIRST);
        assert_eq!(doc["snapshots"][PANEL]["dependencies"]["engine"], NEXT);
    }
}

#[test]
fn moving_coverage_between_dependency_groups_does_not_pair_independent_hosts() {
    let [base, native] = [false, true].map(|installed| {
        let original = graph(
            installed,
            Layout::SplitInBoth,
            false,
            AddedDependency::Engine,
        );
        let mut doc = original.project().unwrap().clone();
        for (id, types) in [("api", "1.0.0"), ("app", "2.0.0")] {
            let importer = &mut doc["importers"][id];
            importer["devDependencies"]["types"] = json!({"specifier":types,"version":types});
            if installed {
                let coverage = importer["devDependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("coverage")
                    .unwrap();
                importer["dependencies"]["coverage"] = coverage;
            }
        }
        if installed {
            // Both installations keep distinct hosts, and disagree on which one coverage loads.
            doc["snapshots"][COVERAGE]["dependencies"]["engine"] = NEXT.into();
            doc["snapshots"][PANEL]["dependencies"]["engine"] = FIRST.into();
            doc["importers"]["integration"]["devDependencies"] =
                json!({"coverage":{"specifier":"1.0.0","version":PLUGIN}});
        }
        let lock = parse(doc);
        lock.validate(Default::default()).unwrap();
        lock
    });
    let manifests = ["1.0.0","2.0.0"].map(|types| [
        json!({"devDependencies":{"coverage":"1.0.0","engine":"1.0.0","types":types}}),
        json!({"devDependencies":{"engine":"1.0.0","types":types},"dependencies":{"coverage":"1.0.0"}})
    ]);
    let new = json!({"devDependencies":{"coverage":"1.0.0"}});
    let changes = [
        super::change("api", &manifests[0][0], &manifests[0][1]),
        super::change("app", &manifests[1][0], &manifests[1][1]),
        ManifestChange {
            importer: "integration",
            before: None,
            after: Some(&new),
        },
    ];
    let config = WorkspaceConfig::default();
    let result = converge(
        &base,
        &native,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    let doc = result.project().unwrap();
    assert_ne!(
        doc["snapshots"][COVERAGE]["dependencies"]["engine"],
        doc["snapshots"][PANEL]["dependencies"]["engine"]
    );
}
