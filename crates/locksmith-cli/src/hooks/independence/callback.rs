//! Check the data and capabilities reachable from each exported callback.
use super::{Binding, Callable, Module, binding_name, property_name, reserved};
use oxc_ast::ast::{Expression as Expr, *};

#[derive(Clone, Copy)]
pub(super) enum Value<'a> {
    Json,
    Manifest,
    Map,
    Options,
    Context,
    // Only immutable local bindings preceding this arrow are in its closure.
    Closure(Callable<'a>, usize),
}

impl Value<'_> {
    fn json(self) -> Option<Self> {
        matches!(self, Self::Json | Self::Manifest | Self::Map).then_some(self)
    }
}

type Scope<'a> = Vec<(&'a str, Value<'a>)>;

pub(super) struct Checker<'a, 'm> {
    module: &'m Module<'a>,
    pub(super) inputs: super::JsonInputs,
    remaining: usize,
    preparing: bool,
}

impl<'a, 'm> Checker<'a, 'm> {
    pub(super) fn new(module: &'m Module<'a>) -> Self {
        Self {
            module,
            inputs: Default::default(),
            remaining: super::MAX_WORK,
            preparing: false,
        }
    }

    pub(super) fn hook(&mut self, function: Callable<'a>, first: Value<'a>) -> Option<()> {
        self.preparing = matches!(first, Value::Options);
        self.function(function, &[first, Value::Context], &[], 0)
    }

    fn visit(&mut self, depth: usize) -> Option<usize> {
        self.remaining = self.remaining.checked_sub(1)?;
        (depth < 96).then_some(depth + 1)
    }

    fn bind(
        &self,
        scope: &mut Scope<'a>,
        pattern: &BindingPattern<'a>,
        value: Value<'a>,
    ) -> Option<()> {
        let name = binding_name(pattern)?;
        if reserved(name)
            || self.module.bindings.contains_key(name)
            || scope.iter().any(|(k, _)| *k == name)
        {
            return None;
        }
        scope.push((name, value));
        Some(())
    }

    fn function(
        &mut self,
        func: Callable<'a>,
        args: &[Value<'a>],
        outer: &[(&'a str, Value<'a>)],
        depth: usize,
    ) -> Option<()> {
        let depth = self.visit(depth)?;
        let (params, body) = match func {
            Callable::Function(f) => (&*f.params, f.body.as_deref()?),
            Callable::Arrow(f) => (&*f.params, &*f.body),
        };
        if params.rest.is_some() {
            return None;
        }
        let mut scope = outer.to_vec();
        for (i, param) in params.items.iter().enumerate() {
            self.bind(
                &mut scope,
                &param.pattern,
                args.get(i).copied().unwrap_or(Value::Json),
            )?;
        }
        // Oxc represents an expression-bodied arrow as one expression statement.
        self.block(&body.statements, &mut scope, depth)
    }

    fn block(
        &mut self,
        stmts: &'a [Statement<'a>],
        scope: &mut Scope<'a>,
        depth: usize,
    ) -> Option<()> {
        let initial = scope.len();
        for stmt in stmts {
            self.statement(stmt, scope, depth)?;
        }
        scope.truncate(initial);
        Some(())
    }

    fn statement(
        &mut self,
        stmt: &'a Statement<'a>,
        scope: &mut Scope<'a>,
        depth: usize,
    ) -> Option<()> {
        let depth = self.visit(depth)?;
        match stmt {
            Statement::BlockStatement(b) => self.block(&b.body, scope, depth)?,
            Statement::IfStatement(test) => {
                self.json(&test.test, scope, depth)?;
                self.statement(&test.consequent, scope, depth)?;
                if let Some(other) = &test.alternate {
                    self.statement(other, scope, depth)?;
                }
            }
            Statement::ReturnStatement(ret) => {
                if let Some(arg) = &ret.argument {
                    self.json(arg, scope, depth)?;
                }
            }
            Statement::ExpressionStatement(stmt) => {
                self.json(&stmt.expression, scope, depth)?;
            }
            Statement::VariableDeclaration(decl) if decl.kind == VariableDeclarationKind::Const => {
                for var in &decl.declarations {
                    let init = var.init.as_ref()?;
                    let value = if let Expr::ArrowFunctionExpression(f) = init {
                        Value::Closure(Callable::Arrow(f), scope.len())
                    } else {
                        self.expr(init, scope, depth)?
                    };
                    self.bind(scope, &var.id, value)?;
                }
            }
            Statement::ThrowStatement(throw) => {
                if let Expr::NewExpression(e) = &throw.argument {
                    if !e.callee.is_specific_id("Error") {
                        return None;
                    }
                    for arg in &e.arguments {
                        self.json(arg.as_expression()?, scope, depth)?;
                    }
                } else {
                    self.json(&throw.argument, scope, depth)?;
                }
            }
            Statement::EmptyStatement(_) => {}
            _ => return None,
        }
        Some(())
    }

    fn json(&mut self, e: &'a Expr<'a>, scope: &Scope<'a>, depth: usize) -> Option<Value<'a>> {
        self.expr(e, scope, depth)?.json()
    }

    fn expr(&mut self, e: &'a Expr<'a>, scope: &Scope<'a>, depth: usize) -> Option<Value<'a>> {
        let depth = self.visit(depth)?;
        if let Some(m) = e.as_member_expression() {
            return self.member(m, scope, depth);
        }
        match e {
            Expr::Identifier(id) => {
                return scope
                    .iter()
                    .find(|(key, _)| *key == id.name.as_str())
                    .map(|(_, v)| *v)
                    .or_else(|| (id.name == "undefined").then_some(Value::Json));
            }
            Expr::StringLiteral(_)
            | Expr::NumericLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NullLiteral(_)
            | Expr::BigIntLiteral(_) => {}
            Expr::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => return self.call(call, scope, depth),
                other => return self.member(other.as_member_expression()?, scope, depth),
            },
            Expr::CallExpression(call) => return self.call(call, scope, depth),
            Expr::TemplateLiteral(template) => {
                for e in &template.expressions {
                    self.json(e, scope, depth)?;
                }
            }
            Expr::ArrayExpression(array) => {
                for item in &array.elements {
                    if !matches!(item, ArrayExpressionElement::Elision(_)) {
                        self.json(item.as_expression()?, scope, depth)?;
                    }
                }
            }
            Expr::ObjectExpression(object) => {
                for item in &object.properties {
                    let value = match item {
                        ObjectPropertyKind::SpreadProperty(spread) => &spread.argument,
                        ObjectPropertyKind::ObjectProperty(p) if data_key(property_name(p)?) => {
                            &p.value
                        }
                        _ => return None,
                    };
                    self.json(value, scope, depth)?;
                }
                return Some(Value::Map);
            }
            Expr::LogicalExpression(bin) => {
                self.json(&bin.left, scope, depth)?;
                self.json(&bin.right, scope, depth)?;
            }
            Expr::BinaryExpression(bin)
                if !matches!(bin.operator.as_str(), "in" | "instanceof") =>
            {
                self.json(&bin.left, scope, depth)?;
                self.json(&bin.right, scope, depth)?;
            }
            Expr::ConditionalExpression(cond) => {
                self.json(&cond.test, scope, depth)?;
                self.json(&cond.consequent, scope, depth)?;
                self.json(&cond.alternate, scope, depth)?;
            }
            Expr::UnaryExpression(unary) if unary.operator.as_str() == "delete" => {
                self.write(unary.argument.as_member_expression()?, None, scope, depth)?;
            }
            Expr::UnaryExpression(unary) => {
                self.json(&unary.argument, scope, depth)?;
            }
            Expr::AssignmentExpression(assign) if assign.operator.as_str() == "=" => {
                let value = self.json(&assign.right, scope, depth)?;
                self.write(
                    assign.left.as_member_expression()?,
                    Some(value),
                    scope,
                    depth,
                )?;
            }
            _ => return None,
        }
        Some(Value::Json)
    }

    fn member(
        &mut self,
        member: &'a MemberExpression<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Option<Value<'a>> {
        let key = member_key(member)?;
        let object = member.object();
        if let Expr::CallExpression(call) = object
            && call.callee.is_specific_id("require")
            && let [Argument::StringLiteral(path)] = call.arguments.as_slice()
            && let Some(file) = path.value.strip_prefix("./")
            && file.ends_with(".json")
            && !file.contains(['/', '\\', ':'])
            && data_key(key)
        {
            // Only a primitive own JSON field is admissible. The Git witness
            // also checks the actual file, preventing module fallback or aliasing.
            self.inputs.insert((file.to_owned(), key.to_owned()));
            return Some(Value::Json);
        }
        if self.preparing
            && matches!(key, "INIT_CWD" | "PWD")
            && matches!(object, Expr::StaticMemberExpression(m) if m.object.is_specific_id("process") && m.property.name == "env")
        {
            return Some(Value::Json);
        }
        let receiver = self.expr(object, scope, depth)?;
        if matches!(receiver, Value::Options) {
            return (key == "lockfileDir").then_some(Value::Json);
        }
        receiver.json()?;
        if key != "length" && !data_key(key) {
            return None;
        }
        Some(
            if matches!(receiver, Value::Manifest) && dependency_map(key) {
                Value::Map
            } else {
                Value::Json
            },
        )
    }

    fn write(
        &mut self,
        member: &'a MemberExpression<'a>,
        value: Option<Value<'a>>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Option<()> {
        let key = member_key(member)?;
        if !data_key(key) {
            return None;
        }
        match self.expr(member.object(), scope, depth)? {
            Value::Manifest if dependency_map(key) => {
                matches!(value, None | Some(Value::Map)).then_some(())
            }
            Value::Manifest | Value::Map => Some(()),
            _ => None,
        }
    }

    fn call(
        &mut self,
        call: &'a CallExpression<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Option<Value<'a>> {
        if let Expr::Identifier(id) = &call.callee {
            let name = id.name.as_str();
            let (func, outer) = match scope.iter().find(|(key, _)| *key == name) {
                Some((_, Value::Closure(f, len))) => (*f, &scope[..*len]),
                Some(_) => return None,
                None => (self.module.function(name)?, &[][..]),
            };
            if func.is_async() {
                return None;
            }
            let mut args = Vec::with_capacity(call.arguments.len());
            for arg in &call.arguments {
                args.push(self.json(arg.as_expression()?, scope, depth)?);
            }
            self.function(func, &args, outer, depth)?;
            return Some(Value::Json);
        }
        let member = call.callee.as_member_expression()?;
        let key = member_key(member)?;
        for (i, arg) in call.arguments.iter().enumerate() {
            let arg = arg.as_expression()?;
            if !(i == 0
                && matches!(key, "replace" | "replaceAll" | "split")
                && matches!(arg, Expr::RegExpLiteral(_)))
            {
                self.json(arg, scope, depth)?;
            }
        }
        let object = member.object();
        let allowed = if object.is_specific_id("console") {
            matches!(key, "log" | "info" | "warn" | "error" | "debug")
        } else if self.preparing && object.is_specific_id("process") {
            key == "cwd"
        } else if self.preparing
            && matches!(object, Expr::Identifier(id) if matches!(self.module.bindings.get(id.name.as_str()), Some(Binding::Path)))
        {
            matches!(
                key,
                "resolve" | "join" | "dirname" | "basename" | "relative" | "normalize"
            )
        } else {
            matches!(
                key,
                "startsWith"
                    | "endsWith"
                    | "includes"
                    | "slice"
                    | "substring"
                    | "trim"
                    | "toLowerCase"
                    | "toUpperCase"
                    | "split"
                    | "join"
                    | "replace"
                    | "replaceAll"
                    | "indexOf"
                    | "lastIndexOf"
            ) && self.json(object, scope, depth).is_some()
        };
        allowed.then_some(Value::Json)
    }
}

fn member_key<'a>(m: &MemberExpression<'a>) -> Option<&'a str> {
    match m {
        MemberExpression::StaticMemberExpression(m) => Some(m.property.name.as_str()),
        MemberExpression::ComputedMemberExpression(m) => match &m.expression {
            Expr::StringLiteral(s) => Some(s.value.as_str()),
            _ => None,
        },
        _ => None,
    }
}

fn dependency_map(name: &str) -> bool {
    matches!(
        name,
        "dependencies" | "optionalDependencies" | "devDependencies" | "peerDependencies"
    )
}

// A missing own property can return an intrinsic function or prototype. Only
// JSON-typed data may flow into helper arguments and manifest writes.
fn data_key(name: &str) -> bool {
    !matches!(
        name,
        "prototype"
            | "constructor"
            | "__proto__"
            | "toString"
            | "toLocaleString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
            | "at"
            | "with"
            | "concat"
            | "every"
            | "some"
            | "forEach"
            | "map"
            | "filter"
            | "reduce"
            | "reduceRight"
            | "fill"
            | "find"
            | "findIndex"
            | "findLast"
            | "findLastIndex"
            | "indexOf"
            | "lastIndexOf"
            | "includes"
            | "join"
            | "pop"
            | "push"
            | "shift"
            | "unshift"
            | "reverse"
            | "toReversed"
            | "sort"
            | "toSorted"
            | "slice"
            | "splice"
            | "toSpliced"
            | "copyWithin"
            | "flatMap"
            | "flat"
            | "values"
            | "keys"
            | "entries"
            | "length"
            | "charCodeAt"
            | "charAt"
            | "codePointAt"
            | "isWellFormed"
            | "toWellFormed"
            | "endsWith"
            | "startsWith"
            | "match"
            | "matchAll"
            | "search"
            | "split"
            | "substring"
            | "substr"
            | "repeat"
            | "replace"
            | "replaceAll"
            | "padEnd"
            | "padStart"
            | "trim"
            | "trimEnd"
            | "trimRight"
            | "trimStart"
            | "trimLeft"
            | "localeCompare"
            | "normalize"
            | "toLowerCase"
            | "toUpperCase"
            | "toLocaleLowerCase"
            | "toLocaleUpperCase"
            | "anchor"
            | "big"
            | "blink"
            | "bold"
            | "fixed"
            | "fontcolor"
            | "fontsize"
            | "italics"
            | "link"
            | "small"
            | "strike"
            | "sub"
            | "sup"
            | "toExponential"
            | "toFixed"
            | "toPrecision"
    )
}
