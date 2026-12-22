use super::{ConvergeOptions, Lockfile, WorkspaceConfig, change, converge};
use locksmith::{RegistryMetadata, RegistryRequest, ValidateOptions};
use serde_json::{Value, json};

// pnpm 11.25.0 installed the editor with engine 1.0.0 on the baseline and
// 1.1.0 on the updated tool. Both installations use published iconv-lite tarballs.
const BASE: &str = include_str!("../../fixtures/rebound-ordinary-child/baseline.yaml");
const INSTALLED: &str = include_str!("../../fixtures/rebound-ordinary-child/installed.yaml");
const SEPARATE: &str = include_str!("../../fixtures/rebound-ordinary-child/separate-reader.yaml");
const NEW_EDITOR: &str = include_str!("../../fixtures/rebound-ordinary-child/new-editor.yaml");

fn reconcile(installed: &str, decoder: &str, registry: Option<&RegistryMetadata>) -> Lockfile {
    reconcile_with_hook(installed, decoder, registry, false)
}

fn reconcile_with_hook(
    installed: &str,
    decoder: &str,
    registry: Option<&RegistryMetadata>,
    read_package: bool,
) -> Lockfile {
    let baseline = Lockfile::parse(BASE).unwrap();
    let native = Lockfile::parse(installed).unwrap();
    let root = json!({"name":"fixture-root","version":"1.0.0","private":true});
    let editor = |tool| json!({"dependencies":{"tool":tool,"engine":"^1.0.0"}});
    let web = |decoder| json!({"dependencies":{"compat":"1.0.0","decoder":decoder}});
    let (old_editor, new_editor) = (editor("1.0.0"), editor("2.0.0"));
    let (old_web, new_web) = (web("1.0.0"), web(decoder));
    let changes = [
        change(".", &root, &root),
        change("apps/editor", &old_editor, &new_editor),
        change("apps/web", &old_web, &new_web),
    ];
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"packages":["apps/*"],"autoDedupe":false,"minimumReleaseAge":0}),
        &"11.25.0".parse().unwrap(),
    )
    .unwrap();
    let run = |input| {
        let options = ConvergeOptions {
            configuration: Some(&config),
            registry,
            ..Default::default()
        };
        if read_package {
            locksmith::converge_in_with_read_package(
                locksmith::FileRoots {
                    lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    home_dir: None,
                },
                &baseline,
                input,
                &changes,
                options,
            )
        } else {
            converge(&baseline, input, &changes, options)
        }
        .unwrap()
    };
    let first = run(&native);
    first
        .validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    assert!(first.documents_equal(&run(&first)));
    first
}

#[test]
fn a_rebound_editor_recovers_its_recorded_codec_in_the_first_pass() {
    let result = reconcile(INSTALLED, "1.0.0", None);
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["editor@1.0.0(engine@1.0.0)"]["dependencies"]["iconv-lite"],
        "0.7.2"
    );
    assert_eq!(
        snapshots["decoder@1.0.0"]["dependencies"]["iconv-lite"],
        "0.7.2"
    );
    assert!(snapshots.get("iconv-lite@0.7.3").is_none());
}

#[test]
fn an_independent_reader_keeps_its_newer_required_codec() {
    let result = reconcile(SEPARATE, "2.0.0", None);
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["editor@1.0.0(engine@1.0.0)"]["dependencies"]["iconv-lite"],
        "0.7.2"
    );
    assert_eq!(
        snapshots["decoder@2.0.0"]["dependencies"]["iconv-lite"],
        "0.7.3"
    );
}

#[test]
fn a_new_editor_release_uses_its_own_published_codec_range() {
    let records: Value = serde_json::from_str(include_str!(
        "../../fixtures/rebound-ordinary-child/publications.json"
    ))
    .unwrap();
    let mut registry = RegistryMetadata::default();
    for release in records["releases"].as_array().unwrap() {
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: release["name"].as_str().unwrap().into(),
                    version: release["version"].as_str().unwrap().into(),
                },
                release.clone(),
                records["registry"].as_str().unwrap(),
                false,
            )
            .unwrap();
    }
    let result = reconcile(NEW_EDITOR, "1.0.0", Some(&registry));
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["editor@2.0.0(engine@1.0.0)"]["dependencies"]["iconv-lite"],
        "0.7.3"
    );
    assert_eq!(
        snapshots["compat@1.0.0"]["dependencies"]["iconv-lite"],
        "0.7.2"
    );
}

#[test]
fn a_rebound_editor_cannot_publish_a_codec_the_hook_did_not_witness() {
    let result = reconcile_with_hook(INSTALLED, "1.0.0", None, true);
    let native = Lockfile::parse(INSTALLED).unwrap();
    assert!(result.documents_equal(&native));
}
