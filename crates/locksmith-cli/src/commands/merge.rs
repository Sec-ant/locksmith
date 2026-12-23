//! Load an explicit JSON workspace context for a standalone three-way merge.
use crate::{
    lockfiles::Sources,
    registry::{Network, ProjectRc},
    resolution,
    status::Result,
    ui::Ui,
};
use locksmith::{Lockfile, MergeContext, MergeTarget};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Deserialize)]
struct FileContext {
    target: String,
    manifests: BTreeMap<String, Value>,
    configurations: [Value; 3],
    configuration: Value,
    #[serde(default)]
    patches: BTreeMap<String, String>,
}

pub(super) fn from_file<P: AsRef<Path>>(
    files: [&P; 3],
    path: &P,
    allow_network: bool,
    ui: &Ui,
) -> Result<(Lockfile, Option<u64>)> {
    let FileContext {
        target,
        manifests,
        configurations: source_settings,
        configuration: settings,
        patches,
    } = serde_json::from_slice(&fs::read(path)?)?;
    let target: MergeTarget = target
        .parse()
        .map_err(|_| "context.target must be ours or theirs")?;
    let root = manifests.get(".").ok_or("missing root manifest")?;
    let [base, ours, theirs] = source_settings
        .each_ref()
        .map(locksmith::WorkspaceConfig::explicit_pnpm_version);
    let versions = [base?, ours?, theirs?];
    let inputs = Sources::read(
        files,
        versions.each_ref().map(Option::as_ref),
        crate::workspace::pnpm_version(root).as_ref(),
    )?;
    let locks = inputs.inputs();
    let [base, ours, theirs] = [0, 1, 2].map(|i| {
        locksmith::WorkspaceConfig::from_pnpm_source(
            &source_settings[i],
            Some(root),
            locks[i].recorded_pnpm_version(),
        )
    });
    let configurations = [base?, ours?, theirs?];
    let ((), config, merge) =
        target.workspace_for_candidate(Some(root), locks, |lock| -> Result<_> {
            let version = lock.and_then(Lockfile::recorded_pnpm_version);
            let config =
                locksmith::WorkspaceConfig::from_pnpm_context(&settings, Some(root), version)?;
            let config = crate::resolution::bootstrap_configuration(
                config,
                &settings,
                lock.map(Into::into),
                crate::registry::working_rc,
            )?;
            Ok(((), config))
        })?;
    let context = MergeContext {
        target,
        manifests: &manifests,
        configurations: configurations.each_ref(),
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let pnpm_major = config.pnpm_version.as_ref().map(|v| v.major());
    let root = super::lockfile_parent(files[1].as_ref()).canonicalize()?;
    let hooks = crate::hooks::Hooks::default();
    let linked = crate::resolution::LinkedManifests::default();
    let read_linked = linked.reader(&hooks, |id| {
        crate::workspace::linked::working(&root, &root, &config, id)
    });
    let lock = resolution::merge_with_context(
        &context,
        &settings,
        &hooks,
        allow_network.then_some(Network::Effective(ProjectRc::Working(Path::new(".")))),
        ui,
        |context| merge.merge_with_linked_manifests(context, &root, &read_linked),
    )?;
    Ok((lock, pnpm_major))
}
