//! Check local overrides on the final, reachable dependency graph.
use super::{DeclarationRange, Overrides, missing};
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::{graph, pin, schema, workspace_links::same_file_target},
};

fn file_path(value: &Value) -> Option<&str> {
    value.as_str()?.strip_prefix("file:")
}

// On POSIX the installer can step out of a directory named "a:".
// The frozen verifier in affected pnpm versions treats it as a drive.
fn escapes_drive_like_directory(path: &str) -> bool {
    let Some((first, rest)) = path.split_once(['/', '\\']) else {
        return false;
    };
    !cfg!(windows)
        && matches!(first.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':', ..])
        && graph::linked_importer(".", &rest.replace('\\', "/"))
            .split('/')
            .next()
            == Some("..")
}

fn extension_matches(
    config: &WorkspaceConfig,
    parent: &str,
    version: &str,
    name: &str,
    locked: &str,
    roots: Option<crate::FileRoots<'_>>,
) -> bool {
    let Some(extensions) = config
        .resolution
        .package_extensions
        .as_ref()
        .and_then(Value::as_object)
    else {
        return false;
    };
    extensions.iter().any(|(selector, fields)| {
        schema::parent_matches(selector, parent, version)
            && ["dependencies", "optionalDependencies", "peerDependencies"]
                .into_iter()
                .filter_map(|field| file_path(&fields[field][name]))
                .any(|path| {
                    !escapes_drive_like_directory(path) && same_file_target(path, locked, roots)
                })
    })
}

pub(crate) fn check_transitive_file_overrides(
    doc: &Value,
    config: &WorkspaceConfig,
    roots: Option<crate::FileRoots<'_>>,
    declaration: impl Fn(&str, &str, &str) -> Result<Option<String>, LockfileError>,
) -> Result<(), LockfileError> {
    if !config.runner_semantics().verifies_transitive_file_paths()
        || !schema::section(doc, "overrides").is_some_and(|rules| {
            rules
                .values()
                .filter_map(file_path)
                .any(escapes_drive_like_directory)
        })
    {
        return Ok(());
    }

    let overrides = Overrides::new(doc, config);
    let importers = graph::section(doc, "importers").into_iter().flatten();
    let live = graph::reachable_snapshots_from(doc, importers);
    // Keep the first diagnostic in document order.
    let snapshots = graph::section(doc, "snapshots")
        .into_iter()
        .flatten()
        .filter(|(key, _)| live.contains(key.as_str()));
    for (key, snapshot) in snapshots {
        let release = pin::package_key(key);
        let Some((parent, version)) = pin::package_parts(release)
            .filter(|(_, locator)| !locator.starts_with("file:"))
            .and_then(|_| pin::manifest_identity(release, &doc["packages"][release]))
        else {
            continue;
        };
        'edge: for (group, name, reference) in graph::dep_edges(snapshot) {
            let Some((_, locked)) = reference.as_str().and_then(|p| pin::file_pin(name, p)) else {
                continue;
            };
            // A less specific rule can independently permit the same file.
            let mut ambiguous = None;
            let mut alternatives = Vec::new();
            for rule in overrides.by_name.get(name.as_str()).into_iter().flatten() {
                if !rule.applies_to(parent, version) {
                    continue;
                }
                let Some(path) = file_path(rule.target.value) else {
                    continue;
                };
                if escapes_drive_like_directory(path) {
                    if !rule.target.is_conditional() || same_file_target(path, locked, roots) {
                        ambiguous = Some(path);
                    }
                } else if same_file_target(path, locked, roots) {
                    let Some(range) = &rule.target.range else {
                        continue 'edge;
                    };
                    if range.is_wildcard() {
                        continue 'edge;
                    }
                    alternatives.push(range);
                }
            }
            let Some(path) = ambiguous else { continue };
            if extension_matches(config, parent, version, name, locked, roots) {
                continue;
            }
            if !alternatives.is_empty()
                && let Some(spec) = declaration(key, group, name)?
            {
                let spec = config.catalog_specifier(name, &spec).unwrap_or(&spec);
                let parsed = DeclarationRange::default();
                if alternatives
                    .iter()
                    .any(|range| range.intersects(spec, &parsed))
                {
                    continue;
                }
            }
            return Err(missing(
                &["snapshots", key, name],
                format!(
                    "pnpm cannot reliably reinstall file:{path}. Use file:./{path} in the override to make the relative path explicit"
                ),
            ));
        }
    }
    Ok(())
}
