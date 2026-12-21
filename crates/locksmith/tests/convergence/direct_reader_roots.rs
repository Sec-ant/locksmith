use super::{change, parse};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use locksmith::{
    ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, WorkspaceConfig, converge,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};

struct Sources {
    prior_reader: &'static str,
    installed_root: &'static str,
    has_root: bool,
    foreign: bool,
    declared_override: bool,
}
impl Default for Sources {
    fn default() -> Self {
        Self {
            prior_reader: "1.0.0",
            installed_root: "1.1.0",
            has_root: true,
            foreign: false,
            declared_override: false,
        }
    }
}
fn integrity(name: &str, version: &str) -> String {
    format!(
        "sha512-{}",
        STANDARD.encode(Sha512::digest(format!("{name}@{version}")))
    )
}
impl Sources {
    fn material(&self, installed: bool) -> (Lockfile, Value) {
        let root = if installed {
            self.installed_root
        } else {
            "1.0.0"
        };
        let reader = if installed { root } else { self.prior_reader };
        let mut settings = json!({"dependencies":{"reader":"1.0.0"}});
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"reader":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{},"snapshots":{"reader@1.0.0":{"dependencies":{"ordinary-child":reader}}}});
        if self.has_root {
            settings["dependencies"]["ordinary-child"] = root.into();
            doc["importers"]["."]["dependencies"]["ordinary-child"] =
                json!({"specifier":root,"version":root});
        }
        if self.foreign {
            doc["importers"]["another-project"] =
                json!({"dependencies":{"reader":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        if self.declared_override {
            doc["overrides"] = json!({"reader>ordinary-child":"^1.0.0"});
        }
        for (n, v) in [
            ("reader", "1.0.0"),
            ("ordinary-child", reader),
            ("ordinary-child", root),
        ] {
            let k = format!("{n}@{v}");
            doc["packages"][&k] = json!({"resolution":{"integrity":integrity(n,v)}});
            if n != "reader" {
                doc["snapshots"][k] = json!({});
            }
        }
        (parse(doc), settings)
    }
    fn run(&self, range: Option<&str>) -> Lockfile {
        self.try_run(range).unwrap()
    }
    fn try_run(&self, range: Option<&str>) -> Result<Lockfile, locksmith::LockfileError> {
        let [(base, before), (installed, after)] = [false, true].map(|fresh| self.material(fresh));
        let mut data = RegistryMetadata::default();
        if let Some(range) = range {
            data.insert(&RegistryRequest::Manifest{name:"reader".into(),version:"1.0.0".into()},json!({"name":"reader","version":"1.0.0","dist":{"integrity":integrity("reader","1.0.0"),"tarball":"https://registry.npmjs.org/reader/-/reader-1.0.0.tgz"},"dependencies":{"ordinary-child":range}}),"https://registry.npmjs.org/",false).unwrap();
        }
        let config = WorkspaceConfig::from_pnpm(&if self.declared_override {
            json!({"overrides":{"reader>ordinary-child":"^1.0.0"}})
        } else {
            json!({})
        })
        .unwrap();
        let member = json!({"dependencies":{"reader":"1.0.0"}});
        let mut changes = vec![change(".", &before, &after)];
        if self.foreign {
            changes.push(change("another-project", &member, &member))
        };
        converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                registry: range.map(|_| &data),
                ..Default::default()
            },
        )
    }
}
fn selected(output: &Lockfile) -> &str {
    output.project().unwrap()["snapshots"]["reader@1.0.0"]["dependencies"]["ordinary-child"]
        .as_str()
        .unwrap()
}

#[test]
fn a_published_range_can_keep_the_reader_on_its_explicitly_upgraded_root() {
    let input = Sources::default();
    assert_eq!(selected(&input.run(Some("^1.0.0"))), "1.1.0");
    let Err(locksmith::LockfileError::ResolutionRequired {
        path,
        message,
        request,
    }) = input.try_run(None)
    else {
        panic!("a shared changed root needs its reader declaration");
    };
    assert_eq!(
        path,
        [
            "snapshots",
            "reader@1.0.0",
            "dependencies",
            "ordinary-child"
        ]
    );
    assert!(message.contains("importer ."));
    assert!(
        matches!(request.as_deref(),Some(RegistryRequest::Manifest{name,version}) if name=="reader" && version=="1.0.0")
    );
    assert_eq!(selected(&input.run(Some("~1.0.0"))), "1.0.0");
}
#[test]
fn a_checked_unconditional_project_override_can_supply_the_reader_range_offline() {
    let input = Sources {
        declared_override: true,
        ..Default::default()
    };
    assert_eq!(selected(&input.run(None)), "1.1.0");
}
#[test]
fn an_independently_selected_reader_and_a_reader_without_a_supplier_keep_their_historical_pin() {
    let independent = Sources {
        prior_reader: "1.0.2",
        ..Default::default()
    };
    assert_eq!(selected(&independent.run(Some("^1.0.0"))), "1.0.2");
    assert_eq!(selected(&independent.run(None)), "1.0.2");
    let unanchored = Sources {
        has_root: false,
        ..Default::default()
    };
    assert_eq!(selected(&unanchored.run(Some("^1.0.0"))), "1.0.0");
    assert_eq!(selected(&unanchored.run(None)), "1.0.0");
}
#[test]
fn a_shared_reader_with_a_foreign_workspace_owner_cannot_be_redirected_by_one_root() {
    let input = Sources {
        foreign: true,
        ..Default::default()
    };
    assert_eq!(selected(&input.run(Some("^1.0.0"))), "1.0.0");
    assert_eq!(selected(&input.run(None)), "1.0.0");
}
