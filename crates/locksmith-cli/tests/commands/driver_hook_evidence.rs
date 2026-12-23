use super::*;

#[test]
fn recovering_duplicate_snapshots_requires_an_independent_publication_witness() {
    let hook = "exports.hooks={readPackage(p){if(p.name==='widget')p.dependencies.child='1.0.0';return p}};\n";
    let checksum = sha256_hook(hook);
    for duplicate_topic in [false, true] {
        let repo = Repo::new();
        repo.write(".pnpmfile.cjs", hook);
        let record = |repo: &Repo, duplicate: Option<&str>| {
            record_hook_checksum(repo, &checksum);
            if let Some(key) = duplicate {
                let raw = fs::read_to_string(repo.0.path().join("pnpm-lock.yaml")).unwrap();
                let repeated = format!(r#""snapshots":{{"{key}":{{}},"#);
                repo.write(
                    "pnpm-lock.yaml",
                    &raw.replacen(r#""snapshots":{"#, &repeated, 1),
                );
            }
        };
        record(&repo, (!duplicate_topic).then_some("left@1.0.0"));
        repo.commit("record the original hook and lock");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            record(
                repo,
                (duplicate_topic && side == "theirs").then_some("right@3.0.0"),
            );
        });
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        if duplicate_topic {
            assert_eq!(merged.status.code(), Some(1), "{}", report(&merged));
            let diagnostic = report(&merged);
            assert!(
                diagnostic.contains("right@3.0.0")
                    && diagnostic.contains("verified package records"),
                "{diagnostic}"
            );
            assert_eq!(
                repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
                    .lines()
                    .count(),
                3
            );
        } else {
            assert!(merged.status.success(), "{}", report(&merged));
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        }
    }
}

#[test]
fn duplicate_bootstrap_recovery_checks_compact_hook_evidence_with_its_source_runner() {
    let repo = Repo::new();
    let hook = "exports.hooks={readPackage(p){if(p.name==='widget')p.dependencies.child='1.0.0';return p}};\n";
    let selector = "lib@>=1.0.0 <1.0.9007199254740991";
    repo.write(".pnpmfile.cjs", hook);
    repo.write("lib.patch", "old\n");
    let config = json!({"packages":[],"pmOnFail":"ignore","lockfile":{"format":"v13"},"patchedDependencies":{selector:"lib.patch"}});
    repo.write("pnpm-workspace.yaml", &config.to_string());
    let write = |side: &str, adds_lib: bool, duplicate: bool| {
        let dependencies = if adds_lib {
            json!({"lib":"1.1.0"})
        } else {
            json!({})
        };
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":"pnpm@12.30.1","dependencies":dependencies})
                .to_string(),
        );
        let packages = if adds_lib {
            json!({"lib@1.1.0":{"integrity":"sha512-lib"}})
        } else {
            json!({})
        };
        let doc = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
            "dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false,
            "patchedDependencies":{selector:"01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee"},
            "pnpmfileChecksum":sha256_hook(hook)},
            "projects":{".":{"dependencies":dependencies}},"packages":packages});
        let project = format!("# {side}\n{doc}\n");
        // The only parent with the transformed release declares its runner
        // in package.json but carries no bootstrap document.
        let mut raw = if adds_lib {
            project
        } else {
            with_recorded_manager("12.30.1", &project)
        };
        if duplicate {
            raw = raw.replacen(r#""snapshots":{"#, r#""snapshots":{"pnpm@12.30.1":{},"#, 1);
        }
        repo.write("pnpm-lock.yaml", &raw);
    };
    write("base", false, true);
    repo.commit("record duplicate bootstrap records");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    write("main", false, false);
    repo.commit("deduplicate the bootstrap");
    repo.git(&["switch", "topic"]);
    write("topic", true, false);
    repo.commit("add the only publication witness");
    repo.git(&["switch", "main"]);
    let result = repo.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(result.status.success(), "{}", report(&result));
    let out = Lockfile::parse(&repo.git(&["show", ":pnpm-lock.yaml"])).unwrap();
    assert!(
        out.workspace_closure()
            .unwrap()
            .snapshots
            .contains("lib@1.1.0")
    );
}

#[test]
fn a_git_merge_keeps_an_installed_peer_when_its_fold_lacks_hook_evidence() {
    let read = "exports.hooks={readPackage(p){if(p.name==='bundle')p.dependencies.marker='1.0.0';return p}};\n";
    let final_only = "exports.hooks={afterAllResolved(lock){return lock}};\n";
    for (hook, ancestor_has_hook, observer, expected_host) in [
        (read, false, false, "2.0.0"),
        (read, false, true, "1.0.0"),
        (read, true, false, "1.0.0"),
        (final_only, false, false, "1.0.0"),
    ] {
        let repo = Repo::new();
        repo.git(&["config", "locksmith.mainline", "refs/heads/main"]);
        repo.write(
            "pnpm-workspace.yaml",
            "packages: ['apps/*']\npmOnFail: ignore\ndedupePeers: true\n",
        );
        let write = |stable: bool, feature: bool, witness: bool, active_hook: Option<&str>| {
            let mut doc = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
                "importers":{".":{}}, "packages":{}, "snapshots":{}
            });
            if let Some(source) = active_hook {
                repo.write(".pnpmfile.cjs", source);
                doc["pnpmfileChecksum"] = sha256_hook(source).into();
            }
            let artifact = json!({"resolution":{"integrity":"sha512-fixture"}});
            for (id, enabled, consumer, range, host) in [
                ("apps/web", stable, "widget", "^1", "1.0.0"),
                ("apps/feature", feature, "addon", "*", "2.0.0"),
                ("apps/observer", witness, "addon", "*", "1.0.0"),
            ] {
                let mut manifest = json!({});
                doc["importers"][id] = json!({});
                if enabled {
                    let bound = format!("1.0.0(host@{host})");
                    let release = format!("{consumer}@1.0.0");
                    doc["packages"][&release] = artifact.clone();
                    doc["packages"][release]["peerDependencies"] = json!({"host":range});
                    doc["packages"][format!("host@{host}")] = artifact.clone();
                    doc["snapshots"][format!("host@{host}")] = json!({});
                    doc["snapshots"][format!("{consumer}@{bound}")] =
                        json!({"dependencies":{"host":host}});
                    let direct = if consumer == "addon" {
                        let key = format!("bundle@{bound}");
                        doc["packages"]["bundle@1.0.0"] = artifact.clone();
                        doc["snapshots"][&key] = json!({"dependencies":{"addon":bound},"transitivePeerDependencies":["host"]});
                        if active_hook == Some(read) {
                            doc["snapshots"][key]["dependencies"]["marker"] = "1.0.0".into();
                            doc["packages"]["marker@1.0.0"] = artifact.clone();
                            doc["snapshots"]["marker@1.0.0"] = json!({});
                        }
                        "bundle"
                    } else {
                        "widget"
                    };
                    manifest["dependencies"][direct] = "1.0.0".into();
                    doc["importers"][id]["dependencies"][direct] =
                        json!({"specifier":"1.0.0","version":bound});
                    if id == "apps/observer" {
                        manifest["dependencies"]["host"] = host.into();
                        doc["importers"][id]["dependencies"]["host"] =
                            json!({"specifier":host,"version":host});
                    }
                }
                repo.write(&format!("{id}/package.json"), &manifest.to_string());
            }
            repo.write("pnpm-lock.yaml", &doc.to_string());
        };
        write(false, false, false, ancestor_has_hook.then_some(hook));
        repo.commit("record the common project");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|_, side| {
            write(
                side == "ours",
                side == "theirs",
                observer && side == "ours",
                Some(hook),
            );
        });
        let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert!(merge.status.success(), "{}", report(&merge));
        let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
        let expected = format!("1.0.0(host@{expected_host})");
        assert_eq!(
            merged["importers"]["apps/feature"]["dependencies"]["bundle"]["version"],
            expected
        );
        let bundle = &merged["snapshots"][format!("bundle@{expected}")]["dependencies"];
        assert_eq!(bundle["addon"], expected);
        if hook == read {
            assert_eq!(bundle["marker"], "1.0.0");
        }
    }
}

#[test]
fn a_git_merge_reports_invalid_publication_hook_data_when_folding() {
    const BEFORE: &str =
        include_str!("../../../locksmith/tests/fixtures/file-provider/noimport-base.yaml");
    const WITH_PLUGIN: &str =
        include_str!("../../../locksmith/tests/fixtures/file-provider/noimport-donor.yaml");
    const ENGINE: &[u8] =
        include_bytes!("../../../locksmith/tests/fixtures/file-provider/engine.tgz");
    let hook = "exports.hooks={readPackage(p){if(p.name==='widget')p.peerDependencies.engine=require('./versions.json').range;return p}};\n";
    let checksum = sha256_hook(hook);
    let lock = |yaml: &str| format!("pnpmfileChecksum: {checksum}\n{yaml}");
    let repo = Repo::new();
    repo.git(&["config", "locksmith.mainline", "refs/heads/main"]);
    repo.write(
        "package.json",
        r#"{"private":true,"packageManager":"pnpm@10.33.2"}"#,
    );
    repo.write("pnpm-workspace.yaml", "packages: ['apps/new', 'apps/stable']\nautoInstallPeers: true\ndedupePeers: true\nlinkWorkspacePackages: false\noverrides:\n  host@1.0.0>engine: file:assets/engine.tgz\n");
    repo.write(
        "apps/stable/package.json",
        r#"{"dependencies":{"anchor":"1.0.0"}}"#,
    );
    repo.write("apps/new/package.json", "{}");
    fs::create_dir(repo.0.path().join("assets")).unwrap();
    fs::write(repo.0.path().join("assets/engine.tgz"), ENGINE).unwrap();
    repo.write(".pnpmfile.cjs", hook);
    repo.write("versions.json", r#"{"range":"^1.0.0"}"#);
    repo.write("pnpm-lock.yaml", &lock(BEFORE));
    repo.commit("install the existing consumer");
    repo.git(&["branch", "-f", "topic", "HEAD"]);

    // Editing only the formatting on main makes Git invoke the lockfile driver.
    repo.write(
        "pnpm-lock.yaml",
        &format!("{}\n# Existing installation\n", lock(BEFORE)),
    );
    repo.commit("annotate the mainline lock");
    repo.git(&["checkout", "topic"]);
    repo.write(
        "apps/new/package.json",
        r#"{"dependencies":{"plugin":"1.0.0"}}"#,
    );
    repo.write("pnpm-lock.yaml", &lock(WITH_PLUGIN));
    repo.write("versions.json", "{");
    repo.commit("add the consumer and an incomplete hook input");
    repo.git(&["checkout", "main"]);

    let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
    assert_eq!(merge.status.code(), Some(1), "{}", report(&merge));
    assert!(
        report(&merge).contains("could not read workspace input"),
        "{}",
        report(&merge)
    );
    assert_eq!(
        repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn final_only_hook_checks_the_merged_lock_without_publication_witnesses() {
    for reject in [false, true] {
        let repo = Repo::new();
        let outcome = if reject {
            "throw Error('final policy rejected merge')"
        } else {
            "return lock"
        };
        let hook = format!(
            r#"exports.hooks = {{afterAllResolved(lock) {{
            const web = lock.importers["apps/web"];
            if (web.dependencies.left !== '2.0.0' || web.devDependencies.right !== '3.0.0')
                throw Error('expected both branch changes');
            {outcome}
        }}}}"#
        );
        let digest = sha256_hook(&hook);
        repo.write(".pnpmfile.cjs", &hook);
        record_hook_checksum(&repo, &digest);
        repo.commit("final lock policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, _| record_hook_checksum(r, &digest));
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), !reject, "{}", report(&merged));
        if reject {
            assert!(
                report(&merged).contains("final policy rejected merge"),
                "{}",
                report(&merged)
            );
        } else {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        }
    }
}

#[test]
fn git_driver_merges_independent_changes_with_a_verified_identity_hook() {
    let hook = "module.exports = { hooks: { readPackage(pkg) { return pkg } } };\n";
    // This is the checksum written by pnpm for the complete module above.
    let digest = "sha256-vo6s4hvCrng+nEeHd4VIGWjq13QkjXvZZ26v4bPPZv4=";
    for (recorded, local_hook, global_hook, success) in [
        (digest, true, false, true),
        ("stale", true, false, false),
        (digest, true, true, false),
        (digest, false, false, false),
    ] {
        let repo = Repo::new();
        if local_hook {
            repo.write(".pnpmfile.cjs", hook);
        }
        if global_hook {
            repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
            repo.write(
                "global.cjs",
                "module.exports = require('./transforms.cjs');\n",
            );
            repo.write(
                "transforms.cjs",
                "module.exports = {hooks:{readPackage(p){return p}}};\n",
            );
        }
        record_hook_checksum(&repo, recorded);
        repo.commit("record repository hook");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, side| {
            r.write(&format!("src/{side}.ts"), "export {};\n");
            record_hook_checksum(r, recorded);
        });
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), success, "{}", report(&merged));
        if success {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merged).contains("effective workspace declarations"),
                "{}",
                report(&merged)
            );
        }
    }
}

#[test]
fn git_driver_keeps_conflict_when_a_hook_can_observe_both_branches() {
    for input in [
        "apps/web/package.json",
        "package.json",
        "versions.json",
        "symlink",
    ] {
        if input == "symlink" && !cfg!(unix) {
            continue;
        }
        let repo = Repo::new();
        let original = repo.git(&["show", "HEAD:apps/web/package.json"]);
        let manifest = original.replace("\n}\n", ",\n  \"version\": \"1.0.0\"\n}\n");
        repo.write("apps/web/package.json", &manifest);
        let source = match input {
            "versions.json" => "require('./versions.json').version",
            "package.json" => "require('./package.json').version",
            _ => "p.version",
        };
        if input == "symlink" {
            #[cfg(unix)]
            {
                let path = repo.0.path().join("apps/web/package.json");
                repo.write("manifest-store/package.json", &manifest);
                fs::remove_file(&path).unwrap();
                std::os::unix::fs::symlink("../../manifest-store/package.json", path).unwrap();
            }
        }
        let hook = format!(
            "module.exports={{hooks:{{readPackage(p){{if(p.name==='web' && {source}==='2.0.0' && p.dependencies.left==='2.0.0') p.dependencies.extra='1.0.0';return p}}}}}};\n"
        );
        repo.write(".pnpmfile.cjs", &hook);
        let checksum = match source {
            "require('./versions.json').version" => {
                "sha256-J7CuT+Ji+Nt0u1/QvW5tahDkq9OCdM6/lZmKMaOukM8="
            }
            "require('./package.json').version" => {
                "sha256-qv8Zsk2dNkSbWhae5xaELIxGrvfltVLBhLMcsh+GcdU="
            }
            _ => "sha256-m98TZkZWzcmCOGgsWR5sV1zmjDeAX3uRLKACTAEQnv4=",
        };
        let changed = if input == "symlink" {
            "apps/web/package.json"
        } else {
            input
        };
        if changed != "apps/web/package.json" {
            repo.write(
                changed,
                r#"{"version":"1.0.0","packageManager":"pnpm@10.34.9"}"#,
            );
        }
        record_hook_checksum(&repo, checksum);
        repo.commit("workspace before either input changed");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        let contents = fs::read_to_string(repo.0.path().join(changed)).unwrap();
        repo.write(
            changed,
            &contents
                .replace(r#""version": "1.0.0""#, r#""version": "2.0.0""#)
                .replace(r#""version":"1.0.0""#, r#""version":"2.0.0""#),
        );
        pin_right(&repo, "1.1.0");
        repo.commit("change the other hook input");
        repo.git(&["switch", "topic"]);
        repo.side("ours");
        repo.write(
            "apps/web/package.json",
            &manifest.replace(r#""left": "1.0.0""#, r#""left": "2.0.0""#),
        );
        record_hook_checksum(&repo, checksum);
        repo.commit("upgrade the dependency");
        repo.git(&["switch", "main"]);
        let out = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(out.status.code(), Some(1), "{input}: {}", report(&out));
        assert!(
            report(&out).contains("dependencies / extra"),
            "{input}: {}",
            report(&out)
        );
        assert_eq!(
            repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
                .lines()
                .count(),
            3
        );
    }
}

#[test]
fn git_driver_requires_checkout_independent_publication_transforms_across_edits() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    // These callbacks behave identically on the workspace projects. Only the
    // manifest-only policies can witness publications across checkouts.
    let mut many_rules = String::from("const pin = p => {");
    for id in 0..512 {
        many_rules.push_str(&format!(
            "if (p.name === 'package-{id}') {{ p.dependencies.child = '2.0.0' }}\n"
        ));
    }
    many_rules.push_str("return p.dependencies.child || '1.0.0' };");
    let hooks = [
        (many_rules.as_str(), "pin(p)", true),
        (
            "const pin = v => v.startsWith('2.') ? '2.0.0' : '1.0.0';",
            "pin(p.version)",
            true,
        ),
        (
            "const pin = () => require('./choice.json').v;",
            "pin()",
            false,
        ),
        (
            "let count = 0; const pin = () => String(++count);",
            "pin()",
            false,
        ),
    ];
    for (helper, value, reusable) in hooks {
        let repo = Repo::new();
        let hook = format!(
            "{helper}\nexports.hooks = {{ readPackage(p) {{ if (p.name === 'widget') p.dependencies.child = {value}; return p }} }}"
        );
        let digest = format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&hook))
        );
        repo.write(".pnpmfile.cjs", &hook);
        repo.write("choice.json", r#"{"v":"1.0.0"}"#);
        record_hook_checksum(&repo, &digest);
        repo.commit("record publication policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            repo.write(&format!("src/{side}.ts"), "export {}");
            if side == "ours" {
                repo.write("choice.json", r#"{"v":"2.0.0"}"#);
            }
            record_hook_checksum(repo, &digest);
        });
        let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(
            merge.status.success(),
            reusable,
            "{helper}: {}",
            report(&merge)
        );
        if reusable {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merge).contains("verified package records"),
                "{}",
                report(&merge)
            );
        }
    }
}
