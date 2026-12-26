//! Side outputs for a single convergence. Keep stdout available for YAML and diffs.
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use locksmith::{ConvergeReport, ConvergeStrategy, LockfileError};
use serde_json::json;

use crate::{
    lockfiles::{resolve_write_target, write_atomic},
    status::{Result, UsageError},
};

pub(super) fn check_path(report: &Path, output: Option<&Path>) -> Result<()> {
    // Compare the targets that atomic writes will actually replace, including
    // relative paths and dangling symlinks to a not-yet-created --output.
    fn destination(path: &Path) -> Result<PathBuf> {
        let target = resolve_write_target(path)?;
        if target.try_exists()? {
            return Ok(fs::canonicalize(&target)?);
        }
        let parent = fs::canonicalize(super::super::lockfile_parent(&target))?;
        Ok(parent.join(target.file_name().ok_or("expected a file name")?))
    }
    let path = destination(report)?;
    for other in [Some(Path::new("pnpm-lock.yaml")), output]
        .into_iter()
        .flatten()
    {
        let other = destination(other)?;
        if path.as_os_str().eq_ignore_ascii_case(other.as_os_str()) {
            return Err(UsageError(
                "--report needs a separate file from the lockfile and --output".into(),
            )
            .into());
        }
    }
    Ok(())
}

pub(super) fn save(
    path: &Path,
    output: Option<&Path>,
    report: &impl serde::Serialize,
) -> Result<()> {
    check_path(path, output)?;
    let mut json = serde_json::to_vec_pretty(report)?;
    json.push(b'\n');
    write_atomic(path, &json)
}

pub(super) fn failure(
    path: &Path,
    output: Option<&Path>,
    strategy: ConvergeStrategy,
    error: &(dyn Error + 'static),
) -> Result<()> {
    // Keep the CLI diagnostic on stderr. A registry or hook failure can include
    // credentials, absolute paths or arbitrary subprocess output.
    let source = error.downcast_ref::<LockfileError>();
    let code = source.map_or("CLI_FAILED", LockfileError::code);
    let mut diagnostic = json!({"kind":"unresolved","code":code});
    match source {
        Some(LockfileError::ResolutionRequired {
            path,
            message,
            request,
        }) => {
            diagnostic["path"] = json!(path);
            if let Some(request) = request {
                diagnostic["reason"] = "Missing dependency evidence".into();
                diagnostic["request"] =
                    json!({"name":request.name(),"selector":request.selector()});
            } else {
                diagnostic["reason"] = message.as_str().into();
            }
        }
        Some(LockfileError::Conflicts(conflicts)) => {
            diagnostic["path"] = json!(conflicts[0].path);
            diagnostic["reason"] = conflicts[0].kind.as_str().into();
        }
        Some(LockfileError::ManifestMismatch {
            importer,
            side,
            message,
        }) => {
            diagnostic["path"] = json!(["importers", importer]);
            diagnostic["reason"] = message.as_str().into();
            diagnostic["side"] = (*side).into();
        }
        _ => diagnostic["reason"] = "Convergence failed. See the command diagnostic.".into(),
    }
    redact(&mut diagnostic);
    save(
        path,
        output,
        &json!({"schemaVersion":1,"strategy":strategy,"error":diagnostic}),
    )
}

fn redact(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => map.values_mut().for_each(redact),
        serde_json::Value::Array(values) => values.iter_mut().for_each(redact),
        serde_json::Value::String(s) if s.contains("//") => *s = "[redacted URL]".into(),
        _ => {}
    }
}

// Peer-qualified keys can span thousands of characters. Keep full identifiers
// in the JSON report and distinguish collapsed instances in the summary.
fn compact(value: &str) -> String {
    let mut chars = value.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut result: String = chars.by_ref().take(88).collect();
    if chars.next().is_some() {
        result.truncate(locksmith::package_key(&result).len());
        result.push('…');
    }
    result
}

fn path(parts: &[String], separator: &str) -> String {
    parts
        .iter()
        .map(|key| compact(key))
        .collect::<Vec<_>>()
        .join(separator)
}

pub(super) fn summary(report: &ConvergeReport) {
    let delta = &report.converged;
    eprintln!(
        "Against baseline: {} changed importers, {} additional workspaces reach changes",
        delta.changed_importers.len(),
        delta.additional_workspaces.len()
    );
    eprintln!(
        "  {} version changes, {} peer rebindings, {} role changes",
        delta.version_changes, delta.peer_rebindings, delta.role_changes
    );
    eprintln!(
        "  {} changed artifacts, {} catalog edits",
        delta.artifact_changes, delta.catalog_changes
    );
    eprintln!(
        "  Snapshots: +{} -{} ({} modified), {} added before convergence",
        delta.snapshots_added,
        delta.snapshots_removed,
        delta.snapshot_changes,
        report.installed.snapshots_added
    );
    if !report.groups.is_empty() {
        eprintln!("  Targets: baseline -> installed -> converged");
    }
    for group in report.groups.iter().take(10) {
        let witness = group
            .example_path
            .as_ref()
            .map(|parts| format!("\n  {}", path(parts, " -> ")))
            .unwrap_or_default();
        eprintln!("\n{}{}", path(&group.path, " / "), witness);
        for decision in group.decisions.iter().take(5) {
            let keys = [&decision.baseline, &decision.installed, &decision.converged];
            let mut targets = keys.map(|k| compact(k.as_deref().unwrap_or("-")));
            for i in 0..targets.len() {
                for j in 0..i {
                    if keys[j] != keys[i] && targets[j] == targets[i] {
                        targets[i].push_str(" (different instance)");
                    }
                }
            }
            eprintln!(
                "  {:?}  {}  {}",
                decision.kind,
                path(&decision.path, " / "),
                targets.join(" -> ")
            );
            eprintln!("    {}", decision.reason);
            if !decision.alternatives.is_empty() {
                eprintln!("    Candidates: {}", path(&decision.alternatives, ", "));
            }
        }
        if group.decisions.len() > 5 {
            eprintln!(
                "  … {} more decisions (see --report)",
                group.decisions.len() - 5
            );
        }
    }
    if report.groups.len() > 10 {
        eprintln!("… {} more groups (see --report)", report.groups.len() - 10);
    }
}
