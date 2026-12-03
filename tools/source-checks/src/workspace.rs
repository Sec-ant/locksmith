//! Resolve workspace dependencies by package ID, independently of source imports.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
};

use crate::{layers::Package, references::Symbols};
use serde::Deserialize;

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    workspace_members: BTreeSet<String>,
    packages: Vec<Member>,
    resolve: Resolution,
}

#[derive(Deserialize)]
struct Member {
    id: String,
    name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Resolution {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    pkg: String,
    dep_kinds: Vec<DepKind>,
}

#[derive(Deserialize)]
struct DepKind {
    kind: Option<String>,
}

pub(super) fn check_dependencies(root: &Path, symbols: &mut Symbols) -> bool {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--locked",
            "--all-features",
            "--format-version",
            "1",
        ])
        .current_dir(root)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Metadata = serde_json::from_slice(&output.stdout).expect("Cargo metadata v1");
    let members: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .filter(|p| metadata.workspace_members.contains(&p.id))
        .map(|p| (p.id.as_str(), p))
        .collect();
    let crates = metadata.workspace_root.join("crates");
    let mut production = BTreeMap::new();
    for package in Package::ALL {
        let manifest = crates.join(package.directory()).join("Cargo.toml");
        let member = members
            .values()
            .find(|m| m.manifest_path == manifest)
            .unwrap_or_else(|| panic!("missing workspace member {}", manifest.display()));
        production.insert(member.id.as_str(), package);
        // Also recognize accidental references to a workspace library before its
        // manifest dependency is added. Real dependency aliases take precedence.
        for library in member.targets.iter().filter(|t| {
            t.kind
                .iter()
                .any(|k| matches!(k.as_str(), "lib" | "cdylib"))
        }) {
            for consumer in Package::ALL {
                symbols.add_extern(consumer.directory(), &library.name, package.directory());
            }
        }
    }

    let mut violations = 0;
    let mut edges = 0;
    for node in &metadata.resolve.nodes {
        let Some(&source) = production.get(node.id.as_str()) else {
            continue;
        };
        for dep in &node.deps {
            let Some(target) = members.get(dep.pkg.as_str()) else {
                continue;
            };
            if dep
                .dep_kinds
                .iter()
                .all(|k| k.kind.as_deref() == Some("dev"))
            {
                continue;
            }
            edges += 1;
            let other = production.get(dep.pkg.as_str()).copied();
            println!(
                "Cargo: {} -> {} (as {})",
                members[node.id.as_str()].name,
                target.name,
                dep.name
            );
            if let Some(package) = other {
                symbols.add_extern(source.directory(), &dep.name, package.directory());
            }
            if source == Package::Core || other != Some(Package::Core) {
                violations += 1;
                eprintln!(
                    "forbidden workspace dependency: {} -> {}",
                    members[node.id.as_str()].name,
                    target.name
                );
            }
        }
    }
    println!("{edges} production Cargo dependencies on workspace members, {violations} violations");
    violations == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn renamed_platform_build_dependency_cannot_point_at_another_adapter() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = ['crates/*']\nresolver = '3'\n",
        )
        .unwrap();
        for (dir, name) in [
            ("locksmith", "core-engine"),
            ("locksmith-cli", "command-line"),
            ("locksmith-node", "native-addon"),
        ] {
            let member = root.join("crates").join(dir);
            fs::create_dir_all(member.join("src")).unwrap();
            fs::write(member.join("src/lib.rs"), "").unwrap();
            fs::write(
                member.join("Cargo.toml"),
                format!("[package]\nname = '{name}'\nversion = '0.0.0'\nedition = '2024'\n"),
            )
            .unwrap();
        }
        let cli = root.join("crates/locksmith-cli/Cargo.toml");
        let package = fs::read_to_string(&cli).unwrap();
        for (kind, allowed) in [("dev-dependencies", true), ("build-dependencies", false)] {
            fs::write(&cli, format!(
                "{package}\n[target.'cfg(windows)'.{kind}]\nrenamed = {{ package='native-addon', path='../locksmith-node' }}\n"
            )).unwrap();
            assert!(
                Command::new("cargo")
                    .args(["generate-lockfile", "--offline"])
                    .current_dir(root)
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(
                check_dependencies(root, &mut Symbols::default()),
                allowed,
                "{kind}"
            );
        }
    }
}
