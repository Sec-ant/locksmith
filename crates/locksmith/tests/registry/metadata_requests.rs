use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest,
    WorkspaceConfig,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn registry_requests_cover_independent_missing_pins_across_workspace_members() {
    let lock = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}\n").unwrap();
    let cfg = WorkspaceConfig::default();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"first":"1.0.0","local":"link:./vendor"}}),
        ),
        ("app".into(), json!({"dependencies":{"second":"2.0.0"}})),
    ]);
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let errors = ctx.merge_with_requests([&lock; 3]).unwrap_err();
    let requests: BTreeMap<_, _> = errors
        .into_iter()
        .map(|error| {
            let LockfileError::ResolutionRequired {
                request: Some(req), ..
            } = error
            else {
                panic!("expected a registry lookup, got {error}")
            };
            (req.name().to_owned(), req.selector().to_owned())
        })
        .collect();
    assert_eq!(
        requests,
        BTreeMap::from([
            ("first".into(), "1.0.0".into()),
            ("second".into(), "2.0.0".into())
        ])
    );
}

#[test]
fn published_sibling_dependencies_are_requested_in_one_batch() {
    for group in ["dependencies", "peerDependencies"] {
        let mut registry = RegistryMetadata::default();
        let request = RegistryRequest::Version {
            name: "parent".into(),
            selector: "1.0.0".into(),
        };
        registry.insert(&request, json!({"name":"parent","version":"1.0.0",group:{"a":"1","b":"2"},"dist":{"shasum":"0123456789abcdef0123456789abcdef01234567","tarball":"https://example.org/parent/-/parent-1.0.0.tgz"}}),"https://example.org",false).unwrap();
        let lock = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}\n").unwrap();
        let cfg = WorkspaceConfig::default();
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"parent":"1.0.0"}}))]);
        let ctx = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: Some(&registry),
        };
        let mut names = std::collections::BTreeSet::new();
        for error in ctx.merge_with_requests([&lock; 3]).unwrap_err() {
            let LockfileError::ResolutionRequired {
                path,
                request: Some(request),
                ..
            } = error
            else {
                panic!("{error}")
            };
            assert_eq!(path, ["snapshots", "parent@1.0.0", request.name()]);
            names.insert(request.name().to_owned());
        }
        assert_eq!(
            names,
            std::collections::BTreeSet::from(["a".into(), "b".into()])
        );
    }
}

#[test]
fn terminal_peer_errors_take_precedence_over_pending_registry_requests() {
    let mut registry = RegistryMetadata::default();
    for (name, group, dependency, spec) in [
        ("a", "dependencies", "q", "1.0.0"),
        ("b", "peerDependencies", "p", "catalog:missing"),
    ] {
        let request = RegistryRequest::Version {
            name: name.into(),
            selector: "1.0.0".into(),
        };
        registry.insert(&request, json!({"name":name,"version":"1.0.0",
            group:{dependency:spec},"dist":{"shasum":"0123456789abcdef0123456789abcdef01234567",
                "tarball":format!("https://example.org/{name}/-/{name}-1.0.0.tgz")}
        }), "https://example.org", false).unwrap();
    }
    let lock = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}\n").unwrap();
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"1.0.0","b":"1.0.0"}}),
    )]);
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: Some(&registry),
    };
    let errors = context.merge_with_requests([&lock; 3]).unwrap_err();
    assert!(
        matches!(
            errors.as_slice(),
            [LockfileError::ResolutionRequired { path, request: None, .. }]
                if path == &["snapshots", "b@1.0.0", "p"]
        ),
        "{errors:?}"
    );
}
