//! Assemble workspace resolution inputs and apply registry and peer policy.
use crate::{hooks::Hooks, policy::Policy, registry::Network, status::Result, ui::Ui};
use locksmith::{Lockfile, LockfileError, MergeContext};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap};

type Manifest = std::result::Result<Option<Value>, LockfileError>;

pub(super) fn bootstrap_configuration(
    mut config: locksmith::WorkspaceConfig,
    raw: &serde_json::Value,
    lock: Option<locksmith::MergeInput<'_>>,
    read_rc: impl FnOnce() -> Result<Option<String>>,
) -> Result<locksmith::WorkspaceConfig> {
    crate::workspace::apply_manager_policy(&mut config);
    config
        .config_registries
        .extend(crate::registry::bootstrap_registries(
            raw,
            lock,
            config.pnpm_version.as_ref(),
            read_rc,
        )?);
    Ok(config)
}

pub(super) fn merge_with_context(
    merge: &locksmith::ContextualMerge<'_>,
    context: &MergeContext<'_>,
    raw: &Value,
    hooks: &crate::hooks::Hooks,
    network: Option<Network<'_>>,
    read_linked: impl Fn(&str) -> std::result::Result<Option<Value>, locksmith::LockfileError>,
    ui: &Ui,
) -> Result<Lockfile> {
    let result = crate::registry::resolve(
        crate::registry::Lookup::Required,
        hooks,
        network,
        raw,
        context.configuration.pnpm_version.as_ref(),
        ui,
        |registry| {
            let context = MergeContext {
                registry,
                ..*context
            };
            merge.merge_with_linked_manifests(&context, &read_linked)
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

// Retry registry resolution without invoking a stateful readPackage hook twice.
#[derive(Default)]
pub(crate) struct LinkedManifests(RefCell<BTreeMap<String, Option<Value>>>);

impl LinkedManifests {
    pub(crate) fn reader(
        &self,
        hooks: &Hooks,
        read: impl FnMut(&str) -> Manifest,
    ) -> impl Fn(&str) -> Manifest {
        let read = RefCell::new(read);
        move |id| {
            if let Some(manifest) = self.0.borrow().get(id) {
                return Ok(manifest.clone());
            }
            let effective = read.borrow_mut()(id)?
                .map(|manifest| hooks.manifest(manifest))
                .transpose()
                .map_err(|e| LockfileError::WorkspaceInput(e.to_string()))?;
            self.0.borrow_mut().insert(id.to_owned(), effective.clone());
            Ok(effective)
        }
    }
}
