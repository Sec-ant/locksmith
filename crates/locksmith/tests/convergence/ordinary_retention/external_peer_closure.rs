use super::{INTEGRITY, change, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge};
use serde_json::{Value, json};

// pnpm shortens the cyclic loop→compiler peer while retaining the nested platform provider.
const COMPILER: &str = "1.0.0(loop@1.0.0)(platform@1.0.0(seed@1.0.0))(style@1.0.0)";
const LOADER: &str = "1.0.0(compiler@1.0.0)";

fn workspace(entry: &str, style: &str, internal: &str) -> (Lockfile, Value) {
    let deps = json!({"entry":entry,"loader":"1.0.0","analyzer":"1.0.0","compiler":"1.0.0","loop":"1.0.0","platform":"1.0.0","seed":"1.0.0"});
    let pin = |spec: &str, raw: &str| json!({"specifier":spec,"version":raw});
    let package = json!({"resolution":{"integrity":INTEGRITY}});
    let plugin = format!("1.0.0(style@{style})");
    let mut doc = json!({
      "lockfileVersion":"9.0","importers":{".":{"dependencies":{"entry":pin(entry,entry),"loader":pin("1.0.0",LOADER),"compiler":pin("1.0.0",COMPILER),"loop":pin("1.0.0","1.0.0(compiler@1.0.0)"),"platform":pin("1.0.0","1.0.0(seed@1.0.0)"),"seed":pin("1.0.0","1.0.0")}}},
      "packages":{"compiler@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"loop":"*","platform":"*","style":"1.0.0"}},
        "loop@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"compiler":"*"}},
        "platform@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"seed":"*"}},
        "loader@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"compiler":"*"}},
        "plugin@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"style":"*"}},
        "style@1.0.0":package,format!("style@{style}"):package,"seed@1.0.0":package,
        "nested@1.0.0":package,format!("leaf@{internal}"):package,format!("entry@{entry}"):package},
      "snapshots":{
        format!("entry@{entry}"):{"dependencies":{"loader":LOADER}},
        format!("loader@{LOADER}"):{"dependencies":{"compiler":COMPILER,"style":style,"plugin":plugin}},
        format!("plugin@{plugin}"):{"dependencies":{"style":style}},
        format!("compiler@{COMPILER}"):{"dependencies":{"loop":"1.0.0(compiler@1.0.0)","platform":"1.0.0(seed@1.0.0)","style":"1.0.0","nested":"1.0.0"}},
        "loop@1.0.0(compiler@1.0.0)":{"dependencies":{"compiler":COMPILER}},
        "platform@1.0.0(seed@1.0.0)":{"dependencies":{"seed":"1.0.0"}},
        "seed@1.0.0":{},"style@1.0.0":{},format!("style@{style}"):{},
        "nested@1.0.0":{"dependencies":{"leaf":internal}},format!("leaf@{internal}"):{}
      }
    });
    doc["packages"]["analyzer@1.0.0"] = doc["packages"]["loader@1.0.0"].clone();
    doc["snapshots"][format!("analyzer@{LOADER}")] =
        doc["snapshots"][format!("loader@{LOADER}")].clone();
    doc["snapshots"][format!("entry@{entry}")]["dependencies"]["analyzer"] = LOADER.into();
    doc["importers"]["."]["dependencies"]["analyzer"] = pin("1.0.0", LOADER);
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    (parse(doc), json!({"dependencies":deps}))
}

#[test]
fn an_external_compiler_keeps_its_complete_locked_subtree_while_the_loader_restores_its_own_style_group()
 {
    let (base, before) = workspace("1.0.0", "1.0.0", "1.0.0");
    let cfg = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&cfg),
        ..Default::default()
    };
    for (leaf, reusable) in [("1.0.0", true), ("1.1.0", false)] {
        let (candidate, after) = workspace("2.0.0", "1.1.0", leaf);
        let updates = [change(".", &before, &after)];
        let result = converge(&base, &candidate, &updates, options);
        let callers = [format!("loader@{LOADER}"), format!("analyzer@{LOADER}")];
        if reusable {
            let out = result.unwrap();
            for caller in callers {
                let body = &out.project().unwrap()["snapshots"][&caller];
                assert_eq!(body, &base.project().unwrap()["snapshots"][&caller]);
                assert_eq!(body["dependencies"]["compiler"], COMPILER);
            }
            assert!(
                converge(&base, &out, &updates, options)
                    .unwrap()
                    .documents_equal(&out)
            );
        } else {
            let Err(LockfileError::Conflicts(rows)) = result else {
                panic!("both callers depend on the changed compiler subtree");
            };
            for caller in callers {
                assert!(rows.iter().any(|r| r.path == ["snapshots", &caller]));
            }
        }
    }
}

#[test]
fn a_v13_external_compiler_witness_includes_its_peer_declaration() {
    let make = |entry: &str, compiler_range: &str| {
        let manifest = json!({"dependencies":{"entry":entry,"loader":"1.0.0","compiler":"1.0.0","style":"1.0.0"}});
        let artifact = json!({"integrity":INTEGRITY});
        let doc = json!({
            "lockfileVersion":"13.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":manifest},
            "packages":{
                format!("entry@{entry}"):{"integrity":INTEGRITY,"dependencies":{"loader":"1.0.0"}},
                "loader@1.0.0":{"integrity":INTEGRITY,"dependencies":{"plugin":"1.0.0","style":entry},
                    "peerDependencies":{"compiler":{"specifier":"*","version":"1.0.0"}}},
                "plugin@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"style":{"specifier":"*","version":entry}}},
                "compiler@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"style":{"specifier":compiler_range,"version":"1.0.0"}}},
                "style@1.0.0":artifact,format!("style@{entry}"):artifact
            }
        });
        (parse(doc), manifest)
    };
    let (base, before) = make("1.0.0", "^2");
    let root = &base.project().unwrap()["importers"]["."]["dependencies"]["loader"]["version"];
    let loader = format!("loader@{}", root.as_str().unwrap());
    for (range, unchanged) in [("^2", true), ("^1", false)] {
        let (installed, after) = make("2.0.0", range);
        let out = converge(
            &base,
            &installed,
            &[change(".", &before, &after)],
            Default::default(),
        );
        if unchanged {
            assert_eq!(
                out.unwrap().project().unwrap()["snapshots"][&loader],
                base.project().unwrap()["snapshots"][&loader]
            );
        } else {
            assert!(
                matches!(out, Err(LockfileError::Conflicts(rows)) if rows.iter().any(|r| {
                    r.kind == locksmith::ConflictKind::SharedDependency && r.path == ["snapshots", &loader]
                }))
            );
        }
    }
}
