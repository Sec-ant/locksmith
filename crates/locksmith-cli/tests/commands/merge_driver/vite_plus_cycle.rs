use super::*;

const BASE: &str = include_str!("../../fixtures/vite-plus-peer-cycle/base.yaml");
const OURS: &str = include_str!("../../fixtures/vite-plus-peer-cycle/ours.yaml");
const THEIRS: &str = include_str!("../../fixtures/vite-plus-peer-cycle/theirs.yaml");

fn inputs(raw: &str) -> (Value, Value) {
    let lock = graph(raw.as_bytes());
    let mut manifests = json!({});
    for (id, importer) in lock["importers"].as_object().unwrap() {
        let mut manifest = json!({"private":true});
        for (name, pin) in importer["devDependencies"].as_object().unwrap() {
            manifest["devDependencies"][name] = pin["specifier"].clone();
        }
        manifests[id] = manifest;
    }
    let mut config = json!({"packages":["cli","packages/*"],"autoInstallPeers":false,"pmOnFail":"ignore",
        "peerDependencyRules":{"allowAny":["vite","vitest"],"allowedVersions":{"vite":"*","vitest":"*"}},
        "overrides":lock["overrides"]});
    for (name, pin) in lock["catalogs"]["default"].as_object().unwrap() {
        config["catalog"][name] = pin["specifier"].clone();
    }
    (config, manifests)
}

fn record<'a>(doc: &'a Value, name: &str, raw: &Value) -> (&'a String, &'a Value) {
    let snapshots = doc["snapshots"].as_object().unwrap();
    let raw = raw.as_str().unwrap();
    snapshots
        .get_key_value(&format!("{name}@{raw}"))
        .or_else(|| snapshots.get_key_value(raw))
        .unwrap()
}

fn assert_workspace(doc: &Value, id: &str, cli_runner: &str) {
    let root = &doc["importers"][id]["devDependencies"];
    let (suite_key, suite) = record(doc, "vite-plus", &root["vite-plus"]["version"]);
    let (runner, suite_runner) = record(doc, "vitest", &suite["dependencies"]["vitest"]);
    let (_, browser) = record(
        doc,
        "@vitest/browser",
        &suite["dependencies"]["@vitest/browser"],
    );
    let (_, ui) = record(doc, "@vitest/ui", &browser["dependencies"]["@vitest/ui"]);
    assert_eq!(
        record(doc, "vitest", &ui["dependencies"]["vitest"]).0,
        cli_runner,
        "{id}: the UI uses the shared CLI runner"
    );
    assert_eq!(
        record(doc, "vitest", &browser["dependencies"]["vitest"]).0,
        runner
    );
    let (_, playwright) = record(
        doc,
        "@vitest/browser-playwright",
        &suite["optionalDependencies"]["@vitest/browser-playwright"],
    );
    assert_eq!(
        record(doc, "vitest", &playwright["dependencies"]["vitest"]).0,
        runner
    );
    if matches!(
        id,
        "packages/image-resources" | "packages/openapi-content-mapper"
    ) {
        assert_ne!(runner, cli_runner, "{id}: the browser keeps its own runner");
    } else {
        assert_eq!(
            runner, cli_runner,
            "{id}: the browser shares the CLI runner"
        );
    }
    let (engine, core) = record(doc, "vite", &suite["dependencies"]["vite"]);
    assert_eq!(
        record(doc, "vite", &suite_runner["dependencies"]["vite"]).0,
        engine
    );
    assert_eq!(record(doc, "vite", &root["vite"]["version"]).0, engine);
    assert_eq!(
        core["optionalDependencies"]["@types/node"],
        root["@types/node"]["version"]
    );
    let (_, formatter) = record(doc, "oxfmt", &suite["dependencies"]["oxfmt"]);
    let back = formatter["optionalDependencies"]
        .get("vite-plus")
        .or_else(|| formatter["dependencies"].get("vite-plus"))
        .unwrap();
    assert_eq!(record(doc, "vite-plus", back).0, suite_key);
}

fn assert_scopes(doc: &Value) {
    let root = &doc["importers"]["cli"]["devDependencies"];
    let (runner, _) = record(doc, "vitest", &root["vitest"]["version"]);
    for id in [
        ".",
        "cli",
        "packages/image-resources",
        "packages/openapi-content-mapper",
    ] {
        assert_workspace(doc, id, runner);
    }
}

fn merge(repo: &Repo, locks: [&str; 3], config: Value, manifests: Value) -> Output {
    let configs = locks.map(|raw| inputs(raw).0);
    repo.write(
        "context.json",
        &json!({"target":"ours","configuration":config,"configurations":configs,
            "manifests":manifests,"patches":{}})
        .to_string(),
    );
    for (path, raw) in ["base.yaml", "ours.yaml", "theirs.yaml"]
        .into_iter()
        .zip(locks)
    {
        repo.write(path, raw);
    }
    repo.cmd(
        CLI,
        &[
            "merge",
            "--context",
            "context.json",
            "base.yaml",
            "ours.yaml",
            "theirs.yaml",
        ],
    )
}

#[test]
fn merging_an_aliased_vite_upgrade_preserves_the_test_runner_and_the_formatter_cycle() {
    // The Dify workspace lowered its Node types on one branch and upgraded
    // VitePlus on the other. The formatter loads VitePlus through a peer;
    // the UI sees the test runner through a shortened peer key.
    let repo = Repo::new();
    let write = |raw: &str| {
        let (config, manifests) = inputs(raw);
        for (id, manifest) in manifests.as_object().unwrap() {
            let path = if id == "." {
                "package.json".into()
            } else {
                format!("{id}/package.json")
            };
            repo.write(&path, &format!("{manifest:#}\n"));
        }
        repo.write("pnpm-workspace.yaml", &format!("{config:#}\n"));
        repo.write("pnpm-lock.yaml", raw);
    };
    write(BASE);
    let git_merge = merge_workspace_edits(&repo, || write(THEIRS), || write(OURS));
    assert!(git_merge.status.success(), "{}", report(&git_merge));
    assert_scopes(&graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));

    let staged = |path| serde_json::from_str::<Value>(&repo.git(&["show", path])).unwrap();
    let final_manifest = json!({
        ".":staged(":package.json"), "cli":staged(":cli/package.json"),
        "packages/image-resources":staged(":packages/image-resources/package.json"),
        "packages/openapi-content-mapper":staged(":packages/openapi-content-mapper/package.json")
    });
    let explicit = merge(
        &repo,
        [BASE, OURS, THEIRS],
        staged(":pnpm-workspace.yaml"),
        final_manifest,
    );
    assert!(explicit.status.success(), "{}", report(&explicit));
    assert_scopes(&graph(&explicit.stdout));
}

fn merge_with_node_types_from_ours(locks: &[String; 3]) -> Output {
    let (ours, manifests) = inputs(&locks[1]);
    let (mut config, _) = inputs(&locks[2]);
    config["catalog"]["@types/node"] = ours["catalog"]["@types/node"].clone();
    merge(
        &Repo::new(),
        locks.each_ref().map(String::as_str),
        config,
        manifests,
    )
}

#[test]
fn independently_locked_vite_providers_keep_their_own_typescript() {
    let locks = [BASE, OURS, THEIRS].map(|raw| {
        let mut doc = graph(raw.as_bytes());
        let independent =
            doc["importers"]["packages/image-resources"]["devDependencies"]["vite"].clone();
        doc["importers"]["cli"]["devDependencies"]["vite"] = independent;
        doc.to_string()
    });
    let result = merge_with_node_types_from_ours(&locks);
    assert!(result.status.success(), "{}", report(&result));
    let doc = graph(&result.stdout);
    let root = &doc["importers"]["cli"]["devDependencies"];
    let (_, suite) = record(&doc, "vite-plus", &root["vite-plus"]["version"]);
    let (_, external) = record(&doc, "vite", &root["vite"]["version"]);
    let (_, internal) = record(&doc, "vite", &suite["dependencies"]["vite"]);
    assert_eq!(external["optionalDependencies"]["typescript"], "7.1.0-beta");
    assert_eq!(
        internal["optionalDependencies"]["typescript"],
        "@typescript/typescript6@6.0.2"
    );
}

#[test]
fn replacing_the_cli_runner_with_an_unrelated_alias_keeps_the_shared_peer_conflict() {
    let mut locks = [BASE, OURS, THEIRS].map(|raw| {
        let mut doc = graph(raw.as_bytes());
        doc["overrides"].as_object_mut().unwrap().remove("vitest@*");
        doc
    });
    let ours = &mut locks[1];
    let root = &ours["importers"]["cli"]["devDependencies"];
    let (_, suite) = record(ours, "vite-plus", &root["vite-plus"]["version"]);
    let (_, browser) = record(
        ours,
        "@vitest/browser",
        &suite["dependencies"]["@vitest/browser"],
    );
    let (ui, _) = record(ours, "@vitest/ui", &browser["dependencies"]["@vitest/ui"]);
    ours["importers"]["cli"]["devDependencies"]["vitest"] =
        json!({"specifier":"npm:@vitest/ui@5.1.0","version":ui});
    let result = merge_with_node_types_from_ours(&locks.map(|doc| doc.to_string()));
    assert!(!result.status.success());
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains("@vitest/coverage-v8"), "{diagnostic}");
    assert!(
        diagnostic.contains("different concrete providers"),
        "{diagnostic}"
    );
}
