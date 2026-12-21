use super::*;

const BASE: &str = include_str!("../../fixtures/rule-projection-hook/baseline.yaml");
const INSTALLED: &str = include_str!("../../fixtures/rule-projection-hook/installed.yaml");
const HOOK: &str = include_str!("../../fixtures/rule-projection-hook/hook.cjs");

fn config(mask: &str) -> String {
    format!(
        "packages:\n  - apps/*\noverrides:\n  mask: {mask}\npackageExtensions:\n  container:\n    dependencies:\n      runtime: '*'\n"
    )
}

// pnpm 10.22.0 installed the same container release under both overrides.
// The anchor also installs the preview's old badge in the final workspace.
fn fixture(base: &str, installed: &str, hook: &str) -> Repo {
    let repo = Repo::new();
    repo.git(&["rm", "-r", "apps/web"]);
    repo.write(
        "package.json",
        r#"{"name":"fixture-root","private":true,"packageManager":"pnpm@10.22.0"}"#,
    );
    repo.write(".pnpmfile.cjs", hook);
    repo.write(
        "apps/anchor/package.json",
        r#"{"name":"anchor","private":true,"dependencies":{"badge-anchor":"1.0.0"}}"#,
    );
    repo.write(
        "apps/preview/package.json",
        r#"{"name":"preview","private":true,"dependencies":{"badge":"^1.0.0"}}"#,
    );
    let stage = |range, lock| {
        let manifest = json!({"name":"app","private":true,"dependencies":{
            "container":"1.0.0","runtime":range,"mask":"*","img-tool":"1.0.0"
        }});
        repo.write("apps/app/package.json", &manifest.to_string());
        repo.write("pnpm-workspace.yaml", &config(range));
        repo.write("pnpm-lock.yaml", lock);
    };
    stage("^1.0.0", base);
    repo.commit("install the initial runtime");
    stage("^2.0.0", installed);
    repo
}

#[test]
fn rule_projection_uses_the_new_native_peer_context_and_keeps_a_portable_root() {
    for prune in [false, true] {
        let repo = fixture(BASE, INSTALLED, HOOK);
        let mut args = vec!["converge", "HEAD"];
        if prune {
            args.push("--no-orphans");
        }
        let result = repo.cmd(CLI, &args);
        assert!(result.status.success(), "{}", report(&result));
        let doc = graph(&result.stdout);
        let snapshots = &doc["snapshots"];
        assert_eq!(
            snapshots["container@1.0.0"]["dependencies"]["runtime"],
            "2.0.0"
        );
        assert_eq!(
            snapshots["runtime@2.0.0"]["dependencies"]["native-agent"],
            "2.0.0"
        );
        assert!(snapshots.get("native-agent@1.0.0").is_none());
        assert_eq!(
            doc["importers"]["apps/app"]["dependencies"]["mask"]["version"],
            "2.0.0"
        );
        assert_eq!(
            snapshots["img-tool@1.0.0"]["dependencies"]["bin-helper"],
            "1.0.0"
        );
        assert_eq!(
            doc["importers"]["apps/preview"]["dependencies"]["badge"]["version"],
            "1.0.0"
        );
        repo.write(
            "pnpm-lock.yaml",
            std::str::from_utf8(&result.stdout).unwrap(),
        );
        let repeated = repo.cmd(CLI, &args);
        assert!(repeated.status.success(), "{}", report(&repeated));
        assert_eq!(result.stdout, repeated.stdout);
    }
}

#[test]
fn a_reader_rewritten_by_the_hook_still_needs_evidence_for_an_ordinary_change() {
    let repo = fixture(
        include_str!("../../fixtures/rule-projection-hook/rewritten-baseline.yaml"),
        include_str!("../../fixtures/rule-projection-hook/rewritten-installed.yaml"),
        include_str!("../../fixtures/rule-projection-hook/rewritten-hook.cjs"),
    );
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("snapshots / container@1.0.0: pnpmfile"));
}

#[test]
fn the_installed_graph_must_witness_the_final_override_before_recovery() {
    let repo = fixture(BASE, INSTALLED, HOOK);
    repo.write("pnpm-workspace.yaml", &config("^3.0.0"));
    let result = repo.cmd(CLI, &["converge", "HEAD", "--no-orphans"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("overrides: locked selectors or their precedence differ"));
}
