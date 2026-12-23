use super::*;

fn project(locked: Option<(&str, &str)>) -> Value {
    let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    if let Some((name, range)) = locked {
        let version = if range == "*" {
            "1.0.0"
        } else {
            range.trim_start_matches('^')
        };
        lock["importers"]["."]["dependencies"][name] = json!({"specifier":range,"version":version});
        let key = format!("{name}@{version}");
        lock["packages"][&key] = json!({"resolution":{}});
        lock["snapshots"][key] = json!({});
    }
    lock
}

#[test]
fn workspace_compatibility_follows_the_runner_and_the_members_own_version() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "pnpm-workspace.yaml", "packages: []\n");
    for (pnpm, package, version, edge) in [
        ("11.20.0", "@nuxt/vite-builder", "4.5.2", None),
        (
            "11.21.0",
            "@nuxt/vite-builder",
            "4.4.0",
            Some(("unplugin", "^2.3.5")),
        ),
        (
            "11.24.0",
            "@nuxt/vite-builder",
            "4.5.0",
            Some(("unplugin", "^3.3.0")),
        ),
        ("11.24.0", "@nuxt/vite-builder", "3.0.0", None),
        (
            "11.28.0",
            "@angular/build",
            "20.0.0",
            Some(("tslib", "^2.3.0")),
        ),
        ("11.28.1", "@nuxt/vite-builder", "4.5.2", None),
        (
            "12.0.0",
            "@nuxt/vite-builder",
            "4.5.2",
            Some(("unplugin", "^3.3.0")),
        ),
        (
            "12.7.0",
            "@nuxt/vite-builder",
            "4.5.2",
            Some(("unplugin", "^3.3.0")),
        ),
        ("12.8.0", "@nuxt/vite-builder", "4.5.2", None),
        ("12.0.0-rc.1", "@nuxt/vite-builder", "4.5.2", None),
        (
            "12.0.0-rc.2",
            "@nuxt/vite-builder",
            "4.5.2",
            Some(("unplugin", "^3.3.0")),
        ),
        ("12.0.0-rc.6", "@eslint/core", "1.0.0", None),
        (
            "12.0.0-rc.7",
            "@eslint/core",
            "1.0.0",
            Some(("json-schema", "*")),
        ),
        (
            "12.0.0-rc.9",
            "@eslint/core",
            "1.0.0",
            Some(("json-schema", "*")),
        ),
        ("12.0.0-rc.10", "@eslint/core", "1.0.0", None),
    ] {
        write_input(
            root,
            "package.json",
            json!({"name":package,"version":version}),
        );
        let active = edge.is_some();
        let other = if active {
            None
        } else {
            Some(("unplugin", "^3.3.0"))
        };
        for (pin, status) in [(edge, 0), (other, 1)] {
            write_input(
                root,
                "pnpm-lock.yaml",
                with_recorded_manager(pnpm, &project(pin).to_string()),
            );
            let output = check_workspace(root, status, (pnpm, package, version, pin));
            if status == 1 {
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("dependency "),
                    "{}",
                    report(&output)
                );
            }
        }
    }
}

#[test]
fn workspace_overrides_and_read_package_observe_stock_extension_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let extension = json!({"@nuxt/vite-builder@>=4.5.0":{"dependencies":{"unplugin":"^4.0.0"}}});
    // Recorded by pnpm 11.24.0 for this packageExtensions table.
    let checksum = "sha256-wYqlx/B12Y7UeFK01mz+DCKr2LYAVeXGAEbJg09sJv0=";
    for (ignore, configured, authored, expected) in [
        (false, false, Some("4.0.0"), Some("4.0.0")),
        (false, false, None, Some("^3.3.0")),
        (true, false, None, None),
        (false, true, None, Some("^3.3.0")),
        (true, true, None, Some("^4.0.0")),
    ] {
        let mut manifest = json!({"name":"@nuxt/vite-builder","version":"4.5.2"});
        if let Some(raw) = authored {
            manifest["dependencies"]["unplugin"] = raw.into();
        }
        let mut settings = json!({"packages":[],"ignoreCompatibilityDb":ignore});
        if configured {
            settings["packageExtensions"] = extension.clone();
        }
        write_input(root, "package.json", manifest);
        write_input(root, "pnpm-workspace.yaml", settings);
        let mut lock = project(expected.map(|range| ("unplugin", range)));
        if configured {
            lock["packageExtensionsChecksum"] = checksum.into();
        }
        write_input(
            root,
            "pnpm-lock.yaml",
            with_recorded_manager("11.24.0", &lock.to_string()),
        );
        check_workspace(root, 0, (ignore, configured, authored));
    }
    let overrides = json!({"unplugin":"4.0.0"});
    write_input(
        root,
        "pnpm-workspace.yaml",
        json!({"packages":[], "overrides":overrides}),
    );
    let mut lock = project(Some(("unplugin", "4.0.0")));
    lock["overrides"] = overrides;
    write_input(
        root,
        "pnpm-lock.yaml",
        with_recorded_manager("11.24.0", &lock.to_string()),
    );
    check_workspace(root, 0, "workspace override of a built-in dependency");

    // A user hook may intentionally remove a compatibility dependency.
    let hook = r#"export const hooks = {readPackage(pkg){if(pkg.name==="@nuxt/vite-builder"){if(pkg.dependencies?.unplugin!=="^3.3.0")throw Error("missing stock extension"); delete pkg.dependencies.unplugin;}return pkg;}};"#;
    write_input(root, "pnpm-workspace.yaml", "packages: []\n");
    write_input(root, ".pnpmfile.mjs", hook);
    for (pin, status) in [(None, 0), (Some(("unplugin", "^3.3.0")), 1)] {
        let mut lock = project(pin);
        lock["pnpmfileChecksum"] = sha256_hook(hook).into();
        write_input(
            root,
            "pnpm-lock.yaml",
            with_recorded_manager("11.24.0", &lock.to_string()),
        );
        check_workspace(root, status, pin);
    }
}

#[test]
fn explicit_merge_context_uses_the_final_declarations_even_when_every_parent_has_an_old_pin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "parent", project(Some(("unplugin", "4.0.0"))));
    for disabled in [false, true] {
        let config = json!({"packageManager":"pnpm@11.24.0","ignoreCompatibilityDb":disabled});
        // An effective manifest can omit this edge after readPackage, or after
        // an authored deletion with the compatibility database disabled.
        let context = json!({"target":"ours","configuration":config,
            "configurations":[config,config,config],"patches":{},
            "manifests":{".":{"name":"@nuxt/vite-builder","version":"4.5.2"}}});
        write_input(root, "context", context);
        let output = Command::new(CLI)
            .current_dir(root)
            .args([
                "merge",
                "--context",
                "context",
                "parent",
                "parent",
                "parent",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", report(&output));
        assert!(
            graph(&output.stdout)["importers"]["."]["dependencies"]
                .get("unplugin")
                .is_none()
        );
    }
}

#[test]
fn additional_workspace_selector_supplies_a_dependency_alongside_builtin_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (folder, name, version) in [
        ("vite", "@nuxt/vite-builder", "4.5.2"),
        ("plugin", "unplugin", "3.3.0"),
        ("addon", "addon", "1.0.0"),
    ] {
        write_input(
            root,
            &format!("{folder}/package.json"),
            json!({"name":name,"version":version}),
        );
    }
    // Both stock runners record the same two dependency pins.
    let hook = r#"export const hooks = {readPackage(pkg) { if (pkg.name === "@nuxt/vite-builder" && (pkg.dependencies?.unplugin !== "^3.3.0" || pkg.dependencies?.addon !== "workspace:*")) throw Error("missing effective workspace dependency"); return pkg; }};"#;
    for (pnpm, checksum, reads_packages) in [
        (
            "11.24.0",
            "sha256-IA27lsKyZVF5THiMbjXLCKjxtFo2VwEtyfZj1nDddcc=",
            true,
        ),
        (
            "12.7.0",
            "sha256-yLTJbAA0gYK1sCDUqhnIzGxviQG74rNakzzjj2fysP0=",
            false,
        ),
    ] {
        let mut rules = json!({
            "@nuxt/vite-builder@>=4.5.0":{"dependencies":{"unplugin":"^4.0.0"}},
            "@nuxt/vite-builder@4.5.2":{"dependencies":{"addon":"workspace:*"}}
        });
        if reads_packages {
            rules["@nuxt/vite-builder@>=4.5.0"]["optionalDependencies"] = Value::Null;
        }
        write_input(
            root,
            "pnpm-workspace.yaml",
            json!({"packages":["vite","plugin","addon"],
            "packageExtensions":rules,"preferWorkspacePackages":true,"linkWorkspacePackages":true}),
        );
        write_input(
            root,
            "package.json",
            json!({"name":"root","version":"1.0.0","packageManager":format!("pnpm@{pnpm}")}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","packageExtensionsChecksum":checksum,
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{},"addon":{},"plugin":{},"vite":{"dependencies":{
                "addon":{"specifier":"workspace:*","version":"link:../addon"},
                "unplugin":{"specifier":"^3.3.0","version":"link:../plugin"}
            }}}
        });
        if reads_packages {
            write_input(root, ".pnpmfile.mjs", hook);
            lock["pnpmfileChecksum"] = sha256_hook(hook).into();
        } else {
            fs::remove_file(root.join(".pnpmfile.mjs")).unwrap();
        }
        for (keep_addon, status) in [(true, 0), (false, 1)] {
            if !keep_addon {
                lock["importers"]["vite"]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("addon");
            }
            write_input(
                root,
                "pnpm-lock.yaml",
                with_recorded_manager(pnpm, &lock.to_string()),
            );
            let result = check_workspace(root, status, (pnpm, keep_addon));
            if !keep_addon {
                assert!(
                    report(&result).contains("dependency addon"),
                    "{}",
                    report(&result)
                );
            }
        }
    }
}

#[test]
fn package_extension_checksums_follow_the_runners_serialized_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    // Recorded by stock pnpm 11.24.0 (raw JS object) and 12.7.0
    // (typed extension). An explicitly false optional flag remains meaningful.
    for (rule, js, native) in [
        (
            json!({"dependencies":null,"optionalDependencies":null,"peerDependencies":null,"peerDependenciesMeta":null}),
            "sha256-bjF/CnKVDfizJD43BNV9WAxp++kd6jrsdTwu1dLA3Cw=",
            "sha256-AFedokYB5kHoneQZflHGVHEF7xPoW3lDgrPcwUGZVhc=",
        ),
        (
            json!({"comment":"declaration"}),
            "sha256-q0vGEjIzesM7GCXc+Fo3UI/HESDFvvUbq6Eo0kvE7RI=",
            "sha256-AFedokYB5kHoneQZflHGVHEF7xPoW3lDgrPcwUGZVhc=",
        ),
        (
            json!({"comment":"declaration","dependencies":{}}),
            "sha256-uQRNW6SqUoJi3MrC8UMMeO6kZx8jA+vDLu0gasBqriw=",
            "sha256-lvIG1LHVcdoomhRn5RiWTEkfS6cMZNqZMsxTkdqlGqc=",
        ),
        (
            json!({"peerDependenciesMeta":{"host":{"optional":false,"comment":"label"}}}),
            "sha256-J5CWXMo99FaTMqLVWRJb9/PqWytmcjwf/XRfDS0gkZA=",
            "sha256-UuXjQrkIHn4vacgV2e0uIzvIgHnZcki5iIDkWj9MPcE=",
        ),
        (
            json!({"peerDependenciesMeta":{"host":{"optional":null}}}),
            "sha256-tlGpcw4A276FolEx3vRdwGyBHg9iSTrCfWr4aCCFJI4=",
            "sha256-WcsmLKkU8OaBc5TSX1BLOweqx72zT3ZEp1Jq+FmbqAo=",
        ),
        (
            json!({"peerDependenciesMeta":{"host":{"comment":"label"}}}),
            "sha256-TyJq8RANMioPLmrmgz4Dmz88kyhw2XHDJrFdQgCG0rI=",
            "sha256-WcsmLKkU8OaBc5TSX1BLOweqx72zT3ZEp1Jq+FmbqAo=",
        ),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            json!({"packages":[],"packageExtensions":{"unused@*":rule}}),
        );
        for (pnpm, expected, stale) in [("11.24.0", js, native), ("12.7.0", native, js)] {
            for (checksum, status) in [(expected, 0), (stale, 1)] {
                let lock = json!({"lockfileVersion":"9.0","packageExtensionsChecksum":checksum,"importers":{".":{}}});
                write_input(
                    root,
                    "pnpm-lock.yaml",
                    with_recorded_manager(pnpm, &lock.to_string()),
                );
                let output = check_workspace(root, status, (pnpm, checksum));
                if status != 0 {
                    assert!(report(&output).contains("packageExtensionsChecksum differs"));
                }
            }
        }
    }
}
