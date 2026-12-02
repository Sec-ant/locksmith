//! Enforce core layer boundaries and Rust <-> Node contract parity.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use syn::{
    Ident, UseTree,
    visit::{self, Visit},
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn layer_rank(name: &str) -> Option<u8> {
    match name {
        "model" => Some(0),
        "yaml" => Some(1),
        "lockfile" => Some(2),
        "peer" => Some(3),
        "resolve" => Some(4),
        "ops" => Some(5),
        _ => None,
    }
}

fn file_layer(core_src: &Path, path: &Path) -> Option<&'static str> {
    let rel = path.strip_prefix(core_src).ok()?;
    let top = rel.components().next()?.as_os_str().to_str()?;
    match top {
        "model" => Some("model"),
        "yaml" => Some("yaml"),
        "lockfile.rs" => Some("lockfile"),
        "peer" => Some("peer"),
        "resolve" => Some("resolve"),
        "ops" => Some("ops"),
        _ => None,
    }
}

fn strip_comments_and_tests(text: &str) -> String {
    let active = text.split("#[cfg(test)]").next().unwrap_or(text);
    active
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

// The first name identifies the source module; the last is its name after any rename.
fn use_bindings(tree: &UseTree, root: Option<&Ident>, bind: &mut impl FnMut(&Ident, &Ident)) {
    match tree {
        UseTree::Path(path) => {
            let root = root
                .or_else(|| (path.ident != "crate" && path.ident != "self").then_some(&path.ident));
            use_bindings(&path.tree, root, bind);
        }
        UseTree::Group(group) => {
            for item in &group.items {
                use_bindings(item, root, bind);
            }
        }
        UseTree::Name(name) => bind(root.unwrap_or(&name.ident), &name.ident),
        UseTree::Rename(name) => bind(root.unwrap_or(&name.ident), &name.rename),
        UseTree::Glob(_) => {
            if let Some(root) = root {
                bind(root, root);
            }
        }
    }
}

fn root_exports(lib: &syn::File) -> BTreeMap<String, String> {
    let mut exports = BTreeMap::new();
    for item in &lib.items {
        if let syn::Item::Use(item) = item {
            use_bindings(&item.tree, None, &mut |root, name| {
                let layer = root.to_string();
                if layer_rank(&layer).is_some() {
                    exports.insert(name.to_string(), layer);
                }
            });
        }
    }
    exports
}

#[derive(Default)]
struct CrateReferences(BTreeSet<String>);

fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg") && attr.parse_args::<Ident>().is_ok_and(|name| name == "test")
    })
}

impl<'ast> Visit<'ast> for CrateReferences {
    fn visit_use_path(&mut self, path: &'ast syn::UsePath) {
        if path.ident == "crate" {
            use_bindings(&path.tree, None, &mut |root, _| {
                self.0.insert(root.to_string());
            });
        } else {
            visit::visit_use_path(self, path);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut names = path.segments.iter();
        if names.next().is_some_and(|s| s.ident == "crate")
            && let Some(name) = names.next()
        {
            self.0.insert(name.ident.to_string());
        }
        visit::visit_path(self, path);
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        use syn::Item::*;
        let attrs = match item {
            Const(i) => &i.attrs,
            Enum(i) => &i.attrs,
            ExternCrate(i) => &i.attrs,
            Fn(i) => &i.attrs,
            ForeignMod(i) => &i.attrs,
            Impl(i) => &i.attrs,
            Macro(i) => &i.attrs,
            Mod(i) => &i.attrs,
            Static(i) => &i.attrs,
            Struct(i) => &i.attrs,
            Trait(i) => &i.attrs,
            TraitAlias(i) => &i.attrs,
            Type(i) => &i.attrs,
            Union(i) => &i.attrs,
            Use(i) => &i.attrs,
            _ => return visit::visit_item(self, item),
        };
        if !is_test_only(attrs) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        if !is_test_only(&method.attrs) {
            visit::visit_impl_item_fn(self, method);
        }
    }
}

fn referenced_layers(
    raw: &str,
    body: &str,
    exports: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut refs = CrateReferences::default();
    refs.visit_file(&syn::parse_file(raw).unwrap());
    // Keep checking explicit crate::layer paths inside macro bodies, which syn does not visit.
    for path in body.split("crate::").skip(1) {
        let name = path
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap();
        if layer_rank(name).is_some() {
            refs.0.insert(name.to_owned());
        }
    }
    refs.0
        .into_iter()
        .filter_map(|name| {
            if layer_rank(&name).is_some() {
                Some(name)
            } else {
                exports.get(&name).cloned()
            }
        })
        .collect()
}

#[test]
fn equivalent_imports_refer_to_the_same_architecture_layer() {
    let lib = syn::parse_quote! {
        pub use lockfile::{Lockfile, Lockfile as PublicLock};
        pub use model::error::LockfileError;
    };
    let exports = root_exports(&lib);
    for source in [
        "use crate::lockfile::Lockfile;",
        "use crate::{lockfile::{Lockfile as Local}};",
        "use crate::Lockfile;",
        "fn check(_: &crate::PublicLock) {}",
        "impl Probe { fn check(_: &crate::Lockfile) {} }",
    ] {
        assert_eq!(
            referenced_layers(source, source, &exports),
            BTreeSet::from(["lockfile".into()]),
            "{source}"
        );
    }
    let source = "
        #[cfg(test)] mod tests { use crate::Lockfile; }
        #[cfg(test)] use crate::Lockfile;
        #[cfg(test)] fn example(_: crate::Lockfile) {}
        impl Probe {
            #[cfg(test)] fn check(_: &crate::Lockfile) {}
            fn production(_: &crate::LockfileError) {}
        }
    ";
    assert_eq!(
        referenced_layers(source, &strip_comments_and_tests(source), &exports),
        BTreeSet::from(["model".into()])
    );
}

#[test]
fn core_respects_six_layer_dag_and_lockfile_encapsulation() {
    let root = repo_root();
    let core_src = root.join("crates/locksmith/src");
    let mut files = Vec::new();
    collect_rs_files(&core_src, &mut files);
    files.sort();

    let lib = fs::read_to_string(core_src.join("lib.rs")).unwrap();
    let exports = root_exports(&syn::parse_file(&lib).unwrap());
    let mut errors = Vec::new();
    for path in files {
        let Some(src_layer) = file_layer(&core_src, &path) else {
            continue;
        };
        let src_rank = layer_rank(src_layer).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let body = strip_comments_and_tests(&raw);
        let rel = path.strip_prefix(&root).unwrap().display();

        for target in referenced_layers(&raw, &body, &exports) {
            let rank = layer_rank(&target).unwrap();
            if rank > src_rank {
                errors.push(format!(
                    "{rel}: reverse-layer reference to {target} from layer {src_layer}"
                ));
            }
            if matches!(src_layer, "peer" | "resolve" | "ops") && target == "yaml" {
                errors.push(format!(
                    "{rel}: layer {src_layer} must not bypass lockfile.rs to import crate::yaml"
                ));
            }
        }

        if src_layer != "lockfile" {
            if body.contains("Lockfile {") || body.contains("Lockfile{") {
                errors.push(format!(
                    "{rel}: direct `Lockfile {{ ... }}` construction outside lockfile.rs"
                ));
            }
            for mut_call in [
                ".documents.get_mut(",
                ".documents.insert(",
                ".documents.remove(",
                ".documents.clear(",
            ] {
                if body.contains(mut_call) {
                    errors.push(format!(
                        "{rel}: direct `{mut_call}` mutation outside lockfile.rs"
                    ));
                }
            }
        }
    }

    assert!(
        errors.is_empty(),
        "Core architecture violations:\n{}",
        errors.join("\n")
    );
}

#[test]
fn rust_and_node_error_codes_and_exports_stay_in_sync() {
    let root = repo_root();
    let error_rs = fs::read_to_string(root.join("crates/locksmith/src/model/error.rs")).unwrap();
    let dts = fs::read_to_string(root.join("npm/index.d.ts")).unwrap();
    let mjs = fs::read_to_string(root.join("npm/index.mjs")).unwrap();

    // Extract string codes from LockfileError::code().
    let code_fn = error_rs
        .split("pub const fn code(&self)")
        .nth(1)
        .expect("LockfileError::code")
        .split("impl From<serde_saphyr::Error>")
        .next()
        .unwrap();
    let mut core_codes = BTreeSet::new();
    for segment in code_fn.split('"').skip(1).step_by(2) {
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            core_codes.insert(segment.to_owned());
        }
    }
    // UNMET_PEERS is CLI-only (strictPeerDependencies); CLI_FAILED is Node wrapper-only.
    core_codes.remove("UNMET_PEERS");
    core_codes.insert("CLI_FAILED".into());

    let dts_error_block = dts
        .split("export type LockfileError")
        .nth(1)
        .expect("LockfileError in index.d.ts")
        .split("\n\n")
        .next()
        .unwrap();
    let mut dts_codes = BTreeSet::new();
    for segment in dts_error_block.split('\'').skip(1).step_by(2) {
        if !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            dts_codes.insert(segment.to_owned());
        }
    }
    assert_eq!(
        dts_codes, core_codes,
        "npm/index.d.ts LockfileError codes drifted from crates/locksmith/src/model/error.rs"
    );

    // Verify ESM exports match index.d.ts default api object.
    let mjs_exports: BTreeSet<String> = mjs
        .split("export const {")
        .nth(1)
        .unwrap()
        .split("} = api")
        .next()
        .unwrap()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let dts_exports: BTreeSet<String> = dts
        .split("declare const api: {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().split(':').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        mjs_exports, dts_exports,
        "npm/index.mjs exports drifted from npm/index.d.ts"
    );
}

#[test]
fn integration_tests_do_not_use_thread_sleep() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_files(&root.join("crates/locksmith/tests"), &mut files);
    collect_rs_files(&root.join("crates/locksmith-cli/tests"), &mut files);
    files.sort();
    let mut offenders = Vec::new();
    let forbidden = concat!("thread::", "sleep(");
    for path in files {
        let content = fs::read_to_string(&path).unwrap();
        if content.contains(forbidden) {
            offenders.push(path.strip_prefix(&root).unwrap().display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "Avoid thread::sleep in integration tests:\n{}",
        offenders.join("\n")
    );
}
