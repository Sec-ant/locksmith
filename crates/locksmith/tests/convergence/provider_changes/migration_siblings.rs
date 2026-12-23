mod competing;

use super::super::{change, lock, parse};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::{Value, json};

const BASE: &str = "1.0.0";
const NEW: &str = "2.0.0";
const INDEPENDENT: &str = "3.0.0";

fn site(host: &str, style: &str, plugin_host: &str, host_range: &str) -> (Value, Value) {
    let bundler = |h: &str| format!("1.0.0(host@{h})");
    let plugin = format!("1.0.0(bundler@{})", bundler(plugin_host));
    let theme = format!("1.0.0(style@{style})");
    let site = format!("1.0.0(host@{host})(style@{style})");
    let mut states = json!({
        format!("site@{site}"):{"dependencies":{"bundler":bundler(host),"plugin":plugin,"theme":theme},"transitivePeerDependencies":["host","style"]},
        format!("plugin@{plugin}"):{"dependencies":{"bundler":bundler(plugin_host)}},
        format!("theme@{theme}"):{"dependencies":{"style":style}},
        format!("style@{style}"):{}
    });
    for provider in [host, plugin_host] {
        states[format!("bundler@{}", bundler(provider))] =
            json!({"dependencies":{"host":provider}});
        states[format!("host@{provider}")] = json!({});
    }
    let mut imports = json!({".":{}, "website":{}});
    let mut manifest = json!({});
    for (name, range, pin) in [
        ("site", "^1", site.as_str()),
        ("host", host_range, host),
        ("style", "^1", style),
    ] {
        imports["website"]["dependencies"][name] = json!({"specifier":range,"version":pin});
        manifest["dependencies"][name] = range.into();
    }
    let mut doc = lock(imports, states).project().unwrap().clone();
    for (package, peer) in [
        ("bundler", "host"),
        ("plugin", "bundler"),
        ("theme", "style"),
    ] {
        doc["packages"][format!("{package}@1.0.0")]["peerDependencies"] = json!({peer:"*"});
    }
    (doc, manifest)
}

fn migrate(
    (old, original): (Value, Value),
    (new, installed): (Value, Value),
) -> locksmith::Lockfile {
    let config =
        |v: &str| WorkspaceConfig::from_pnpm_version(&json!({}), &v.parse().unwrap()).unwrap();
    let before = config("11.7.0");
    let after = config("11.28.5");
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        no_orphans: true,
        ..Default::default()
    };
    let managers = ["11.7.0", "11.28.5"].map(|v| json!({"packageManager":format!("pnpm@{v}")}));
    let changes = [
        change(".", &managers[0], &managers[1]),
        change("website", &original, &installed),
    ];
    let baseline = parse(old);
    let result = converge(&baseline, &parse(new), &changes, options).unwrap();

    assert!(
        converge(&baseline, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
    result
}

#[test]
fn a_runner_upgrade_preserves_the_bundler_loaded_by_a_site_and_its_plugin() {
    for (range, independent) in [(NEW, false), ("*", false), (NEW, true)] {
        let old = site(
            BASE,
            BASE,
            if independent { INDEPENDENT } else { BASE },
            if range == "*" { "*" } else { BASE },
        );
        let new = site(
            NEW,
            "1.1.0",
            if independent { INDEPENDENT } else { NEW },
            range,
        );
        let result = migrate(old, new);
        let out = result.project().unwrap();
        let roots = &out["importers"]["website"]["dependencies"];
        let selected = roots["site"]["version"].as_str().unwrap();
        let deps = &out["snapshots"][format!("site@{selected}")]["dependencies"];
        let plugin = deps["plugin"].as_str().unwrap();
        let loaded = &out["snapshots"][format!("plugin@{plugin}")]["dependencies"]["bundler"];
        let host = if range == "*" { BASE } else { NEW };
        assert_eq!(deps["bundler"], format!("1.0.0(host@{host})"));
        if independent {
            assert_eq!(loaded, &format!("1.0.0(host@{INDEPENDENT})"));
        } else {
            assert_eq!(loaded, &deps["bundler"]);
        }
        assert_eq!(roots["style"]["version"], BASE);
    }
}

#[test]
fn a_sites_aliased_bundler_reaches_its_plugin_and_the_optional_preset_using_that_plugin() {
    let make = |host: &str, style: &str| {
        let (mut doc, manifest) = site(host, style, host, host);
        let site = doc["importers"]["website"]["dependencies"]["site"]["version"]
            .as_str()
            .unwrap();
        let site = format!("site@{site}");
        let record = &mut doc["snapshots"][site];
        let alias = record["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("bundler")
            .unwrap();
        record["dependencies"]["compiler"] = format!("bundler@{}", alias.as_str().unwrap()).into();
        let plugin = record["dependencies"]["plugin"]
            .as_str()
            .unwrap()
            .to_owned();
        let preset = format!("1.0.0(plugin@{plugin})");
        record["optionalDependencies"]["preset"] = preset.clone().into();
        doc["packages"]["preset@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-test"},"peerDependencies":{"plugin":"^1"}});
        doc["snapshots"][format!("preset@{preset}")] = json!({"dependencies":{"plugin":plugin}});
        (doc, manifest)
    };
    let result = migrate(make(BASE, BASE), make(NEW, "1.1.0"));
    let doc = result.project().unwrap();
    let site = doc["importers"]["website"]["dependencies"]["site"]["version"]
        .as_str()
        .unwrap();
    let site = &doc["snapshots"][format!("site@{site}")];
    let plugin = site["dependencies"]["plugin"].as_str().unwrap();
    let preset = site["optionalDependencies"]["preset"].as_str().unwrap();
    let loaded = &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["bundler"];
    assert_eq!(loaded, &format!("1.0.0(host@{NEW})"));
    assert_eq!(
        site["dependencies"]["compiler"],
        format!("bundler@{}", loaded.as_str().unwrap())
    );
    assert_eq!(
        doc["snapshots"][format!("preset@{preset}")]["dependencies"]["plugin"],
        plugin
    );
}

#[derive(Clone, Copy)]
enum Plugin {
    Flattened,
    Independent,
    Alias,
}

fn merge_branch(release: &str, host: &str, style: &str, plugin: Plugin) -> locksmith::Lockfile {
    let provider = |host: &str| format!("1.0.0(host@{host})");
    let site = format!("{release}(host@{host})(style@{style})");
    let theme = format!("1.0.0(style@{style})");
    let mut states = json!({
        format!("site@{site}"):{"dependencies":{"bundler":provider(host),"theme":theme},"transitivePeerDependencies":["host","style"]},
        format!("theme@{theme}"):{"dependencies":{"style":style}},format!("style@{style}"):{}
    });
    let own_host = if matches!(plugin, Plugin::Independent) {
        INDEPENDENT
    } else {
        host
    };
    for version in [host, own_host] {
        states[format!("bundler@{}", provider(version))] = json!({"dependencies":{"host":version}});
        states[format!("host@{version}")] = json!({});
    }
    let edges = &mut states[format!("site@{site}")]["dependencies"];
    let (peers, reference, deps) = if matches!(plugin, Plugin::Alias) {
        // The alias moves with host and still loads the same ordinary codec.
        let reference = format!("1.0.0(codec@{BASE})(host@{host})");
        edges["adapter"] = format!("plugin@{reference}").into();
        edges["codec"] = BASE.into();
        states["codec@1.0.0"] = json!({});
        (
            json!({"codec":"*","host":"*"}),
            reference,
            json!({"codec":BASE,"host":host}),
        )
    } else {
        // The plugin key prints the bundler release. The edge records its host.
        let reference = format!("1.0.0(bundler@{BASE})(host@{host})");
        edges["plugin"] = reference.clone().into();
        (
            json!({"bundler":"*","host":"*"}),
            reference,
            json!({"bundler":provider(own_host),"host":host}),
        )
    };
    states[format!("plugin@{reference}")] = json!({"dependencies":deps});
    let mut importers = json!({".":{},"website":{}});
    for (name, spec, pin) in [
        ("site", release, site.as_str()),
        ("host", host, host),
        ("style", style, style),
    ] {
        importers["website"]["dependencies"][name] = json!({"specifier":spec,"version":pin});
    }
    let mut doc = lock(importers, states).project().unwrap().clone();
    if !matches!(plugin, Plugin::Alias) {
        doc["settings"] = json!({"dedupePeers":true});
    }
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = peers;
    doc["packages"]["bundler@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"]["theme@1.0.0"]["peerDependencies"] = json!({"style":"*"});
    parse(doc)
}

fn merge_site(
    base: &locksmith::Lockfile,
    ours: &locksmith::Lockfile,
    theirs: &locksmith::Lockfile,
    flat: bool,
    style: &str,
) -> locksmith::Lockfile {
    use locksmith::{MergeContext, MergeTarget, merge};
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":flat})).unwrap();
    let manifests = std::collections::BTreeMap::from([
        (".".into(), json!({})),
        (
            "website".into(),
            json!({"dependencies":{"site":BASE,"style":style,"host":NEW}}),
        ),
    ]);
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &Default::default(),
        registry: None,
    };
    merge(base, ours, theirs, Some(&ctx)).unwrap()
}

#[test]
fn merging_a_sites_release_with_a_new_host_keeps_each_plugins_concrete_provider() {
    for plugin in [Plugin::Flattened, Plugin::Independent, Plugin::Alias] {
        let flat = !matches!(plugin, Plugin::Alias);
        let base = merge_branch("3.0.0", INDEPENDENT, "1.2.0", plugin);
        let ours = merge_branch(BASE, BASE, BASE, plugin);
        let theirs = merge_branch(NEW, NEW, "1.1.0", plugin);
        let out = merge_site(&base, &ours, &theirs, flat, BASE);
        let doc = out.project().unwrap();
        let roots = &doc["importers"]["website"]["dependencies"];
        assert_eq!(roots["style"]["version"], BASE);
        let site = roots["site"]["version"].as_str().unwrap();
        let edges = &doc["snapshots"][format!("site@{site}")]["dependencies"];
        assert_eq!(edges["bundler"], format!("1.0.0(host@{NEW})"));
        let key = edges["adapter"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("plugin@{}", edges["plugin"].as_str().unwrap()));
        let loaded = &doc["snapshots"][key]["dependencies"];
        assert_eq!(loaded["host"], NEW);
        match plugin {
            Plugin::Flattened => assert_eq!(loaded["bundler"], edges["bundler"]),
            Plugin::Independent => {
                assert_eq!(loaded["bundler"], format!("1.0.0(host@{INDEPENDENT})"))
            }
            Plugin::Alias => assert_eq!(loaded["codec"], edges["codec"]),
        }
    }
}
