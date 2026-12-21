use super::super::{change, lock, parse};
use locksmith::{
    ConvergeOptions, Lockfile, MergeContext, MergeTarget, WorkspaceConfig, converge, merge,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod companion_assignments;
mod companion_scopes;
mod coupled_owners;
mod descendant_range;
mod incumbent_provider;
mod merge_choices;
mod retained_external;
mod source_changes;

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Shared,
    NestedShared,
    SharedWithinOnePackage,
    PreviouslySplit,
    SeparateProjects,
    BothCanKeepTheBaseline,
}

const FIRST: &str = "1.0.0";
const NEXT: &str = "2.0.0";
const READER: &str = "1.0.0(host@1.0.0)(marker@1.0.0)";
const LAYOUTS: [Layout; 6] = [
    Layout::Shared,
    Layout::NestedShared,
    Layout::SharedWithinOnePackage,
    Layout::PreviouslySplit,
    Layout::SeparateProjects,
    Layout::BothCanKeepTheBaseline,
];

fn config(layout: Layout) -> WorkspaceConfig {
    let mut settings = json!({"dedupePeers":true});
    if layout != Layout::BothCanKeepTheBaseline {
        settings["overrides"] = json!({"compiler@2.0.0>seed":NEXT});
    }
    WorkspaceConfig::from_pnpm_version(&settings, &"10.33.2".parse().unwrap()).unwrap()
}

fn input(release: &str, layout: Layout) -> (Lockfile, BTreeMap<String, Value>) {
    let pin = |spec: &str, value: &str| json!({"specifier":spec,"version":value});
    let host = |seed: &str| format!("1.0.0(seed@{seed})");
    let compiler_seed = if layout == Layout::PreviouslySplit {
        NEXT
    } else {
        release
    };
    let compiler = format!("{release}(activation@{release})");
    let mut importers = json!({".":{}});
    let (build, plugins) = if layout == Layout::SeparateProjects {
        ("apps/compile", "apps/consume")
    } else {
        ("apps/build", "apps/build")
    };
    importers[build]["dependencies"]["compiler"] = pin(release, &compiler);
    importers[build]["dependencies"]["activation"] = pin(release, release);
    let plugin_root = if layout == Layout::NestedShared {
        "plugin-scripts"
    } else {
        "plugin"
    };
    importers[plugins]["dependencies"][plugin_root] = pin(release, release);
    importers[plugins]["dependencies"]["marker"] = pin(FIRST, FIRST);
    let mut records = json!({
        (format!("compiler@{compiler}")):{"dependencies":{"activation":release,"host":host(compiler_seed)}},
        (format!("activation@{release}")):{}, "marker@1.0.0":{},
        (format!("plugin@{release}")):{"dependencies":{"reader":READER}},
        (format!("reader@{READER}")):{"dependencies":{"host":host(release),"marker":FIRST}}
    });
    if layout == Layout::NestedShared {
        records[format!("plugin-scripts@{release}")] = json!({"dependencies":{"plugin":release}});
    }
    if layout == Layout::SharedWithinOnePackage {
        let roots = importers[build]["dependencies"].as_object_mut().unwrap();
        roots.remove("compiler");
        roots.remove("plugin");
        roots.insert("build-suite".into(), pin(release, release));
        records[format!("build-suite@{release}")] =
            json!({"dependencies":{"compiler":compiler,"plugin":release}});
    }
    for seed in [compiler_seed, release] {
        records[format!("seed@{seed}")] = json!({});
        records[format!("host@{}", host(seed))] = json!({"dependencies":{"seed":seed}});
    }
    if layout != Layout::BothCanKeepTheBaseline {
        records[format!("compiler@{compiler}")]["dependencies"]["seed"] = compiler_seed.into();
    }
    if layout == Layout::PreviouslySplit && release == FIRST {
        // This plugin release supplies its own host and seed to the reader.
        let deps = &mut records["plugin@1.0.0"]["dependencies"];
        deps["host"] = host(FIRST).into();
        deps["seed"] = FIRST.into();
    }
    let mut doc = lock(importers, records).project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true});
    if layout != Layout::BothCanKeepTheBaseline {
        doc["overrides"] = json!({"compiler@2.0.0>seed":NEXT});
    }
    doc["packages"][format!("compiler@{release}")]["peerDependencies"] = json!({"activation":"*"});
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"seed":"*"});
    doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"host":"^1","marker":"*"});
    let manifests = doc["importers"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, r)| {
            let specifiers: BTreeMap<_, _> = r["dependencies"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, pin)| (name, &pin["specifier"]))
                .collect();
            (id.clone(), json!({"dependencies":specifiers}))
        })
        .collect();
    (parse(doc), manifests)
}

fn loaded_hosts(lock: &Lockfile) -> [&str; 2] {
    let doc = lock.project().unwrap();
    let roots = doc["importers"].as_object().unwrap();
    let build = roots.get("apps/build");
    let compile = build.unwrap_or_else(|| &roots["apps/compile"]);
    let consume = build.unwrap_or_else(|| &roots["apps/consume"]);
    let snapshot = |name: &str, version: &Value| {
        &doc["snapshots"][format!("{name}@{}", version.as_str().unwrap())]
    };
    let (compiler, plugin) = if let Some(suite) = compile["dependencies"].get("build-suite") {
        let children = &snapshot("build-suite", &suite["version"])["dependencies"];
        (
            snapshot("compiler", &children["compiler"]),
            snapshot("plugin", &children["plugin"]),
        )
    } else {
        let compiler = snapshot("compiler", &compile["dependencies"]["compiler"]["version"]);
        let plugin = if let Some(helper) = consume["dependencies"].get("plugin-scripts") {
            let helper = snapshot("plugin-scripts", &helper["version"]);
            snapshot("plugin", &helper["dependencies"]["plugin"])
        } else {
            snapshot("plugin", &consume["dependencies"]["plugin"]["version"])
        };
        (compiler, plugin)
    };
    let reader = snapshot("reader", &plugin["dependencies"]["reader"]);
    [compiler, reader].map(|s| s["dependencies"]["host"].as_str().unwrap())
}

fn preferred(layout: Layout) -> [&'static str; 2] {
    match layout {
        Layout::BothCanKeepTheBaseline => ["1.0.0(seed@1.0.0)"; 2],
        Layout::Shared | Layout::NestedShared | Layout::SharedWithinOnePackage => {
            ["1.0.0(seed@2.0.0)"; 2]
        }
        Layout::SeparateProjects | Layout::PreviouslySplit => {
            ["1.0.0(seed@2.0.0)", "1.0.0(seed@1.0.0)"]
        }
    }
}

#[test]
fn reconciling_a_flat_reader_preserves_the_host_it_shared_with_an_independent_root() {
    for layout in LAYOUTS {
        let (base, before) = input(FIRST, layout);
        let (native, after) = input(NEXT, layout);
        let changes: Vec<_> = after
            .iter()
            .map(|(id, m)| change(id, &before[id], m))
            .collect();
        let config = config(layout);
        let options = ConvergeOptions {
            configuration: Some(&config),
            baseline_configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let result = converge(&base, &native, &changes, options).unwrap();
        result.validate(Default::default()).unwrap();
        assert_eq!(loaded_hosts(&result), preferred(layout));
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn retaining_the_plugin_preserves_its_readers_shared_host_on_repeated_convergence() {
    for layout in [Layout::Shared, Layout::PreviouslySplit] {
        let material = |release| {
            let (lock, mut manifests) = input(release, layout);
            let mut doc = lock.project().unwrap().clone();
            doc["importers"]["apps/build"]["dependencies"]["plugin"]["specifier"] = "*".into();
            manifests.get_mut("apps/build").unwrap()["dependencies"]["plugin"] = "*".into();
            (parse(doc), manifests)
        };
        let (base, before) = material(FIRST);
        let (native, after) = material(NEXT);
        let edits: Vec<_> = after
            .iter()
            .map(|(id, m)| change(id, &before[id], m))
            .collect();
        let config = config(layout);
        let options = ConvergeOptions {
            configuration: Some(&config),
            baseline_configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let result = converge(&base, &native, &edits, options).unwrap();
        let deps = &result.project().unwrap()["importers"]["apps/build"]["dependencies"];
        assert_eq!(deps["plugin"]["version"], FIRST);
        assert_eq!(loaded_hosts(&result), preferred(layout));
        let again = converge(&base, &result, &edits, options).unwrap();
        assert_eq!(
            again.to_yaml(Default::default()).unwrap(),
            result.to_yaml(Default::default()).unwrap()
        );
    }
}

#[test]
fn a_merge_target_keeps_the_compiler_and_reader_together_when_their_sources_agree() {
    for layout in LAYOUTS {
        let (baseline, _) = input(FIRST, layout);
        let (native, mut manifests) = input(NEXT, layout);
        let make_parent = |lock: &Lockfile, added: bool| {
            let mut doc = lock.project().unwrap().clone();
            doc["importers"]["apps/other"] = if added {
                json!({"dependencies":{"marker":{"specifier":FIRST,"version":FIRST}}})
            } else {
                json!({})
            };
            parse(doc)
        };
        let base = make_parent(&baseline, false);
        let other = make_parent(&baseline, true);
        let upgrade = make_parent(&native, false);
        manifests.insert(
            "apps/other".into(),
            json!({"dependencies":{"marker":FIRST}}),
        );
        let cfg = config(layout);
        let patches = BTreeMap::new();
        for (ours, theirs, old_first) in [(&other, &upgrade, true), (&upgrade, &other, false)] {
            for (target, prefer_old) in [
                (MergeTarget::Ours, old_first),
                (MergeTarget::Theirs, !old_first),
            ] {
                let context = MergeContext {
                    target,
                    manifests: &manifests,
                    configuration: &cfg,
                    configurations: [&cfg; 3],
                    patches: &patches,
                    registry: None,
                };
                let merged = merge(&base, ours, theirs, Some(&context)).unwrap();
                merged.validate(Default::default()).unwrap();
                let expected = if prefer_old {
                    preferred(layout)
                } else {
                    loaded_hosts(&native)
                };
                assert_eq!(loaded_hosts(&merged), expected);
                assert_eq!(
                    merged.project().unwrap()["importers"]["apps/other"]["dependencies"]["marker"]
                        ["version"],
                    FIRST
                );
            }
        }
    }
}
