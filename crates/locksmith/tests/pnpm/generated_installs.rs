use super::{assert_success, cfg};
use base64::{Engine, engine::general_purpose::STANDARD};
use locksmith::{ConvergeOptions, FormatOptions, Lockfile, ManifestChange, converge};
use proptest::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha512};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

#[path = "../support/graph/peers.rs"]
mod peers;
use peers::PeerEdit;

type Resources = BTreeMap<String, (&'static str, Vec<u8>)>;

/// Build npm packuments and installable tarballs from the same generated manifests.
fn resources(manifests: Vec<serde_json::Value>, root: &Path, registry: &str) -> Resources {
    let mut resources = BTreeMap::new();
    let mut packages = BTreeMap::new();
    fs::create_dir(root.join("package")).unwrap();
    for mut manifest in manifests {
        let name = manifest["name"].as_str().unwrap().to_owned();
        let version = manifest["version"].as_str().unwrap().to_owned();
        fs::write(root.join("package/package.json"), manifest.to_string()).unwrap();
        let archive = Command::new("tar")
            .current_dir(root)
            .args(["-czf", "-", "package"])
            .output()
            .unwrap();
        assert!(archive.status.success(), "could not pack {name}@{version}");
        let path = format!("/{name}/-/{name}-{version}.tgz");
        manifest["dist"] = json!({
            "tarball": format!("{registry}{path}"),
            "integrity": format!("sha512-{}", STANDARD.encode(Sha512::digest(&archive.stdout))),
        });
        resources.insert(path, ("application/octet-stream", archive.stdout));
        let packument = packages
            .entry(name.clone())
            .or_insert_with(|| json!({"name": name}));
        packument["versions"][&version] = manifest;
        packument["time"][&version] = "2020-01-01T00:00:00Z".into();
        packument["dist-tags"]["latest"] = version.into();
    }
    for (name, packument) in packages {
        resources.insert(
            format!("/{name}"),
            ("application/json", serde_json::to_vec(&packument).unwrap()),
        );
    }

    resources
}

pub(super) fn with_registry(
    manifests: Vec<serde_json::Value>,
    root: &Path,
    test: impl FnOnce(&str),
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let registry = format!("http://{address}");
    let resources = resources(manifests, root, &registry);

    // Scope the listener to this generated registry, including when an assertion panics.
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    // The downloader can cancel a speculative connection before accept().
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionAborted => continue,
                    result => result.unwrap(),
                };
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let mut request = String::new();
                let mut reader = BufReader::new(&stream);
                reader.read_line(&mut request).unwrap();
                let path = request.split_whitespace().nth(1).unwrap_or("");
                for header in reader.lines() {
                    if header.unwrap().is_empty() {
                        break;
                    }
                }
                let (status, mime, body) = match resources.get(path) {
                    Some((mime, body)) => (200, *mime, body.as_slice()),
                    None => (404, "text/plain", &b"unknown fixture"[..]),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} Response\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                ).unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&registry)));
        stop.store(true, Ordering::Release);
        TcpStream::connect(address).unwrap();
        if let Err(failure) = outcome {
            std::panic::resume_unwind(failure);
        }
    });
}

pub(super) fn native_install(dir: &Path, store: &Path, registry: &str, frozen: bool) -> Lockfile {
    let mut cmd = Command::new(env::var_os("PNPM_BIN").expect("set PNPM_BIN"));
    cmd.current_dir(dir)
        .env("CI", "true")
        .env("NO_PROXY", "127.0.0.1")
        .env("XDG_CACHE_HOME", store.join("cache"))
        .args([
            "install",
            "--ignore-scripts",
            "--config.manage-package-manager-versions=false",
        ])
        .arg(format!("--registry={registry}"))
        .arg("--store-dir")
        .arg(store)
        .arg(if frozen {
            "--frozen-lockfile"
        } else {
            "--no-frozen-lockfile"
        });
    assert_success(cmd.output().unwrap());
    Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
}

fn prepare(dir: &Path, case: PeerEdit, host: u8, pin_leaf: bool, registry: &str) {
    fs::create_dir_all(dir).unwrap();
    let mut config = case.configuration(host);
    config["packages"] = json!(["apps/*"]);
    config["registry"] = registry.into();
    config["minimumReleaseAge"] = 0.into();
    for (name, mut manifest) in case.manifests() {
        if name == "." {
            // pnpm 9 reads overrides from the root manifest.
            manifest["pnpm"]["overrides"] = config["overrides"].clone();
        }
        if pin_leaf {
            manifest["dependencies"]["leaf"] = "1.0.0".into();
        }
        let path = dir.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("package.json"), manifest.to_string()).unwrap();
    }
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(&config).unwrap(),
    )
    .unwrap();
}

fn compare(case: PeerEdit) {
    let tmp = tempfile::tempdir().unwrap();
    with_registry(case.registry(), tmp.path(), |registry| {
        let baseline = tmp.path().join("base");
        let installed = tmp.path().join("candidate");
        let store = tmp.path().join("store");
        prepare(&baseline, case, case.before, true, registry);
        native_install(&baseline, &store, registry, false);
        prepare(&baseline, case, case.before, false, registry);
        let base = native_install(&baseline, &store, registry, false);
        case.assert_bindings(base.project().unwrap(), case.before, "1.0.0");
        prepare(&installed, case, case.after, false, registry);
        let candidate = native_install(&installed, &store, registry, false);
        case.assert_bindings(candidate.project().unwrap(), case.after, "1.2.0");

        let manifests = case.manifests();
        let changes: Vec<_> = manifests
            .iter()
            .map(|(id, manifest)| ManifestChange {
                importer: id,
                before: Some(manifest),
                after: Some(manifest),
            })
            .collect();
        let before = cfg(&case.configuration(case.before));
        let after = cfg(&case.configuration(case.after));
        let out = converge(
            &base,
            &candidate,
            &changes,
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        )
        .unwrap();
        case.assert_bindings(out.project().unwrap(), case.after, "1.0.0");
        case.assert_peer_instances(candidate.project().unwrap(), out.project().unwrap());
        let lock = out.to_yaml(FormatOptions::default()).unwrap();
        fs::write(installed.join("pnpm-lock.yaml"), &lock).unwrap();
        native_install(&installed, &store, registry, true);
        // Ask Node which providers the installed consumer actually resolves.
        let observed = Command::new("node")
            .current_dir(&installed)
            .args([
                "-e",
                r#"
            const { createRequire } = require('node:module');
            const { resolve } = require('node:path');
            const paths = process.argv.slice(1).map(id => {
                const root = createRequire(resolve(id, 'package.json'));
                const consumer = createRequire(root.resolve('consumer/package.json'));
                const adapter = createRequire(consumer.resolve('adapter/package.json'));
                return [adapter('host/package.json').version, root('leaf/package.json').version];
            });
            console.log(JSON.stringify(paths));
        "#,
            ])
            .args(manifests.keys())
            .output()
            .unwrap();
        assert!(
            observed.status.success(),
            "{}",
            String::from_utf8_lossy(&observed.stderr)
        );
        let installed_pins: Vec<[String; 2]> = serde_json::from_slice(&observed.stdout).unwrap();
        assert_eq!(
            installed_pins,
            vec![[peers::version(case.after), "1.0.0".to_owned()]; manifests.len()]
        );
        assert_eq!(
            fs::read_to_string(installed.join("pnpm-lock.yaml")).unwrap(),
            lock
        );
    });
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3, max_shrink_iters: 8, ..ProptestConfig::default() })]
    #[test]
    #[ignore = "requires PNPM_BIN and tar; uses a loopback npm registry"]
    fn generated_peer_edits_match_native_bindings(
        workspaces in 1u8..=3, before in 0u8..3, delta in 1u8..3,
        optional in any::<bool>(), direct in any::<bool>(), catalog in any::<bool>()
    ) {
        compare(PeerEdit {workspaces, before, after: (before + delta) % 3, optional, direct, catalog});
    }
}
