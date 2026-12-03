//! Resolve the source paths we use for layer checks, including facade re-exports.
use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use syn::{
    Item, Meta, Token, UseTree,
    punctuated::Punctuated,
    visit::{self, Visit},
};

type Path = Vec<String>;

#[derive(Default)]
pub(super) struct Symbols {
    externs: BTreeMap<String, BTreeMap<String, String>>,
    definitions: BTreeMap<Path, Path>,
    inherent_methods: Vec<(Path, Path, String)>,
    imports: BTreeMap<Path, Path>,
}

impl Symbols {
    pub(super) fn add_extern(&mut self, package: &str, alias: &str, target: &str) {
        self.externs
            .entry(package.to_owned())
            .or_default()
            .insert(alias.to_owned(), target.to_owned());
    }

    fn qualify(&self, scope: &[String], relative: &[String]) -> Path {
        let mut names = relative.iter().peekable();
        let mut base = scope.to_owned();
        match names.peek().map(|s| s.as_str()) {
            Some("crate") => {
                names.next();
                base.truncate(1);
            }
            Some("self") => {
                names.next();
            }
            Some("super") => {
                while names.next_if(|s| *s == "super").is_some() {
                    assert!(base.len() > 1, "super outside crate root: {scope:?}");
                    base.pop();
                }
            }
            Some(first) => {
                if let Some(target) = self.externs.get(&scope[0]).and_then(|deps| deps.get(first)) {
                    names.next();
                    base = vec![target.clone()];
                }
            }
            None => {}
        }
        base.extend(names.cloned());
        base
    }
}

pub(super) fn imports(tree: &UseTree, prefix: &mut Path, visit: &mut impl FnMut(&[String], &str)) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            imports(&path.tree, prefix, visit);
            prefix.pop();
        }
        UseTree::Group(group) => {
            for item in &group.items {
                imports(item, prefix, visit);
            }
        }
        UseTree::Glob(_) => visit(prefix, "*"),
        _ => {
            let (original, alias) = match tree {
                UseTree::Name(i) => (&i.ident, &i.ident),
                UseTree::Rename(i) => (&i.ident, &i.rename),
                _ => unreachable!(),
            };
            if original == "self" {
                let name = if alias == "self" {
                    prefix.last().unwrap().clone()
                } else {
                    alias.to_string()
                };
                visit(prefix, &name);
            } else {
                prefix.push(original.to_string());
                visit(prefix, &alias.to_string());
                prefix.pop();
            }
        }
    }
}

fn requires_tests(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") || list.path.is_ident("any") => {
            let terms = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .unwrap();
            if list.path.is_ident("all") {
                terms.iter().any(requires_tests)
            } else {
                terms.iter().all(requires_tests)
            }
        }
        _ => false,
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg") && requires_tests(&attr.parse_args::<Meta>().unwrap())
    })
}

fn attributes(item: &Item) -> &[syn::Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::TraitAlias(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

impl Symbols {
    pub(super) fn index(&mut self, scope: &[String], items: &[Item]) {
        self.definitions.insert(scope.to_owned(), scope.to_owned());
        for item in items.iter().filter(|i| !test_only(attributes(i))) {
            let name = match item {
                Item::Mod(i) => {
                    let mut inner = scope.to_owned();
                    inner.push(i.ident.to_string());
                    if let Some((_, items)) = &i.content {
                        self.index(&inner, items);
                    }
                    continue;
                }
                Item::Use(i) => {
                    imports(&i.tree, &mut vec![], &mut |source, alias| {
                        if alias != "*" && alias != "_" {
                            let mut alias_path = scope.to_owned();
                            alias_path.push(alias.into());
                            self.imports.insert(alias_path, self.qualify(scope, source));
                        } else if alias == "*"
                            && scope.len() == 1
                            && !matches!(i.vis, syn::Visibility::Inherited)
                        {
                            panic!(
                                "enumerate crate-root re-exports so that their layer can be checked"
                            );
                        }
                    });
                    continue;
                }
                Item::Impl(i) if i.trait_.is_none() => {
                    if let syn::Type::Path(ty) = &*i.self_ty {
                        let ty = self.qualify(scope, &segments(&ty.path));
                        for member in &i.items {
                            if let syn::ImplItem::Fn(method) = member
                                && !test_only(&method.attrs)
                            {
                                self.inherent_methods.push((
                                    scope.to_vec(),
                                    ty.clone(),
                                    method.sig.ident.to_string(),
                                ));
                            }
                        }
                    }
                    continue;
                }
                Item::Const(i) => &i.ident,
                Item::Enum(i) => &i.ident,
                Item::Fn(i) => &i.sig.ident,
                Item::Static(i) => &i.ident,
                Item::Struct(i) => &i.ident,
                Item::Trait(i) => &i.ident,
                Item::TraitAlias(i) => &i.ident,
                Item::Type(i) => &i.ident,
                Item::Union(i) => &i.ident,
                Item::Macro(i) if i.ident.is_some() => i.ident.as_ref().unwrap(),
                _ => continue,
            };
            let mut ident = scope.to_vec();
            ident.push(name.to_string());
            self.definitions.insert(ident, scope.to_owned());
        }
    }

    /// An inherent method may be implemented above its type's defining module.
    /// Resolve the impl's self type after imports from every module are indexed.
    pub(super) fn resolve_methods(&mut self) -> BTreeSet<(Path, Path)> {
        let mut extensions = BTreeSet::new();
        for (module, ty, name) in std::mem::take(&mut self.inherent_methods) {
            if let Some(mut path) = self.expand(ty) {
                if let Some(owner) = self.definitions.get(&path)
                    && owner.get(1) != module.get(1)
                {
                    extensions.insert((owner.clone(), module.clone()));
                }
                path.push(name);
                self.definitions.insert(path, module);
            }
        }
        extensions
    }

    fn expand(&self, mut path: Path) -> Option<Path> {
        let mut seen = BTreeSet::new();
        loop {
            if self.definitions.contains_key(&path) {
                return Some(path);
            }
            // An imported type or module can prefix an associated item path.
            let prefix = (2..=path.len())
                .rev()
                .find(|len| self.imports.contains_key(&path[..*len]));
            let Some(prefix) = prefix else {
                return Some(path);
            };
            if !seen.insert(path[..prefix].to_vec()) {
                return None;
            }
            let mut target = self.imports[&path[..prefix]].clone();
            target.extend_from_slice(&path[prefix..]);
            path = target;
        }
    }
    fn owner(&self, path: Path) -> Option<&Path> {
        let path = self.expand(path)?;
        (1..=path.len()).rev().find_map(|len| {
            let owner = self.definitions.get(&path[..len])?;
            // An unknown external path has no in-workspace owner.
            (len == path.len() || owner != &path[..len]).then_some(owner)
        })
    }
}

fn segments(path: &syn::Path) -> Path {
    path.segments.iter().map(|s| s.ident.to_string()).collect()
}

pub(super) struct References<'a> {
    symbols: &'a Symbols,
    scope: Path,
    self_type: Option<Path>,
    pub(super) targets: BTreeSet<Path>,
}

impl<'a> References<'a> {
    pub(super) fn new(symbols: &'a Symbols, scope: &[String]) -> Self {
        Self {
            symbols,
            scope: scope.to_vec(),
            self_type: None,
            targets: BTreeSet::new(),
        }
    }

    fn record(&mut self, path: &[String]) {
        let qualified = if path.first().is_some_and(|first| first == "Self")
            && let Some(ty) = &self.self_type
        {
            let mut qualified = ty.clone();
            qualified.extend_from_slice(&path[1..]);
            qualified
        } else {
            self.symbols.qualify(&self.scope, path)
        };
        // Even a lower-layer type creates a dependency on a higher module if the
        // caller explicitly selects the re-export through that higher module.
        for length in 2..=qualified.len() {
            let prefix = &qualified[..length];
            if self
                .symbols
                .definitions
                .get(prefix)
                .is_some_and(|owner| owner == prefix)
            {
                self.targets.insert(prefix.to_owned());
            }
        }
        if let Some(owner) = self.symbols.owner(qualified) {
            self.targets.insert(owner.clone());
        }
    }

    fn macro_paths(&mut self, tokens: TokenStream) {
        let tokens = tokens.into_iter().collect::<Vec<_>>();
        let mut position = 0;
        while let Some(token) = tokens.get(position) {
            position += 1;
            if let TokenTree::Group(group) = token {
                self.macro_paths(group.stream());
            }
            let TokenTree::Ident(first) = token else {
                continue;
            };
            if first == "use" {
                let statement: TokenStream = tokens[position - 1..]
                    .iter()
                    .take_while(|t| !matches!(t, TokenTree::Punct(p) if p.as_char() == ';'))
                    .cloned()
                    .chain(";".parse::<TokenStream>().unwrap())
                    .collect();
                if let Ok(item) = syn::parse2::<syn::ItemUse>(statement) {
                    self.visit_item_use(&item);
                }
            }
            // A path inside an expression macro is an opaque token stream to syn.
            let mut path = vec![first.to_string()];
            while let [
                TokenTree::Punct(a),
                TokenTree::Punct(b),
                TokenTree::Ident(ident),
                ..,
            ] = &tokens[position..]
            {
                if a.as_char() != ':' || b.as_char() != ':' {
                    break;
                }
                path.push(ident.to_string());
                position += 3;
            }
            if path.len() > 1 {
                self.record(&path);
            }
        }
    }
}

impl<'ast> Visit<'ast> for References<'_> {
    // A visibility restriction names a scope, not a consumed API.
    fn visit_visibility(&mut self, _: &'ast syn::Visibility) {}

    fn visit_item(&mut self, item: &'ast Item) {
        if !test_only(attributes(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let ty = match item.self_ty.as_ref() {
            syn::Type::Path(ty) => Some(self.symbols.qualify(&self.scope, &segments(&ty.path))),
            _ => None,
        };
        let outer = std::mem::replace(&mut self.self_type, ty);
        visit::visit_item_impl(self, item);
        self.self_type = outer;
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        if let Some(qself) = &expr.qself
            && qself.position == 0
            && let syn::Type::Path(ty) = &*qself.ty
        {
            let mut path = segments(&ty.path);
            path.extend(segments(&expr.path));
            self.record(&path);
        }
        visit::visit_expr_path(self, expr);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if let Some((_, items)) = &item.content {
            self.scope.push(item.ident.to_string());
            for item in items {
                self.visit_item(item);
            }
            self.scope.pop();
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        imports(&item.tree, &mut vec![], &mut |path, _| self.record(path));
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.record(&segments(path));
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.visit_path(&mac.path);
        self.macro_paths(mac.tokens.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_path_suffixes_do_not_resolve_as_separate_references() {
        let root = vec![String::from("locksmith")];
        let mut symbols = Symbols::default();
        let lib = syn::parse_file(
            "mod engine { pub struct Entry; } pub use engine::Entry as Public;
             mod unrelated { pub struct Entry; }
             mod client { pub use crate::unrelated::Entry as Public; mod inner {} }",
        )
        .unwrap();
        symbols.index(&root, &lib.items);
        let scope = vec![String::from("locksmith"), "client".into(), "inner".into()];
        let mut refs = References::new(&symbols, &scope);
        refs.visit_file(&syn::parse_file("call!(super::super::Public::new());").unwrap());
        let engine = vec![String::from("locksmith"), "engine".into()];
        let unrelated = vec![String::from("locksmith"), "unrelated".into()];
        assert!(refs.targets.contains(&engine));
        assert!(!refs.targets.contains(&unrelated));
    }

    #[test]
    fn imports_paths_and_macro_arguments_resolve_to_the_defining_module() {
        let root = vec!["locksmith".to_owned()];
        let client = vec!["locksmith".into(), "client".into()];
        let engine = vec!["locksmith".into(), "engine".into()];
        let mut symbols = Symbols::default();
        symbols.index(
            &root,
            &syn::parse_file(
                "
            mod engine { pub struct Record; }
            mod facade { pub use crate::engine::Record as Entry; }
            mod workflow { impl crate::Public { pub fn run() {} } }
            pub use facade::Entry as Public;
        ",
            )
            .unwrap()
            .items,
        );

        symbols.resolve_methods();
        let workflow = vec!["locksmith".into(), "workflow".into()];
        for call in ["crate::Public::run()", "<crate::Public>::run()"] {
            let mut refs = References::new(&symbols, &client);
            refs.visit_file(&syn::parse_file(&format!("fn f() {{ {call}; }}")).unwrap());
            assert!(refs.targets.contains(&workflow), "{call}");
        }
        let mut local_impl = References::new(&symbols, &client);
        local_impl.visit_file(
            &syn::parse_file("impl crate::Public { fn local() { Self::run(); } }").unwrap(),
        );
        assert!(local_impl.targets.contains(&workflow));
        for input in [
            "use crate::engine::Record;",
            "use crate::{\nengine::{Record as Local},\n};",
            "use super::{Public as Local};",
            "fn f(_: crate::Public) {}",
            "inspect!(vec![crate::Public::new()]);",
            "make_items! { use crate::{Public}; }",
            "mod inner { use super::super::Public; }",
            "#[cfg(test)] mod only_tests {} fn production(_: crate::Public) {}",
        ] {
            let mut refs = References::new(&symbols, &client);
            refs.visit_file(&syn::parse_file(input).unwrap());
            assert_eq!(refs.targets, BTreeSet::from([engine.clone()]), "{input}");
        }
        let mut named_facade = References::new(&symbols, &client);
        named_facade.visit_file(&syn::parse_file("fn f(_: crate::facade::Entry) {}").unwrap());
        assert_eq!(
            named_facade.targets,
            BTreeSet::from([engine, vec!["locksmith".into(), "facade".into()]])
        );
        let mut refs = References::new(&symbols, &client);
        refs.visit_file(
            &syn::parse_file(
                r#"
            // use crate::Public;
            pub(crate) fn log() { log!("crate::Public"); }
            #[cfg(all(test, unix))] mod tests { use crate::Public; }
            impl Example { #[cfg(test)] fn test(_: crate::Public) {} }
        "#,
            )
            .unwrap(),
        );
        assert!(refs.targets.is_empty());
    }
}
