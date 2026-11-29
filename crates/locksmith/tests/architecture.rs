//! Enforce core layer boundaries and Rust <-> Node contract parity.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn layer_rank(name: &str) -> Option<u8> {
    match name {
        "model" => Some(0),
        "yaml" => Some(1),
        "lockfile" => Some(2),
        "peer" => Some(3),
        "resolve" => Some(4),
        "ops" => Some(5),
        _ => None,
    }
}

fn file_layer(core_src: &Path, path: &Path) -> Option<&'static str> {
    let rel = path.strip_prefix(core_src).ok()?;
    let top = rel.components().next()?.as_os_str().to_str()?;
    match top {
        "model" => Some("model"),
        "yaml" => Some("yaml"),
        "lockfile.rs" => Some("lockfile"),
        "peer" => Some("peer"),
        "resolve" => Some("resolve"),
        "ops" => Some("ops"),
        _ => None,
    }
}

fn strip_comments_and_tests(text: &str) -> String {
    let active = text.split("#[cfg(test)]").next().unwrap_or(text);
    active
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn core_respects_six_layer_dag_and_lockfile_encapsulation() {
    let root = repo_root();
    let core_src = root.join("crates/locksmith/src");
    let mut files = Vec::new();
    collect_rs_files(&core_src, &mut files);
    files.sort();

    let mut errors = Vec::new();
    for path in files {
        let Some(src_layer) = file_layer(&core_src, &path) else {
            continue;
        };
        let src_rank = layer_rank(src_layer).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let body = strip_comments_and_tests(&raw);
        let rel = path.strip_prefix(&root).unwrap().display();

        for target in ["model", "yaml", "lockfile", "peer", "resolve", "ops"] {
            let needle = format!("crate::{target}");
            let mut rest = body.as_str();
            while let Some(pos) = rest.find(&needle) {
                let after = rest.as_bytes().get(pos + needle.len()).copied();
                let boundary = after.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_');
                if boundary {
                    let target_rank = layer_rank(target).unwrap();
                    if target_rank > src_rank {
                        errors.push(format!(
                            "{rel}: reverse-layer import {needle} from layer {src_layer}"
                        ));
                    }
                    if matches!(src_layer, "peer" | "resolve" | "ops") && target == "yaml" {
                        errors.push(format!(
                            "{rel}: layer {src_layer} must not bypass lockfile.rs to import crate::yaml"
                        ));
                    }
                }
                rest = &rest[pos + needle.len()..];
            }
        }

        if src_layer != "lockfile" {
            if body.contains("Lockfile {") || body.contains("Lockfile{") {
                errors.push(format!(
                    "{rel}: direct `Lockfile {{ ... }}` construction outside lockfile.rs"
                ));
            }
            for mut_call in [
                ".documents.get_mut(",
                ".documents.insert(",
                ".documents.remove(",
                ".documents.clear(",
            ] {
                if body.contains(mut_call) {
                    errors.push(format!(
                        "{rel}: direct `{mut_call}` mutation outside lockfile.rs"
                    ));
                }
            }
        }
    }

    assert!(
        errors.is_empty(),
        "Core architecture violations:\n{}",
        errors.join("\n")
    );
}

#[test]
fn rust_and_node_error_codes_and_exports_stay_in_sync() {
    let root = repo_root();
    let error_rs = fs::read_to_string(root.join("crates/locksmith/src/model/error.rs")).unwrap();
    let dts = fs::read_to_string(root.join("npm/index.d.ts")).unwrap();
    let mjs = fs::read_to_string(root.join("npm/index.mjs")).unwrap();

    // Extract string codes from LockfileError::code().
    let code_fn = error_rs
        .split("pub const fn code(&self)")
        .nth(1)
        .expect("LockfileError::code")
        .split("impl From<serde_saphyr::Error>")
        .next()
        .unwrap();
    let mut core_codes = BTreeSet::new();
    for segment in code_fn.split('"').skip(1).step_by(2) {
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            core_codes.insert(segment.to_owned());
        }
    }
    // UNMET_PEERS is CLI-only (strictPeerDependencies); CLI_FAILED is Node wrapper-only.
    core_codes.remove("UNMET_PEERS");
    core_codes.insert("CLI_FAILED".into());

    let dts_error_block = dts
        .split("export type LockfileError")
        .nth(1)
        .expect("LockfileError in index.d.ts")
        .split("\n\n")
        .next()
        .unwrap();
    let mut dts_codes = BTreeSet::new();
    for segment in dts_error_block.split('\'').skip(1).step_by(2) {
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            dts_codes.insert(segment.to_owned());
        }
    }
    assert_eq!(
        dts_codes, core_codes,
        "npm/index.d.ts LockfileError codes drifted from crates/locksmith/src/model/error.rs"
    );

    // Verify ESM exports match index.d.ts default api object.
    let mjs_exports: BTreeSet<String> = mjs
        .split("export const {")
        .nth(1)
        .unwrap()
        .split("} = api")
        .next()
        .unwrap()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let dts_exports: BTreeSet<String> = dts
        .split("declare const api: {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().split(':').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        mjs_exports, dts_exports,
        "npm/index.mjs exports drifted from npm/index.d.ts"
    );
}

#[test]
fn integration_tests_do_not_use_thread_sleep() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_files(&root.join("crates/locksmith/tests"), &mut files);
    collect_rs_files(&root.join("crates/locksmith-cli/tests"), &mut files);
    files.sort();
    let mut offenders = Vec::new();
    let forbidden = concat!("thread::", "sleep(");
    for path in files {
        let content = fs::read_to_string(&path).unwrap();
        if content.contains(forbidden) {
            offenders.push(path.strip_prefix(&root).unwrap().display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "Avoid thread::sleep in integration tests:\n{}",
        offenders.join("\n")
    );
}
