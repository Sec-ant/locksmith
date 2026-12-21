use super::{change, manifest, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, converge};
use serde_json::json;

// The reader and supplier share the parser in both native pnpm installations.
// The reader also loads the engine directly and through its adapter and parser.
fn inputs() -> [Lockfile; 2] {
    [
        include_str!("../../fixtures/supplied-peer-child/baseline.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed.yaml"),
    ]
    .map(|input| Lockfile::parse(input).unwrap())
}

fn run(base: &Lockfile, installed: &Lockfile) -> Result<Lockfile, LockfileError> {
    let before = manifest(base.project().unwrap(), ".");
    let after = manifest(installed.project().unwrap(), ".");
    converge(
        base,
        installed,
        &[change(".", &before, &after)],
        ConvergeOptions::default(),
    )
}

#[test]
fn an_adopted_supplier_and_a_readers_peer_keep_their_shared_parser() {
    let [base, installed] = inputs();
    let result = run(&base, &installed).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(run(&base, &result).unwrap().documents_equal(&result));
}

#[test]
fn a_shared_parser_does_not_authorize_upgrading_an_unrelated_ordinary_child() {
    let [base, installed] = inputs();
    let changed = |lock: &Lockfile, leaf: &str| {
        let mut doc = lock.project().unwrap().clone();
        let reader = doc["importers"]["."]["dependencies"]["reader"]["version"]
            .as_str()
            .unwrap();
        let key = format!("reader@{reader}");
        doc["snapshots"][key]["dependencies"]["leaf"] = leaf.into();
        doc["snapshots"][format!("leaf@{leaf}")] = json!({});
        doc["packages"][format!("leaf@{leaf}")] = json!({"resolution":{"integrity":"sha512-leaf"}});
        parse(doc)
    };
    reader_needs_evidence(&changed(&base, "1.0.0"), &changed(&installed, "1.1.0"));
}

#[test]
fn native_hashed_and_v13_bindings_keep_the_supplied_parser() {
    for sources in [
        [
            include_str!("../../fixtures/supplied-peer-child/baseline-hashed.yaml"),
            include_str!("../../fixtures/supplied-peer-child/installed-hashed.yaml"),
        ],
        [
            include_str!("../../fixtures/supplied-peer-child/baseline-v13.yaml"),
            include_str!("../../fixtures/supplied-peer-child/installed-v13.yaml"),
        ],
    ] {
        let [base, installed] = sources.map(|source| Lockfile::parse(source).unwrap());
        let result = run(&base, &installed).unwrap();
        assert!(result.documents_equal(&installed));
        assert!(run(&base, &result).unwrap().documents_equal(&result));
    }
}

fn reader_needs_evidence(base: &Lockfile, installed: &Lockfile) {
    let error = run(base, installed).unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired { path, .. }
        if path == ["importers", ".", "dependencies", "reader"])
    );
}

#[test]
fn introducing_the_supplier_only_in_the_final_workspace_is_insufficient() {
    let [base, installed] = inputs();
    let mut doc = base.project().unwrap().clone();
    let supplier = doc["importers"]["."]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("supplier")
        .unwrap();
    let key = format!("supplier@{}", supplier["version"].as_str().unwrap());
    doc["snapshots"].as_object_mut().unwrap().remove(&key);
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("supplier@1.0.0");
    reader_needs_evidence(&parse(doc), &installed);
}

#[test]
fn a_supplier_installed_under_an_alias_does_not_establish_the_parser_update() {
    let [base, installed] = inputs().map(|source| {
        let mut doc = source.project().unwrap().clone();
        let deps = doc["importers"]["."]["dependencies"]
            .as_object_mut()
            .unwrap();
        let supplier = deps.remove("supplier").unwrap();
        let spec = supplier["specifier"].as_str().unwrap();
        let reference = supplier["version"].as_str().unwrap();
        deps.insert(
            "supplier-alias".into(),
            json!({
                "specifier":format!("npm:supplier@{spec}"),
                "version":format!("supplier@{reference}"),
            }),
        );
        parse(doc)
    });
    reader_needs_evidence(&base, &installed);
}

#[test]
fn the_supplier_must_still_depend_on_the_parser_as_an_ordinary_dependency() {
    let base = Lockfile::parse(include_str!(
        "../../fixtures/supplied-peer-child/baseline-ordinary-supplier.yaml"
    ))
    .unwrap();
    for source in [
        include_str!("../../fixtures/supplied-peer-child/installed-without-parser.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-peer-supplier.yaml"),
    ] {
        reader_needs_evidence(&base, &Lockfile::parse(source).unwrap());
    }
}

#[test]
fn the_shared_parser_does_not_authorize_an_independent_v13_below_peer_update() {
    let [base, installed] = [
        include_str!("../../fixtures/supplied-peer-child/baseline-v13.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-v13-extra-host.yaml"),
    ]
    .map(|source| Lockfile::parse(source).unwrap());
    reader_needs_evidence(&base, &installed);
}

#[test]
fn the_supplied_parser_is_preserved_through_an_ordinary_cycle_and_a_workspace_link_change() {
    let [base, installed] = [
        include_str!("../../fixtures/supplied-peer-child/baseline-cycle.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-cycle.yaml"),
    ]
    .map(|source| Lockfile::parse(source).unwrap());
    let result = run(&base, &installed).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(run(&base, &result).unwrap().documents_equal(&result));
}

#[test]
fn an_ordinary_parser_alias_does_not_witness_the_readers_named_peer() {
    let [base, installed] = [
        include_str!("../../fixtures/supplied-peer-child/baseline-aliased-parser.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-aliased-parser.yaml"),
    ]
    .map(|source| Lockfile::parse(source).unwrap());
    reader_needs_evidence(&base, &installed);
}

#[test]
fn a_shared_parser_does_not_authorize_an_unverified_linked_child() {
    // Both locks name the same link. The directory supplied a different
    // publication in each native install, which the lock alone cannot verify.
    let [base, installed] = [
        include_str!("../../fixtures/supplied-peer-child/baseline-linked-leaf.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-linked-leaf.yaml"),
    ]
    .map(|source| Lockfile::parse(source).unwrap());
    reader_needs_evidence(&base, &installed);
}

#[test]
fn a_shared_parser_does_not_authorize_moving_another_peer_to_an_aliased_release() {
    let [base, installed] = [
        include_str!("../../fixtures/supplied-peer-child/baseline-other-peer-alias.yaml"),
        include_str!("../../fixtures/supplied-peer-child/installed-other-peer-alias.yaml"),
    ]
    .map(|source| Lockfile::parse(source).unwrap());
    reader_needs_evidence(&base, &installed);
}
