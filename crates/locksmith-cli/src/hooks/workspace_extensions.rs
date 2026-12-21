//! Package extensions applied to a workspace's authored manifests before user readPackage hooks.
use crate::{status::Result, workspace::Project};
use locksmith::{RunnerSemantics, WorkspaceConfig};
use serde_json::{Map, Value};

pub(super) fn for_project(project: &Project) -> Result<Vec<WorkspaceConfig>> {
    let runner = RunnerSemantics::for_version(project.pnpm_version.as_ref());
    let builtins = if project.config["ignoreCompatibilityDb"] == true {
        &[]
    } else {
        runner.workspace_pnpm_compat_extensions()
    };
    if builtins.is_empty() && project.config.get("packageExtensions").is_none() {
        return Ok(Vec::new());
    }
    let configured = project.configuration()?;
    if builtins.is_empty() {
        return Ok(vec![configured]);
    }
    let mut rules: Map<_, _> = builtins.iter().cloned().collect();
    let user = configured
        .resolution
        .package_extensions
        .as_ref()
        .and_then(Value::as_object);
    let mut stages = Vec::new();
    // The native runner executes the two extenders separately. The JS runner
    // first combines identical selectors, giving earlier fields precedence.
    if !runner.native_resolver()
        && let Some(user) = user
    {
        for (selector, extension) in user {
            match rules.get_mut(selector) {
                None => {
                    rules.insert(selector.clone(), extension.clone());
                }
                Some(builtin) => {
                    for (field, values) in extension.as_object().into_iter().flatten() {
                        if let Some(mut merged) = values.as_object().cloned() {
                            merged.extend(
                                builtin[field]
                                    .as_object()
                                    .into_iter()
                                    .flatten()
                                    .map(|(k, v)| (k.clone(), v.clone())),
                            );
                            builtin[field] = Value::Object(merged);
                        }
                    }
                }
            }
        }
    }
    let mut compat = configured.clone();
    compat.resolution.package_extensions = Some(Value::Object(rules));
    stages.push(compat);
    if runner.native_resolver() && user.is_some() {
        stages.push(configured);
    }
    Ok(stages)
}
