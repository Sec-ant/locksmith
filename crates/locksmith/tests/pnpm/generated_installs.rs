use super::{
    assert_success, cfg, frozen, offline, read_lock, record_recovery::assert_record_recovery,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, ManifestChange, RepairContext, Value,
    WorkspaceConfig, converge,
};
use proptest::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha512};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::Mutex,
    thread,
    time::Duration,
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

fn disconnected(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
    )
}

/// Serve one complete HTTP request. A client closing an incomplete request is
/// not a registry error; other I/O failures are propagated to the listener.
fn serve_connection(
    stream: &mut impl Read,
    response: &mut impl Write,
    resources: &Resources,
) -> io::Result<()> {
    let mut request = String::new();
    let mut reader = BufReader::new(stream);
    if reader.read_line(&mut request)? == 0 {
        return Ok(());
    }
    let path = request.split_whitespace().nth(1).unwrap_or("");
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header)? == 0 {
            return Ok(());
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
    }
    let (status, mime, body) = match resources.get(path) {
        Some((mime, body)) => (200, *mime, body.as_slice()),
        None => (404, "text/plain", &b"unknown fixture"[..]),
    };
    write!(
        response,
        "HTTP/1.1 {status} Response\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    response.write_all(body)
}

fn handle_connection(
    stream: &mut impl Read,
    response: &mut impl Write,
    resources: &Resources,
) -> io::Result<()> {
    match serve_connection(stream, response, resources) {
        Err(error) if disconnected(&error) => Ok(()),
        result => result,
    }
}

#[test]
fn cancelled_registry_connections_are_isolated() {
    struct Failure(io::ErrorKind);
    impl Read for Failure {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
    }
    impl Write for Failure {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let resources = Resources::from([("/fixture".into(), ("text/plain", b"ok".to_vec()))]);
    let request = &b"GET /fixture HTTP/1.1\r\nHost: localhost\r\n\r\n"[..];
    for kind in [
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::BrokenPipe,
        io::ErrorKind::TimedOut,
        io::ErrorKind::WouldBlock,
    ] {
        handle_connection(&mut Failure(kind), &mut Vec::new(), &resources).unwrap();
        let mut input = request;
        handle_connection(&mut input, &mut Failure(kind), &resources).unwrap();
    }
    let unrelated = io::ErrorKind::PermissionDenied;
    assert_eq!(
        handle_connection(&mut Failure(unrelated), &mut Vec::new(), &resources)
            .unwrap_err()
            .kind(),
        unrelated
    );
    let mut input = request;
    assert_eq!(
        handle_connection(&mut input, &mut Failure(unrelated), &resources)
            .unwrap_err()
            .kind(),
        unrelated
    );
    let mut response = Vec::new();
    handle_connection(
        &mut &request[..request.len() - 2],
        &mut response,
        &resources,
    )
    .unwrap();
    assert!(
        response.is_empty(),
        "incomplete request must not produce a response"
    );
    let mut input = request;
    handle_connection(&mut input, &mut response, &resources).unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    assert!(response.ends_with(b"ok"));
}

#[derive(Default)]
struct RegistryState {
    stopping: bool,
    active: Option<TcpStream>,
}

impl RegistryState {
    fn begin(&mut self, stream: &TcpStream) -> io::Result<bool> {
        if self.stopping {
            return Ok(false);
        }
        self.active = Some(stream.try_clone()?);
        Ok(true)
    }

    fn finish(&mut self) {
        self.active = None;
    }
}

// On normal return or unwind, stop the active connection (if any) before
// joining the scoped listener. Otherwise wake the listener's pending accept.
struct RegistryShutdown<'a> {
    state: &'a Mutex<RegistryState>,
    address: SocketAddr,
}

impl Drop for RegistryShutdown<'_> {
    fn drop(&mut self) {
        let active = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.stopping = true;
            state.active.take()
        };
        if let Some(stream) = active {
            // A completed request can already have closed its connection.
            let _ = stream.shutdown(Shutdown::Both);
        } else {
            // The worker may have already left the accept loop.
            let _ = TcpStream::connect(self.address);
        }
    }
}

fn serve_registry(listener: TcpListener, resources: &Resources, state: &Mutex<RegistryState>) {
    while !state.lock().unwrap().stopping {
        let stream = match listener.accept() {
            // The downloader can cancel a speculative connection before accept().
            Err(error) if disconnected(&error) => continue,
            result => result.unwrap().0,
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        if !state.lock().unwrap().begin(&stream).unwrap() {
            break;
        }
        // Speculative downloads can be cancelled during either read or write.
        let result = handle_connection(&mut &stream, &mut &stream, resources);
        state.lock().unwrap().finish();
        result.unwrap();
    }
}

fn with_registry_resources(listener: TcpListener, resources: &Resources, test: impl FnOnce(&str)) {
    let address = listener.local_addr().unwrap();
    let registry = format!("http://{address}");
    let state = Mutex::new(RegistryState::default());
    thread::scope(|scope| {
        let _shutdown = RegistryShutdown {
            state: &state,
            address,
        };
        scope.spawn(|| serve_registry(listener, resources, &state));
        test(&registry);
    });
}

#[test]
fn registry_callback_lifecycle_serves_requests_and_joins_worker() {
    let resources = Resources::from([("/fixture".into(), ("text/plain", b"ok".to_vec()))]);
    // An empty callback can finish before the worker reaches accept.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // Returning from thread::scope certifies the worker was joined. The OS
    // may immediately reuse this ephemeral port in a parallel fixture.
    with_registry_resources(listener, &resources, |_| {});
    for panics in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let outcome = std::panic::catch_unwind(|| {
            with_registry_resources(listener, &resources, |registry| {
                assert_eq!(registry, format!("http://{address}"));
                let mut stream = TcpStream::connect(address).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .write_all(b"GET /fixture HTTP/1.1\r\nHost: localhost\r\n\r\n")
                    .unwrap();
                let mut response = Vec::new();
                stream.read_to_end(&mut response).unwrap();
                assert!(response.starts_with(b"HTTP/1.1 200"));
                assert!(response.ends_with(b"ok"));
                assert!(!panics, "callback failure");
            });
        });
        if panics {
            let failure = outcome.unwrap_err();
            assert_eq!(failure.downcast_ref::<&str>(), Some(&"callback failure"));
        } else {
            outcome.unwrap();
        }
    }
}

#[test]
fn registry_shutdown_closes_the_registered_connection() {
    // Exercise the connection lifecycle without a request parser or external client.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    let (connection, _) = listener.accept().unwrap();
    let state = Mutex::new(RegistryState::default());
    assert!(state.lock().unwrap().begin(&connection).unwrap());
    connection
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut stream = &connection;
            assert_eq!(
                stream.read(&mut [0; 1]).unwrap(),
                0,
                "active worker read was not interrupted by shutdown"
            );
        });
        let shutdown = RegistryShutdown {
            state: &state,
            address,
        };
        drop(shutdown);
        worker.join().unwrap();
    });
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(
        client.read(&mut [0; 1]).unwrap(),
        0,
        "active connection not shut down"
    );
    let mut state = state.lock().unwrap();
    assert!(state.active.is_none());
    assert!(
        !state.begin(&connection).unwrap(),
        "shutdown must prevent new active work"
    );
}

pub(super) fn with_registry(
    manifests: Vec<serde_json::Value>,
    root: &Path,
    test: impl FnOnce(&str),
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let registry = format!("http://{}", listener.local_addr().unwrap());
    let resources = resources(manifests, root, &registry);
    with_registry_resources(listener, &resources, test);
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

fn peer_settings(case: PeerEdit, host: u8, registry: &str) -> Value {
    let mut config = case.configuration(host);
    config["packages"] = json!(["apps/*"]);
    config["registry"] = registry.into();
    config["minimumReleaseAge"] = 0.into();
    config
}

// pnpm 12.19 introduced v13 alongside v9. Newer major versions default to v13.
pub(super) fn compact_settings(mut settings: Value) -> Option<Value> {
    let version = super::pnpm_version();
    if version.major() != 12 || version.minor() < 19 {
        return None;
    }
    settings["lockfile"] = json!({"format":"v13"});
    Some(settings)
}

fn prepare(dir: &Path, case: PeerEdit, config: &Value, pin_leaf: bool) {
    let mut manifests = case.manifests();
    if super::pnpm_version().major() == 9 {
        // pnpm 9 reads overrides from the root manifest.
        manifests.get_mut(".").unwrap()["pnpm"]["overrides"] = config["overrides"].clone();
    }
    if pin_leaf {
        for manifest in manifests.values_mut() {
            manifest["dependencies"]["leaf"] = "1.0.0".into();
        }
    }
    write_workspace(dir, &manifests, config);
}

pub(super) fn write_workspace(dir: &Path, manifests: &BTreeMap<String, Value>, config: &Value) {
    fs::create_dir_all(dir).unwrap();
    for (name, manifest) in manifests {
        let path = dir.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("package.json"), manifest.to_string()).unwrap();
    }
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(config).unwrap(),
    )
    .unwrap();
}

pub(super) fn recover_native(
    parent: &Lockfile,
    manifests: &BTreeMap<String, Value>,
    configuration: &WorkspaceConfig,
) -> Lockfile {
    assert_record_recovery(
        parent,
        &RepairContext {
            manifests,
            configuration,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
}

fn compare(case: PeerEdit) {
    let tmp = tempfile::tempdir().unwrap();
    with_registry(case.registry(), tmp.path(), |registry| {
        let baseline = tmp.path().join("base");
        let installed = tmp.path().join("candidate");
        let store = tmp.path().join("store");
        let initial = peer_settings(case, case.before, registry);
        let settings = peer_settings(case, case.after, registry);
        prepare(&baseline, case, &initial, true);
        native_install(&baseline, &store, registry, false);
        prepare(&baseline, case, &initial, false);
        let base = native_install(&baseline, &store, registry, false);
        case.assert_bindings(base.project().unwrap(), case.before, "1.0.0");
        prepare(&installed, case, &settings, false);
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
        let recovered = recover_native(&candidate, &manifests, &after);
        // A separate workspace starts without candidate node_modules links.
        let verify = |dir: &str, result: &Lockfile, leaf: &str, config: &Value| {
            let lock = result.to_yaml(FormatOptions::default()).unwrap();
            let frozen = tmp.path().join(dir);
            prepare(&frozen, case, config, false);
            fs::write(frozen.join("pnpm-lock.yaml"), &lock).unwrap();
            native_install(&frozen, &store, registry, true);
            // Ask Node which providers the installed consumer actually resolves.
            let observed = Command::new("node")
                .current_dir(&frozen)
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
            let installed_pins: Vec<[String; 2]> =
                serde_json::from_slice(&observed.stdout).unwrap();
            assert_eq!(
                installed_pins,
                vec![[peers::version(case.after), leaf.to_owned()]; manifests.len()]
            );
            assert_eq!(
                fs::read_to_string(frozen.join("pnpm-lock.yaml")).unwrap(),
                lock
            );
        };
        verify("frozen", &out, "1.0.0", &settings);
        verify("recovered", &recovered, "1.2.0", &settings);
        if let Some(compact) = compact_settings(settings) {
            let dir = tmp.path().join("compact");
            prepare(&dir, case, &compact, false);
            let native = native_install(&dir, &store, registry, false);
            assert_eq!(native.project().unwrap()["lockfileVersion"], "13.0");
            case.assert_bindings(native.project().unwrap(), case.after, "1.2.0");
            let recovered = recover_native(&native, &manifests, &cfg(&compact));
            verify("v13", &recovered, "1.2.0", &compact);
        }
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

fn recover_injected_workspaces(
    settings: Value,
    manifests: &BTreeMap<String, Value>,
    path: &[&str],
) -> impl Iterator<Item = Lockfile> {
    let compact = compact_settings(settings.clone());
    std::iter::once(settings).chain(compact).map(move |raw| {
        let lock = recover_injected_workspace(&raw, manifests, path);
        let compact = raw["lockfile"]["format"] == "v13" || super::pnpm_version().major() >= 13;
        let expected = if compact { "13.0" } else { "9.0" };
        assert_eq!(lock.project().unwrap()["lockfileVersion"], expected);
        lock
    })
}

fn recover_injected_workspace(
    raw: &Value,
    manifests: &BTreeMap<String, Value>,
    path: &[&str],
) -> Lockfile {
    let tmp = tempfile::tempdir().unwrap();
    let prepare = |folder: &str| {
        let dir = tmp.path().join(folder);
        write_workspace(&dir, manifests, raw);
        if super::pnpm_version().major() == 9 {
            fs::write(
                dir.join(".npmrc"),
                "dedupe-injected-deps=false\nlink-workspace-packages=true\n",
            )
            .unwrap();
        }
        dir
    };
    let original = prepare("native");
    offline(
        &original,
        &["install", "--lockfile-only", "--no-frozen-lockfile"],
    );
    let native = read_lock(&original);
    let recovered = recover_native(&native, manifests, &cfg(raw));
    let dir = prepare("frozen");
    assert!(frozen(&dir, &recovered).documents_equal(&native));
    let installed = Command::new("node")
        .current_dir(dir.join("app"))
        .args([
            "-e",
            r#"
            const { createRequire } = require('node:module');
            let file = require.resolve('./package.json');
            for (const name of process.argv.slice(1))
                file = createRequire(file).resolve(name + '/package.json');
            console.log(JSON.stringify(require(file)));
            "#,
        ])
        .args(path)
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&installed.stdout).unwrap(),
        manifests["lib"]
    );
    native
}

#[test]
#[ignore = "requires PNPM_BIN and Node"]
fn injected_workspace_record_recovery() {
    let runner = super::pnpm_version();
    let mut cases = vec![
        ("lib", "workspace:^1", "1.0.0"),
        ("lib", "^1", "1.0.0"),
        ("alias", "workspace:lib@^1", "1.0.0"),
        ("alias", "npm:lib@^1", "1.0.0"),
    ];
    if locksmith::RunnerSemantics::for_version(Some(runner)).nonsemver_workspace_links(true) {
        cases.push(("alias", "workspace:lib@1", "1"));
    }
    for (name, spec, version) in cases {
        for catalog in [false, true] {
            // pnpm 9 and 10 reject workspace: declarations in catalogs.
            if catalog && runner.major() < 11 && spec.starts_with("workspace:") {
                continue;
            }
            let mut raw = json!({
                "packages":["app", "lib"], "linkWorkspacePackages":true, "dedupeInjectedDeps":false
            });
            let declared = if catalog {
                raw["catalog"][name] = spec.into();
                "catalog:"
            } else {
                spec
            };
            let manifests = BTreeMap::from([
                (".".into(), json!({"name":"root","private":true})),
                ("lib".into(), json!({"name":"lib","version":version})),
                (
                    "app".into(),
                    json!({"name":"app","dependencies":{name:declared},
                        "dependenciesMeta":{name:{"injected":true}}}),
                ),
            ]);
            for native in recover_injected_workspaces(raw, &manifests, &[name]) {
                assert!(
                    native.project().unwrap()["snapshots"]
                        .get("lib@file:lib")
                        .is_some(),
                    "{name}@{spec}, catalog={catalog}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires PNPM_BIN and Node"]
fn injected_workspace_record_recovery_with_a_transitive_alias() {
    // Both the bridge importer and its injected snapshot refer to the same
    // missing lib. The bridge sorts first, before lib has been restored.
    let raw = json!({
        "packages":["app","bridge","lib"], "linkWorkspacePackages":true, "dedupeInjectedDeps":false
    });
    let manifests = BTreeMap::from([
        (".".into(), json!({"name":"root","private":true})),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
        (
            "bridge".into(),
            json!({"name":"bridge","version":"1.0.0","dependencies":{"choice":"workspace:lib@1"},
                "dependenciesMeta":{"choice":{"injected":true}}}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"workspace:*"},
                "dependenciesMeta":{"bridge":{"injected":true}}}),
        ),
    ]);
    for native in recover_injected_workspaces(raw, &manifests, &["bridge", "choice"]) {
        let doc = native.project().unwrap();
        assert_eq!(
            doc["importers"]["bridge"]["dependencies"]["choice"]["version"],
            "lib@file:lib"
        );
        assert_eq!(
            doc["snapshots"]["bridge@file:bridge"]["dependencies"]["choice"],
            "lib@file:lib"
        );
    }
}
