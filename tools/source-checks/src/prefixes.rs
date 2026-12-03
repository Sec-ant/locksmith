//! Compile the lower half of each boundary that adds inherent methods to a
//! lower-level type. With the higher impl absent, rustc checks method-call
//! syntax, inferred receivers and trait resolution against the real modules.
use std::{collections::BTreeSet, fmt::Write, path::Path, process::Command};

use quote::ToTokens;
use syn::Item;

use crate::{
    layers::Package,
    references::{Symbols, imports, test_only},
    workspace::Metadata,
};

fn crate_root(lib: &syn::File, src: &Path, cut: &str) -> String {
    let mut unavailable = BTreeSet::new();
    let mut code = String::from("#![allow(dead_code, unused_imports)]\nfn main() {}\n");
    for item in &lib.items {
        let Item::Mod(module) = item else { continue };
        let name = module.ident.to_string();
        if Package::Core.level(&name) >= Package::Core.level(cut) {
            unavailable.insert(name);
            continue;
        }
        let path = if src.join(&name).is_dir() {
            src.join(&name).join("mod.rs")
        } else {
            src.join(&name).with_extension("rs")
        };
        for attr in &module.attrs {
            writeln!(code, "{}", attr.to_token_stream()).unwrap();
        }
        writeln!(
            code,
            "#[path = {path:?}] {} mod {name};",
            module.vis.to_token_stream()
        )
        .unwrap();
    }
    // Only root aliases can hide the first module of a use path. Resolve
    // them without following re-exports inside the modules removed by the cut.
    let scope = vec![Package::Core.directory().to_owned()];
    let mut names = Symbols::default();
    for item in &lib.items {
        if let Item::Use(item) = item
            && !test_only(&item.attrs)
        {
            imports(&item.tree, &mut vec![], &mut |path, alias| {
                names.add_named_import(&scope, path, alias)
            });
        }
    }
    for item in &lib.items {
        let Item::Use(item) = item else { continue };
        imports(&item.tree, &mut vec![], &mut |path, alias| {
            let origin = names.import_path(&scope, path);
            let head = origin.as_ref().and_then(|p| p.get(1));
            if path.is_empty() || head.is_some_and(|name| unavailable.contains(name)) {
                return;
            }
            // A glob imports the module's contents; a root alias such as
            // `use crate as root` is valid even without a named module.
            if alias == "*" && origin.as_ref().is_some_and(|path| path.len() == 1) {
                return;
            }
            for attr in &item.attrs {
                writeln!(code, "{}", attr.to_token_stream()).unwrap();
            }
            let vis = item.vis.to_token_stream();
            let leading = item.leading_colon.to_token_stream();
            let source = path.join("::");
            if alias == "*" {
                writeln!(code, "{vis} use {leading}{source}::*;").unwrap();
            } else {
                writeln!(code, "{vis} use {leading}{source} as {alias};").unwrap();
            }
        });
    }
    code
}

pub(super) fn check(workspace: &Metadata, lib: &syn::File, cuts: &BTreeSet<String>) -> bool {
    if cuts.is_empty() {
        return true;
    }
    let scratch = tempfile::tempdir().unwrap();
    workspace.prepare_manifests(scratch.path());
    let core = Path::new("crates/locksmith/src");
    let targets = scratch.path().join(core).join("bin");
    std::fs::create_dir_all(&targets).unwrap();
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo
        .current_dir(&workspace.workspace_root)
        .args([
            "check",
            "--locked",
            "--offline",
            "--all-features",
            "-p",
            "es-locksmith",
        ])
        .arg("--manifest-path")
        .arg(scratch.path().join("Cargo.toml"))
        .arg("--target-dir")
        .arg(workspace.target_directory.join("layer-checks"));
    for cut in cuts {
        let name = format!("below_{cut}");
        std::fs::write(
            targets.join(&name).with_extension("rs"),
            crate_root(lib, &workspace.workspace_root.join(core), cut),
        )
        .unwrap();
        cargo.args(["--bin", &name]);
    }
    println!(
        "Type-checking core below {}",
        cuts.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    cargo
        .status()
        .expect("compile core layer boundaries")
        .success()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn compile(dir: &Path, source: &str) -> std::process::Output {
        fs::write(dir.join("probe.rs"), source).unwrap();
        Command::new("rustc")
            .current_dir(dir)
            .args(["--edition=2024", "--emit=metadata", "probe.rs"])
            .output()
            .unwrap()
    }

    #[test]
    fn a_probe_preserves_root_aliases_and_lower_module_globs() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        let lib = syn::parse_file(
            "mod model; mod ops; use crate as root; use root::{model::*, ops::Higher};",
        )
        .unwrap();
        fs::write(
            dir.join("model.rs"),
            "pub struct Lower; fn lower(_: crate::root::Lower) {}",
        )
        .unwrap();
        let result = compile(dir, &crate_root(&lib, dir, "ops"));
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn a_test_only_alias_does_not_replace_the_production_binding() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        fs::write(
            dir.join("model.rs"),
            "pub struct Shared; fn consumer(_: crate::Shared) {}",
        )
        .unwrap();
        fs::write(dir.join("ops.rs"), "pub struct Shared;").unwrap();

        for (production, tests, test_cfg) in [
            ("model", "ops", "test"),
            ("model", "ops", "any(test, doctest)"),
            ("ops", "model", "all(test, any(unix, windows))"),
        ] {
            let root = format!(
                "mod model; mod ops;
                 #[cfg(not(test))] use {production} as selected;
                 #[cfg({test_cfg})] use {tests} as selected;
                 use selected::Shared;"
            );
            assert!(
                compile(dir, &format!("{root} fn main() {{}}"))
                    .status
                    .success()
            );
            let lib = syn::parse_file(&root).unwrap();
            let result = compile(dir, &crate_root(&lib, dir, "ops"));
            let errors = String::from_utf8_lossy(&result.stderr);
            if production == "model" {
                assert!(result.status.success(), "{errors}");
            } else {
                assert!(!result.status.success());
                assert!(errors.contains("crate::Shared"), "{errors}");
            }
        }
    }

    #[test]
    fn rustc_resolves_dot_calls_on_their_actual_receivers() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path();
        let lib = syn::parse_file("mod model; mod resolve;").unwrap();
        let model = "pub struct Config; struct Unrelated; impl Unrelated { fn verify(&self) {} }";
        fs::write(
            dir.join("resolve.rs"),
            "impl crate::model::Config { pub fn verify(&self) {} }",
        )
        .unwrap();
        let probe = |cut| compile(dir, &crate_root(&lib, dir, cut));

        fs::write(
            dir.join("model.rs"),
            format!("{model} fn call(x: Unrelated) {{ x.verify() }}"),
        )
        .unwrap();
        assert!(probe("resolve").status.success());

        fs::write(
            dir.join("model.rs"),
            format!("{model} fn call(x: Config) {{ x.verify() }}"),
        )
        .unwrap();
        assert!(
            probe("ops").status.success(),
            "method is available in the full program"
        );
        let cut = probe("resolve");
        assert!(!cut.status.success());
        assert!(String::from_utf8_lossy(&cut.stderr).contains("E0599"));
    }
}
