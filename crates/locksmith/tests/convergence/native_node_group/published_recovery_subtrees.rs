use super::change;
use locksmith::{
    ConvergeOptions, Lockfile, LockfileError, RegistryMetadata, RegistryRequest, ValidateOptions,
    WorkspaceConfig, converge,
};
use serde_json::Value;

// pnpm 12.30.1 generated these locks from the same registry. In the third
// installation only wire-format, a dependency of adapter, gains a release.
const BASE: &str = include_str!("published_recovery_subtrees/baseline.yaml");
const INSTALLED: &str = include_str!("published_recovery_subtrees/installed.yaml");
const UPDATED_GRANDCHILD: &str =
    include_str!("published_recovery_subtrees/updated-grandchild.yaml");

fn publications(omit: Option<&str>) -> RegistryMetadata {
    let data: Value =
        serde_json::from_str(include_str!("published_recovery_subtrees/registry.json")).unwrap();
    let mut registry = RegistryMetadata::default();
    for manifest in data["manifests"].as_array().unwrap() {
        let name = manifest["name"].as_str().unwrap();
        if Some(name) != omit {
            registry
                .insert(
                    &RegistryRequest::Manifest {
                        name: name.into(),
                        version: manifest["version"].as_str().unwrap().into(),
                    },
                    manifest.clone(),
                    data["registry"].as_str().unwrap(),
                    false,
                )
                .unwrap();
        }
    }
    registry
}

fn recover(
    installed: &Lockfile,
    registry: &RegistryMetadata,
    no_orphans: bool,
) -> Result<Lockfile, LockfileError> {
    let project: Value =
        serde_json::from_str(include_str!("published_recovery_subtrees/workspace.json")).unwrap();
    let config = WorkspaceConfig::from_pnpm(&project["configuration"]).unwrap();
    let before = &project["manifests"];
    let mut after = before.clone();
    after["service"]["dependencies"]["suite"] = "2.0.0".into();
    let changes: Vec<_> = before
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, old)| change(id, old, &after[id]))
        .collect();
    converge(
        &Lockfile::parse(BASE).unwrap(),
        installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            registry: Some(registry),
            no_orphans,
            ..Default::default()
        },
    )
}

#[test]
fn published_ordinary_and_optional_readers_recover_one_complete_historical_subtree() {
    let installed = Lockfile::parse(INSTALLED).unwrap();
    let registry = publications(None);
    for no_orphans in [false, true] {
        let result = recover(&installed, &registry, no_orphans).unwrap();
        let doc = result.project().unwrap();
        let snapshots = &doc["snapshots"];
        for (reader, group) in [
            ("first-reader@1.0.0", "dependencies"),
            ("second-reader@1.0.0", "optionalDependencies"),
        ] {
            assert_eq!(snapshots[reader][group]["ordinary-child"], "1.0.0");
        }
        assert_eq!(
            snapshots["ordinary-child@1.0.0"]["dependencies"]["adapter"],
            "1.0.0"
        );
        assert_eq!(
            snapshots["adapter@1.0.0"]["dependencies"]["wire-format"],
            "1.0.0"
        );
        assert!(snapshots.get("ordinary-child@1.1.0").is_none());
        assert_eq!(
            snapshots["driver@1.0.0"],
            installed.project().unwrap()["snapshots"]["driver@1.0.0"]
        );

        let wire: Value =
            serde_saphyr::from_str(&result.to_yaml(Default::default()).unwrap()).unwrap();
        let forwarded = &wire["packages"]["peer-wrapper@1.0.0"]["peerDependencies"]["plugin-token"];
        let external = &wire["projects"]["observer"]["dependencies"]["plugin-token"]["version"];
        assert_eq!(forwarded["below"], true);
        assert_eq!(external, "1.1.0");
        assert_eq!(&forwarded["version"], external);
        assert_eq!(
            &snapshots["ordinary-token-reader@1.0.0"]["dependencies"]["plugin-token"],
            external
        );
        result
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
    }
}

#[test]
fn a_shared_direct_child_with_a_changed_grandchild_keeps_both_installed_reader_pins() {
    let installed = Lockfile::parse(UPDATED_GRANDCHILD).unwrap();
    let result = recover(&installed, &publications(None), true).unwrap();
    assert!(result.documents_equal(&installed));
}

#[test]
fn an_optional_reader_and_its_historical_target_each_require_their_own_publication() {
    let installed = Lockfile::parse(INSTALLED).unwrap();
    for missing in ["second-reader", "ordinary-child"] {
        let error = recover(&installed, &publications(Some(missing)), true).unwrap_err();
        assert!(matches!(error,
            LockfileError::ResolutionRequired { request: Some(request), .. }
                if *request == (RegistryRequest::Manifest { name: missing.into(), version: "1.0.0".into() })
        ));
    }
}
