use super::{INTEGRITY, run, workspace};
use serde_json::json;

#[test]
fn an_independent_ancestor_or_importer_keeps_the_engine_it_supplied_to_both_readers() {
    for (supplied_by_importer, alias, specifier, reference) in [
        (false, "engine", "1.0.0", "1.0.0"),
        (true, "engine", "1.0.0", "1.0.0"),
        (false, "compat", "npm:engine@1.0.0", "engine@1.0.0"),
        (true, "compat", "npm:engine@1.0.0", "engine@1.0.0"),
    ] {
        let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
        let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        for doc in [&mut base, &mut installed] {
            doc["packages"]["engine@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"]["engine@1.0.0"] = json!({});
            if supplied_by_importer {
                doc["importers"]["consumer"] = json!({"dependencies":{
                    "shared":{"specifier":"1.0.0","version":"1.0.0"},
                    alias:{"specifier":specifier,"version":reference}
                }});
            } else {
                doc["snapshots"]["steady@1.0.0"]["dependencies"][alias] = reference.into();
            }
        }
        let out = run(&base, &installed);
        let doc = out.project().unwrap();
        let selected = doc["snapshots"]["shared@1.0.0"]["dependencies"]["tools"]
            .as_str()
            .unwrap();
        let tools = &doc["snapshots"][format!("tools@{selected}")]["dependencies"];
        for reader in ["checker", "reporter"] {
            let instance = format!("{reader}@{}", tools[reader].as_str().unwrap());
            assert_eq!(
                doc["snapshots"][instance]["dependencies"]["engine"],
                "1.0.0"
            );
        }
        assert!(run(&base, doc).documents_equal(&out));
    }
}

#[test]
fn two_paths_from_one_adopter_can_both_use_the_repaired_tools() {
    let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    for (doc, entry) in [(&mut base, "1.0.0"), (&mut installed, "2.0.0")] {
        doc["snapshots"][format!("entry@{entry}")]["dependencies"]["relay"] = "1.0.0".into();
        doc["packages"]["relay@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"]["relay@1.0.0"] = json!({"dependencies":{"shared":"1.0.0"}});
    }
    let output = run(&base, &installed);
    let doc = output.project().unwrap();
    let direct = &doc["snapshots"]["entry@2.0.0"]["dependencies"]["shared"];
    assert_eq!(
        direct,
        &doc["snapshots"]["relay@1.0.0"]["dependencies"]["shared"]
    );
    assert_eq!(
        doc["snapshots"][format!("shared@{}", direct.as_str().unwrap())]["dependencies"]["tools"],
        "1.0.0(engine@2.0.0)"
    );
    assert!(run(&base, doc).documents_equal(&output));
}
