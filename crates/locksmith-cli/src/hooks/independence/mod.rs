//! Prove that the same CommonJS hook transforms a publication using only its
//! manifest. The JS runtime still executes the hook. An unrecognized construct
//! requires independent publication evidence.
mod callback;

use std::collections::HashMap;

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;

use callback::{Checker, Value};

// This optional proof runs on repository input. Bound the input to the native
// parser as well as the amount of work spent following helper calls.
const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_WORK: usize = 20_000;

pub(super) type JsonInputs = std::collections::BTreeSet<(String, String)>;

pub(super) fn publication_inputs(source: &str) -> Option<JsonInputs> {
    analyze(source, true)
}

pub(super) fn config_unchanged(source: &str) -> bool {
    analyze(source, false).is_some()
}

fn analyze(source: &str, publications: bool) -> Option<JsonInputs> {
    if source.len() > MAX_SOURCE_BYTES {
        return None;
    }
    // Oxc 0.102 uses recursive descent. Ordinary hooks fit the caller's stack.
    // Reserve stack for more complex programs only for the duration of parsing.
    let (words, operators) = parse_units(source);
    if words <= 192 && operators <= 192 {
        return check_source(source, publications);
    }
    let units = words + operators;
    if units > MAX_WORK {
        return None;
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024 + units * 8192)
            .spawn_scoped(scope, || check_source(source, publications))
            .ok()?
            .join()
            .expect("pnpmfile analysis thread panicked")
    })
}

fn check_source(source: &str, publications: bool) -> Option<JsonInputs> {
    let arena = Allocator::default();
    let parsed = Parser::new(&arena, source, SourceType::cjs())
        .with_options(ParseOptions {
            preserve_parens: false,
            ..Default::default()
        })
        .parse();
    if parsed.panicked || !parsed.errors.is_empty() {
        return None;
    }
    Module::check(&parsed.program.body, publications)
}

// This bounds parser work before there is an AST. Counting words and potential
// expression introducers also charges text in comments and literals. No JS
// token or effect is inferred from these counts. The worker stack is a virtual
// reservation and is released when the proof finishes.
fn parse_units(source: &str) -> (usize, usize) {
    let mut words = 0;
    let mut operators = 0;
    let mut in_word = false;
    for byte in source.bytes() {
        let word = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$');
        words += usize::from(word && !in_word);
        operators += usize::from(b"([{?=:!~+-*/&|^%<>".contains(&byte));
        in_word = word;
    }
    (words, operators)
}

#[derive(Clone, Copy)]
enum Callable<'a> {
    Function(&'a Function<'a>),
    Arrow(&'a ArrowFunctionExpression<'a>),
}

impl<'a> Callable<'a> {
    fn expression(expr: &'a Expression<'a>) -> Option<Self> {
        match expr {
            Expression::FunctionExpression(f) if f.id.is_none() && !f.generator => {
                Some(Self::Function(f))
            }
            Expression::ArrowFunctionExpression(f) => Some(Self::Arrow(f)),
            _ => None,
        }
    }

    fn is_async(self) -> bool {
        match self {
            Self::Function(f) => f.r#async,
            Self::Arrow(f) => f.r#async,
        }
    }
}

#[derive(Clone, Copy)]
enum Binding<'a> {
    Function(Callable<'a>),
    Path,
}

#[derive(Default)]
struct Module<'a> {
    bindings: HashMap<&'a str, Binding<'a>>,
}

impl<'a> Module<'a> {
    fn check(statements: &'a [Statement<'a>], publications: bool) -> Option<JsonInputs> {
        let mut module = Self::default();
        let mut exports = None;
        for statement in statements {
            if exports.is_some() {
                return None;
            }
            match statement {
                Statement::FunctionDeclaration(f) if !f.generator => {
                    module.bind(
                        f.id.as_ref()?.name.as_str(),
                        Binding::Function(Callable::Function(f)),
                    )?;
                }
                Statement::VariableDeclaration(decl)
                    if decl.kind == VariableDeclarationKind::Const =>
                {
                    for d in &decl.declarations {
                        let init = d.init.as_ref()?;
                        let binding = if let Some(f) = Callable::expression(init) {
                            Binding::Function(f)
                        } else if is_path_import(init) {
                            Binding::Path
                        } else {
                            return None;
                        };
                        module.bind(binding_name(&d.id)?, binding)?;
                    }
                }
                Statement::ExpressionStatement(s) if exports.is_none() => {
                    exports = Some(exported_hooks(&s.expression)?);
                }
                _ => return None,
            }
        }
        let mut checker = Checker::new(&module);
        for (name, expr) in exports? {
            let first = match name {
                "readPackage" => Value::Manifest,
                "preResolution" => Value::Options,
                "afterAllResolved" if !publications => Value::Json,
                _ => return None,
            };
            let function = match expr {
                Expression::Identifier(id) => module.function(id.name.as_str())?,
                _ => Callable::expression(expr)?,
            };
            if publications {
                checker.hook(function, first)?;
            }
        }
        Some(checker.inputs)
    }

    fn bind(&mut self, name: &'a str, value: Binding<'a>) -> Option<()> {
        (!reserved(name) && self.bindings.insert(name, value).is_none()).then_some(())
    }

    fn function(&self, name: &str) -> Option<Callable<'a>> {
        match self.bindings.get(name)? {
            Binding::Function(f) => Some(*f),
            Binding::Path => None,
        }
    }
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "require"
            | "module"
            | "exports"
            | "process"
            | "console"
            | "Error"
            | "undefined"
            | "arguments"
            | "eval"
    )
}

fn binding_name<'a>(pattern: &BindingPattern<'a>) -> Option<&'a str> {
    match &pattern.kind {
        BindingPatternKind::BindingIdentifier(id) => Some(id.name.as_str()),
        _ => None,
    }
}

fn is_path_import(expr: &Expression<'_>) -> bool {
    matches!(expr, Expression::CallExpression(call) if call.callee.is_specific_id("require")
        && matches!(call.arguments.as_slice(), [Argument::StringLiteral(s)] if matches!(s.value.as_str(), "path" | "node:path")))
}

fn property_name<'a>(p: &ObjectProperty<'a>) -> Option<&'a str> {
    if p.kind != PropertyKind::Init {
        return None;
    }
    match &p.key {
        PropertyKey::StaticIdentifier(id) if !p.computed => Some(id.name.as_str()),
        PropertyKey::StringLiteral(s) => Some(s.value.as_str()),
        _ => None,
    }
}

fn fields<'a>(expr: &'a Expression<'a>) -> Option<HashMap<&'a str, &'a Expression<'a>>> {
    let Expression::ObjectExpression(obj) = expr else {
        return None;
    };
    let mut fields = HashMap::new();
    for p in &obj.properties {
        let ObjectPropertyKind::ObjectProperty(p) = p else {
            return None;
        };
        if p.computed || fields.insert(property_name(p)?, &p.value).is_some() {
            return None;
        }
    }
    Some(fields)
}

fn exported_hooks<'a>(expr: &'a Expression<'a>) -> Option<HashMap<&'a str, &'a Expression<'a>>> {
    let Expression::AssignmentExpression(assign) = expr else {
        return None;
    };
    let AssignmentTarget::StaticMemberExpression(member) = &assign.left else {
        return None;
    };
    if assign.operator.as_str() != "=" {
        return None;
    }
    match member.property.name.as_str() {
        "hooks" if member.object.is_specific_id("exports") => fields(&assign.right),
        "exports" if member.object.is_specific_id("module") => {
            let mut top = fields(&assign.right)?;
            let hooks = top.remove("hooks");
            if !top.is_empty() {
                return None;
            }
            fields(hooks?)
        }
        _ => None,
    }
}

// A directly returned object may forward the input's unknown options without
// observing them. Only its first spread can enumerate the projected config.
pub(super) fn copies_config(source: String) -> bool {
    if source.len() > MAX_SOURCE_BYTES {
        return false;
    }
    let (words, operators) = parse_units(&source);
    if words + operators > 192 {
        return false;
    }
    let arena = Allocator::default();
    let expr = |text| {
        let mut parsed = Parser::new(&arena, text, SourceType::mjs())
            .with_options(ParseOptions {
                preserve_parens: false,
                ..Default::default()
            })
            .parse();
        if !parsed.errors.is_empty() || parsed.program.body.len() != 1 {
            return None;
        }
        match parsed.program.body.pop()? {
            Statement::ExpressionStatement(s) => Some(s.unbox().expression),
            _ => None,
        }
    };
    // Function.prototype.toString preserves the syntax of an object method.
    // Parse the entire source in its corresponding expression context.
    let direct = format!("({source})");
    let method = format!("({{{source}}})");
    let callable = match expr(&direct) {
        Some(f @ (Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_))) => f,
        _ => match expr(&method) {
            Some(Expression::ObjectExpression(mut obj)) if obj.properties.len() == 1 => {
                match obj.properties.pop() {
                    Some(ObjectPropertyKind::ObjectProperty(p)) if p.method => p.unbox().value,
                    _ => return false,
                }
            }
            _ => return false,
        },
    };
    let (params, body, concise) = match &callable {
        Expression::ArrowFunctionExpression(f) => (&f.params, Some(&*f.body), f.expression),
        Expression::FunctionExpression(f) if !f.generator => (&f.params, f.body.as_deref(), false),
        _ => return false,
    };
    let [param] = params.items.as_slice() else {
        return false;
    };
    let Some(arg) = binding_name(&param.pattern) else {
        return false;
    };
    let Some(body) = body else { return false };
    if params.rest.is_some() {
        return false;
    }
    let value = match body.statements.as_slice() {
        [Statement::ExpressionStatement(e)] if concise => Some(&e.expression),
        [Statement::ReturnStatement(r)] => r.argument.as_ref(),
        _ => None,
    };
    let Some(Expression::ObjectExpression(obj)) = value else {
        return false;
    };
    let [ObjectPropertyKind::SpreadProperty(first), fields @ ..] = obj.properties.as_slice() else {
        return false;
    };
    first.argument.is_specific_id(arg)
        && fields.iter().all(|field| {
            matches!(field, ObjectPropertyKind::ObjectProperty(p) if !p.method &&
            property_name(p).is_some_and(|k| !matches!(k, "__proto__" | "then")))
        })
}
