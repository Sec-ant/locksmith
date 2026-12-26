use super::*;
use locksmith::{ConvergeStrategy, Convergence, LockfileError};

#[test]
fn an_explicit_update_preserves_the_provider_and_rebinds_its_consumers_only() {
    let make = |host: &str, drift: &str| {
        let instance = format!("1.0.0(host@{host})");
        let mut lock = lock(
            json!({"app":{"dependencies":{
                "host":{"specifier":"^1","version":host},
                "plugin":{"specifier":"1.0.0","version":instance},
                "leaf":{"specifier":"^1","version":drift}
            }}}),
            json!({
                format!("host@{host}"): {},
                format!("leaf@{drift}"): {},
                format!("plugin@{instance}"): {"dependencies":{"host":host}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        lock["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        parse(lock)
    };
    let baseline = make("1.0.0", "1.0.0");
    let candidate = make("1.1.0", "1.2.0");
    let manifest = json!({"dependencies":{"host":"^1","plugin":"1.0.0","leaf":"^1"}});
    let changes = [change("app", &manifest, &manifest)];
    let request = || Convergence::new(&baseline, &candidate, &changes, Default::default());
    assert!(request().resolve().unwrap().documents_equal(&baseline));
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let plan = request()
            .strategy(strategy)
            .keep_installed("app", "host")
            .plan()
            .unwrap();
        let output = plan.lockfile;
        assert!(output.documents_equal(&make("1.1.0", "1.0.0")));
        let replay = Convergence::new(&baseline, &output, &changes, Default::default())
            .strategy(strategy)
            .keep_installed("app", "host")
            .resolve()
            .unwrap();
        assert!(replay.documents_equal(&output));
    }
    // Keeping only the consumer cannot silently replace its installed host
    // when the unprotected provider is restored to its baseline.
    assert!(matches!(request().keep_installed("app","plugin").resolve(),
        Err(LockfileError::ResolutionRequired{path,..}) if path.last().is_some_and(|s|s=="plugin")));
    for (id, dep) in [("missing", "host"), ("app", "typo")] {
        let error = request().keep_installed(id, dep).resolve().unwrap_err();
        assert!(matches!(error, LockfileError::ManifestMismatch { .. }));
    }
}
