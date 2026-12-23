use super::{INTEGRITY, change, document, parse};
use locksmith::converge;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Forwarded,
    Removed,
    Available,
    WorkspaceAlias,
    NewForwarder,
    Direct,
}

#[test]
fn restoring_a_local_group_preserves_the_source_of_each_unbound_optional_peer() {
    let manifest = |v: &str| json!({"dependencies":{"entry":v}});
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let workspace = |updated: bool, signal: Signal| {
        let entry = if updated { "2.0.0" } else { "1.0.0" };
        let host = if updated { "1.1.0" } else { "1.0.0" };
        let mut doc = document("1.0.0", "1.0.0", host, false);
        let publication = json!({"resolution":{"integrity":INTEGRITY}});
        doc["importers"]["."]["dependencies"] =
            json!({"entry":{"specifier":entry,"version":entry}});
        doc["packages"][format!("entry@{entry}")] = publication.clone();
        doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
        let logger = if updated { "1.1.0" } else { "1.0.0" };
        doc["packages"][format!("logger@{logger}")] = publication.clone();
        doc["snapshots"][format!("logger@{logger}")] = json!({});
        let exposes = updated != (signal == Signal::Removed);
        if exposes {
            let meta = &mut doc["packages"][format!("logger@{logger}")];
            meta["peerDependencies"] = json!({"signal":"^1"});
            meta["peerDependenciesMeta"] = json!({"signal":{"optional":true}});
            doc["snapshots"]["parent@1.0.0"]["transitivePeerDependencies"] = json!(["signal"]);
        }
        if signal == Signal::Direct {
            doc["snapshots"]["parent@1.0.0"]["dependencies"]["logger"] = logger.into();
        } else {
            let forwarder = if updated && signal == Signal::NewForwarder {
                "1.1.0"
            } else {
                "1.0.0"
            };
            doc["snapshots"]["parent@1.0.0"]["dependencies"]["forwarder"] = forwarder.into();
            doc["packages"][format!("forwarder@{forwarder}")] = publication.clone();
            let body = &mut doc["snapshots"][format!("forwarder@{forwarder}")];
            *body = json!({"dependencies":{"logger":logger}});
            if exposes {
                body["transitivePeerDependencies"] = json!(["signal"]);
            }
        }
        if signal == Signal::Available {
            doc["importers"]["tools"] =
                json!({"dependencies":{"signal":{"specifier":"^1","version":"1.0.0"}}});
            doc["packages"]["signal@1.0.0"] = publication;
            doc["snapshots"]["signal@1.0.0"] = json!({});
        }
        if signal == Signal::WorkspaceAlias {
            doc["importers"]["tools"] = json!({"dependencies":{
                "local-signal":{"specifier":"workspace:signal@*","version":"link:../signal"}
            }});
            doc["importers"]["signal"] = json!({});
        }
        parse(doc)
    };
    for signal in [
        Signal::Forwarded,
        Signal::Removed,
        Signal::Available,
        Signal::WorkspaceAlias,
        Signal::NewForwarder,
        Signal::Direct,
    ] {
        let base = workspace(false, signal);
        let installed = workspace(true, signal);
        let result = converge(&base, &installed, &changes, Default::default()).unwrap();
        let group = &result.project().unwrap()["snapshots"]["parent@1.0.0"];
        let host = if signal == Signal::Forwarded {
            "1.0.0"
        } else {
            "1.1.0"
        };
        assert_eq!(group["dependencies"]["host"], host);
        assert_eq!(
            group["dependencies"]["adapter"],
            format!("1.0.0(host@{host})")
        );
        assert!(
            converge(&base, &result, &changes, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}
