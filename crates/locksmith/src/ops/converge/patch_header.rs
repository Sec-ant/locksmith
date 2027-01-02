//! Verify patch header changes against the selected artifacts and final files.
use super::{ChangeSet, ConvergeOptions, installed};
use crate::{
    Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{patch, schema},
    resolve::ordinary::{checked_roots, direct_readers::MissingDeclaration},
};
use std::collections::BTreeMap;

/// Compare resolution settings after a verified removal without rewriting
/// the baseline graph. Its patched snapshots still identify distinct artifacts.
pub(super) fn pruned_baseline(
    baseline: &Lockfile,
    installed: &Lockfile,
    options: ConvergeOptions<'_>,
) -> Result<Option<WorkspaceConfig>, LockfileError> {
    if let Some((before, after)) = options.baseline_configuration.zip(options.configuration)
        && let Some((base, native)) = baseline.project().zip(installed.project())
        && patch::removed_unused(before, after, base, native)
        && patch::matches_workspace(native, after, options.patches.unwrap_or(&BTreeMap::new()))?
    {
        let mut comparable = before.clone();
        comparable.patches.clone_from(&after.patches);
        // With no runner pin, deleting the last structured rule removes
        // the encoding hint, even when flat paths remain.
        if after.pnpm_version.is_none() {
            comparable.patch_encoding = after.patch_encoding;
        }
        return Ok(Some(comparable));
    }
    Ok(None)
}

pub(super) fn equivalent(
    baseline: &Value,
    native: &Value,
    config: &WorkspaceConfig,
    contents: &BTreeMap<String, String>,
) -> Result<bool, LockfileError> {
    let Some(current) = schema::section(native, "patchedDependencies").filter(|records| {
        config.patch_encoding == crate::PatchEncoding::Sha256
            && !records.is_empty()
            && records.values().all(Value::is_string)
    }) else {
        return Ok(false);
    };
    let legacy = patch::records(config, contents, crate::PatchEncoding::Sha256WithPath)?;
    Ok(legacy.as_ref().is_some_and(|legacy| {
        let expected = legacy.as_object().expect("patch records");
        patch::records_match(baseline, Some(legacy))
            && current.len() == expected.len()
            && expected
                .iter()
                .all(|(selector, row)| current.get(selector) == row.get("hash"))
    }))
}

pub(super) fn recover(
    missing: &MissingDeclaration,
    [baseline, native]: [&Lockfile; 2],
    selected: &Lockfile,
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
) -> Result<Option<Lockfile>, LockfileError> {
    let Some((config, contents)) = options.configuration.zip(options.patches) else {
        return Ok(None);
    };
    if !missing.permits_native_recovery()
        || !equivalent(
            baseline.project().expect("baseline project"),
            native.project().expect("installed project"),
            config,
            contents,
        )?
    {
        return Ok(None);
    }
    let checked = baseline
        .checked_project_with_config(Some(options.baseline_configuration.unwrap_or(config)))?;
    // The checked installation provides independent evidence
    // for this native reader and its shared root. A missing or denied selector
    // never authorizes a new ordinary binding in the assembled reader.
    let previous = installed::converge(&checked, native, inputs, config, options, None)?;
    Ok(missing
        .approved_in(native, &previous)
        .then(|| checked_roots::restore([baseline, native], selected, &previous, config))
        .flatten()
        .filter(|lock| missing.approved_in(native, lock)))
}
