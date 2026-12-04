//! Check dependency direction in the production crates and the Rust/Node packaging contract.
mod contracts;
mod layers;
mod prefixes;
mod references;
mod workspace;

use layers::{Package, layer, module_path};
use references::{References, Symbols};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};
use syn::visit::Visit;

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn check_layers(root: &Path) -> bool {
    let mut modules = Vec::new();
    let mut symbols = Symbols::default();
    let workspace = workspace::Metadata::load(root);
    let workspace_ok = workspace.check_dependencies(&mut symbols);
    let crates = root.join("crates");
    for entry in fs::read_dir(&crates).unwrap() {
        let path = entry.unwrap().path();
        if path.join("Cargo.toml").is_file() {
            assert!(
                Package::ALL
                    .iter()
                    .any(|package| path.ends_with(package.directory())),
                "unassigned production crate: {}",
                path.display()
            );
        }
    }
    for package in Package::ALL {
        let src = crates.join(package.directory()).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files);
        files.sort();
        assert!(!files.is_empty(), "no Rust sources in {}", src.display());
        let build = src.parent().unwrap().join("build.rs");
        if build.is_file() {
            files.push(build.clone());
        }
        for file in files {
            let relative = if file == build {
                Path::new("build.rs")
            } else {
                file.strip_prefix(&src).unwrap()
            };
            let module = module_path(package, relative);
            let (_, name) = layer(&module);
            package.level(name);
            let ast = syn::parse_file(&fs::read_to_string(&file).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            // Private fields let rustc enforce construction and mutation through Lockfile's API.
            if package == Package::Core && name == "lockfile" {
                for item in &ast.items {
                    if let syn::Item::Struct(definition) = item
                        && definition.ident == "Lockfile"
                    {
                        assert!(
                            definition
                                .fields
                                .iter()
                                .all(|field| matches!(field.vis, syn::Visibility::Inherited)),
                            "Lockfile fields must be private"
                        );
                    }
                }
            }
            symbols.index(&module, &ast.items);
            modules.push((file, module, ast));
        }
    }

    let cuts: BTreeSet<_> = symbols
        .resolve_methods()
        .into_iter()
        .filter_map(|(ty, implementation)| {
            let (package, name) = layer(&implementation);
            let (_, defining) = layer(&ty);
            (package == Package::Core && package.level(name) > package.level(defining))
                .then(|| name.to_owned())
        })
        .collect();
    let mut edges = BTreeMap::<_, BTreeSet<_>>::new();
    let mut violations = BTreeSet::new();
    for (file, module, ast) in &modules {
        let (package, source) = layer(module);
        let mut refs = References::new(&symbols, module);
        refs.visit_file(ast);
        for dependency in &refs.targets {
            let (other_package, target) = layer(dependency);
            if (package, source) == (other_package, target) {
                if ((package == Package::Core && source == "ops")
                    || (package == Package::Cli && source == "commands"))
                    && let (Some(caller), Some(callee)) = (module.get(2), dependency.get(2))
                    && caller != callee
                {
                    violations.insert(format!(
                        "{}: {source}/{caller} -> {source}/{callee}",
                        file.strip_prefix(root).unwrap().display()
                    ));
                }
                continue;
            }
            let from = format!("{}/{}", package.directory(), source);
            let to = format!("{}/{}", other_package.directory(), target);
            edges.entry(from.clone()).or_default().insert(to.clone());
            let permitted = if other_package != package {
                other_package == Package::Core && package != Package::Core
            } else {
                package.level(target) < package.level(source)
                    && !(package == Package::Core
                        && matches!(source, "peer" | "resolve" | "ops")
                        && target == "yaml")
            };
            if !permitted {
                violations.insert(format!(
                    "{}: {from} -> {to}",
                    file.strip_prefix(root).unwrap().display()
                ));
            }
        }
    }
    for (source, targets) in edges {
        println!(
            "{source} -> {}",
            targets.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    for error in &violations {
        eprintln!("{error}");
    }
    println!(
        "{} source files, {} layer violations (file, target layer)",
        modules.len(),
        violations.len()
    );
    let core = modules
        .iter()
        .find(|(_, module, _)| module.as_slice() == ["locksmith"])
        .unwrap();
    workspace_ok && violations.is_empty() && prefixes::check(&workspace, &core.2, &cuts)
}

fn main() -> ExitCode {
    let root = Path::new(".");
    if !check_layers(root) {
        return ExitCode::FAILURE;
    }
    contracts::check_node_contract(root);
    contracts::check_test_sources(root);
    ExitCode::SUCCESS
}
