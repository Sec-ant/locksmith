//! Send observations from the real Rust APIs to the shared SMT verification suite.
use serde_json::json;
use std::{
    path::Path,
    process::{Command, Stdio},
};

pub fn prove<const N: usize>(
    names: [&str; N],
    inputs: usize,
    domain: &str,
    rows: &[[i32; N]],
    contract: &str,
) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/verify-invariants.mjs");
    let mut child = Command::new("node")
        .arg(script)
        .arg("--observations")
        .stdin(Stdio::piped())
        .spawn()
        .expect("run the SMT verification suite");
    let observations: Vec<_> = rows.iter().map(|row| row.as_slice()).collect();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &json!({"names":names.as_slice(),"inputs":inputs,"domain":domain,"rows":observations,"contract":contract}),
    ).unwrap();
    assert!(child.wait().unwrap().success(), "SMT verification failed");
}
