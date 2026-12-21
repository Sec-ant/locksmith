use super::{Source, manifests, run_sources};
use locksmith::{Lockfile, Value, WorkspaceConfig};
use serde_json::json;

fn source(text: &str) -> Source {
    let lock = Lockfile::parse(text).unwrap();
    let workspace = manifests(lock.project().unwrap(), ">=24.0.0");
    (lock, workspace)
}

fn active_version<'a>(doc: &'a Value, id: &str, root: &str) -> &'a str {
    doc["importers"][id]["dependencies"][root]["version"]
        .as_str()
        .unwrap()
}

#[test]
fn native_hashed_and_compact_locks_restore_the_same_installed_utility() {
    // Stock pnpm produced and froze both source locks in each format.
    for (base, native, version, format) in [
        (
            include_str!("../../fixtures/adopted-ordinary/hashed-B.yaml"),
            include_str!("../../fixtures/adopted-ordinary/hashed-C.yaml"),
            "12.3.4",
            json!({"peersSuffixMaxLength":1}),
        ),
        (
            include_str!("../../fixtures/adopted-ordinary/v13-B.yaml"),
            include_str!("../../fixtures/adopted-ordinary/v13-C.yaml"),
            "12.30.1",
            json!({"autoDedupe":false,"dedupePeers":true,"lockfile":{"format":"v13"}}),
        ),
    ] {
        let old = source(base);
        let original = old.0.project().unwrap();
        let old_tool = active_version(original, "packages/cli", "other-tool");
        let retained =
            original["snapshots"][format!("other-tool@{old_tool}")]["dependencies"]["utility"]
                .clone();
        let mut settings =
            json!({"packages":["packages/*"],"strictPeerDependencies":false,"minimumReleaseAge":0});
        settings
            .as_object_mut()
            .unwrap()
            .extend(format.as_object().unwrap().clone());
        let cfg = WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let result = run_sources(old, source(native), &cfg).unwrap();
        let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        assert!(parsed.documents_equal(&result));
        let d = parsed.project().unwrap();
        let utility = &d["importers"]["packages/config"]["devDependencies"]["utility"]["version"];
        let plugin = active_version(d, "packages/config", "plugin");
        assert_eq!(active_version(d, "packages/cli", "plugin"), plugin);
        assert_eq!(
            &d["snapshots"][format!("plugin@{plugin}")]["dependencies"]["utility"],
            utility
        );
        let other = active_version(d, "packages/cli", "other-tool");
        assert_eq!(
            &d["snapshots"][format!("other-tool@{other}")]["dependencies"]["utility"],
            &retained
        );
        assert_ne!(utility, &retained);
    }
}

#[test]
fn adopting_a_shared_plugin_checks_the_allowed_version_of_its_childs_other_peer() {
    let base = include_str!("../../fixtures/adopted-ordinary/renderer-B.yaml");
    let installed = include_str!("../../fixtures/adopted-ordinary/renderer-C.yaml");
    let reconcile = |allowed: &str| {
        let settings = json!({
            "packages": ["packages/*"],
            "lockfile": {"format":"v13"},
            "autoDedupe": false,
            "dedupePeers": true,
            "peerDependencyRules": {"allowedVersions":{"utility@1.1.0>renderer": allowed}}
        });
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.30.1".parse().unwrap()).unwrap();
        run_sources(source(base), source(installed), &cfg)
    };

    let result = reconcile("^2").unwrap();
    let d = result.project().unwrap();
    let config = "packages/config";
    let plugin = format!("plugin@{}", active_version(d, config, "plugin"));
    let utility = d["importers"][config]["devDependencies"]["utility"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(d["snapshots"][&plugin]["dependencies"]["utility"], utility);
    assert_eq!(
        d["snapshots"][format!("utility@{utility}")]["dependencies"]["renderer"],
        active_version(d, config, "renderer")
    );

    let Err(locksmith::LockfileError::Conflicts(conflicts)) = reconcile("^3") else {
        panic!("the rule excludes the installed renderer");
    };
    assert!(conflicts.iter().any(|c| c.path == ["snapshots", &plugin]));
}
