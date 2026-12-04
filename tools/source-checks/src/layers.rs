//! Order the units of each production crate from foundations to entry points.
//! Modules at the same level are independent (edges between them also fail).
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Package {
    Core,
    Cli,
    Node,
}

impl Package {
    pub(super) const ALL: [Self; 3] = [Self::Core, Self::Cli, Self::Node];

    pub(super) fn directory(self) -> &'static str {
        match self {
            Self::Core => "locksmith",
            Self::Cli => "locksmith-cli",
            Self::Node => "locksmith-node",
        }
    }

    fn levels(self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Core => &[
                &["model", "profile"],
                &["yaml"],
                &["lockfile"],
                &["peer"],
                &["resolve"],
                &["ops"],
                &["lib"],
            ],
            Self::Cli => &[
                &["status"],
                &["git", "ui", "lock_inputs"],
                &["workspace", "args"],
                &["hooks", "policy"],
                &["registry"],
                &["resolution"],
                &["commands"],
                &["main"],
            ],
            Self::Node => &[
                &["diagnostic", "build"],
                &["options", "worker"],
                &["addon"],
                &["lib"],
            ],
        }
    }

    pub(super) fn level(self, layer: &str) -> usize {
        self.levels()
            .iter()
            .position(|row| row.contains(&layer))
            .unwrap_or_else(|| {
                panic!(
                    "unassigned architecture layer: {}/{layer}",
                    self.directory()
                )
            })
    }
}

pub(super) fn module_path(package: Package, relative_path: &Path) -> Vec<String> {
    let mut path: Vec<_> = relative_path
        .with_extension("")
        .iter()
        .map(|part| part.to_str().unwrap().to_owned())
        .collect();
    if matches!(
        path.last().map(String::as_str),
        Some("mod" | "lib" | "main")
    ) {
        path.pop();
    }
    // The package prefix separates the three crate roots during path resolution.
    path.insert(0, package.directory().to_owned());
    path
}

pub(super) fn layer(module: &[String]) -> (Package, &str) {
    let package = Package::ALL
        .into_iter()
        .find(|p| p.directory() == module[0])
        .unwrap();
    let name = module.get(1).map_or(
        if package == Package::Cli {
            "main"
        } else {
            "lib"
        },
        String::as_str,
    );
    (package, name)
}
