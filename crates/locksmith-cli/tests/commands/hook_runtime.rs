use super::*;

#[test]
fn pnpmfile_reads_helpers_from_the_selected_revision_and_awaits_results() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    let source = r#"const path = require('node:path')
const fs = require('fs')
const range = require('./rules/read.cjs')
if (!fs.existsSync(process.cwd())) throw Error('missing workspace directory')
if (('NODE_ENV' in process.env) !== (process.env.NODE_ENV !== undefined) ||
    Object.hasOwn(process.env, 'NODE_ENV') !== (process.env.NODE_ENV !== undefined)) throw Error('inconsistent environment')
exports.hooks = {
  preResolution({lockfileDir}) {
    if (path.resolve('.') !== lockfileDir) throw Error('wrong working directory')
  },
  async readPackage(pkg) {
    if (pkg.name === 'web') pkg.dependencies.left = await range()
    return pkg
  }
}"#;
    repo.write(".pnpmfile.cjs", source);
    repo.write(
        "rules/read.cjs",
        "module.exports = async () => require('./policy')",
    );
    repo.write("rules/policy/package.json", r#"{"main":"choice"}"#);
    repo.write("rules/policy/choice/index.json", r#""wrong""#);
    repo.write("rules/policy/choice.json", r#""1.0.0""#);
    record_hook_checksum(
        &repo,
        &format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
        ),
    );
    repo.commit("commit hook and its helper");
    let validate = || repo.cmd(CLI, &["validate", "--workspace"]);
    let valid = Command::new(CLI)
        .args(["validate", "--workspace"])
        .current_dir(repo.0.path())
        .env("NODE_ENV", "test")
        .output()
        .unwrap();
    assert!(valid.status.success(), "{}", report(&valid));
    repo.write("rules/policy/choice.json", r#""^1.0.0""#);
    let stale = validate();
    assert_eq!(stale.status.code(), Some(1), "{}", report(&stale));
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "1.0.0"
    );
    repo.commit("change only the imported rule");
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "^1.0.0"
    );
    fs::write(repo.0.path().join("pnpm-lock.yaml"), repaired.stdout).unwrap();
    let converged = repo.cmd(CLI, &["converge", "HEAD^"]);
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(
        graph(&converged.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "^1.0.0"
    );
}

#[test]
fn commonjs_hooks_respect_the_module_format_of_the_resolved_file() {
    let repo = Repo::new();
    let helper = "if (typeof module !== 'undefined') module.exports = {legacy: true}";
    repo.write("rules/helper.js", helper);
    let hook = r#"exports.hooks = {readPackage(pkg) {
      // An optional loader fallback must not authorize a different manifest.
      try { if (!require('./rules/helper').legacy) delete pkg.dependencies.left } catch {}
      return pkg
    }}"#;
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    for package_type in ["commonjs", "module"] {
        repo.write(
            "rules/package.json",
            &json!({"type":package_type}).to_string(),
        );
        repo.commit("set the helper package type");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            if package_type == "commonjs" {
                assert!(out.status.success(), "{}", report(&out));
            } else {
                assert!(
                    !out.status.success() && out.stdout.is_empty(),
                    "{}",
                    report(&out)
                );
                let error = String::from_utf8_lossy(&out.stderr);
                assert!(
                    error.contains("Synchronous require() of ES module")
                        && error.contains("helper.js"),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn configured_js_entry_uses_its_package_module_format() {
    let repo = Repo::new();
    let source = "export const hooks = { afterAllResolved() { throw Error('entry executed') } }";
    repo.write("rules/package.json", r#"{"type":"module"}"#);
    repo.write("rules/entry.js", source);
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: rules/entry.js\n",
    );
    record_hook_checksum(&repo, &sha256_hook(source));
    repo.commit("configure an ES module with a js extension");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty() && report(&out).contains("entry executed"),
        "{}",
        report(&out)
    );
}

#[test]
fn catching_an_esm_require_at_hook_startup_cannot_hide_the_unsupported_input() {
    let repo = Repo::new();
    let hook = "try { require('./rules/helper.js') } catch {}
exports.hooks = {}";
    repo.write(".pnpmfile.cjs", hook);
    repo.write("rules/package.json", "{}");
    repo.write("rules/helper.js", "export const legacy = true");
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.commit("require an untyped ES module at startup");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
    assert!(
        report(&out).contains("Synchronous require() of ES module"),
        "{}",
        report(&out)
    );
}

#[test]
fn esm_pnpmfile_checks_the_final_lock_and_propagates_hook_failures() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: .pnpmfile.mjs\n",
    );
    let source = r#"import { message } from './policy/index.js'
export const hooks = {async afterAllResolved(lock) {
  if (lock.importers['apps/web'].specifiers.left !== '1.0.0') throw Error('unexpected lock representation')
  const error = message()
  if (error) throw Error(error)
  return lock
}}"#;
    repo.write(".pnpmfile.mjs", source);
    repo.write("policy/ready.js", "await Promise.resolve()");
    repo.write(
        "policy/rules/text.js",
        "module.exports = file => require('fs').readFileSync(file, 'utf8')",
    );
    repo.write(
        "policy/index.js",
        r#"import './ready.js'
import read from './rules/text.js'
import cachedRead from './rules/cached.cjs'
import path, {join, posix, win32} from 'node:path'
import unix from 'node:path/posix'
import windows from 'path/win32'
if (unix !== posix || windows !== win32 || unix.sep !== '/' || windows.sep !== '\\') throw Error('wrong path dialect')
if (path !== (process.platform === 'win32' ? windows : unix)) throw Error('wrong default path dialect')
const sibling = path.relative(join(process.cwd(), 'apps', 'sdk'), join(process.cwd(), 'packages', 'lib'))
const expected = ['..', '..', 'packages', 'lib'].join(path.sep)
if (path.normalize(sibling) !== expected || join('..', '..', 'packages', 'lib') !== expected) throw Error('lost relative parents')
if (read !== cachedRead) throw Error('CommonJS helper ran twice')
export function message() { return read(join(import.meta.dirname, '..', 'policy.txt')) }"#,
    );
    repo.write(
        "policy/rules/cached.cjs",
        "module.exports = require('./text.js')",
    );
    repo.write("policy.txt", "");
    record_hook_checksum(
        &repo,
        &format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
        ),
    );
    for (policy, rules) in [
        (r#"{"type":"module"}"#, r#"{"type":"commonjs"}"#),
        ("{}", "{}"),
    ] {
        repo.write("policy/package.json", policy);
        repo.write("policy/rules/package.json", rules);
        repo.commit("record resolution policy");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let clean = repo.cmd(CLI, &args);
            assert!(clean.status.success(), "{policy}: {}", report(&clean));
        }
    }
    repo.write("policy.txt", "release policy rejected the lock");
    repo.commit("reject final resolution");
    let denied = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert!(
        report(&denied).contains("release policy rejected the lock"),
        "{}",
        report(&denied)
    );
    let file_only = repo.cmd(CLI, &["validate", "pnpm-lock.yaml"]);
    assert!(file_only.status.success(), "{}", report(&file_only));
}

#[test]
fn final_hook_preserves_override_precedence_and_respects_quiet() {
    let repo = Repo::new();
    let rules = json!({"tool@^1":"1.0.0", "tool@>=1 <2":"1.0.1"});
    repo.write(
        "pnpm-workspace.yaml",
        &format!("packages: ['apps/*']\noverrides: {rules}\n"),
    );
    let source = r#"const fs = require('fs');
exports.hooks = {afterAllResolved(lock, ctx) {
  ctx.log('checking override order')
  if (fs.existsSync('reverse')) lock.overrides = Object.fromEntries(Object.entries(lock.overrides).reverse())
  return lock
}}"#;
    repo.write(".pnpmfile.cjs", source);
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    lock["overrides"] = rules;
    lock["pnpmfileChecksum"] = json!(sha256_hook(source));
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let args = ["validate", "--workspace"];
    let normal = repo.cmd(CLI, &args);
    assert!(normal.status.success(), "{}", report(&normal));
    assert!(String::from_utf8_lossy(&normal.stderr).contains("checking override order"));
    let quiet = || repo.cmd(CLI, &["--quiet", "validate", "--workspace"]);
    let clean = quiet();
    assert!(
        clean.status.success() && clean.stdout.is_empty() && clean.stderr.is_empty(),
        "{}",
        report(&clean)
    );
    repo.write("reverse", "");
    let changed = quiet();
    assert!(!changed.status.success() && changed.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&changed.stderr)
            .contains("afterAllResolved changes lockfile overrides"),
        "{}",
        report(&changed)
    );
}

#[test]
fn global_only_hook_runs_with_the_checksum_format_of_the_project_runner() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write(
        "global.cjs",
        "exports.hooks={updateConfig(c){console.log('ran global updateConfig');return c},readPackage(p){p.dependencies.left='1.0.0';return p}}",
    );
    let empty = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    for (version, digest) in [
        ("9.15.2", None),
        ("10.12.4", None),
        ("10.13.0-beta.0", None),
        ("10.13.0", Some(empty)),
        ("10.14.0-beta.0", Some(empty)),
    ] {
        repo.write(
            "package.json",
            &json!({"name":"root","packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"left@1.0.0":{"resolution":{}}},"snapshots":{"left@1.0.0":{}}});
        if let Some(hash) = digest {
            lock["pnpmfileChecksum"] = json!(hash);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let result = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(result.status.success(), "{version}: {}", report(&result));
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).contains("ran global updateConfig"),
            digest.is_some(),
            "{version}"
        );
        if digest.is_some() {
            lock.as_object_mut().unwrap().remove("pnpmfileChecksum");
        } else {
            lock["pnpmfileChecksum"] = json!(empty);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let mismatch = repo.cmd(CLI, &["validate", "--workspace"]);
        assert_eq!(mismatch.status.code(), Some(1), "{}", report(&mismatch));
        assert!(
            report(&mismatch).contains("pnpmfileChecksum differs"),
            "{}",
            report(&mismatch)
        );
    }
    for (exports, digest) in [
        ("module.exports={}", None),
        ("module.exports={hooks:{}}", Some(empty)),
    ] {
        repo.write("global.cjs", exports);
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if let Some(digest) = digest {
            lock["pnpmfileChecksum"] = json!(digest);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(out.status.success(), "{}", report(&out));
    }
    repo.write(".npmrc", "global-pnpmfile=global.cjs\nglobal-pnpmfile=\n");
    repo.write(
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#,
    );
    let result = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(result.status.success(), "{}", report(&result));

    repo.write(".npmrc", "global-pnpmfile=../global.cjs\n");
    let result = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(!result.status.success());
    assert!(
        report(&result).contains(
            "global-pnpmfile \"../global.cjs\" must resolve inside the selected workspace root"
        ),
        "{}",
        report(&result)
    );
}

#[test]
fn git_context_checks_a_hook_registered_as_both_global_and_local() {
    let repo = Repo::new();
    let root = json!({"name":"app","packageManager":"pnpm@10.34.9"});
    let empty = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    repo.write("package.json", &root.to_string());
    repo.write(
        "pnpm-workspace.yaml",
        "packages: []\npnpmfile: global.cjs\n",
    );
    repo.write(".npmrc", "global-pnpmfile=./global.cjs\n");
    repo.write(
        "global.cjs",
        "exports.hooks={afterAllResolved(){throw Error('revision veto')}}",
    );
    repo.write(
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","pnpmfileChecksum":empty,"importers":{".":{}}}).to_string(),
    );
    repo.commit("one global and local entry");
    repo.write("context.json", &json!({"manifests":{".":root},"configuration":{"globalPnpmfile":"global.cjs","pnpmfile":"global.cjs","pnpmfileChecksum":empty}}).to_string());
    let out = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(
        !out.status.success() && out.stdout.is_empty() && report(&out).contains("revision veto"),
        "{}",
        report(&out)
    );
    let stale = sha256_hook("other revision");
    repo.write("global.cjs", "throw Error('unrelated hook loaded')");
    record_hook_checksum(&repo, &stale);
    repo.commit("complete lock from another hook configuration");
    repo.write("context.json", &json!({"manifests":{".":root},"configuration":{"globalPnpmfile":"global.cjs","pnpmfile":"global.cjs","pnpmfileChecksum":stale}}).to_string());
    let out = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[test]
fn git_and_disk_hooks_resolve_indexes_and_internal_links() {
    let repo = Repo::new();
    let mut source = String::from(
        "const fs=require('fs'); if(require('./policy')!=='json-index') throw Error('wrong index'); if(require('./both')!=='js-index') throw Error('wrong precedence');",
    );
    repo.write("rules", "module.exports='exact'");
    repo.write("rules.js", "throw Error('ignored fallback')");
    source.push_str("if(require('./rules')!=='exact') throw Error('wrong extensionless file');");
    repo.write("explicit.cjs", "module.exports=3");
    repo.write("both.cjs", "module.exports='unexpected extension'");
    source.push_str("if(require('./explicit.cjs')!==3) throw Error('explicit cjs');");
    repo.write("policy/index.json", "\u{feff}\"json-index\"");
    repo.write("both/index.json", r#""json-index""#);
    repo.write("both/index.js", "module.exports='js-index'");
    #[cfg(unix)]
    {
        repo.write("dir/inner/data", "x");
        repo.write("dir/policy.txt", "physical");
        repo.write("policy.txt", "lexical");
        std::os::unix::fs::symlink("dir/inner", repo.0.path().join("nested")).unwrap();
        source.push_str("if(fs.readFileSync('nested/../policy.txt','utf8')!=='physical' || !fs.existsSync('nested/../inner/data')) throw Error('fs traversal');");
        repo.write(r"literal\name", "backslash");
        std::os::unix::fs::symlink("policy", repo.0.path().join("linked")).unwrap();
        source.push_str(r"if(fs.readFileSync('literal\\name','utf8') !== 'backslash' || require('./linked') !== 'json-index') throw Error('wrong linked or literal path');");
    }
    source.push_str("let directoryRead=false;try{fs.readFileSync(process.cwd(),'utf8');directoryRead=true}catch{} if(!fs.existsSync(process.cwd()) || directoryRead) throw Error('invalid directory handling'); exports.hooks={};");
    repo.write(".pnpmfile.cjs", &source);
    record_hook_checksum(&repo, &sha256_hook(&source));
    repo.commit("module resolution");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(CLI, &args);
        assert!(result.status.success(), "{}", report(&result));
    }
    #[cfg(unix)]
    {
        fs::remove_file(repo.0.path().join("nested")).unwrap();
        let target = repo.0.path().join("dir/inner").canonicalize().unwrap();
        std::os::unix::fs::symlink(target, repo.0.path().join("nested")).unwrap();
        let result = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(result.status.success(), "{}", report(&result));
    }
}

#[test]
fn missing_hook_reports_canonical_order_for_the_selected_runner() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@9.15.2"}"#);
    let doc = json!({"lockfileVersion":"9.0","pnpmfileChecksum":"recorded","importers":{".":{"optionalDependencies":{"opt":{"specifier":"1.0.0","version":"1.0.0"}},"devDependencies":{"dev":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"dev@1.0.0":{"resolution":{}},"opt@1.0.0":{"resolution":{}}},"snapshots":{"dev@1.0.0":{},"opt@1.0.0":{}}});
    let lock = Lockfile::parse(&doc.to_string()).unwrap();
    repo.write(
        "pnpm-lock.yaml",
        &lock
            .to_yaml(locksmith::FormatOptions {
                canonical: true,
                pnpm_major: Some(9),
            })
            .unwrap(),
    );
    let result = repo.cmd(CLI, &["validate", "--workspace", "--canonical"]);
    assert_eq!(result.status.code(), Some(2), "{}", report(&result));
    assert!(
        report(&result).contains("source for the recorded pnpmfile"),
        "{}",
        report(&result)
    );
    let override_version = repo.cmd(
        CLI,
        &[
            "validate",
            "--workspace",
            "--canonical",
            "--pnpm-version",
            "10.33.2",
        ],
    );
    assert_eq!(
        override_version.status.code(),
        Some(1),
        "{}",
        report(&override_version)
    );
}

#[test]
fn worktree_hook_rejects_oversized_source_and_data_files() {
    let repo = Repo::new();
    let source = "require('fs').readFileSync('large.txt','utf8'); exports.hooks={};";
    repo.write(".pnpmfile.cjs", source);
    record_hook_checksum(&repo, &sha256_hook(source));
    for path in ["large.txt", ".pnpmfile.cjs"] {
        fs::File::create(repo.0.path().join(path))
            .unwrap()
            .set_len(64 * 1024 * 1024 + 1)
            .unwrap();
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(
            !out.status.success() && report(&out).contains("exceeds"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn workspace_overrides_use_authored_ranges_before_read_package() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"packageManager":"pnpm@10.34.9","dependencies":{"left":"^1"}}"#,
    );
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\noverrides: {other: '$left'}\n",
    );
    let source = "exports.hooks={updateConfig(c){if(c.overrides.other!=='^1')throw Error('unresolved override');return c},readPackage(p){if(p.dependencies.left)p.dependencies.left='1.0.0';return p}}";
    repo.write(".pnpmfile.cjs", source);
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    lock["overrides"] = json!({"other":"^1"});
    lock["pnpmfileChecksum"] = json!(sha256_hook(source));
    lock["importers"]["."] =
        json!({"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record the authored override and transformed importers");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(CLI, &args);
        assert!(result.status.success(), "{}", report(&result));
    }
}

#[test]
fn hook_checksums_require_an_exported_hooks_object() {
    let repo = Repo::new();
    let original = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    for (src, hashed) in [
        ("module.exports={}", false),
        (
            "exports.default={hooks:{readPackage(){throw Error('unregistered')}}}",
            false,
        ),
        ("module.exports={hooks:{}}", true),
    ] {
        repo.write(".pnpmfile.cjs", src);
        for recorded in [false, true] {
            let mut lock = original.clone();
            if recorded {
                lock["pnpmfileChecksum"] = json!(sha256_hook(src));
            }
            repo.write("pnpm-lock.yaml", &lock.to_string());
            let out = repo.cmd(CLI, &["validate", "--workspace"]);
            assert_eq!(
                out.status.code(),
                Some(i32::from(hashed != recorded)),
                "{}",
                report(&out)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn pnpmfile_aliases_share_module_state_and_register_distinct_paths() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: [one.cjs, './dir/../one.cjs', two.cjs]\n",
    );
    std::os::unix::fs::symlink("one.cjs", repo.0.path().join("two.cjs")).unwrap();
    for provider in [false, true] {
        let extra = if provider { "importPackage(){}," } else { "" };
        let source = format!(
            "let calls=0;exports.hooks={{{extra}readPackage(p){{if(p.name==='web')calls++;return p}},afterAllResolved(l){{if(calls!==2)throw Error('wrong registrations');return l}}}}"
        );
        repo.write("one.cjs", &source);
        let digest = sha256_hook(&source);
        record_hook_checksum(&repo, &sha256_hook(&format!("{digest},{digest}")));
        repo.commit("configure two logical hook paths");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert_eq!(out.status.success(), !provider, "{}", report(&out));
            if provider {
                assert!(report(&out).contains("multiple pnpmfiles define importPackage"));
            }
        }
    }
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: one.cjs\n",
    );
    let single = "exports.hooks={importPackage(){throw Error('install-only phase')}}";
    repo.write("one.cjs", single);
    record_hook_checksum(&repo, &sha256_hook(single));
    let out = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[test]
fn bare_subpath_respects_package_exports_before_file_probes() {
    let repo = Repo::new();
    let hook = "if(require('@scope/rules/selector.js')!=='physical')throw Error('wrong file');exports.hooks={}";
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.write(
        "node_modules/@scope/rules/selector.js",
        "module.exports='physical'",
    );
    repo.write(
        "node_modules/@scope/rules/public.js",
        "module.exports='public'",
    );
    for has_exports in [false, true] {
        let manifest = if has_exports {
            json!({"exports":{"./selector.js":"./public.js"}})
        } else {
            json!({})
        };
        repo.write(
            "node_modules/@scope/rules/package.json",
            &manifest.to_string(),
        );
        repo.git(&["add", "-f", "node_modules/@scope/rules"]);
        repo.commit("use a bare package subpath");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert_eq!(out.status.success(), !has_exports, "{}", report(&out));
            if has_exports {
                assert!(report(&out).contains("package exports require Node resolution"));
            }
        }
    }
}

#[test]
fn each_read_package_hook_gets_its_own_pnpm_context() {
    let repo = Repo::new();
    let local = r#"let calls=0; exports.hooks={
      readPackage(pkg,c) {
        if (c.globalCache) throw Error('leaked global state')
        if (Boolean(c.localCache)!==(++calls>1 && SHARED)) throw Error('unexpected local context lifetime')
        c.localCache=true
        return pkg
      },
      afterAllResolved(lock,c) {
        if (calls < 2 || c.localCache || c.globalCache) throw Error('incorrect readPackage lifetime')
        return lock
      }}"#;
    repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
    for (version, shared) in [("10.34.9", true), ("12.16.0", false)] {
        let local = local.replace("SHARED", if shared { "true" } else { "false" });
        repo.write(".pnpmfile.cjs", &local);
        record_hook_checksum(&repo, &sha256_hook(&local));
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write("global.cjs", &format!("let calls=0;exports.hooks={{readPackage(pkg,c){{if(Boolean(c.globalCache)!==(++calls>1 && {shared})) throw Error('unexpected cache lifetime');c.globalCache=true;return pkg}}}}"));
        repo.commit("declare hook context lifetime");
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(out.status.success(), "{version}: {}", report(&out));
    }
}

#[test]
fn typed_helpers_execute_in_the_revision_and_config_spread_preserves_known_options() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: .pnpmfile.mjs\n",
    );
    let source =
        "import {configure} from './policy.mts'; export const hooks={updateConfig:configure}";
    repo.write(".pnpmfile.mjs", source);
    record_hook_checksum(&repo, &sha256_hook(source));
    let helper = r#"interface Options {dir:string}
      export const configure = (config:Options) => ({...config,
        lockfileDir: process.versions.node && process.arch ? config.dir : 'invalid'})"#;
    repo.write("policy.mts", helper);
    repo.commit("declare typed configuration hook");
    repo.write("policy.mts", "throw Error('working tree helper')");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    let has_node = Command::new("node")
        .env_clear()
        .envs(
            ["PATH", "SystemRoot"]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .args([
            "--input-type=commonjs",
            "-p",
            "typeof require('node:module').stripTypeScriptTypes",
        ])
        .output()
        .is_ok_and(|p| p.status.success() && p.stdout.trim_ascii_end() == b"function");
    if !has_node {
        assert!(
            !out.status.success() && report(&out).contains("Node"),
            "{}",
            report(&out)
        );
        return;
    }
    assert!(out.status.success(), "{}", report(&out));
    repo.write(
        "policy.mts",
        "export const {configure} = {configure(config:object) { return {...config} }}",
    );
    repo.commit("forward install settings from an object method");
    let method = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(method.status.success(), "{}", report(&method));
    for unsafe_body in [
        "try {Object.keys(config)} catch {} return config",
        "const keys=Object.keys(config); return {...config, observed:keys.length}",
        "return {...config, observed:Object.keys(config).length}",
        "const copy={...config}; return {...copy, observed:copy.unavailableOption}",
    ] {
        repo.write(
            "policy.mts",
            &format!("export function configure(config:object){{{unsafe_body}}}"),
        );
        repo.commit("inspect incomplete install options");
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(
            !out.status.success()
                && out.stdout.is_empty()
                && report(&out).contains("full pnpm installation context"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn hook_environment_preserves_inherited_properties_and_detects_shadowing() {
    let repo = Repo::new();
    let hook = r#"exports.hooks = {updateConfig(config) {
      if (process.env.toString() !== '[object Object]' || !('toString' in process.env) ||
          process.env.hasOwnProperty('toString') || !process.env.hasOwnProperty('CI')) {
        throw Error('unexpected environment properties')
      }
      return config
    }}"#;
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.commit("declare configuration hook");
    let mut command = Command::new(CLI);
    command
        .current_dir(repo.0.path())
        .args(["repair", "HEAD"])
        .env("CI", "1")
        .env_remove("hasOwnProperty")
        .env_remove("toString");
    let valid = command.output().unwrap();
    assert!(valid.status.success(), "{}", report(&valid));
    let shadowed = command.env("toString", "shadowed").output().unwrap();
    assert!(
        !shadowed.status.success()
            && shadowed.stdout.is_empty()
            && report(&shadowed).contains("external environment variable toString"),
        "{}",
        report(&shadowed)
    );
}

#[test]
fn caught_environment_access_cannot_supply_hook_configuration() {
    let repo = Repo::new();
    for (read, reason) in [
        ("process.env.LOCKSMITH_TEST_RULE", "LOCKSMITH_TEST_RULE"),
        (
            "'LOCKSMITH_TEST_RULE' in process.env",
            "LOCKSMITH_TEST_RULE",
        ),
        (
            "Object.hasOwn(process.env, 'LOCKSMITH_TEST_RULE')",
            "LOCKSMITH_TEST_RULE",
        ),
        ("Object.keys(process.env)", "full environment"),
    ] {
        let hook =
            format!("exports.hooks={{updateConfig(c){{try {{ {read} }} catch {{}} return c}}}}");
        repo.write(".pnpmfile.cjs", &hook);
        record_hook_checksum(&repo, &sha256_hook(&hook));
        repo.commit("declare configuration hook");
        let out = Command::new(CLI)
            .current_dir(repo.0.path())
            .env("LOCKSMITH_TEST_RULE", "1")
            .args(["repair", "HEAD"])
            .output()
            .unwrap();
        assert!(
            !out.status.success() && out.stdout.is_empty() && report(&out).contains(reason),
            "{read}: {}",
            report(&out)
        );
    }
}

#[test]
fn a_thrown_proxy_keeps_its_hook_diagnostic() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    let repo = Repo::new();
    let source = "exports.hooks = {afterAllResolved() { throw new Proxy(new Error('policy rejection'), {getPrototypeOf() {throw Error('secondary')}}) }}";
    repo.write(".pnpmfile.cjs", source);
    record_hook_checksum(
        &repo,
        &format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
        ),
    );
    repo.commit("record the hook");
    let result = repo.cmd(CLI, &["repair", "HEAD"]);
    let diagnostic = report(&result);
    assert!(
        !result.status.success() && result.stdout.is_empty(),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("afterAllResolved: policy rejection"),
        "{diagnostic}"
    );
}

#[test]
fn unavailable_fs_calls_identify_the_read_only_hook_boundary() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    for (body, success, identifies_write) in [
        ("fs.writeFileSync('diagnostic.txt', 'written')", false, true),
        (
            "if (typeof fs.writeFileSync === 'function') fs.writeFileSync('diagnostic.txt', 'written')",
            true,
            false,
        ),
        (
            "try { fs.writeFileSync('diagnostic.txt', 'written') } catch {}",
            true,
            false,
        ),
        (
            "void fs.writeFileSync\nconst wrong = undefined\nwrong()",
            false,
            false,
        ),
        (
            "fs.writeFileSync('diagnostic.txt', fs.otherUnavailable)",
            false,
            false,
        ),
    ] {
        let source = format!(
            "const fs=require('node:fs');exports.hooks={{afterAllResolved(lock){{\n{body}\nreturn lock}}}}"
        );
        repo.write(".pnpmfile.cjs", &source);
        record_hook_checksum(
            &repo,
            &format!(
                "sha256-{}",
                base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&source))
            ),
        );
        repo.commit("record the hook");
        let result = repo.cmd(CLI, &["repair", "HEAD"]);
        assert_eq!(result.status.success(), success, "{}", report(&result));
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            diagnostic.contains("fs.writeFileSync"),
            identifies_write,
            "{diagnostic}"
        );
        if identifies_write {
            assert!(diagnostic.contains("read-only"), "{diagnostic}");
        }
        assert!(!repo.0.path().join("diagnostic.txt").exists());
    }
}

#[test]
fn pnpm_13_passes_the_expanded_graph_to_after_all_resolved() {
    let repo = Repo::new();
    repo.write("package.json",r#"{"private":true,"packageManager":"pnpm@13.0.0-alpha.0","dependencies":{"leaf":"1.0.0"}}"#);
    repo.write("pnpm-workspace.yaml", "packages: []\npmOnFail: ignore\n");
    let hook = r#"exports.hooks = {
      updateConfig(config) {
        if (config.extraEnv.npm_command !== 'install') throw Error('expected install environment')
        return config
      },
      afterAllResolved(lock) {
        if (lock.lockfileVersion !== '13.0' ||
            lock.importers['.'].dependencies.leaf.version !== '1.0.0' ||
            !lock.snapshots['leaf@1.0.0']) throw Error('expected expanded graph')
        return lock
      }
    }"#;
    repo.write(".pnpmfile.cjs", hook);
    let lock = json!({"lockfileVersion":"13.0",
        "settings":{"addMissingPeerTypes":true,"autoDedupe":true,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"pnpmfileChecksum":sha256_hook(hook)},
        "projects":{".":{"dependencies":{"leaf":"1.0.0"}}},
        "packages":{"leaf@1.0.0":{"integrity":"sha512-leaf"}}
    });
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let out = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(out.status.success(), "{}", report(&out));
}
