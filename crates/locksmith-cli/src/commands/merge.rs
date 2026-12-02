use std::{collections::BTreeMap, error::Error, fs, path::Path, thread};

use locksmith::{Lockfile, LockfileError, MergeContext, MergeInput, MergeTarget};
use serde::Deserialize;
use serde_json::Value;

use crate::registry::ProjectRc;
use crate::{Result, policy::Policy, ui::Ui};

type ReadResult<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn read_source(path: &Path) -> ReadResult<Lockfile> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Lockfile::try_from(text)?)
}

pub(crate) fn read_three<P: AsRef<Path>>(files: [&P; 3]) -> ReadResult<[Lockfile; 3]> {
    #[cfg(feature = "bench-profile")]
    let _span = locksmith::profile::span("merge_input_parsing");
    let paths = files.map(AsRef::as_ref);
    // The base size approximates each of the three lockfiles from the same workspace.
    if paths[0]
        .metadata()
        .is_ok_and(|file| crate::parallel_parse(file.len().saturating_mul(3)))
    {
        return thread::scope(|scope| {
            let spawn =
                |path| thread::Builder::new().spawn_scoped(scope, move || read_source(path));
            let base = spawn(paths[0]);
            let ours = spawn(paths[1]);
            let theirs = read_source(paths[2]);
            let finish =
                |worker: std::io::Result<thread::ScopedJoinHandle<'_, ReadResult<Lockfile>>>,
                 path| {
                    match worker {
                        Ok(worker) => worker.join().expect("lockfile parser"),
                        Err(_) => read_source(path),
                    }
                };
            Ok([finish(base, paths[0])?, finish(ours, paths[1])?, theirs?])
        });
    }
    Ok([
        read_source(paths[0])?,
        read_source(paths[1])?,
        read_source(paths[2])?,
    ])
}

pub(crate) enum Sources {
    Parsed([Lockfile; 3]),
    Yaml([String; 3]),
}

impl Sources {
    pub fn read<P: AsRef<Path>>(files: [&P; 3]) -> Result<Self> {
        match read_three(files) {
            Ok(locks) => Ok(Self::Parsed(locks)),
            Err(e)
                if matches!(
                    e.downcast_ref::<LockfileError>(),
                    Some(LockfileError::Parse(_))
                ) =>
            {
                let [base, ours, theirs] = files.map(fs::read_to_string);
                Ok(Self::Yaml([base?, ours?, theirs?]))
            }
            Err(e) => Err(e as Box<dyn Error>),
        }
    }

    pub(crate) fn inputs(&self) -> [MergeInput<'_>; 3] {
        match self {
            Self::Parsed(locks) => locks.each_ref().map(MergeInput::from),
            Self::Yaml(text) => text.each_ref().map(|s| MergeInput::from(s.as_str())),
        }
    }
}

pub(crate) fn with_context(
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

#[derive(Deserialize)]
struct FileContext {
    target: String,
    manifests: BTreeMap<String, Value>,
    configurations: [Value; 3],
    configuration: Value,
    #[serde(default)]
    patches: BTreeMap<String, String>,
}

pub fn from_file<P: AsRef<Path>>(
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
    let target = match target.as_str() {
        "ours" => MergeTarget::Ours,
        "theirs" => MergeTarget::Theirs,
        _ => return Err("context.target must be ours or theirs".into()),
    };
    let root = manifests.get(".").ok_or("missing root manifest")?;
    let inputs = Sources::read(files)?;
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
            let config = crate::workspace::bootstrap_configuration(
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
    let lock = with_context(
        &merge,
        &context,
        &settings,
        &crate::hooks::Hooks::default(),
        allow_network.then_some(ProjectRc::Working),
        ui,
    )?;
    Ok((lock, pnpm_major))
}
