use super::{ConvergeOptions, Lockfile, WorkspaceConfig, change, converge, parse, workspace};
use locksmith::LockfileError;
use serde_json::{Value, json};

fn recover(
    declared: &Value,
    baseline_header: &Value,
    installed_header: &Value,
) -> Result<Lockfile, LockfileError> {
    let with_header = |version: &str, header: &Value| {
        let (lock, manifest) = workspace(version, false);
        let mut doc = lock.project().unwrap().clone();
        doc["overrides"] = header.clone();
        (parse(doc), manifest)
    };
    let (base, before) = with_header("1.0.0", baseline_header);
    let (installed, after) = with_header("2.0.0", installed_header);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"overrides":declared}))?;
    let changes = [change(".", &before, &after)];
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options)?;
    assert!(converge(&base, &result, &changes, options)?.documents_equal(&result));
    Ok(result)
}

#[test]
fn checked_install_recovery_writes_independent_overrides_in_the_workspaces_order() {
    let declared = json!({"plugin>partner":"1.0.0","reporter>runner":"1.0.0"});
    let reversed = json!({"reporter>runner":"1.0.0","plugin>partner":"1.0.0"});
    for (base, installed) in [(&declared, &reversed), (&reversed, &declared)] {
        let result = recover(&declared, base, installed).unwrap();
        let rendered = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        let doc = rendered.project().unwrap();
        let keys: Vec<_> = doc["overrides"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["plugin>partner", "reporter>runner"]);
        assert_eq!(
            doc["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            "1.0.0(host@2.0.0)"
        );
    }
}

#[test]
fn checked_install_recovery_rejects_a_header_with_reversed_competing_overrides() {
    let declared = json!({"bundle>runner@^1":"1.0.0","bundle>runner@1.x":"2.0.0"});
    let reversed = json!({"bundle>runner@1.x":"2.0.0","bundle>runner@^1":"1.0.0"});
    let result = recover(&declared, &declared, &reversed);
    assert!(
        matches!(result, Err(LockfileError::ResolutionRequired { path, .. }) if path == ["overrides"])
    );
}
