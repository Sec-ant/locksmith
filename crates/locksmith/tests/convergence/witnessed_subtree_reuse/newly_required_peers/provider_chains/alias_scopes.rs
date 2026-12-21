use super::{ADDED, BASE, edges, json, root};
use crate::witnessed_subtree_reuse::installed_locks;
use locksmith::Lockfile;

fn installation(added: bool, forwarded: bool) -> Lockfile {
    let plugin_range = "^1 || ^2";
    let alias = json!({"plugin":{"specifier":"npm:actual@*","version":"actual@1.0.0"}});
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":true,"autoInstallPeers":true},
        "projects":{".":{},"feature":{},"guard":{"dependencies":{"host":"9.0.0","plugin":"npm:actual@1.0.0"}},
            "stable":{"dependencies":{"host":BASE,"plugin":BASE,"renderer":BASE,"palette":"4.0.0"}}},
        "packages":{"actual@1.0.0":{},"palette@4.0.0":{},
            "plugin@1.0.0":{"peerDependencies":{"host":{"specifier":plugin_range,"version":BASE}}},
            "host@1.0.0":{"peerDependencies":{"renderer":{"specifier":"^1","version":BASE}}},
            "renderer@1.0.0":{"peerDependencies":{"palette":{"specifier":"*","version":"4.0.0"}}},
            "host@9.0.0":{"peerDependencies":alias}}
    });
    if forwarded {
        doc["packages"]["host@9.0.0"] = json!({"dependencies":{"forwarder":BASE},
            "peerDependencies":{"plugin":{"version":"actual@1.0.0","below":true}}});
        doc["packages"]["forwarder@1.0.0"] = json!({"peerDependencies":alias});
    }
    if added {
        doc["projects"]["feature"]["dependencies"] =
            json!({"plugin":{"specifier":BASE,"version":BASE,"with":{"host":ADDED}}});
        doc["packages"]["host@2.0.0"] =
            json!({"peerDependencies":{"renderer":{"specifier":"^2","version":ADDED}}});
        doc["packages"]["renderer@2.0.0"] = json!({});
        doc["packages"]["plugin@1.0.0"] = json!({"peerDependencies":{"host":plugin_range},"snapshots":[
            {"peerDependencies":{"host":{"version":BASE}}},
            {"peerDependencies":{"host":{"version":ADDED}}}
        ]});
    }
    for (name, pkg) in doc["packages"].as_object_mut().unwrap() {
        pkg["integrity"] = format!("sha512-{name}").into();
    }
    Lockfile::parse(&doc.to_string()).unwrap()
}

#[test]
fn a_v13_host_alias_keeps_its_actual_package_and_the_features_recorded_host_selector() {
    for forwarded in [false, true] {
        let target = installation(false, forwarded);
        let input = installation(true, forwarded);
        let out = installed_locks(&target, &input, &["feature"]);
        let doc = out.project().unwrap();
        let host = edges(doc, "host", root(doc, "guard", "host"));
        let receiver = if forwarded {
            edges(doc, "forwarder", host["forwarder"].as_str().unwrap())
        } else {
            host
        };
        // Both v13 wires select the same actual@1 package for the guard's plugin alias.
        assert_eq!(receiver["plugin"], root(doc, "guard", "plugin"));
        assert_eq!(receiver["plugin"], "actual@1.0.0");
        let installed = root(input.project().unwrap(), "feature", "plugin");
        let selected = root(doc, "feature", "plugin");
        if forwarded {
            // The guard's below alias and the feature's real plugin have
            // different owners. Preserve the complete incoming host selector.
            assert_eq!(selected, installed);
        } else {
            assert_eq!(selected, root(doc, "stable", "plugin"));
        }
    }
}
