use locksmith::{LockfileError, PeerIssue, RegistryRequest, Value};
use napi::{Env, Error, JsValue, bindgen_prelude::JsObjectValue};
use serde_json::json;

pub(super) type Result<T> = std::result::Result<T, LockfileError>;

pub(super) fn peers(issues: Vec<PeerIssue>) -> Vec<Value> {
    issues
        .into_iter()
        .map(|issue| {
            json!({
                "snapshot": issue.snapshot, "peer": issue.peer,
                "wanted": issue.wanted, "resolved": issue.resolved,
            })
        })
        .collect()
}

pub(super) fn exception(env: &Env, error: LockfileError) -> napi::Result<Error> {
    let mut object = env.create_error(Error::from_reason(error.to_string()))?;
    let code = error.code();
    let details = match error {
        LockfileError::ResolutionRequired {
            path,
            message,
            request,
        } => {
            let request = request.map(|request| match *request {
                RegistryRequest::Version { name, selector } => {
                    json!({"kind":"version","name":name,"selector":selector})
                }
                RegistryRequest::Manifest { name, version } => {
                    json!({"kind":"manifest","name":name,"version":version})
                }
                _ => Value::Null,
            });
            json!({"path":path,"reason":message,"request":request})
        }
        LockfileError::Conflicts(conflicts) => {
            let conflicts: Vec<_> = conflicts
                .into_iter()
                .map(|conflict| {
                    json!({
                        "kind": conflict.kind.as_str(),
                        "document": conflict.document.as_str(),
                        "path": conflict.path,
                        "base": conflict.base,
                        "ours": conflict.ours,
                        "theirs": conflict.theirs,
                    })
                })
                .collect();
            json!({ "conflicts": conflicts })
        }
        LockfileError::InvalidGraph(issues) => {
            let issues: Vec<_> = issues
                .into_iter()
                .map(|issue| {
                    json!({
                        "document": issue.document.as_str(),
                        "path": issue.path,
                        "message": issue.message,
                    })
                })
                .collect();
            json!({ "issues": issues })
        }
        LockfileError::InvalidManifest(importer) => json!({"importer":importer}),
        LockfileError::ManifestMismatch {
            importer,
            side,
            message,
        } => json!({"importer":importer,"side":side,"reason":message}),
        LockfileError::GlobalConfigurationChanged { importer, field } => {
            json!({"importer":importer,"field":field})
        }
        LockfileError::UnsupportedVersion { version } => json!({"version":version}),
        LockfileError::Parse(_)
        | LockfileError::InvalidDocument(_)
        | LockfileError::WorkspaceInput(_)
        | LockfileError::OutputMismatch
        | _ => Value::Null,
    };
    object.set_named_property("code", code)?;
    object.set_named_property("details", details)?;
    Ok(object.to_unknown().into())
}
