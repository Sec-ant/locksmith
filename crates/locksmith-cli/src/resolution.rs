//! Assemble workspace resolution inputs and apply registry and peer policy.
use crate::{policy::Policy, registry::ProjectRc, status::Result, ui::Ui};
use locksmith::{Lockfile, MergeContext};
use serde_json::Value;

pub(super) fn bootstrap_configuration(
    mut config: locksmith::WorkspaceConfig,
    raw: &serde_json::Value,
    lock: Option<locksmith::MergeInput<'_>>,
    read_rc: impl FnOnce() -> Result<Option<String>>,
) -> Result<locksmith::WorkspaceConfig> {
    crate::workspace::apply_manager_policy(&mut config);
    config
        .config_registries
        .extend(crate::registry::bootstrap_registries(raw, lock, read_rc)?);
    Ok(config)
}

pub(super) fn merge_with_context(
    merge: &locksmith::ContextualMerge<'_>,
    context: &MergeContext<'_>,
    raw: &Value,
    hooks: &crate::hooks::Hooks,
    network: Option<ProjectRc<'_>>,
    ui: &Ui,
) -> Result<Lockfile> {
    let result = crate::registry::resolve(
        crate::registry::Lookup::Merge,
        hooks,
        network,
        raw,
        context
            .configuration
            .pnpm_version
            .as_ref()
            .map(|v| v.major()),
        ui,
        |registry| {
            let context = MergeContext {
                registry,
                ..*context
            };
            if registry.is_some() {
                merge.merge_with_requests(&context)
            } else {
                merge.merge(&context).map_err(|e| vec![e])
            }
        },
    )?;
    Policy::from_configuration(context.configuration).check_peers(
        raw,
        &result,
        context.manifests,
        ui,
    )?;
    Ok(result)
}
