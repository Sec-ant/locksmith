use super::{BASE, NEW, json, lock, merge_site, parse};
use locksmith::Lockfile;

fn site(host: &str, style: &str, release: &str) -> Lockfile {
    let bundler = |h: &str| format!("1.0.0(host@{h})");
    let plugin = |h: &str| format!("1.0.0(bundler@{})(style@{style})", bundler(h));
    let left = format!("1.0.0(style@{style})");
    let right = format!("1.0.0(host@{host})(style@{style})");
    let site = format!("{release}(host@{host})(style@{style})");
    let mut states = json!({
        format!("site@{site}"):{"dependencies":{"left":left,"right":right},"transitivePeerDependencies":["host","style"]},
        format!("left@{left}"):{"dependencies":{"host":NEW,"bundler":bundler(NEW),"plugin":plugin(NEW)},"transitivePeerDependencies":["style"]},
        format!("right@{right}"):{"dependencies":{"bundler":bundler(host),"plugin":plugin(host)},"transitivePeerDependencies":["host","style"]},
        format!("style@{style}"):{}
    });
    for (host, ink) in [
        (NEW, BASE),
        (host, if host == NEW { BASE } else { "1.1.0" }),
    ] {
        states[format!("bundler@{}", bundler(host))] = json!({"dependencies":{"host":host}});
        states[format!("plugin@{}", plugin(host))] =
            json!({"dependencies":{"bundler":bundler(host),"style":style,"ink":ink}});
        states[format!("host@{host}")] = json!({});
        states[format!("ink@{ink}")] = json!({});
    }
    let mut importers = json!({".":{},"website":{}});
    for (name, spec, pin) in [
        ("site", release, site.as_str()),
        ("host", host, host),
        ("style", style, style),
    ] {
        importers["website"]["dependencies"][name] = json!({"specifier":spec,"version":pin});
    }
    let mut doc = lock(importers, states).project().unwrap().clone();
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"bundler":"*","style":"*"});
    doc["packages"]["bundler@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    parse(doc)
}

#[test]
fn reusing_the_same_plugin_key_cannot_replace_an_independently_installed_ordinary_child() {
    let base = site("3.0.0", "3.0.0", "3.0.0");
    let ours = site(BASE, BASE, BASE);
    let theirs = site(NEW, NEW, NEW);
    let out = merge_site(&base, &ours, &theirs, false, NEW);
    let doc = out.project().unwrap();
    let site = doc["importers"]["website"]["dependencies"]["site"]["version"]
        .as_str()
        .unwrap();
    let branches = &doc["snapshots"][format!("site@{site}")]["dependencies"];
    // Both branches now supply the same bundler. Sharing the plugin record
    // would replace one of the two ordinary ink releases recorded by this site.
    for (name, ink) in [("left", BASE), ("right", "1.1.0")] {
        let branch = branches[name].as_str().unwrap();
        let deps = &doc["snapshots"][format!("{name}@{branch}")]["dependencies"];
        assert_eq!(deps["bundler"], format!("1.0.0(host@{NEW})"));
        let plugin = deps["plugin"].as_str().unwrap();
        let own = &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"];
        assert_eq!(own["ink"], ink);
        assert_eq!(own["style"], NEW);
    }
}
