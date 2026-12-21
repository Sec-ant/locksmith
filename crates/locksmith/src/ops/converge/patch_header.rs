//! A verified change in pnpm's patch record format leaves the patched artifacts unchanged.
use super::{ChangeSet, ConvergeOptions, installed};
use crate::{
    Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{patch, schema},
    resolve::ordinary::{
        checked_roots,
        direct_readers::{self, Decision, MissingDeclaration},
    },
};
use std::collections::BTreeMap;

pub(super) fn equivalent(
    baseline: &Value,
    native: &Value,
    config: &WorkspaceConfig,
    contents: &BTreeMap<String, String>,
) -> Result<bool, LockfileError> {
    let Some(current) = schema::section(native, "patchedDependencies") else {
        return Ok(false);
    };
    if config.patch_encoding != crate::PatchEncoding::Sha256
        || current.is_empty()
        || !current.values().all(Value::is_string)
    {
        return Ok(false);
    }
    let Some(legacy) = patch::records(config, contents, crate::PatchEncoding::Sha256WithPath)?
    else {
        return Ok(false);
    };
    let expected = legacy.as_object().expect("patch records");
    Ok(patch::records_match(baseline, Some(&legacy))
        && current.len() == expected.len()
        && expected
            .iter()
            .all(|(selector, row)| current.get(selector) == row.get("hash")))
}

pub(super) fn recover(
    missing: &MissingDeclaration,
    [baseline, native]: [&Lockfile; 2],
    selected: &Lockfile,
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
) -> Result<Option<Lockfile>, LockfileError> {
    let (Some(config), Some(contents)) = (options.configuration, options.patches) else {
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
    if !missing.approved_in(native, &previous) {
        return Ok(None);
    }
    let Some(restored) = checked_roots::restore([baseline, native], selected, &previous, config)
    else {
        return Ok(None);
    };
    if !missing.approved_in(native, &restored) {
        return Ok(None);
    }
    match direct_readers::final_choice(
        [baseline, native],
        &restored,
        options.reader_sources(config),
    )? {
        Decision::Unchanged => Ok(Some(restored)),
        Decision::Restore(next) => Ok(missing.approved_in(native, &next).then_some(next)),
        Decision::Missing(error) => Err(error.into_error(options.registry, config)),
    }
}
