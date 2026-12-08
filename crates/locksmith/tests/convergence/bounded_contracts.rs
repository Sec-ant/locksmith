use super::{bounded, nested_peer_contract};
use serde_json::json;

#[test]
#[ignore = "requires Z3; run just verify"]
fn bounded_contract_for_nested_peer_scope() {
    let versions = ["1.0.0", "2.0.0"];
    let mut rows = Vec::new();
    for roles @ [adapter_is_peer, host_is_peer] in
        [[false, false], [false, true], [true, false], [true, true]]
    {
        for (before, old) in versions.iter().enumerate() {
            for (after, new) in versions.iter().enumerate() {
                let result = nested_peer_contract::project(roles, old, new).unwrap();
                let doc = result.project().unwrap();
                let roots = &doc["importers"]["app"]["dependencies"];
                let consumer = roots["consumer"]["version"].as_str().unwrap();
                let body = &doc["snapshots"][format!("consumer@{consumer}")];
                let adapter = body["dependencies"]["adapter"].as_str().unwrap();
                let host = &doc["snapshots"][format!("adapter@{adapter}")]["dependencies"]["host"];
                let exposed = &body["transitivePeerDependencies"];
                rows.push([
                    i32::from(adapter_is_peer),
                    i32::from(host_is_peer),
                    before as i32,
                    after as i32,
                    versions.iter().position(|&v| host == v).unwrap() as i32,
                    i32::from(roots["adapter"]["version"] == adapter),
                    i32::from(
                        exposed
                            .as_array()
                            .is_some_and(|names| names.contains(&json!("host"))),
                    ),
                ]);
            }
        }
    }
    bounded::prove(
        [
            "adapter_is_peer",
            "host_is_peer",
            "old_host",
            "new_host",
            "bound_host",
            "same_adapter",
            "exposes_host",
        ],
        4,
        "(and (bit adapter_is_peer) (bit host_is_peer) (bit old_host) (bit new_host))",
        &rows,
        "(and (= new_host bound_host) (= same_adapter 1)
              (= exposes_host (ite (and (= adapter_is_peer 0) (= host_is_peer 1)) 1 0)))",
    );
}

#[test]
#[ignore = "requires Z3; run just verify"]
fn bounded_contract_for_a_shared_flat_peer() {
    use super::provider_changes::{FLAT_PLUGIN, upgrade_flat_peer};
    let mut rows = Vec::new();
    for group in ["dependencies", "optionalDependencies"] {
        for replaced in [&[][..], &["plugin"], &["runner"], &["plugin", "runner"]] {
            for refresh_leaf in [false, true] {
                let (accepted, new_host, old_leaf) = match upgrade_flat_peer(
                    group,
                    replaced,
                    refresh_leaf,
                ) {
                    Ok(out) => {
                        out.validate(Default::default()).unwrap();
                        let doc = out.project().unwrap();
                        let body = &doc["snapshots"][FLAT_PLUGIN];
                        let runner = body[group]["runner"].as_str().unwrap();
                        (
                            1,
                            i32::from(
                                doc["snapshots"][format!("runner@{runner}")]["dependencies"]["host"]
                                    == "2.0.0",
                            ),
                            i32::from(body["dependencies"]["leaf"] == "1.0.0"),
                        )
                    }
                    Err(locksmith::LockfileError::Conflicts(_)) => (0, 0, 0),
                    Err(error) => panic!("unexpected error: {error}"),
                };
                rows.push([
                    i32::from(group == "optionalDependencies"),
                    i32::from(replaced.contains(&"plugin")),
                    i32::from(replaced.contains(&"runner")),
                    i32::from(refresh_leaf),
                    accepted,
                    new_host,
                    old_leaf,
                ]);
            }
        }
    }
    bounded::prove(
        [
            "optional",
            "replace_plugin",
            "replace_runner",
            "refresh_leaf",
            "accepted",
            "new_host",
            "old_leaf",
        ],
        4,
        "(and (bit optional) (bit replace_plugin) (bit replace_runner) (bit refresh_leaf))",
        &rows,
        "(and (= (= accepted 1) (and (= replace_plugin 0) (= replace_runner 0)))
              (=> (= accepted 1) (and (= new_host 1) (= old_leaf 1))))",
    );
}
