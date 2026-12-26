//! Exercise histories that end at the same declarations, then change an
//! unrelated project after the selected graph has been installed.
use super::{
    cfg,
    generated_installs::{native_install, with_registry},
    pnpm_version,
};
use locksmith::{ConvergeOptions, ConvergeStrategy, Convergence, FormatOptions, ManifestChange};
use serde_json::json;
use std::{fs, process::Command};

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn independent_updates_and_an_unrelated_install_preserve_the_selected_peer_context() {
    let version = pnpm_version();
    if (version.major(), version.minor()) < (12, 30) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"host","version":"0.9.0"}),
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"host","version":"1.1.0"}),
            json!({"name":"plugin","version":"1.0.0","peerDependencies":{"host":"*"}}),
            json!({"name":"wrapper","version":"1.0.0","dependencies":{"plugin":"1.0.0"}}),
            json!({"name":"other","version":"1.0.0"}),
            json!({"name":"other","version":"2.0.0"}),
            json!({"name":"extra","version":"1.0.0"}),
        ],
        root,
        |registry| {
            for format in ["v9", "v13"] {
                let dir = root.join(format);
                let settings = json!({"packages":["apps/*"],"registry":registry,"minimumReleaseAge":0,"lockfile":{"format":format}});
                fs::create_dir_all(&dir).unwrap();
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                fs::write(
                    dir.join("package.json"),
                    r#"{"name":"root","private":true}"#,
                )
                .unwrap();
                let config = cfg(&settings);
                let opts = ConvergeOptions {
                    baseline_configuration: Some(&config),
                    configuration: Some(&config),
                    no_orphans: true,
                    ..Default::default()
                };
                let write = |id: &str, deps: serde_json::Value| {
                    let path = dir.join(id);
                    fs::create_dir_all(&path).unwrap();
                    let v = json!({"name":id.replace('/',"-"),"private":true,"dependencies":deps});
                    fs::write(path.join("package.json"), v.to_string()).unwrap();
                    v
                };
                let app = |id: &str, host: &str| write(id, json!({"host":host,"wrapper":"1.0.0"}));
                let a = |host: &str| app("apps/a", host);
                let d = |other: &str| write("apps/d", json!({"other":other}));
                let lock = dir.join("pnpm-lock.yaml");
                let before = a("0.9.0");
                let prior = d("1.0.0");
                app("apps/b", "1.0.0");
                app("apps/c", "1.1.0");
                let install = |frozen| native_install(&dir, &store, registry, frozen);
                let base = install(false);
                let original = fs::read(&lock).unwrap();
                let mut expected = None;
                for (first_host, first_other) in [
                    ("1.0.0", "1.0.0"),
                    ("0.9.0", "2.0.0"),
                    ("1.1.0", "2.0.0"),
                    ("0.9.0", "1.0.0"),
                ] {
                    fs::write(&lock, &original).unwrap();
                    a(first_host);
                    d(first_other);
                    install(false);
                    let after = a("^1.0.0");
                    let next = d("2.0.0");
                    let candidate = install(false);
                    let edits = [
                        ManifestChange {
                            importer: "apps/a",
                            before: Some(&before),
                            after: Some(&after),
                        },
                        ManifestChange {
                            importer: "apps/d",
                            before: Some(&prior),
                            after: Some(&next),
                        },
                    ];
                    let plan = Convergence::new(&base, &candidate, &edits, opts)
                        .strategy(ConvergeStrategy::Stable)
                        .plan()
                        .unwrap();
                    let yaml = plan.lockfile.to_yaml(FormatOptions::default()).unwrap();
                    assert_eq!(expected.get_or_insert_with(|| yaml.clone()), &yaml);
                    fs::write(&lock, &yaml).unwrap();
                    install(true);
                    let output=Command::new("node").current_dir(&dir).args(["-e",r#"
                    const {createRequire} = require('node:module');
                    const assert = require('node:assert/strict');
                    for (const [id,expected] of [['a','1.1.0'],['b','1.0.0'],['c','1.1.0']]) {
                        const app=createRequire(process.cwd()+'/apps/'+id+'/package.json');
                        const wrapper=createRequire(app.resolve('wrapper/package.json'));
                        const plugin=createRequire(wrapper.resolve('plugin/package.json'));
                        assert.equal(app('host/package.json').version,expected);
                        assert.equal(app.resolve('host/package.json'),plugin.resolve('host/package.json'));
                    }
                "#]).output().unwrap();
                    super::assert_success(output);
                    write("apps/d", json!({"other":"2.0.0","extra":"1.0.0"}));
                    install(false);
                    d("2.0.0");
                    let again = install(false);
                    assert_eq!(fs::read_to_string(&lock).unwrap(), yaml);
                    assert!(again.documents_equal(&plan.lockfile));
                }
                a("0.9.0");
                d("1.0.0");
                let reverted = install(false);
                let restored = Convergence::new(&base, &reverted, &[], opts)
                    .strategy(ConvergeStrategy::Stable)
                    .resolve()
                    .unwrap();
                assert_eq!(
                    restored
                        .to_yaml(FormatOptions::default())
                        .unwrap()
                        .as_bytes(),
                    original
                );
            }
        },
    )
}
