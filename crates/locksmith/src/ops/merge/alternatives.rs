//! Accept duplicate snapshot records only when all possible merges agree.
use crate::{
    DocumentKind, Lockfile, LockfileError, MergeContext, MergeInput, Value,
    lockfile::MAX_COMBINATIONS,
};

/// Merge YAML using final workspace intent, recovering duplicated snapshots.
///
/// Valid inputs use the contextual resolver directly. If a snapshot key occurs
/// repeatedly, all distinct values remain candidates. Every combination must
/// produce the same validated graph, including override precedence. A failed
/// combination or a disagreement returns an error; no candidate is preferred
/// merely because it appears first or last in the text.
///
/// Recovery accepts duplicates only in the top-level `snapshots` mapping and
/// requires string mapping keys and rejects YAML merge keys (`<<`) in the
/// affected input. Other malformed input
/// remains an error. Recovery checks at most 16 combinations and returns
/// `ResolutionRequired` before graph construction if the input exceeds this
/// work budget. Combinations run serially, holding one combination and one
/// serialized result in memory.
/// The library performs no filesystem, network, or package-manager operations.
pub(super) fn resolve(
    inputs: [MergeInput<'_>; 3],
    context: &MergeContext<'_>,
    selection: crate::resolve::MergeSelection<'_>,
    directories: crate::resolve::directories::Inputs<'_>,
) -> Result<Lockfile, LockfileError> {
    let mut choices = Vec::new();
    let mut locks = Vec::with_capacity(3);
    for (side, input) in inputs.into_iter().enumerate() {
        let text = match input {
            MergeInput::Parsed(lock) => {
                locks.push(lock.clone());
                continue;
            }
            MergeInput::Yaml(text) => text,
        };
        let version = context.configurations[side].pnpm_version.as_ref();
        match Lockfile::parse_for_pnpm(text, version) {
            Ok(lock) => locks.push(lock),
            Err(LockfileError::Parse(_)) => {
                locks.push(
                    Lockfile::parse_with_alternatives(
                        text,
                        version,
                        MAX_COMBINATIONS,
                        |kind, key, values| {
                            choices.push(Choice {
                                side,
                                kind,
                                key,
                                values,
                                index: 0,
                            });
                        },
                    )
                    .map_err(|mut error| {
                        if let LockfileError::ResolutionRequired { path, .. } = &mut error {
                            path.insert(0, ["base", "ours", "theirs"][side].into());
                        }
                        error
                    })?,
                );
            }
            Err(error) => return Err(error),
        }
    }
    // An input error belongs to the workspace, not to the particular
    // interpretation of a duplicate snapshot that first required the file.
    let failed = std::cell::Cell::new(false);
    let reader = directories
        .read_linked
        .as_ref()
        .map(|read| |id: &str| read(id).inspect_err(|_| failed.set(true)));
    let resolve = |locks: &[Lockfile]| {
        crate::resolve::resolve(
            [&locks[0], &locks[1], &locks[2]],
            context,
            selection,
            crate::resolve::directories::Inputs {
                read_linked: reader
                    .as_ref()
                    .map(|read| read as &crate::model::workspace_links::LinkedManifest<'_>),
                ..directories
            },
        )
    };
    if choices.is_empty() {
        return resolve(&locks);
    }
    let mut combinations = 1usize;
    for choice in &choices {
        if choice.values.len() > MAX_COMBINATIONS / combinations {
            return Err(ambiguity(
                &choices,
                format!(
                    "duplicate snapshot recovery exceeds its {MAX_COMBINATIONS}-combination work budget"
                ),
            ));
        }
        combinations *= choice.values.len();
    }
    let mut reference = String::new();
    loop {
        failed.set(false);
        let result = resolve(&locks).map_err(|error| {
            if failed.get()
                || context.registry.is_some()
                    && matches!(
                        error,
                        LockfileError::ResolutionRequired {
                            request: Some(_),
                            ..
                        }
                    )
            {
                return error;
            }
            ambiguity(
                &choices,
                format!("a duplicate snapshot interpretation failed: {error}"),
            )
        })?;
        if reference.is_empty() {
            reference = result.render_verified_documents()?;
        } else if !result.matches_rendered_documents(&reference) {
            return Err(ambiguity(
                &choices,
                "duplicate snapshot interpretations produce different graphs".into(),
            ));
        }
        // The result may share an environment document with an input. Release
        // it before changing the next candidate, without cloning an input tree.
        drop(result);
        if !advance(&mut choices, &mut locks) {
            break;
        }
    }
    // Reparse only the agreed result, after releasing the candidate graphs.
    // Its text is valid and can now be reused byte-for-byte by normal operations.
    drop(locks);
    drop(choices);
    Lockfile::parse_for_pnpm(reference, context.configuration.pnpm_version.as_ref())
}

struct Choice {
    side: usize,
    kind: DocumentKind,
    key: String,
    values: Vec<Value>,
    index: usize,
}

fn ambiguity(choices: &[Choice], message: String) -> LockfileError {
    let choice = choices
        .iter()
        .find(|choice| choice.index != 0)
        .unwrap_or(&choices[0]);
    LockfileError::ResolutionRequired {
        request: None,
        path: vec![
            ["base", "ours", "theirs"][choice.side].into(),
            format!("{:?}", choice.kind),
            "snapshots".into(),
            choice.key.clone(),
        ],
        message,
    }
}

fn advance(choices: &mut [Choice], locks: &mut [Lockfile]) -> bool {
    for choice in choices.iter_mut().rev() {
        choice.index += 1;
        let carry = choice.index == choice.values.len();
        if carry {
            choice.index = 0;
        }
        locks[choice.side].set_snapshot_alternative(
            choice.kind,
            &choice.key,
            choice.values[choice.index].clone(),
        );
        if !carry {
            return true;
        }
    }
    false
}
