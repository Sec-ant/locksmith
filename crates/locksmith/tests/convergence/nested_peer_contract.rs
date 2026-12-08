use locksmith::{ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge};
use serde_json::json;

/// The workspace override selects host. Each edge on consumer → adapter → host
/// can represent an ordinary dependency or a peer.
pub fn project(
    [adapter_is_peer, host_is_peer]: [bool; 2],
    before_host: &str,
    after_host: &str,
) -> Result<Lockfile, LockfileError> {
    let make = |host: &str| -> Result<_, LockfileError> {
        let adapter = if host_is_peer {
            format!("1.0.0(host@{host})")
        } else {
            "1.0.0".to_owned()
        };
        let consumer = match (adapter_is_peer, host_is_peer) {
            (true, _) => format!("1.0.0(adapter@{adapter})"),
            (false, true) => format!("1.0.0(host@{host})"),
            (false, false) => "1.0.0".to_owned(),
        };
        let config = WorkspaceConfig::from_pnpm(&json!({"overrides":{"host":host}}))?;
        let resolution = json!({"integrity":"sha512-test"});
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "overrides":{"host":host},
            "importers":{
                ".":{"dependencies":{"host":{"specifier":host,"version":host}}},
                "app":{"dependencies":{
                    "adapter":{"specifier":"1.0.0","version":adapter},
                    "consumer":{"specifier":"1.0.0","version":consumer}
                }}
            },
            "packages":{
                format!("host@{host}"):{"resolution":resolution},
                "adapter@1.0.0":{"resolution":resolution},
                "consumer@1.0.0":{"resolution":resolution}
            },
            "snapshots":{
                format!("host@{host}"): {},
                format!("adapter@{adapter}"):{"dependencies":{"host":host}},
                format!("consumer@{consumer}"):{"dependencies":{"adapter":adapter}}
            }
        });
        if host_is_peer {
            doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        }
        if adapter_is_peer {
            doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"adapter":"*"});
        } else if host_is_peer {
            doc["snapshots"][format!("consumer@{consumer}")]["transitivePeerDependencies"] =
                json!(["host"]);
        }
        Ok((Lockfile::parse(&doc.to_string())?, config))
    };
    let (baseline, before) = make(before_host)?;
    let (installed, after) = make(after_host)?;
    converge(
        &baseline,
        &installed,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
}
