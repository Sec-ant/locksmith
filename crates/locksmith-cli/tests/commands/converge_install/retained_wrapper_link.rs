use super::*;

const BASE: &str = include_str!("../../fixtures/retained-wrapper-link/baseline.yaml");
const INSTALLED: &str = include_str!("../../fixtures/retained-wrapper-link/installed.yaml");

fn repo_with_upgraded_engine() -> Repo {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"name":"root","private":true,"packageManager":"pnpm@10.14.0"}"#,
    );
    repo.write(
        "pnpm-workspace.yaml",
        include_str!("../../fixtures/retained-wrapper-link/pnpm-workspace.yaml"),
    );
    for dir in ["vendor/leaf", "apps/app/vendor/leaf"] {
        repo.write(
            &format!("{dir}/package.json"),
            r#"{"name":"leaf","version":"1.0.0","main":"index.js"}"#,
        );
        repo.write(
            &format!("{dir}/index.js"),
            &format!("module.exports = '{dir}'\n"),
        );
    }
    let manifest = |version| {
        json!({
            "name":"app","private":true,"dependencies":{
                "wrapper":"1.0.0", "engine":version, "host":version, "leaf":"link:vendor/leaf"
            }
        })
        .to_string()
    };
    repo.write("apps/app/package.json", &manifest("1.0.0"));
    repo.write("pnpm-lock.yaml", BASE);
    repo.commit("install the baseline engine");
    repo.write("apps/app/package.json", &manifest("2.0.0"));
    repo
}

#[test]
fn retained_wrapper_shares_the_upgraded_engine_when_its_link_matches_the_winning_override() {
    let repo = repo_with_upgraded_engine();
    repo.write("pnpm-lock.yaml", INSTALLED);
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    assert_eq!(graph(&result.stdout), graph(INSTALLED.as_bytes()));
    repo.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&result.stdout).unwrap(),
    );
    let second = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(second.status.success(), "{}", report(&second));
    assert_eq!(second.stdout, result.stdout);
}

#[test]
fn the_importers_local_leaf_cannot_substitute_for_the_wrappers_workspace_root_link() {
    let repo = repo_with_upgraded_engine();
    let mut installed = graph(INSTALLED.as_bytes());
    let deps = &installed["importers"]["apps/app"]["dependencies"];
    let wrapper = format!("wrapper@{}", deps["wrapper"]["version"].as_str().unwrap());
    // This directory exists and has the same name and version as the override target.
    installed["snapshots"][&wrapper]["dependencies"]["leaf"] = "link:apps/app/vendor/leaf".into();
    repo.write("pnpm-lock.yaml", &installed.to_string());
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    let result = graph(&result.stdout);
    assert_eq!(
        result["snapshots"][&wrapper]["dependencies"]["leaf"],
        "link:vendor/leaf"
    );
    assert_eq!(
        result["importers"]["apps/app"]["dependencies"]["leaf"]["version"],
        "link:vendor/leaf"
    );
}
