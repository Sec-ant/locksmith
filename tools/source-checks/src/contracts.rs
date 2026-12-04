use std::{collections::BTreeSet, fs, path::Path};

pub(super) fn check_node_contract(root: &Path) {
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

pub(super) fn check_test_sources(root: &Path) {
    let mut files = Vec::new();
    super::collect_rs_files(&root.join("crates/locksmith/tests"), &mut files);
    super::collect_rs_files(&root.join("crates/locksmith-cli/tests"), &mut files);
    files.sort();
    let mut offenders = Vec::new();
    let forbidden = concat!("thread::", "sleep(");
    for path in files {
        let content = fs::read_to_string(&path).unwrap();
        if content.contains(forbidden) {
            offenders.push(path.strip_prefix(root).unwrap().display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "Avoid thread::sleep in integration tests:\n{}",
        offenders.join("\n")
    );
}
