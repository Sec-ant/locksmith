use serde_json::{Value, json};

use crate::status::Result;

// pnpm 9 and 10 also read these resolver and peer settings from project .npmrc.
pub(super) fn legacy_settings(
    text: &str,
    config: &mut Value,
    version: Option<&node_semver::Version>,
) -> Result<()> {
    const FLAGS: &[(&str, &str)] = &[
        ("auto-install-peers", "autoInstallPeers"),
        ("ignore-pnpmfile", "ignorePnpmfile"),
        ("dedupe-peers", "dedupePeers"),
        ("dedupe-peer-dependents", "dedupePeerDependents"),
        ("dedupe-injected-deps", "dedupeInjectedDeps"),
        ("exclude-links-from-lockfile", "excludeLinksFromLockfile"),
        (
            "project-scoped-optional-peers",
            "projectScopedOptionalPeers",
        ),
        (
            "resolve-peers-from-workspace-root",
            "resolvePeersFromWorkspaceRoot",
        ),
        ("strict-peer-dependencies", "strictPeerDependencies"),
        ("inject-workspace-packages", "injectWorkspacePackages"),
        ("prefer-workspace-packages", "preferWorkspacePackages"),
    ];
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
    {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if let Some((flag, field)) = FLAGS.iter().find(|(flag, _)| key.trim() == *flag) {
            let semantics = locksmith::RunnerSemantics::for_version(version);
            let supported = semantics.legacy_npmrc_flag(flag);
            if !supported {
                continue;
            }
            let flag = ini_value(value)
                .parse()
                .map_err(|_| format!("{key} expects true or false"))?;
            config[field] = Value::Bool(flag);
        } else {
            let unquoted = ini_value(value);
            match key.trim() {
                "link-workspace-packages" => {
                    config["linkWorkspacePackages"] = match unquoted {
                        "deep" => json!("deep"),
                        _ => json!(unquoted.parse::<bool>()?),
                    }
                }
                "peers-suffix-max-length"
                    if locksmith::RunnerSemantics::for_version(version)
                        .npmrc_peer_suffix_limit() =>
                {
                    config["peersSuffixMaxLength"] = json!(unquoted.parse::<usize>()?)
                }
                "global-pnpmfile" if unquoted.is_empty() => {
                    config
                        .as_object_mut()
                        .expect("workspace settings")
                        .remove("globalPnpmfile");
                }
                "global-pnpmfile" => config["globalPnpmfile"] = json!(unquoted),
                "pnpmfile" => config["pnpmfile"] = json!(unquoted),
                _ => (),
            }
        }
    }
    Ok(())
}

fn ini_value(value: &str) -> &str {
    let value = value.trim();
    if let Some(quote @ ('"' | '\'')) = value.chars().next()
        && let Some((quoted, rest)) = value[1..].split_once(quote)
    {
        let rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with(['#', ';']) {
            return quoted;
        }
    }
    value
        .split_once(['#', ';'])
        .map_or(value, |(flag, _)| flag.trim_end())
}

#[cfg(test)]
#[test]
fn legacy_npmrc_keeps_dedupe_injected_deps_in_effective_settings() {
    for runner in ["9.0.0", "9.15.9", "10.0.0", "10.34.9"] {
        let mut config = json!({});
        legacy_settings(
            "dedupe-injected-deps=false",
            &mut config,
            Some(&runner.parse().unwrap()),
        )
        .unwrap();
        assert_eq!(config["dedupeInjectedDeps"], false);
    }
}
