use super::{change, parse};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::json;

#[test]
fn an_older_release_must_cover_the_owner_adopting_the_shared_parent() {
    let parent = json!({"specifier":"1.0.0","version":"1.0.0"});
    let document = |installed: bool| {
        let leaf = if installed { "2.0.0" } else { "1.0.0" };
        let mut lock = json!({"lockfileVersion":"9.0",
            "importers":{".":{},"legacy":{"dependencies":{"parent":parent}},"added":{}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":"sha512-parent"}},
                format!("leaf@{leaf}"):{"resolution":{"integrity":format!("sha512-leaf-{leaf}")}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"leaf":leaf}}, format!("leaf@{leaf}"):{}}
        });
        if installed {
            lock["importers"]["added"] = json!({"dependencies":{"parent":parent}});
        } else {
            lock["packages"]["leaf@1.0.0"]["engines"] = json!({"node":">=18"});
        }
        parse(lock)
    };
    let base = document(false);
    let installed = document(true);
    let legacy = json!({"engines":{"node":">=14"},"dependencies":{"parent":"1.0.0"}});
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for (engine, expected) in [(">=20", "1.0.0"), (">=14", "2.0.0")] {
        let before = json!({"engines":{"node":engine}});
        let after = json!({"engines":{"node":engine},"dependencies":{"parent":"1.0.0"}});
        let changes = [
            change("legacy", &legacy, &legacy),
            change("added", &before, &after),
        ];
        let result = converge(&base, &installed, &changes, options).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["leaf"],
            expected
        );
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}
