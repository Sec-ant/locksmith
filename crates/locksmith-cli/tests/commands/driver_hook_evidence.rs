use super::*;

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
