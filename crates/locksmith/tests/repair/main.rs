mod generated_recovery;
mod injected_compact;
mod parent_and_registry_evidence;
mod peer_and_patch_recovery;
mod pinned_declarations;
mod source_edits;
mod workspace_attestation;

use locksmith::{Lockfile, LockfileError, RepairContext, Value, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

const LOCK: &str = r#"# application
lockfileVersion: '9.0'

catalogs:
  default:
    chosen:
      specifier: ^1.0.0
      version: 1.0.0

importers:

  .:
    dependencies:
      chosen:
        specifier: 'catalog:'
        version: 1.0.1
      stable:
        specifier: ^2.0.0
        version: 2.0.2

packages:

  chosen@1.0.0:
    resolution: {integrity: sha512-a}

  chosen@1.0.1:
    resolution: {integrity: sha512-b}

  stable@2.0.2:
    resolution: {integrity: sha512-c}

snapshots:

  chosen@1.0.0: {}

  chosen@1.0.1: {}

  stable@2.0.2: {}
"#;

fn run(text: &str, range: &str, parent: Option<&Lockfile>) -> Result<String, LockfileError> {
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"chosen":"catalog:","stable":"^2.0.0"}}),
    )]);
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"chosen":range}})).unwrap();
    let parents = parent.into_iter().map(|p| (p, &config)).collect::<Vec<_>>();
    repair(
        text,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &parents,
            registry: None,
            no_orphans: false,
        },
    )?
    .to_yaml(locksmith::FormatOptions::default())
}

const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn publication(
    registry: &mut locksmith::RegistryMetadata,
    (name, version): (&str, &str),
    declarations: Value,
) {
    let mut raw = json!({"name":name,"version":version,"dist":{"integrity":INTEGRITY,"tarball":format!("https://registry.example/{name}/-/{name}-{version}.tgz")}});
    raw.as_object_mut()
        .unwrap()
        .extend(declarations.as_object().unwrap().clone());
    registry
        .insert(
            &locksmith::RegistryRequest::Manifest {
                name: name.into(),
                version: version.into(),
            },
            raw,
            "https://registry.example/",
            false,
        )
        .unwrap();
}
