//! Evidence for merging without running repository JavaScript.
use crate::{Value, WorkspaceConfig, model::checksum};
use std::path::Component;

/// Normalize a declared workspace file path, allowing at most the given number of parent directories.
///
/// # Errors
/// Returns an error for an absolute path, an empty filename or a path outside the allowed ancestor.
pub fn workspace_file_path(path: &str, max_parent_depth: usize) -> Result<String, String> {
    let mut parts = Vec::new();
    let mut parents = 0usize;
    for component in std::path::Path::new(path).components() {
        match component {
            Component::Normal(s) => parts.push(s.to_str().unwrap()),
            Component::CurDir => (),
            Component::ParentDir => {
                if parts.pop().is_none() {
                    parents += 1;
                    if parents > max_parent_depth {
                        return Err(format!(
                            "expected a workspace-relative configuration path, got {path:?}"
                        ));
                    }
                }
            }
            _ => {
                return Err(format!(
                    "expected a workspace-relative configuration path, got {path:?}"
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("empty workspace file path".into());
    }
    Ok(std::iter::repeat_n("..", parents)
        .chain(parts)
        .collect::<Vec<_>>()
        .join("/"))
}

/// Return distinct local pnpmfile declarations in registration order.
/// When the paths are implicit, the captured source map identifies the selected files.
///
/// # Errors
/// Returns an error for malformed or out-of-bounds file declarations.
pub fn pnpmfile_paths(config: &Value, depth: usize) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    if config["ignorePnpmfile"] == true {
        return Ok(paths);
    }
    let mut add = |path: &str| -> Result<(), String> {
        let path = workspace_file_path(path, depth)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
        Ok(())
    };
    match config.get("pnpmfile") {
        Some(Value::String(s)) => add(s)?,
        Some(Value::Array(items)) => {
            for item in items {
                add(item.as_str().ok_or("pnpmfile expects paths")?)?;
            }
        }
        Some(_) => return Err("pnpmfile expects a path or a list of paths".into()),
        None => {
            if let Some(sources) = config["pnpmfileChecksum"].as_object() {
                for path in sources.keys() {
                    add(path)?;
                }
            }
        }
    }
    Ok(paths)
}

impl WorkspaceConfig {
    /// Check the configured hook sources against the checksum written by pnpm.
    #[must_use]
    pub fn matches_pnpmfile(&self, recorded: Option<&Value>) -> bool {
        if self.resolution.pnpmfile_checksum.is_none()
            && self.resolution.parameters.contains_key("globalPnpmfile")
        {
            // pnpm 10.13 introduced hashing the (possibly empty) list of local hooks.
            let many = self
                .pnpm_version
                .as_ref()
                .map(|v| v >= &node_semver::Version::from((10, 13, 0)));
            return match recorded {
                None => many != Some(true),
                Some(hash) => {
                    many != Some(false)
                        && hash == "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
                }
            };
        }
        checksum::hooks_match(self.resolution.pnpmfile_checksum.as_ref(), recorded)
    }

    /// Whether the recorded hook consists entirely of verified empty exports or
    /// identity readPackage functions. Other JavaScript requires source evidence.
    pub fn has_identity_pnpmfile(&self, recorded: Option<&Value>) -> bool {
        // pnpm excludes the global hook from the recorded checksum.
        if self.resolution.parameters.contains_key("globalPnpmfile") {
            return false;
        }
        let hook = self.resolution.pnpmfile_checksum.as_ref();
        hook.and_then(Value::as_object).is_some_and(|files| {
            !files.is_empty()
                && files
                    .iter()
                    .all(|(path, body)| body.as_str().is_some_and(|js| identity_export(path, js)))
                && checksum::hooks_match(hook, recorded)
        })
    }
}

// Recognize complete, closed expressions, never search a script for a return
// statement. Unrecognized syntax (including imports and other hooks) is opaque.
fn identity_export(path: &str, mut source: &str) -> bool {
    let mut tokens = Vec::new();
    while !source.is_empty() {
        let rest = source.trim_start_matches([' ', '\t', '\r', '\n']);
        if (tokens.last() == Some(&"return") || rest.starts_with("=>"))
            && source[..source.len() - rest.len()].contains(['\n', '\r'])
        {
            return false; // JavaScript automatic semicolon insertion.
        }
        source = rest;
        if source.is_empty() {
            break;
        }
        let word = source
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
            .count();
        let len = if word > 0 {
            word
        } else if source.starts_with("=>") {
            2
        } else if source.starts_with(['.', '=', '{', '}', '(', ')', ',', ';', ':']) {
            1
        } else {
            return false;
        };
        let (token, rest) = source.split_at(len);
        tokens.push(token);
        if tokens.len() > 32 {
            return false;
        }
        source = rest;
    }
    let module = tokens.strip_suffix(&[";"]).unwrap_or(&tokens);
    let object = if path.ends_with(".cjs") {
        module.strip_prefix(&["module", ".", "exports", "="][..])
    } else if path.ends_with(".mjs") {
        module.strip_prefix(&["export", "default"][..])
    } else {
        None
    };
    let hooks = if let Some(object) = object {
        if object == ["{", "}"] {
            return true;
        }
        let Some(inner) = object
            .strip_prefix(&["{", "hooks", ":"][..])
            .and_then(|v| v.strip_suffix(&["}"]))
        else {
            return false;
        };
        inner.strip_suffix(&[","]).unwrap_or(inner)
    } else if path.ends_with(".mjs") {
        let Some(hooks) = module.strip_prefix(&["export", "const", "hooks", "="][..]) else {
            return false;
        };
        hooks
    } else {
        return false;
    };
    let Some(fields) = hooks
        .strip_prefix(&["{"])
        .and_then(|v| v.strip_suffix(&["}"]))
    else {
        return false;
    };
    if fields.is_empty() {
        return true;
    }
    match fields.strip_suffix(&[","]).unwrap_or(fields) {
        ["readPackage", "(", arg, ")", "{", "return", value, "}"]
        | ["readPackage", "(", arg, ")", "{", "return", value, ";", "}"]
        | ["readPackage", ":", arg, "=>", value]
        | ["readPackage", ":", "(", arg, ")", "=>", value] => {
            arg == value
                && !oxc_syntax::keyword::is_reserved_keyword(arg)
                && !matches!(*arg, "eval" | "arguments")
                && arg.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
        }
        _ => false,
    }
}
