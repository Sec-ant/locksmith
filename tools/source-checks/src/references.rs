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

// An ordinary build sets neither test flag. Other options can vary across
// production targets and features; retain any branch whose result is unknown.
fn production_cfg(meta: &Meta) -> Option<bool> {
    match meta {
        Meta::Path(path) if path.is_ident("test") || path.is_ident("doctest") => Some(false),
        Meta::List(list)
            if list.path.is_ident("all")
                || list.path.is_ident("any")
                || list.path.is_ident("not") =>
        {
            let terms = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .unwrap();
            if list.path.is_ident("not") {
                return production_cfg(terms.first()?).map(|value| !value);
            }
            let all = list.path.is_ident("all");
            let mut result = Some(all);
            for term in &terms {
                match production_cfg(term) {
                    // False decides all(...); true decides any(...).
                    Some(value) if value != all => return Some(value),
                    None => result = None,
                    _ => {}
                }
            }
            result
        }
        _ => None,
    }
}

pub(super) fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && production_cfg(&attr.parse_args::<Meta>().unwrap()) == Some(false)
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
    pub(super) fn add_named_import(&mut self, scope: &[String], source: &[String], alias: &str) {
        if !matches!(alias, "*" | "_") {
            let mut name = scope.to_owned();
            name.push(alias.into());
            self.imports.insert(name, self.qualify(scope, source));
        }
    }

    pub(super) fn import_path(&self, scope: &[String], source: &[String]) -> Option<Path> {
        self.expand(self.qualify(scope, source))
    }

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
                        if alias == "*" && scope.len() == 1 {
                            panic!(
                                "list the names imported from {}::* in the {} crate root so their layers can be checked",
                                source.join("::"),
                                scope[0]
                            );
                        }
                        self.add_named_import(scope, source, alias);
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

    fn expand(&self, path: Path) -> Option<Path> {
        self.expand_imports(path, &mut BTreeSet::new())
    }

    fn expand_imports<'a>(
        &'a self,
        mut path: Path,
        active: &mut BTreeSet<&'a Path>,
    ) -> Option<Path> {
        while !self.definitions.contains_key(&path) {
            // Resolve the alias itself before following the rest of the path.
            // A later segment can legitimately refer to the same root alias.
            let Some((alias, source)) = (2..=path.len())
                .rev()
                .find_map(|length| self.imports.get_key_value(&path[..length]))
            else {
                break;
            };
            if !active.insert(alias) {
                return None;
            }
            let mut target = self.expand_imports(source.clone(), active)?;
            active.remove(alias);
            if target == *alias {
                break;
            }
            target.extend_from_slice(&path[alias.len()..]);
            path = target;
        }
        Some(path)
    }
    fn owner(&self, path: Path) -> Option<&Path> {
        let path = self.expand(path)?;
        // A named root import may come from a module that uses a nested glob.
        // Its module is still required even if the member was generated or
        // forwarded. The crate namespace alone supplies no evidence of an edge.
        (2..=path.len())
            .rev()
            .find_map(|length| self.definitions.get(&path[..length]))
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
        for length in 2..qualified.len() {
            if let Some(prefix) = self.symbols.expand(qualified[..length].to_vec())
                && prefix.len() > 1
                && self.symbols.definitions.get(&prefix) == Some(&prefix)
            {
                self.targets.insert(prefix);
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
    fn target_dependent_imports_remain_in_the_production_graph() {
        for (predicate, excluded) in [
            ("any(test, unix)", false),
            ("not(any(doctest, feature = \"scoped\"))", false),
            ("not(test,)", false),
            ("not(all(doctest, unix))", false),
            ("not(any(not(test), unix))", true),
            ("any(test, doctest)", true),
        ] {
            let import: syn::ItemUse =
                syn::parse_str(&format!("#[cfg({predicate})] use crate::ops::Shared;")).unwrap();
            assert_eq!(test_only(&import.attrs), excluded, "{predicate}");
        }
    }

    #[test]
    fn crate_roots_require_named_imports_and_reexports() {
        let root = vec!["locksmith".into()];
        for declaration in [
            "use ops::*;",
            "pub(crate) use self::ops::*;",
            "use crate::r#type::*;",
            "pub use crate::{ops::*, model::Lower};",
        ] {
            let lib = syn::parse_file(declaration).unwrap();
            let result = std::panic::catch_unwind(|| Symbols::default().index(&root, &lib.items));
            assert!(result.is_err(), "accepted wildcard import: {declaration}");
        }
    }

    #[test]
    fn named_root_aliases_keep_their_owner_and_nested_globs_are_allowed() {
        let root = vec!["locksmith".into()];
        let scope = vec!["locksmith".into(), "client".into()];
        let lib = syn::parse_file(
            "mod model { pub struct Lower; } use crate as root;
             use self::root::model::Lower as Exposed;
             mod client { use crate::model::*; fn lower(_: Lower) {} }",
        )
        .unwrap();
        let mut symbols = Symbols::default();
        symbols.index(&root, &lib.items);
        for input in [
            "fn f(_: super::Exposed) {}",
            "fn f(_: crate::root::Exposed) {}",
            "use crate::model::*; fn f(_: Lower) {}",
        ] {
            let mut refs = References::new(&symbols, &scope);
            refs.visit_file(&syn::parse_file(input).unwrap());
            refs.targets.remove(&scope);
            assert_eq!(
                refs.targets,
                BTreeSet::from([vec!["locksmith".into(), "model".into()]])
            );
        }
    }

    #[test]
    fn an_explicit_module_path_through_a_root_alias_keeps_its_layer() {
        let root = vec!["locksmith".into()];
        let model = vec!["locksmith".into(), "model".into()];
        let ops = vec!["locksmith".into(), "ops".into()];
        let lib = syn::parse_file(
            "mod model { pub struct Lower; }
             mod ops { pub use crate::model::Lower; mod nested { pub struct Higher; } pub use nested::*; }
             use crate as root; use root::ops::Higher as Forwarded;",
        ).unwrap();
        let mut symbols = Symbols::default();
        symbols.index(&root, &lib.items);
        for (input, targets) in [
            (
                "fn f(_: crate::root::ops::Lower) {}",
                BTreeSet::from([ops.clone(), model.clone()]),
            ),
            ("fn f(_: crate::Forwarded) {}", BTreeSet::from([ops])),
        ] {
            let mut refs = References::new(&symbols, &model);
            refs.visit_file(&syn::parse_file(input).unwrap());
            assert_eq!(refs.targets, targets, "{input}");
        }
    }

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
