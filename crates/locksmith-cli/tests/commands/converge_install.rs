use super::*;

#[test]
fn converge_reads_ref_and_worktree_and_outputs_only_required_changes() {
    let r = Repo::new();
    let path = r.0.path().join("pnpm-lock.yaml");
    let baseline = fs::read(&path).unwrap();
    let same = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(same.status.success(), "{}", report(&same));
    assert_eq!(same.stdout, baseline);
    let workspace = r.0.path().join("pnpm-workspace.yaml");
    let yaml = fs::read_to_string(&workspace).unwrap();
    fs::write(&workspace, format!("# workspace packages\n{yaml}")).unwrap();
    let equivalent = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(equivalent.status.success(), "{}", report(&equivalent));
    assert_eq!(equivalent.stdout, baseline);
    r.side("ours");
    let mut drifted = graph(&fs::read(&path).unwrap());
    drifted["importers"]["apps/web"]["devDependencies"]["right"]["version"] = json!("1.5.0");
    for section in ["packages", "snapshots"] {
        let old = drifted[section]
            .as_object_mut()
            .unwrap()
            .remove("right@1.0.0")
            .unwrap();
        drifted[section]["right@1.5.0"] = old;
    }
    r.write("pnpm-lock.yaml", &drifted.to_string());
    let candidate = fs::read(&path).unwrap();
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "2.0.0"
    );
    assert_eq!(
        graph(&out.stdout)["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );
    assert_eq!(fs::read(&path).unwrap(), candidate);
    r.write("pnpm-workspace.yaml", "packages: ['other/*']");
    let rejected = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!rejected.status.success());
    assert!(report(&rejected).contains("pnpm-workspace.yaml"));
    assert!(rejected.stdout.is_empty());
}

#[test]
fn converge_in_a_nested_workspace_discovers_untracked_members() {
    for (pattern, member) in [("apps/*", "apps/web"), ("apps/**", "apps/team/web")] {
        let r = Repo::new();
        r.write("nested/package.json", "{}");
        r.write(
            "nested/pnpm-workspace.yaml",
            &format!("packages: ['{pattern}']"),
        );
        r.write("nested/.gitignore", "apps/ignored/\n");
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        r.write("nested/pnpm-lock.yaml", &lock.to_string());
        r.commit("nested workspace");

        r.write("nested/apps/ignored/package.json", "ignored by Git");
        r.write(
            &format!("nested/{member}/package.json"),
            r#"{"name":"new-member","dependencies":{"local":"link:../local"}}"#,
        );
        lock["importers"][member] = json!({"dependencies":{"local":{"specifier":"link:../local","version":"link:../local"}}});
        r.write("nested/pnpm-lock.yaml", &lock.to_string());

        let out = Command::new(CLI)
            .current_dir(r.0.path().join("nested"))
            .args(["converge", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
    }
}

#[test]
fn converge_across_a_pnpm_upgrade_keeps_baseline_pins_and_applies_final_overrides() {
    let r = Repo::new();
    let make = |child: &str, old: bool| {
        let mut lock = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"}},
                format!("child@{child}"):{"resolution":{"integrity":format!("sha512-{child}")}}},
            "snapshots":{"plugin@1.0.0":{"dependencies":{"child":child}},format!("child@{child}"):{}}});
        if old {
            lock["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"color":"*"});
            lock["packages"]["plugin@1.0.0"]["peerDependenciesMeta"] =
                json!({"color":{"optional":true}});
        } else {
            lock["overrides"] = json!({"plugin>color":"-"});
        }
        lock.to_string()
    };
    let manifest = |version: &str| {
        json!({"packageManager":format!("pnpm@{version}"),"dependencies":{"plugin":"1.0.0"}})
            .to_string()
    };
    r.git(&["rm", "apps/web/package.json"]);
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\nonlyBuiltDependencies: []\n",
    );
    r.write("package.json", &manifest("10.33.2"));
    r.write("pnpm-lock.yaml", &make("1.0.0", true));
    r.commit("before upgrade");
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\npmOnFail: ignore\nallowBuilds: {}\noverrides: {'plugin>color': '-'}\n",
    );
    r.write("package.json", &manifest("12.21.0"));
    r.write("pnpm-lock.yaml", &make("1.1.0", false));
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let result = graph(&out.stdout);
    assert_eq!(
        result["snapshots"]["plugin@1.0.0"]["dependencies"]["child"],
        "1.0.0"
    );
    assert!(
        result["packages"]["plugin@1.0.0"]
            .get("peerDependencies")
            .is_none()
    );
    assert!(
        result["packages"]["plugin@1.0.0"]
            .get("peerDependenciesMeta")
            .is_none()
    );
    assert_eq!(result["overrides"]["plugin>color"], "-");
    r.write("pnpm-lock.yaml", std::str::from_utf8(&out.stdout).unwrap());
    let repeat = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeat.status.success(), "{}", report(&repeat));
    assert_eq!(repeat.stdout, out.stdout);
    r.write("pnpm-lock.yaml", &make("1.0.0", true));
    let stale = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!stale.status.success());
    assert!(stale.stdout.is_empty());
    assert!(report(&stale).contains("overrides"));
}

#[test]
fn a_runner_upgrade_can_select_another_unchanged_default_hook() {
    let repo = Repo::new();
    repo.write(".pnpmfile.cjs", "module.exports = {};\n");
    repo.write(
        ".pnpmfile.mjs",
        "export const hooks = { readPackage(pkg) {return pkg} }\n",
    );
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    // pnpm 10 uses the CJS file; pnpm 12 selects the ES module.
    lock["pnpmfileChecksum"] = json!("sha256-giK4Fp7obyXNzNhNNANABgrj8M/1Xi6p00TXwzJzO3E=");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("track both default hooks");
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    lock["pnpmfileChecksum"] = json!("sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["pnpmfileChecksum"],
        lock["pnpmfileChecksum"]
    );
    repo.write(".pnpmfile.mjs", "export const hooks = {};\n");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(!out.status.success());
}

#[test]
fn a_newly_recorded_runner_uses_the_installed_patch_contents() {
    let r = Repo::new();
    let manager = |policy| {
        json!({"devEngines":{"packageManager":{"name":"pnpm","version":"12.21.0","onFail":policy}}})
            .to_string()
    };
    r.write("package.json", &manager("ignore"));
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\nallowUnusedPatches: true\npatchedDependencies: {unused: unused.patch}\n",
    );
    r.write("unused.patch", "old\n");
    let project = json!({"lockfileVersion":"9.0","importers":{".":{}},"patchedDependencies":{"unused":"01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee"}});
    r.write("pnpm-lock.yaml", &project.to_string());
    r.commit("use a patch without managing pnpm");
    r.write("package.json", &manager("download"));
    let boot = json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.21.0","version":"12.21.0"}}}},"packages":{"pnpm@12.21.0":{"resolution":{}}},"snapshots":{"pnpm@12.21.0":{}}});
    r.write("pnpm-lock.yaml", &format!("---\n{boot}\n---\n{project}\n"));
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["patchedDependencies"],
        project["patchedDependencies"]
    );
}

#[test]
fn converge_accepts_changes_to_an_ignored_explicit_hook_across_pnpm_versions() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npmOnFail: ignore\nignorePnpmfile: true\npnpmfile: hooks/custom.cjs\n",
    );
    repo.write("hooks/custom.cjs", "module.exports = {};\n");
    repo.commit("ignore the workspace hook");
    let original = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    repo.write("hooks/custom.cjs", "module.exports = { hooks: {} };\n");

    for version in ["10.34.9", "12.21.0"] {
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{version}: {}", report(&out));
        let result = graph(&out.stdout);
        assert_eq!(result["importers"], original["importers"]);
        assert_eq!(result["snapshots"], original["snapshots"]);
    }
}

#[test]
fn converge_accepts_a_removed_dot_relative_patch_during_a_pnpm_upgrade() {
    let r = Repo::new();
    let workspace = r.git(&["show", "HEAD:pnpm-workspace.yaml"]);
    let unpatched = r.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut baseline = graph(unpatched.as_bytes());
    // SHA-256 of the baseline patch contents, "old\n".
    let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let pin = format!("1.0.0(patch_hash={hash})");
    baseline["patchedDependencies"] = json!({"left":{"hash":hash,"path":"patches/left.patch"}});
    baseline["importers"]["apps/web"]["dependencies"]["left"]["version"] = json!(pin);
    let snapshots = baseline["snapshots"].as_object_mut().unwrap();
    let body = snapshots.remove("left@1.0.0").unwrap();
    snapshots.insert(format!("left@{pin}"), body);
    r.write("pnpm-lock.yaml", &baseline.to_string());
    r.write("patches/left.patch", "old\n");
    r.write(
        "pnpm-workspace.yaml",
        &format!("{workspace}\npatchedDependencies:\n  left: ./patches/left.patch\n"),
    );
    r.commit("patch left");

    r.git(&["rm", "patches/left.patch"]);
    r.write("pnpm-workspace.yaml", &workspace);
    r.write("pnpm-lock.yaml", &unpatched);
    r.write(
        "package.json",
        r#"{"private":true,"packageManager":"pnpm@12.21.0"}"#,
    );
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let result = graph(&out.stdout);
    assert!(result.get("patchedDependencies").is_none());
    assert_eq!(
        result["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "1.0.0"
    );
}

#[test]
fn a_widened_catalog_keeps_one_release_across_new_and_existing_consumers() {
    let r = Repo::new();
    for (install, range, version) in [(false, "1.0.0", "1.0.0"), (true, "^1", "1.1.0")] {
        r.write(
            "pnpm-workspace.yaml",
            &format!("packages: ['apps/*']\ncatalog:\n  right: '{range}'\n"),
        );
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"right":{"specifier":range,"version":version}}},
            "packages":{format!("right@{version}"):{"resolution":{"integrity":"sha512-right"}}},
            "snapshots":{format!("right@{version}"):{}}});
        let group = if install {
            "devDependencies"
        } else {
            "dependencies"
        };
        let consumers = if install {
            &["web", "mobile"][..]
        } else {
            &["web"][..]
        };
        for id in consumers {
            r.write(
                &format!("apps/{id}/package.json"),
                &json!({"name":id,group:{"right":"catalog:"}}).to_string(),
            );
            doc["importers"][format!("apps/{id}")] =
                json!({group:{"right":{"specifier":"catalog:","version":version}}});
        }
        r.write("pnpm-lock.yaml", &doc.to_string());
        if !install {
            r.commit("catalog baseline");
        }
    }
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let doc = graph(&out.stdout);
    assert_eq!(
        doc["catalogs"]["default"]["right"],
        json!({"specifier":"^1","version":"1.0.0"})
    );
    for id in ["apps/web", "apps/mobile"] {
        assert_eq!(
            doc["importers"][id],
            json!({"devDependencies":{"right":{"specifier":"catalog:","version":"1.0.0"}}})
        );
    }
    assert_eq!(doc["snapshots"], json!({"right@1.0.0":{}}));
    fs::write(r.0.path().join("pnpm-lock.yaml"), &out.stdout).unwrap();
    let repeated = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeated.status.success(), "{}", report(&repeated));
    assert_eq!(repeated.stdout, out.stdout);
}

#[test]
fn stale_candidate_settings_are_reported_even_when_the_two_locks_match() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npeersSuffixMaxLength: 32\n",
    );
    repo.commit("change only the suffix length");
    for args in [["converge", "HEAD"], ["repair", "HEAD"]] {
        let out = repo.cmd(CLI, &args);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(
            report(&out).contains("peersSuffixMaxLength"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn converge_tracks_an_installed_git_ignored_member_from_addition_to_removal() {
    let r = Repo::new();
    r.write(
        "package.json",
        r#"{"private":true,"packageManager":"pnpm@12.21.0"}"#,
    );
    r.write(".gitignore", "apps/generated/\n");
    r.commit("ignore generated files");
    let mut manifest = json!({"dependencies":{"local":"link:../local"},
        "dependenciesMeta":{"local":{"injected":false}},
        "publishConfig":{"directory":"dist","linkDirectory":false}});
    r.write("apps/generated/package.json", &manifest.to_string());
    let mut candidate = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    candidate["importers"]["apps/generated"] = json!({"dependencies":{"local":{"specifier":"link:../local","version":"link:../local"}},
            "dependenciesMeta":manifest["dependenciesMeta"],"publishDirectory":"dist","linkDirectory":false});
    r.write("pnpm-lock.yaml", &candidate.to_string());
    check_workspace(r.0.path(), 0, "installed candidate");
    let result = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    r.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&result.stdout).unwrap(),
    );
    check_workspace(r.0.path(), 0, "converged output");
    r.commit("record the generated importer");
    let repeat = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeat.status.success(), "{}", report(&repeat));
    assert_eq!(repeat.stdout, result.stdout);
    let new_link = "link:../other";
    manifest["dependencies"]["local"] = json!(new_link);
    manifest["publishConfig"] = json!({"directory":"build"});
    r.write("apps/generated/package.json", &manifest.to_string());
    candidate["importers"]["apps/generated"]["publishDirectory"] = json!("build");
    candidate["importers"]["apps/generated"]
        .as_object_mut()
        .unwrap()
        .remove("linkDirectory");
    candidate["importers"]["apps/generated"]["dependencies"]["local"] =
        json!({"specifier":new_link,"version":new_link});
    r.write("pnpm-lock.yaml", &candidate.to_string());
    let edit = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(edit.status.success(), "{}", report(&edit));
    r.write("pnpm-lock.yaml", std::str::from_utf8(&edit.stdout).unwrap());
    check_workspace(r.0.path(), 0, "edited generated member");
    r.commit("update generated member");
    fs::remove_dir_all(r.0.path().join("apps/generated")).unwrap();
    candidate["importers"]
        .as_object_mut()
        .unwrap()
        .remove("apps/generated");
    r.write("pnpm-lock.yaml", &candidate.to_string());
    let removed = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(removed.status.success(), "{}", report(&removed));
    r.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&removed.stdout).unwrap(),
    );
    check_workspace(r.0.path(), 0, "removed generated member");
}

#[test]
fn parent_relative_convergence_uses_git_visibility_and_recorded_ignored_members() {
    let r = Repo::new();
    let root = r.0.path().join("ws");
    r.write(".gitignore", "/ws/apps/generated/\n/ws/apps/ignored/\n");
    r.write("ws/package.json", r#"{"packageManager":"pnpm@12.15.0"}"#);
    r.write("ws/apps/tracked/package.json", "{}");
    r.write("ws/apps/generated/package.json", "{}");
    r.write(
        "ws/apps/ignored/package.json",
        r#"{"dependencies":{"missing":"1.0.0"}}"#,
    );
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{},"apps/tracked":{}, "apps/generated":{}}});
    r.write("ws/pnpm-lock.yaml", &lock.to_string());
    for pattern in ["apps/*", "../ws/apps/*"] {
        r.write(
            "ws/pnpm-workspace.yaml",
            &format!("packages: ['{pattern}']\npmOnFail: ignore\n"),
        );
        r.commit("record workspace glob");
        let out = Command::new(CLI)
            .current_dir(&root)
            .args(["--workspace-root", "..", "converge", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{pattern}: {}", report(&out));
        assert_eq!(
            graph(&out.stdout)["importers"],
            lock["importers"],
            "{pattern}"
        );
    }
}

#[test]
fn generated_baseline_uses_the_effective_workspace_metadata_once() {
    let repo = Repo::new();
    let hook = "exports.hooks={readPackage(p){if(p.name==='generated'){if(p.devEngines)throw Error('ran twice');p.devEngines={runtime:{name:'node',version:'22'}}}return p}}";
    repo.write(".gitignore", "apps/generated/\n");
    repo.write(".pnpmfile.cjs", hook);
    repo.write("apps/generated/package.json", r#"{"name":"generated"}"#);
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["pnpmfileChecksum"] = json!(sha256_hook(hook));
    lock["importers"]["apps/generated"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record ignored member and its effective importer");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), lock);
}

#[test]
fn converge_uses_recorded_specifiers_once_for_generated_members() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let overrides = json!({"is-number@5.0.0":"6.0.0","is-number@6.0.0":"7.0.0"});
    r.write(
        "pnpm-workspace.yaml",
        &json!({"packages":["apps/*"],"overrides":overrides}).to_string(),
    );
    let id = "apps/generated";
    let path = "apps/generated/package.json";
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["overrides"] = overrides.clone();
    let importer = |version: &str| json!({"dependencies":{"is-number":{"specifier":version,"version":version}}});
    let manifest = |version: &str| json!({"dependencies":{"is-number":version}}).to_string();
    r.write(path, &manifest("5.0.0"));
    lock["importers"][id] = importer("6.0.0");
    lock["packages"]["is-number@6.0.0"] = json!({"resolution":{}});
    lock["snapshots"]["is-number@6.0.0"] = json!({});
    r.write("pnpm-lock.yaml", &lock.to_string());
    check_workspace(r.0.path(), 0, "baseline");
    r.commit("record the overridden importer");

    r.write(path, &manifest("6.0.0"));
    let stale = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!stale.status.success(), "{}", report(&stale));
    lock["importers"][id] = importer("7.0.0");
    lock["packages"]["is-number@7.0.0"] = json!({"resolution":{}});
    lock["snapshots"]["is-number@7.0.0"] = json!({});
    r.write("pnpm-lock.yaml", &lock.to_string());
    let edit = r.cmd(CLI, &["converge", "HEAD"]);

    fs::remove_file(r.0.path().join(path)).unwrap();
    lock["importers"].as_object_mut().unwrap().remove(id);
    r.write("pnpm-lock.yaml", &lock.to_string());
    let remove = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(
        edit.status.success() && remove.status.success(),
        "edit: {}\nremove: {}",
        report(&edit),
        report(&remove)
    );
    assert_eq!(graph(&edit.stdout)["importers"][id], importer("7.0.0"));
    assert!(graph(&remove.stdout)["importers"].get(id).is_none());

    // A rule and an authored specifier can change while the locked importer stays identical.
    r.write(path, &manifest("6.0.0"));
    lock["importers"][id] = importer("6.0.0");
    lock["overrides"] = json!({"is-number@5.0.0":"6.0.0"});
    r.write(
        "pnpm-workspace.yaml",
        &json!({"packages":["apps/*"],"overrides":lock["overrides"]}).to_string(),
    );
    r.write("pnpm-lock.yaml", &lock.to_string());
    let unchanged = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(unchanged.status.success(), "{}", report(&unchanged));
    assert_eq!(graph(&unchanged.stdout)["importers"][id], importer("6.0.0"));

    // The new extension affects only the release the manifest just stopped using.
    lock["overrides"] = overrides;
    let settings = json!({"packages":["apps/*"],"overrides":lock["overrides"],
        "packageExtensions":{"is-number@6":{"dependencies":{"is-buffer":"2.0.5"}}}});
    r.write("pnpm-workspace.yaml", &settings.to_string());
    // Recorded by pnpm 10.34.9 for the extension above.
    lock["packageExtensionsChecksum"] =
        json!("sha256-zWdDqa44lCRfRipKQcYOcX1RGy6x468mGsfynbmxO5k=");
    lock["importers"][id] = importer("7.0.0");
    for section in ["packages", "snapshots"] {
        lock[section]
            .as_object_mut()
            .unwrap()
            .remove("is-number@6.0.0");
    }
    r.write("pnpm-lock.yaml", &lock.to_string());
    let replaced = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(replaced.status.success(), "{}", report(&replaced));
    assert_eq!(graph(&replaced.stdout)["importers"][id], importer("7.0.0"));
}

#[test]
fn converge_keeps_a_generated_members_peer_pin_across_an_unrelated_edit() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let id = "apps/generated";
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    for (range, pin, link, expected) in [
        ("^1", "1.0.0", "link:../before", "1.0.0"),
        ("^1", "1.1.0", "link:../after", "1.0.0"),
        (">=1", "1.1.0", "link:../after", "1.1.0"),
    ] {
        r.write(
            "apps/generated/package.json",
            &json!({"peerDependencies":{"foo":range},"dependencies":{"local":link}}).to_string(),
        );
        lock["importers"][id] = json!({"dependencies":{"foo":{"specifier":range,"version":pin},"local":{"specifier":link,"version":link}}});
        let key = format!("foo@{pin}");
        lock["packages"][&key] = json!({"resolution":{}});
        lock["snapshots"][&key] = json!({});
        r.write("pnpm-lock.yaml", &lock.to_string());
        if pin == "1.0.0" {
            r.commit("record the generated member's peer");
            continue;
        }
        let result = r.cmd(CLI, &["converge", "HEAD"]);
        assert!(result.status.success(), "{}", report(&result));
        let doc = graph(&result.stdout);
        assert_eq!(
            doc["importers"][id]["dependencies"]["foo"]["version"], expected,
            "{range}"
        );
        assert_eq!(
            doc["importers"][id]["dependencies"]["local"]["version"],
            link
        );
    }
}

#[test]
fn converge_accepts_an_ignored_members_dependency_edit_with_unchanged_dev_engines() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    let mut member = json!({"devEngines":{"packageManager":{"name":"pnpm","version":"10.34.9"}}});
    for spec in ["link:../original", "link:../edited"] {
        member["dependencies"]["local"] = json!(spec);
        lock["importers"]["apps/generated"]["dependencies"]["local"] =
            json!({"specifier":spec,"version":spec});
        r.write("apps/generated/package.json", &member.to_string());
        r.write("pnpm-lock.yaml", &lock.to_string());
        if spec == "link:../original" {
            r.commit("record generated importer");
        }
    }
    let output = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(output.status.success(), "{}", report(&output));
    assert_eq!(
        graph(&output.stdout)["importers"]["apps/generated"],
        lock["importers"]["apps/generated"]
    );
}

#[test]
fn converge_ignores_changes_to_inactive_package_json_settings() {
    let r = Repo::new();
    let mut root = json!({"packageManager":"pnpm@12.21.0"});
    r.write("package.json", &root.to_string());
    r.commit("use pnpm 12");
    root["pnpm"] = json!({"ignoredBuiltDependencies":["build-tool"]});
    r.write("package.json", &root.to_string());
    let result = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    assert_eq!(
        result.stdout,
        fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap()
    );
}

#[test]
fn convergence_uses_the_bootstrap_version_for_unpinned_workspace_configuration() {
    let r = Repo::new();
    let raw = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    let input = with_recorded_manager("12.21.0", &raw);
    r.write("pnpm-lock.yaml", &input);
    r.write("package.json", r#"{"pnpm":"unused by this version"}"#);
    r.commit("lock the package manager");
    check_workspace(r.0.path(), 0, "bootstrap version");
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, input.as_bytes());
}

#[test]
fn workspace_commands_preserve_an_ignored_optional_dependency_even_when_another_member_uses_it() {
    let r = Repo::new();
    let root = json!({"packageManager":"pnpm@10.34.9","optionalDependencies":{"shared":"1.0.0"}});
    let member = json!({"dependencies":{"shared":"1.0.0"}});
    let settings = json!({"packages":["apps/*"],"ignoredOptionalDependencies":["shared"]});
    let lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":["shared"],
        "importers":{".":{},"apps/web":{"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"shared@1.0.0":{"resolution":{}}},"snapshots":{"shared@1.0.0":{}}}).to_string();
    r.write("package.json", &root.to_string());
    r.write("apps/web/package.json", &member.to_string());
    r.write("pnpm-workspace.yaml", &settings.to_string());
    r.write("pnpm-lock.yaml", &lock);
    r.write(
        "context.json",
        &json!({"target":"ours","manifests":{".":root,"apps/web":member},
        "configuration":settings,"configurations":[settings,settings,settings],"patches":{}})
        .to_string(),
    );
    r.commit("installed workspace");
    check_workspace(r.0.path(), 0, "installed lock");
    let mut failures = Vec::new();
    for args in [
        &["converge", "HEAD"][..],
        &["repair", "HEAD"],
        &[
            "merge",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "--context",
            "context.json",
        ],
    ] {
        r.write("pnpm-lock.yaml", &lock);
        let out = r.cmd(CLI, args);
        if !out.status.success() {
            failures.push(format!("{args:?}: {}", report(&out)));
            continue;
        }
        r.write("pnpm-lock.yaml", std::str::from_utf8(&out.stdout).unwrap());
        let check = r.cmd(CLI, &["validate", "--workspace"]);
        if !check.status.success() {
            failures.push(format!("{args:?}: {}", report(&check)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn writing_mixed_optional_exclusions_preserves_the_installers_choices() {
    let r = Repo::new();
    let settings =
        json!({"packages":[],"pmOnFail":"ignore","ignoredOptionalDependencies":["*","!keep"]});
    let mut failures = Vec::new();
    for (version, recorded, filters_on_install, frozen) in [
        ("10.34.9", json!(["!keep", "*"]), true, 0),
        ("11.21.0", json!(["!keep", "*"]), true, 1),
        ("12.4.0", json!(["*", "!keep"]), false, 1),
        ("12.4.1", json!(["*", "!keep"]), true, 0),
    ] {
        let manifest = json!({"packageManager":format!("pnpm@{version}"),
            "optionalDependencies":{"keep":"1.0.0","dev":"2.0.0"},"devDependencies":{"dev":"1.0.0"}});
        let pin = json!({"specifier":"1.0.0","version":"1.0.0"});
        let (importer, dev_key, dev_snapshot) = if filters_on_install {
            (
                json!({"optionalDependencies":{"keep":pin},"devDependencies":{"dev":pin}}),
                "dev@1.0.0",
                json!({}),
            )
        } else {
            (
                json!({"optionalDependencies":{"keep":pin,"dev":{"specifier":"2.0.0","version":"2.0.0"}}}),
                "dev@2.0.0",
                json!({"optional":true}),
            )
        };
        let lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":recorded,
            "importers":{".": importer},"packages":{"keep@1.0.0":{"resolution":{}},dev_key:{"resolution":{}}},
            "snapshots":{"keep@1.0.0":{"optional":true},dev_key:dev_snapshot}});
        r.write("package.json", &manifest.to_string());
        r.write("pnpm-workspace.yaml", &settings.to_string());
        r.write("pnpm-lock.yaml", &lock.to_string());
        r.write(
            "context.json",
            &json!({"target":"ours","manifests":{".":manifest},"configuration":settings,
            "configurations":[settings,settings,settings],"patches":{}})
            .to_string(),
        );
        r.commit("record the installed graph");
        check_workspace(r.0.path(), frozen, version);
        for args in [
            &["converge", "HEAD"][..],
            &["repair", "HEAD"],
            &[
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "context.json",
            ],
        ] {
            let out = r.cmd(CLI, args);
            if !out.status.success() {
                failures.push(format!("{version} {args:?}: {}", report(&out)));
            } else if graph(&out.stdout)["importers"]["."] != importer {
                failures.push(format!(
                    "{version} {args:?}: {}",
                    graph(&out.stdout)["importers"]["."]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn newly_declaring_a_runner_migrates_the_workspace_even_without_a_bootstrap_document() {
    let r = Repo::new();
    r.write("package.json", "{}");
    r.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    r.commit("start with an unspecified pnpm version");
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    r.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npmOnFail: ignore\n",
    );
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout),
        graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes())
    );
}

#[test]
fn converge_accepts_a_pnpm_patch_release_upgrade() {
    let r = Repo::new();
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.8"}"#);
    r.commit("pin package manager");
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout),
        graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes())
    );
}

#[test]
fn converge_replaces_an_invalid_baseline_manager_pin_even_when_the_version_is_unchanged() {
    let repo = Repo::new();
    let project = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let candidate = with_recorded_manager("12.21.0", &project);
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write(
        "pnpm-lock.yaml",
        &candidate.replace(r#""specifier":"12.21.0""#, r#""specifier":"12.20.0""#),
    );
    repo.commit("record the same pnpm version with a stale specifier");
    repo.write("pnpm-lock.yaml", &candidate);

    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let merged = Lockfile::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(
        merged.environment(),
        Lockfile::parse(&candidate).unwrap().environment()
    );
}

#[test]
fn converge_retains_equivalent_qualified_and_plain_pins_for_npm_shorthand() {
    for (target, old_pin, retained) in [
        ("foo", "foo@1.2.0", true),
        ("foo", "1.2.0", true),
        ("other", "other@1.2.0", false),
    ] {
        let repo = Repo::new();
        repo.write("pnpm-workspace.yaml", "packages: []\npmOnFail: ignore\n");
        let writes = |target: &str, version: &str, spec: &str, pin: &str| {
            let key = format!("{target}@{version}");
            repo.write(
                "package.json",
                &json!({"packageManager":"pnpm@12.21.0","dependencies":{"foo":spec}}).to_string(),
            );
            repo.write("pnpm-lock.yaml", &json!({"lockfileVersion":"9.0",
                "importers":{".":{"dependencies":{"foo":{"specifier":spec,"version":pin}}}},
                "packages":{&key:{"resolution":{"integrity":"sha512-fixture"}}},"snapshots":{&key:{}}
            }).to_string());
        };
        writes(target, "1.2.0", &format!("npm:{target}@^1"), old_pin);
        repo.commit("record the baseline dependency");
        writes("foo", "1.3.0", "npm:1", "1.3.0");

        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        let doc = graph(&out.stdout);
        let dep = &doc["importers"]["."]["dependencies"]["foo"];
        assert_eq!(dep["specifier"], "npm:1");
        assert_eq!(dep["version"], if retained { old_pin } else { "1.3.0" });
    }
}
