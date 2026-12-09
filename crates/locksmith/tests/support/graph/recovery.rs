//! A selected package has one ordinary child. Two parents can supply the
//! missing snapshot only when their evidence for that package agrees.
use locksmith::{Lockfile, LockfileError, RepairContext, RepairInput, WorkspaceConfig, repair};
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[path = "records.rs"]
mod records;

pub fn check_repair(pins: [u8; 3], group: u8, reverse: bool) {
    let [left, right, current] = pins.map(|v| format!("1.{v}.0"));
    let group = ["dependencies", "devDependencies", "optionalDependencies"][usize::from(group)];
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([(".".into(), json!({group:{"pkg":"^1.0.0"}}))]);
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let entry = |child: &str| json!({"dependencies":{"child":child}});
    let key = "pkg@1.0.0";
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{group:{"pkg":{"specifier":"^1.0.0","version":"1.0.0"}}}},
        "packages":{key:{"resolution":{"integrity":"sha512-pkg"}}}, "snapshots":{}});
    for child in [&left, &right, &current] {
        let child_key = format!("child@{child}");
        doc["packages"][&child_key] = json!({"resolution":{"integrity":format!("sha512-{child}")}});
        doc["snapshots"][child_key] = json!({});
    }
    let parent = |child: &str| {
        let mut value = doc.clone();
        value["snapshots"][key] = entry(child);
        Lockfile::parse(&value.to_string()).unwrap()
    };
    let parents = [parent(&left), parent(&right)];
    let parents = if reverse {
        [&parents[1], &parents[0]]
    } else {
        [&parents[0], &parents[1]]
    };
    let evidence = parents.map(|parent| (parent, &config));
    let baseline_records = doc.clone();
    let check = |lock: Lockfile, child: &str| {
        let mut expected = baseline_records.clone();
        expected["snapshots"][key] = entry(child);
        records::assert_graph_records(lock.project().unwrap(), &expected);
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            context.patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
        let yaml = lock.to_yaml(Default::default()).unwrap();
        assert_eq!(
            repair(&yaml, &context)
                .unwrap()
                .to_yaml(Default::default())
                .unwrap(),
            yaml
        );
    };
    let repaired = repair(&doc.to_string(), &context.with_parents(&evidence));
    if left == right {
        check(repaired.unwrap(), &left);
    } else {
        assert!(
            matches!(repaired, Err(LockfileError::ResolutionRequired { ref path, .. }) if path == &["snapshots",key])
        );
    }

    // Keep the current child's pin while fixing a stale importer declaration.
    doc["snapshots"][key] = entry(&current);
    doc["importers"]["."][group]["pkg"]["specifier"] = Value::String("~1.0.0".into());
    check(
        repair(&doc.to_string(), &context.with_parents(&evidence)).unwrap(),
        &current,
    );
    let mut changed = manifests.clone();
    changed.get_mut(".").unwrap()[group]["child"] = json!(right);
    let mut stale = doc.clone();
    stale["importers"]["."][group]["child"] = json!({"specifier":"^1.0.0","version":left});
    let repaired = repair(
        &stale.to_string(),
        &RepairContext {
            manifests: &changed,
            ..context.with_parents(&evidence)
        },
    )
    .unwrap();
    let mut expected = baseline_records.clone();
    expected["importers"]["."][group]["child"] = json!({"specifier":right,"version":right});
    expected["snapshots"][key] = entry(&current);
    records::assert_graph_records(repaired.project().unwrap(), &expected);
    repaired
        .validate_workspace(
            &changed,
            &Default::default(),
            &config,
            context.patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();

    // Preserve duplicate occurrences in the wire input so the YAML parser
    // cannot silently select the first or last. The witness must match a copy.
    let (first, second) = if reverse {
        (&right, &left)
    } else {
        (&left, &right)
    };
    let body = |pin: &str| format!("  {key}: {}\n", entry(pin));
    let children = doc["snapshots"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(name, _)| name.as_str() != key)
        .map(|(name, value)| format!("  {name}: {value}\n"))
        .collect::<String>();
    let raw = format!(
        "lockfileVersion: '9.0'\nimporters: {}\npackages: {}\nsnapshots:\n{children}{}{}",
        doc["importers"],
        doc["packages"],
        body(first),
        body(second)
    );
    let witness = Lockfile::parse(&doc.to_string()).unwrap();
    let parsed = RepairInput::parse_with_snapshot_reference(&raw, &witness);
    if left == right || current == left || current == right {
        let expected = if left == right { &left } else { &current };
        check(parsed.unwrap().apply(&context).unwrap(), expected);
    } else {
        assert!(
            matches!(parsed, Err(LockfileError::ResolutionRequired { ref path, .. }) if path == &["snapshots",key])
        );
    }
}
