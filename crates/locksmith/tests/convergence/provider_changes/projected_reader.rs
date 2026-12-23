use super::super::{change, parse};
use locksmith::{
    ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, WorkspaceConfig, converge,
};
use serde_json::{Value, json};
const SRI: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn reader(compiler: &str, runtime: &str) -> (String, String) {
    let loader = format!("8.0.16(esbuild@{compiler})(tsx@{runtime})");
    (format!("4.1.11(vite@{loader})"), loader)
}

fn input(upgraded: bool, installed_shares_compiler: bool) -> (Lockfile, Value) {
    let (old_runtime, new_runtime) = ("4.22.4", "4.23.15");
    let (old_compiler, new_compiler) = ("0.28.1", "0.28.2");
    let runtime = if upgraded { new_runtime } else { old_runtime };
    let compiler = if upgraded && installed_shares_compiler {
        new_compiler
    } else {
        old_compiler
    };
    let spec = if upgraded { "^4.23.15" } else { "^4.21.0" };
    let manifest = json!({"devDependencies":{"tsx":spec,"vitest":"^4.1.11"}});
    let (root, _) = reader(compiler, runtime);
    let (app, _) = reader(compiler, old_runtime);
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{
            ".":{"devDependencies":{"tsx":{"specifier":spec,"version":runtime},"vitest":{"specifier":"^4.1.11","version":root}}},
            "app":{"devDependencies":{"tsx":{"specifier":"^4.21.0","version":old_runtime},"vitest":{"specifier":"^4.1.11","version":app},
                "leaf":{"specifier":"^1","version":if upgraded {"1.1.0"}else{"1.0.0"}}}},
            "lib":{"devDependencies":{"vitest":{"specifier":"^4.1.11","version":root}}}
        },
        "packages":{},"snapshots":{}
    });
    let resolution = json!({"integrity":SRI});
    for (version, build) in [
        (old_runtime, old_compiler),
        (runtime, if upgraded { new_compiler } else { old_compiler }),
    ] {
        for key in [format!("tsx@{version}"), format!("esbuild@{build}")] {
            doc["packages"][key] = json!({"resolution":resolution});
        }
        doc["snapshots"][format!("esbuild@{build}")] = json!({});
        doc["snapshots"][format!("tsx@{version}")] = json!({"dependencies":{"esbuild":build}});
        let (host, loader) = reader(compiler, version);
        doc["snapshots"][format!("vite@{loader}")] =
            json!({"optionalDependencies":{"esbuild":compiler,"tsx":version}});
        doc["snapshots"][format!("vitest@{host}")] =
            json!({"dependencies":{"vite":loader,"@vitest/mocker":host}});
        doc["snapshots"][format!("@vitest/mocker@{host}")] =
            json!({"optionalDependencies":{"vite":loader}});
    }
    doc["packages"]["vite@8.0.16"] = json!({"resolution":resolution,"peerDependencies":{"esbuild":"^0.28.0","tsx":"^4.8.1"},"peerDependenciesMeta":{"esbuild":{"optional":true},"tsx":{"optional":true}}});
    doc["packages"]["vitest@4.1.11"] =
        json!({"resolution":resolution,"peerDependencies":{"vite":"^8"}});
    doc["packages"]["@vitest/mocker@4.1.11"] = json!({"resolution":resolution,"peerDependencies":{"vite":"^8"},"peerDependenciesMeta":{"vite":{"optional":true}}});
    let leaf = if upgraded { "leaf@1.1.0" } else { "leaf@1.0.0" };
    doc["packages"][leaf] = json!({"resolution":resolution});
    doc["snapshots"][leaf] = json!({});
    (parse(doc), manifest)
}

#[test]
fn a_forwarded_peer_and_an_upgraded_root_keep_their_shared_ordinary_child() {
    let (base, before) = input(false, true);
    let config = WorkspaceConfig::default();
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest{name:"tsx".into(),version:"4.23.15".into()},
       json!({"name":"tsx","version":"4.23.15","dependencies":{"esbuild":"~0.28.0"},"dist":{"integrity":SRI,"tarball":"https://example.org/tsx.tgz"}}),
       "https://example.org/",false).unwrap();
    for (installed_shares, metadata, compiler) in [
        (true, None, "0.28.2"),
        (true, Some(&registry), "0.28.1"),
        (false, None, "0.28.1"),
    ] {
        let (installed, after) = input(true, installed_shares);
        for supplied in [None, Some(&config)] {
            let options = ConvergeOptions {
                configuration: supplied,
                baseline_configuration: supplied,
                registry: metadata,
                ..Default::default()
            };
            let edits = [change(".", &before, &after)];
            let result = converge(&base, &installed, &edits, options).unwrap();
            let doc = result.project().unwrap();
            for (id, runtime) in [(".", "4.23.15"), ("lib", "4.23.15"), ("app", "4.22.4")] {
                let (host, loader) = reader(compiler, runtime);
                assert_eq!(
                    doc["importers"][id]["devDependencies"]["vitest"]["version"],
                    host
                );
                assert_eq!(
                    doc["snapshots"][format!("vitest@{host}")]["dependencies"]["vite"],
                    loader
                );
                assert_eq!(
                    doc["snapshots"][format!("@vitest/mocker@{host}")]["optionalDependencies"]["vite"],
                    loader
                );
                assert_eq!(
                    doc["snapshots"][format!("vite@{loader}")]["optionalDependencies"]["tsx"],
                    runtime
                );
            }
            if installed_shares {
                assert_eq!(
                    doc["snapshots"]["tsx@4.23.15"]["dependencies"]["esbuild"],
                    compiler
                );
            }
            assert_eq!(
                doc["importers"]["app"]["devDependencies"]["leaf"]["version"],
                "1.0.0"
            );
            assert_eq!(
                converge(&base, &result, &edits, options).unwrap().project(),
                result.project()
            );
        }
    }
}

#[test]
fn reuniting_a_compiler_does_not_align_an_unrelated_runtime_or_a_local_child() {
    let [(base, before), (native, after)] = [false, true].map(|fresh| {
        let (lock, manifest) = input(fresh, true);
        let mut doc = lock.project().unwrap().clone();
        // Only the root and lib load Vitest. The app still loads its own tsx
        // with a local child that is unrelated to the new registry helper.
        doc["importers"]["app"]["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("vitest");
        doc["snapshots"]["tsx@4.22.4"]["dependencies"]["tools"] = "link:tools".into();
        doc["snapshots"]["tsx@4.22.4"]["dependencies"]["helper"] = "1.0.0".into();
        doc["packages"]["helper@1.0.0"] = json!({"resolution":{"integrity":SRI}});
        doc["snapshots"]["helper@1.0.0"] = json!({});
        if fresh {
            doc["snapshots"]["tsx@4.23.15"]["dependencies"]["tools"] = "1.0.0".into();
            doc["snapshots"]["tsx@4.23.15"]["dependencies"]["helper"] = "1.1.0".into();
            for key in ["tools@1.0.0", "helper@1.1.0"] {
                doc["packages"][key] = json!({"resolution":{"integrity":SRI}});
                doc["snapshots"][key] = json!({});
            }
        }
        (parse(doc), manifest)
    });
    let changes = [change(".", &before, &after)];
    let result = converge(&base, &native, &changes, Default::default()).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["devDependencies"]["tsx"]["version"],
        "4.22.4"
    );
    assert_eq!(
        doc["snapshots"]["tsx@4.22.4"]["dependencies"]["tools"],
        "link:tools"
    );
    assert_eq!(
        doc["snapshots"]["tsx@4.23.15"]["dependencies"]["tools"],
        "1.0.0"
    );
    let host = doc["importers"]["."]["devDependencies"]["vitest"]["version"]
        .as_str()
        .unwrap();
    let loader = doc["snapshots"][format!("vitest@{host}")]["dependencies"]["vite"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("vite@{loader}")]["optionalDependencies"]["esbuild"],
        doc["snapshots"]["tsx@4.23.15"]["dependencies"]["esbuild"]
    );
    result.validate(Default::default()).unwrap();
}
