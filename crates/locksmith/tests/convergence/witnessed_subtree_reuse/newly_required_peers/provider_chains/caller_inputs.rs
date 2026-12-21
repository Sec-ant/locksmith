// These lock documents and workspace settings are supplied directly by a Rust API caller.
use super::{ADDED, BASE, edges, feature_host, json, pin};
use crate::witnessed_subtree_reuse::newly_required_peers::workspace;
use crate::witnessed_subtree_reuse::{installed_graph, manifest};
use locksmith::{Lockfile, MergeContext, MergeTarget, ValidateOptions, WorkspaceConfig, merge};
use serde_json::Value;
use std::collections::BTreeMap;

#[test]
fn an_unresolved_catalog_override_cannot_authorize_an_automatic_host_replacement() {
    // The lock records the outer entry's value. The merge caller can supply
    // the corresponding inner entry or leave that effective range unresolved.
    for resolved in [true, false] {
        let mut settings = json!({"overrides":{"plugin>host":"catalog:outer"},
            "catalogs":{"outer":{"host":"catalog:inner"}}});
        if resolved {
            settings["catalogs"]["inner"] = json!({"host":"*"});
        }
        let cfg = WorkspaceConfig::from_pnpm(&settings).unwrap();
        let graph = |added| {
            let mut doc = workspace(added, None, false, false);
            doc["overrides"] = json!({"plugin>host":"catalog:inner"});
            Lockfile::parse(&doc.to_string()).unwrap()
        };
        let target = graph(false);
        let input = graph(true);
        let donor = input.project().unwrap();
        let manifests = donor["importers"]
            .as_object()
            .unwrap()
            .keys()
            .map(|id| (id.clone(), manifest(donor, id)))
            .collect::<BTreeMap<_, _>>();
        let context = MergeContext {
            target: MergeTarget::Ours,
            configuration: &cfg,
            configurations: [&cfg; 3],
            manifests: &manifests,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let out = merge(&target, &target, &input, Some(&context)).unwrap();
        out.validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
        let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
        assert!(parsed.documents_equal(&out));
        let doc = parsed.project().unwrap();
        let receiver = feature_host(doc);
        let expected = if resolved { BASE } else { ADDED };
        assert_eq!(receiver.split('(').next(), Some(expected));
        assert!(
            merge(&target, &target, &parsed, Some(&context))
                .unwrap()
                .documents_equal(&parsed)
        );
    }
}

#[test]
fn an_ordinary_artifact_key_stays_reachable_when_a_registry_host_is_reused() {
    for locator in [
        "https://example.test/releases/asset.tgz",
        "file:vendor/asset.tgz",
    ] {
        let graph = |added| {
            let mut doc = workspace(added, None, false, false);
            doc["importers"]["assets"]["dependencies"]["viewer"] = pin(BASE, BASE);
            doc["packages"]["viewer@1.0.0"] = json!({"resolution":{"integrity":"sha512-viewer"}});
            doc["snapshots"]["viewer@1.0.0"] = json!({"dependencies":{"host":locator}});
            doc["packages"][locator] =
                json!({"resolution":{"tarball":locator,"integrity":"sha512-asset"}});
            doc["snapshots"][locator] = json!({});
            doc
        };
        let base = graph(false);
        let input = graph(true);
        let out = installed_graph(&base, &input);
        let doc = out.project().unwrap();
        assert_eq!(feature_host(doc), super::root(doc, "stable", "host"));
        assert_eq!(
            edges(doc, "viewer", super::root(doc, "assets", "viewer"))["host"],
            locator
        );
        assert_eq!(doc["packages"][locator], input["packages"][locator]);
        assert!(doc["snapshots"].get(locator).is_some_and(Value::is_object));
    }
}
