use super::*;

fn project(installed: bool, forward: bool) -> (String, Value) {
    let runtime = if installed { "1.0.0" } else { "2.0.0" };
    let version = if installed { "2.0.0" } else { "1.0.0" };
    let hash = if installed {
        format!("{:x}", Sha256::digest(PATCH))
    } else {
        "f".repeat(64)
    };
    let runner =
        |runtime| json!({"specifier":"1.0.0","version":"1.0.0","with":{"runtime":runtime}});
    let engines = ["1.0.0", "2.0.0"].map(|v| json!({"peerDependencies":{"runtime":{"version":v}}}));
    let runners = ["1.0.0", "2.0.0"].map(|v| {
        json!({
            "dependencies":{"engine":{"version":"1.0.0","with":{"runtime":v}}},
            "peerDependencies":{"runtime":{"version":v,"below":true}}
        })
    });
    let mut doc = json!({
        "lockfileVersion":"13.0","settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false,"patchedDependencies":{"other@1.0.0":hash}
        },
        "projects":{
            ".":{},
            "stable":{"devDependencies":{"runner":runner(runtime),"reporter":"1.0.0"}},
            "app":{"devDependencies":{"runner":runner(runtime),"canary":version,"upstream":version,"other":"1.0.0"}},
            "already-supported":{"devDependencies":{"runner":runner("2.0.0"),"reporter":"1.0.0"}}
        },
        "packages":{
            "runtime@1.0.0":{"integrity":"sha512-rt1"},"runtime@2.0.0":{"integrity":"sha512-rt2"},
            "other@1.0.0":{"integrity":"sha512-other"},
            "engine@1.0.0":{"integrity":"sha512-engine","peerDependencies":{"runtime":{"specifier":"^2","optional":true}},"snapshots":engines},
            "runner@1.0.0":{"integrity":"sha512-runner","snapshots":runners},
            "reporter@1.0.0":{"integrity":"sha512-reporter","peerDependencies":{"runner":{"specifier":"1","version":"1.0.0","with":{"runtime":runtime}}}},
            format!("canary@{version}"):{"integrity":"sha512-canary","peerDependencies":{"runtime":{"specifier":"1","version":"1.0.0"}}},
            format!("upstream@{version}"):{"integrity":"sha512-upstream","peerDependencies":{"reporter":{"specifier":"1","version":"1.0.0"}}}
        }
    });
    if forward {
        // The wrapper records a concrete runner reached through the reporter.
        // Changing only the reporter would contradict this native Below edge.
        doc["packages"]["wrapper@1.0.0"] = json!({"integrity":"sha512-wrapper",
            "dependencies":{"reporter":"1.0.0"},
            "peerDependencies":{"runner":{"version":"1.0.0","with":{"runtime":runtime},"below":true}}});
        doc["projects"]["stable"]["devDependencies"]["wrapper"] = json!("1.0.0");
    }
    let config = json!({"packages":["*"],"autoDedupe":false,"dedupePeers":true,
        "lockfile":{"format":"v13"},"patchedDependencies":{"other@1.0.0":"patches/other.patch"}});
    (with_recorded_manager("12.29.0", &doc.to_string()), config)
}

#[test]
fn an_explicit_forwarded_runner_constrains_the_shared_v13_peer_group() {
    for forwarded in [false, true] {
        let doc = run("12.29.0", |installed| project(installed, forwarded));
        let root = &doc["importers"]["stable"]["devDependencies"];
        let selected = runner(if forwarded { "1.0.0" } else { "2.0.0" });
        assert_eq!(root["runner"]["version"], selected);
        let reporter = root["reporter"]["version"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][format!("reporter@{reporter}")]["dependencies"]["runner"],
            selected
        );
    }
}
