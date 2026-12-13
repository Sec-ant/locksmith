//! Compare a v13 merge with a fresh resolution, then install the merged
//! bytes in a new workspace so a stale node_modules cannot mask bad pins.
use super::{
    generated_installs::{native_install, with_registry},
    pnpm_version,
};
use locksmith::{FormatOptions, ValidateOptions, merge};
use serde_json::json;
use std::fs;

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn merge_v13_and_install_two_distinct_peer_providers() {
    let version = pnpm_version();
    if (version.major(), version.minor()) < (12, 19) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"host","version":"2.0.0"}),
            json!({"name":"plugin","version":"1.0.0","peerDependencies":{"host":"*"}}),
        ],
        root,
        |registry| {
            let workspace = |dir: &str, projects: &[&str]| {
                let path = root.join(dir);
                fs::create_dir_all(&path).unwrap();
                let mut settings =
                    json!({"registry":registry,"minimumReleaseAge":0,"packages":["apps/*"]});
                if version.major() == 12 {
                    settings["lockfile"] = json!({"format":"v13"});
                }
                fs::write(
                    path.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                fs::write(
                    path.join("package.json"),
                    r#"{"name":"root","private":true}"#,
                )
                .unwrap();
                for app in projects {
                    let manifest = json!({"name":format!("app-{app}"),"private":true,"dependencies":{"host":format!("{app}.0.0"),"plugin":"1.0.0"}});
                    let app = path.join("apps").join(app);
                    fs::create_dir_all(&app).unwrap();
                    fs::write(app.join("package.json"), manifest.to_string()).unwrap();
                }
                path
            };
            let base = native_install(&workspace("base", &[]), &store, registry, false);
            let left = native_install(&workspace("left", &["1"]), &store, registry, false);
            let right = native_install(&workspace("right", &["2"]), &store, registry, false);
            let expected = workspace("expected", &["1", "2"]);
            let expected_graph = native_install(&expected, &store, registry, false);
            let result = merge(&base, &left, &right, None).unwrap();
            assert_eq!(result.project().unwrap()["lockfileVersion"], "13.0");
            let text = result
                .to_yaml(FormatOptions {
                    canonical: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(result.project(), expected_graph.project());
            // 12.19 inlined small peer maps. Newer versions expand them.
            if (version.major(), version.minor()) >= (12, 20) {
                assert_eq!(
                    text,
                    fs::read_to_string(expected.join("pnpm-lock.yaml")).unwrap()
                );
            }
            let fresh = workspace("fresh", &["1", "2"]);
            let lockfile = fresh.join("pnpm-lock.yaml");
            fs::write(&lockfile, &text).unwrap();
            let installed = native_install(&fresh, &store, registry, true);
            installed
                .validate(ValidateOptions {
                    canonical: true,
                    no_orphans: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(text, fs::read_to_string(&lockfile).unwrap());
            for app in ["1", "2"] {
                let plugin = fresh
                    .join("apps")
                    .join(app)
                    .join("node_modules/plugin")
                    .canonicalize()
                    .unwrap();
                let host = plugin.parent().unwrap().join("host/package.json");
                let manifest: serde_json::Value =
                    serde_json::from_str(&fs::read_to_string(host).unwrap()).unwrap();
                assert_eq!(manifest["version"], format!("{app}.0.0"));
            }
        },
    )
}
