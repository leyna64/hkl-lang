//! Constants and type aliases. This pass runs after name resolution and before the
//! type checker. It works out the value of every `const`, puts that value wherever the
//! constant is used (also as the length of an array type), and replaces every use of a
//! type alias by the type it stands for. The stages after it never see either.

use std::collections::HashMap;

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{PrimTy, Span};

/// The value of a constant.
#[derive(Clone, PartialEq)]
enum Value {
    Int(i128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
}

pub fn expand(module: &mut Module) -> Vec<Diag> {
    let mut aliases = HashMap::new();
    let mut consts = HashMap::new();
    for item in &module.items {
        match &item.kind {
            ItemKind::Alias(alias) => {
                aliases.insert(alias.name.clone(), alias.clone());
            }
            ItemKind::Global(decl) if decl.constant => {
                consts.insert(decl.name.clone(), decl.clone());
            }
            _ => {}
        }
    }
    let mut expander = Expander { aliases, consts, values: HashMap::new(), working: Vec::new(), diags: Vec::new() };
    let mut names: Vec<(String, Span)> = expander.consts.values().map(|decl| (decl.name.clone(), decl.span)).collect();
    names.sort_by_key(|(_, span)| span.start);
    for (name, span) in names {
        expander.value_of(&name, span);
    }
    let mut items = std::mem::take(&mut module.items);
    for item in &mut items {
        expander.item(item);
    }
    items.retain(|item| !matches!(item.kind, ItemKind::Alias(_)));
    module.items = items;
    expander.diags.sort_by_key(|d| d.span.start);
    expander.diags.dedup();
    expander.diags
}

struct Expander {
    aliases: HashMap<String, AliasDecl>,
    consts: HashMap<String, VarDecl>,
    /// The constants worked out so far. `None` for one that could not be.
    values: HashMap<String, Option<Value>>,
    /// The constants being worked out, to notice one that needs itself.
    working: Vec<String>,
    diags: Vec<Diag>,
}

impl Expander {
    fn err(&mut self, msg: impl Into<String>, span: Span) {
        self.diags.push(Diag::new(msg, span));
    }

    // ----- constants -----

    fn value_of(&mut self, name: &str, span: Span) -> Option<Value> {
        if let Some(known) = self.values.get(name) {
            return known.clone();
        }
        let decl = self.consts.get(name)?.clone();
        if self.working.iter().any(|n| n == name) {
            self.err(format!("the constant `{name}` needs its own value to be worked out"), span);
            return None;
        }
        self.working.push(name.to_string());
        let value = match &decl.init {
            Some(init) => self.eval(init).and_then(|value| self.fit(value, &decl)),
            None => None,
        };
        self.working.pop();
        self.values.insert(name.to_string(), value.clone());
        value
    }

    /// Checks that a value is one the declared type of a constant can hold.
    fn fit(&mut self, value: Value, decl: &VarDecl) -> Option<Value> {
        let TypeKind::Prim(prim) = &decl.ty.kind else {
            self.err("a constant is a number, a `bool`, a `char` or a `str`", decl.ty.span);
            return None;
        };
        let range = |bits: u32, signed: bool| {
            if signed { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) } else { (0, (1i128 << bits) - 1) }
        };
        let limits = match prim {
            PrimTy::Int8 => Some(range(8, true)),
            PrimTy::Int16 => Some(range(16, true)),
            PrimTy::Int32 => Some(range(32, true)),
            PrimTy::Int | PrimTy::Int64 => Some(range(64, true)),
            PrimTy::Uint8 => Some(range(8, false)),
            PrimTy::Uint16 => Some(range(16, false)),
            PrimTy::Uint32 => Some(range(32, false)),
            PrimTy::Uint64 => Some(range(64, false)),
            _ => None,
        };
        let span = decl.init.as_ref().map_or(decl.span, |init| init.span);
        match (value, limits, prim) {
            (Value::Int(v), Some((lo, hi)), _) => {
                if v < lo || v > hi {
                    self.err(format!("{v} does not fit in a `{}`", prim.as_str()), span);
                    return None;
                }
                Some(Value::Int(v))
            }
            (Value::Int(v), None, PrimTy::Float | PrimTy::Float32 | PrimTy::Float64) => Some(Value::Float(v as f64)),
            (Value::Float(v), None, PrimTy::Float | PrimTy::Float32 | PrimTy::Float64) => Some(Value::Float(v)),
            (Value::Bool(v), None, PrimTy::Bool) => Some(Value::Bool(v)),
            (Value::Char(v), None, PrimTy::Char) => Some(Value::Char(v)),
            (Value::Str(v), None, PrimTy::Str) => Some(Value::Str(v)),
            (_, _, PrimTy::Int8 | PrimTy::Int16 | PrimTy::Int32 | PrimTy::Int | PrimTy::Int64 | PrimTy::Uint8 | PrimTy::Uint16 | PrimTy::Uint32 | PrimTy::Uint64 | PrimTy::Float | PrimTy::Float32 | PrimTy::Float64 | PrimTy::Bool | PrimTy::Char | PrimTy::Str) => {
                self.err(format!("this value is not a `{}`", prim.as_str()), span);
                None
            }
            _ => {
                self.err("a constant is a number, a `bool`, a `char` or a `str`", decl.ty.span);
                None
            }
        }
    }

    /// Works out an expression while the program is compiled.
    fn eval(&mut self, expr: &Expr) -> Option<Value> {
        let unknown = "a constant must be known when the program is compiled: only literals, other constants, arithmetic and comparisons are allowed here";
        match &expr.kind {
            ExprKind::Int(v) => Some(Value::Int(*v as i128)),
            ExprKind::Float(v) => Some(Value::Float(*v)),
            ExprKind::Bool(v) => Some(Value::Bool(*v)),
            ExprKind::Char(v) => Some(Value::Char(*v)),
            ExprKind::Str(v) => Some(Value::Str(v.clone())),
            ExprKind::Path(segments) if segments.len() == 1 && self.consts.contains_key(&segments[0].name) => {
                self.value_of(&segments[0].name.clone(), expr.span)
            }
            ExprKind::Unary { op, expr: inner } => match (op, self.eval(inner)?) {
                (UnOp::Neg, Value::Int(v)) => Some(Value::Int(-v)),
                (UnOp::Neg, Value::Float(v)) => Some(Value::Float(-v)),
                (UnOp::Not, Value::Bool(v)) => Some(Value::Bool(!v)),
                (UnOp::BitNot, Value::Int(v)) => Some(Value::Int(!v)),
                _ => {
                    self.err(unknown, expr.span);
                    None
                }
            },
            ExprKind::Binary { op, lhs, rhs } => {
                let (left, right) = (self.eval(lhs)?, self.eval(rhs)?);
                let result = match (left, right) {
                    (Value::Int(a), Value::Int(b)) => self.int_op(*op, a, b, expr.span),
                    (Value::Float(a), Value::Float(b)) => Self::float_op(*op, a, b),
                    (Value::Int(a), Value::Float(b)) => Self::float_op(*op, a as f64, b),
                    (Value::Float(a), Value::Int(b)) => Self::float_op(*op, a, b as f64),
                    (Value::Bool(a), Value::Bool(b)) => match op {
                        BinOp::And => Some(Value::Bool(a && b)),
                        BinOp::Or => Some(Value::Bool(a || b)),
                        BinOp::Eq => Some(Value::Bool(a == b)),
                        BinOp::Ne => Some(Value::Bool(a != b)),
                        _ => None,
                    },
                    (a, b) => match op {
                        BinOp::Eq => Some(Value::Bool(a == b)),
                        BinOp::Ne => Some(Value::Bool(a != b)),
                        _ => None,
                    },
                };
                if result.is_none() && !self.diags.iter().any(|d| d.span == expr.span) {
                    self.err(unknown, expr.span);
                }
                result
            }
            ExprKind::Cast { expr: inner, ty } => {
                let value = self.eval(inner)?;
                let TypeKind::Prim(prim) = &ty.kind else {
                    self.err(unknown, expr.span);
                    return None;
                };
                let whole = !matches!(prim, PrimTy::Float | PrimTy::Float32 | PrimTy::Float64 | PrimTy::Bool | PrimTy::Char | PrimTy::Str | PrimTy::Void);
                match (value, prim) {
                    (Value::Int(v), _) if whole => Some(Value::Int(v)),
                    (Value::Float(v), _) if whole => Some(Value::Int(v as i128)),
                    (Value::Char(v), _) if whole => Some(Value::Int(v as i128)),
                    (Value::Bool(v), _) if whole => Some(Value::Int(v as i128)),
                    (Value::Int(v), PrimTy::Float | PrimTy::Float32 | PrimTy::Float64) => Some(Value::Float(v as f64)),
                    (Value::Float(v), PrimTy::Float | PrimTy::Float32 | PrimTy::Float64) => Some(Value::Float(v)),
                    (Value::Int(v), PrimTy::Char) => match u32::try_from(v).ok().and_then(char::from_u32) {
                        Some(c) => Some(Value::Char(c)),
                        None => {
                            self.err(format!("{v} is not a character"), expr.span);
                            None
                        }
                    },
                    _ => {
                        self.err(unknown, expr.span);
                        None
                    }
                }
            }
            _ => {
                self.err(unknown, expr.span);
                None
            }
        }
    }

    fn int_op(&mut self, op: BinOp, a: i128, b: i128, span: Span) -> Option<Value> {
        let int = |v: Option<i128>| v.map(Value::Int);
        match op {
            BinOp::Add => int(a.checked_add(b)),
            BinOp::Sub => int(a.checked_sub(b)),
            BinOp::Mul => int(a.checked_mul(b)),
            BinOp::Div | BinOp::Rem if b == 0 => {
                self.err("this divides by zero", span);
                None
            }
            BinOp::Div => int(a.checked_div(b)),
            BinOp::Rem => int(a.checked_rem(b)),
            BinOp::BitAnd => int(Some(a & b)),
            BinOp::BitOr => int(Some(a | b)),
            BinOp::BitXor => int(Some(a ^ b)),
            BinOp::Shl => int(u32::try_from(b).ok().and_then(|n| a.checked_shl(n))),
            BinOp::Shr => int(u32::try_from(b).ok().and_then(|n| a.checked_shr(n))),
            BinOp::Eq => Some(Value::Bool(a == b)),
            BinOp::Ne => Some(Value::Bool(a != b)),
            BinOp::Lt => Some(Value::Bool(a < b)),
            BinOp::Gt => Some(Value::Bool(a > b)),
            BinOp::Le => Some(Value::Bool(a <= b)),
            BinOp::Ge => Some(Value::Bool(a >= b)),
            BinOp::And | BinOp::Or => None,
        }
    }

    fn float_op(op: BinOp, a: f64, b: f64) -> Option<Value> {
        match op {
            BinOp::Add => Some(Value::Float(a + b)),
            BinOp::Sub => Some(Value::Float(a - b)),
            BinOp::Mul => Some(Value::Float(a * b)),
            BinOp::Div => Some(Value::Float(a / b)),
            BinOp::Eq => Some(Value::Bool(a == b)),
            BinOp::Ne => Some(Value::Bool(a != b)),
            BinOp::Lt => Some(Value::Bool(a < b)),
            BinOp::Gt => Some(Value::Bool(a > b)),
            BinOp::Le => Some(Value::Bool(a <= b)),
            BinOp::Ge => Some(Value::Bool(a >= b)),
            _ => None,
        }
    }

    /// The expression that stands for a constant where it is used: its value, with the
    /// type the constant was declared with.
    fn literal(&mut self, name: &str, span: Span) -> Option<Expr> {
        let value = self.value_of(name, span)?;
        let ty = self.consts.get(name)?.ty.clone();
        let plain = |kind: ExprKind| Expr { kind, span };
        let signed = |negative: bool, kind: ExprKind| {
            let number = plain(kind);
            let number = if negative { plain(ExprKind::Unary { op: UnOp::Neg, expr: Box::new(number) }) } else { number };
            // The cast keeps the declared type: an `int8` constant stays an `int8`.
            plain(ExprKind::Cast { expr: Box::new(number), ty: Type { kind: ty.kind.clone(), span } })
        };
        Some(match value {
            Value::Int(v) => signed(v < 0, ExprKind::Int(v.unsigned_abs() as u64)),
            Value::Float(v) => signed(v < 0.0, ExprKind::Float(v.abs())),
            Value::Bool(v) => plain(ExprKind::Bool(v)),
            Value::Char(v) => plain(ExprKind::Char(v)),
            Value::Str(v) => plain(ExprKind::Str(v)),
        })
    }

    fn is_const(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Path(segments) if segments.len() == 1 && self.consts.contains_key(&segments[0].name) => Some(segments[0].name.clone()),
            _ => None,
        }
    }

    // ----- aliases -----

    /// The type an alias stands for when it is used with these generic arguments.
    fn alias_target(&mut self, name: &str, args: &[Type], span: Span, depth: usize) -> Option<Type> {
        let alias = self.aliases.get(name)?.clone();
        if depth > 32 {
            self.err(format!("the type alias `{name}` stands for itself"), span);
            return None;
        }
        let params: Vec<&String> =
            alias.generics.iter().filter(|g| matches!(g.kind, GenericParamKind::Type { .. })).map(|g| &g.name).collect();
        let args: Vec<&Type> = args.iter().filter(|a| !matches!(a.kind, TypeKind::Lifetime(_))).collect();
        if params.len() != args.len() {
            return None;
        }
        let map: HashMap<&str, &Type> = params.iter().map(|p| p.as_str()).zip(args).collect();
        let mut target = alias.target.clone();
        substitute(&mut target, &map);
        retarget(&mut target, span);
        self.ty_at(&mut target, depth + 1);
        Some(target)
    }

    // ----- walking the program -----

    fn item(&mut self, item: &mut Item) {
        match &mut item.kind {
            ItemKind::Import(_) => {}
            ItemKind::Alias(alias) => self.ty(&mut alias.target),
            ItemKind::Type(decl) => {
                for field in &mut decl.fields {
                    self.ty(&mut field.ty);
                }
            }
            ItemKind::Enum(decl) => {
                for variant in &mut decl.variants {
                    for part in &mut variant.payload {
                        self.ty(part);
                    }
                }
            }
            ItemKind::Interface(decl) => {
                for f in &mut decl.methods {
                    self.function(f);
                }
            }
            ItemKind::Extend(ext) => {
                self.ty(&mut ext.target);
                if let Some(interface) = &mut ext.interface {
                    self.ty(interface);
                }
                if let ExtendBody::Methods(methods) = &mut ext.body {
                    for f in methods {
                        self.function(f);
                    }
                }
            }
            ItemKind::Fn(f) => self.function(f),
            ItemKind::Global(decl) => {
                self.ty(&mut decl.ty);
                if let Some(init) = &mut decl.init {
                    self.expr(init);
                }
            }
            ItemKind::Extern(block) => {
                for f in &mut block.fns {
                    self.function(f);
                }
            }
        }
    }

    fn function(&mut self, f: &mut FnDecl) {
        self.ty(&mut f.ret);
        for param in &mut f.params {
            if let ParamKind::Named { ty, .. } = &mut param.kind {
                self.ty(ty);
            }
        }
        if let Some(body) = &mut f.body {
            self.block(body);
        }
    }

    fn ty(&mut self, ty: &mut Type) {
        self.ty_at(ty, 0);
    }

    fn ty_at(&mut self, ty: &mut Type, depth: usize) {
        let span = ty.span;
        match &mut ty.kind {
            TypeKind::Path(path) => {
                for arg in &mut path.generics {
                    self.ty_at(arg, depth);
                }
                let name = path.segments[0].clone();
                if !self.aliases.contains_key(&name) {
                    return;
                }
                let Some(target) = self.alias_target(&name, &path.generics, span, depth) else { return };
                if path.segments.len() == 1 {
                    *ty = target;
                } else if let TypeKind::Path(real) = target.kind {
                    // `Alias::Variant`: the alias names an enum.
                    path.segments[0] = real.segments[0].clone();
                    path.generics = real.generics;
                } else {
                    self.err(format!("`{name}` stands for a type that has no `{}`", path.segments[1]), span);
                }
            }
            TypeKind::ArrayNamed(inner, name) => {
                self.ty_at(inner, depth);
                let name = name.clone();
                match self.value_of(&name, span) {
                    Some(Value::Int(len)) if len >= 0 => {
                        let inner = std::mem::replace(&mut **inner, Type { kind: TypeKind::Prim(PrimTy::Void), span });
                        ty.kind = TypeKind::Array(Box::new(inner), len as u64);
                    }
                    Some(_) => self.err(format!("the length of an array is a whole number that is not negative, but `{name}` is not"), span),
                    None => {}
                }
            }
            TypeKind::Failable(inner)
            | TypeKind::Heap(inner)
            | TypeKind::Ptr(inner)
            | TypeKind::Slice(inner)
            | TypeKind::Array(inner, _)
            | TypeKind::Ref { inner, .. }
            | TypeKind::Borrow { inner, .. } => self.ty_at(inner, depth),
            TypeKind::Errorable(value, error) => {
                self.ty_at(value, depth);
                if let Some(error) = error {
                    self.ty_at(error, depth);
                }
            }
            TypeKind::Dynamic(items) | TypeKind::Tuple(items) => {
                for item in items {
                    self.ty_at(item, depth);
                }
            }
            TypeKind::Function { params, ret, .. } => {
                for (_, param) in params {
                    self.ty_at(param, depth);
                }
                self.ty_at(ret, depth);
            }
            TypeKind::Prim(_) | TypeKind::Lifetime(_) => {}
        }
    }

    /// The first part of a path in an expression or a pattern: `Alias::new`,
    /// `Alias::Variant`.
    fn head(&mut self, name: &mut String, generics: &mut Vec<Type>, span: Span) {
        for arg in generics.iter_mut() {
            self.ty(arg);
        }
        if !self.aliases.contains_key(name.as_str()) {
            return;
        }
        let Some(target) = self.alias_target(&name.clone(), generics, span, 0) else { return };
        match target.kind {
            TypeKind::Path(real) if real.segments.len() == 1 => {
                *name = real.segments[0].clone();
                *generics = real.generics;
            }
            _ => self.err(format!("`{name}` stands for a type that has nothing to name after `::`"), span),
        }
    }

    fn block(&mut self, block: &mut Block) {
        for stmt in &mut block.stmts {
            match stmt {
                Stmt::Let(decl) => {
                    self.ty(&mut decl.ty);
                    if let Some(init) = &mut decl.init {
                        self.expr(init);
                    }
                }
                Stmt::Expr(expr) => self.expr(expr),
            }
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        let span = pattern.span;
        match &mut pattern.kind {
            PatternKind::Variant { path, parts } => {
                self.head(&mut path.segments[0], &mut path.generics, span);
                for part in parts {
                    self.pattern(part);
                }
            }
            PatternKind::Outcome { inner: Some(inner), .. } => self.pattern(inner),
            PatternKind::Literal(literal) => self.expr(literal),
            _ => {}
        }
    }

    fn exprs(&mut self, exprs: &mut [Expr]) {
        for expr in exprs {
            self.expr(expr);
        }
    }

    fn expr(&mut self, expr: &mut Expr) {
        let span = expr.span;
        // A constant, with or without a mode in front, is its value.
        let named = match &expr.kind {
            ExprKind::Mode { expr: inner, .. } => self.is_const(inner),
            _ => self.is_const(expr),
        };
        if let Some(name) = named {
            if let Some(literal) = self.literal(&name, span) {
                *expr = literal;
            }
            return;
        }
        match &mut expr.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::SelfValue
            | ExprKind::Break
            | ExprKind::Continue
            | ExprKind::Return(None) => {}
            ExprKind::Path(segments) => {
                let first = &mut segments[0];
                self.head(&mut first.name, &mut first.generics, span);
                for segment in segments.iter_mut().skip(1) {
                    for arg in &mut segment.generics {
                        self.ty(arg);
                    }
                }
            }
            ExprKind::New { ty, args } => {
                self.ty(ty);
                self.exprs(args);
            }
            ExprKind::Init { ty, fields } => {
                self.ty(ty);
                for field in fields {
                    self.expr(&mut field.value);
                }
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                self.exprs(args);
            }
            ExprKind::MethodCall { recv, args, .. } => {
                self.expr(recv);
                self.exprs(args);
            }
            ExprKind::Cast { expr: inner, ty } => {
                self.expr(inner);
                self.ty(ty);
            }
            ExprKind::Field { recv: inner, .. }
            | ExprKind::TupleField { recv: inner, .. }
            | ExprKind::Try(inner)
            | ExprKind::Mode { expr: inner, .. }
            | ExprKind::Heap(inner)
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::Return(Some(inner)) => self.expr(inner),
            ExprKind::Assign { target, value, .. } => {
                if let Some(name) = self.is_const(target) {
                    self.err(format!("`{name}` is a constant: it cannot be given another value"), target.span);
                } else {
                    self.expr(target);
                }
                self.expr(value);
            }
            ExprKind::Index { recv: a, index: b } | ExprKind::Binary { lhs: a, rhs: b, .. } | ExprKind::Range { lo: a, hi: b } => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => self.exprs(items),
            ExprKind::Repeat { value, count } => {
                self.expr(value);
                // How many places there are is worked out here.
                match self.eval(count) {
                    Some(Value::Int(n)) if (0..=u32::MAX as i128).contains(&n) => count.kind = ExprKind::Int(n as u64),
                    Some(_) => self.err("the number of places of an array is a whole number that is not negative", count.span),
                    None => {}
                }
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } => self.block(block),
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                if let Some(els) = els {
                    self.expr(els);
                }
            }
            ExprKind::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            ExprKind::For { ty, iter, body, .. } => {
                self.ty(ty);
                self.expr(iter);
                self.block(body);
            }
            ExprKind::Switch { subject, arms } => {
                self.expr(subject);
                for arm in arms {
                    self.pattern(&mut arm.pattern);
                    self.expr(&mut arm.body);
                }
            }
            ExprKind::Format(parts) => {
                for part in parts.iter_mut() {
                    if let FormatPart::Value(value) = part {
                        self.expr(value);
                    }
                }
                let parts = std::mem::take(parts);
                expr.kind = build_text(parts, span);
            }
            ExprKind::Closure(closure) => {
                self.ty(&mut closure.ret);
                for param in &mut closure.params {
                    if let ParamKind::Named { ty, .. } = &mut param.kind {
                        self.ty(ty);
                    }
                }
                self.exprs(&mut closure.captures);
                self.block(&mut closure.body);
            }
        }
    }
}

/// `format "a{x}b"` as the block that builds the text:
///
/// ```text
/// { mut String out = new String(""); (borrow out).push_str("a"); (ref x).show(borrow out);
///   (borrow out).push_str("b"); out }
/// ```
fn build_text(parts: Vec<FormatPart>, span: Span) -> ExprKind {
    // The parts made here get places of their own, which no part of the program has:
    // the stages after this one tell expressions apart by where they are.
    let at = |offset: u32| Span { start: span.start + offset, end: span.start + offset };
    let name = format!("format__{}", span.start);
    let out = |offset: u32| Expr { kind: ExprKind::Path(vec![PathSegment { name: name.clone(), generics: Vec::new() }]), span: at(offset) };
    let moded = |mode: Mode, inner: Expr, offset: u32| Expr { kind: ExprKind::Mode { mode, expr: Box::new(inner) }, span: at(offset) };
    let text = |value: String, offset: u32| Expr { kind: ExprKind::Str(value), span: at(offset) };
    let string = Type { kind: TypeKind::Path(TypePath { segments: vec!["String".to_string()], generics: Vec::new() }), span: at(0) };

    let made = Expr { kind: ExprKind::New { ty: string.clone(), args: vec![text(String::new(), 1)] }, span: at(2) };
    let mut stmts = vec![Stmt::Let(VarDecl {
        constant: false,
        mutable: true,
        storage: Storage::Auto,
        ty: string,
        name: name.clone(),
        init: Some(made),
        span: at(0),
    })];
    for part in parts {
        let call = match part {
            FormatPart::Text(value) => ExprKind::MethodCall {
                recv: Box::new(moded(Mode::Borrow, out(3), 4)),
                name: "push_str".to_string(),
                args: vec![text(value, 5)],
            },
            FormatPart::Value(value) => {
                let place = value.span;
                // A value that already says how it is passed is taken as it is.
                let recv = if matches!(value.kind, ExprKind::Mode { .. }) {
                    value
                } else {
                    Expr { kind: ExprKind::Mode { mode: Mode::Ref, expr: Box::new(value) }, span: Span { start: place.start, end: place.start } }
                };
                ExprKind::MethodCall { recv: Box::new(recv), name: "show".to_string(), args: vec![moded(Mode::Borrow, out(3), 4)] }
            }
        };
        stmts.push(Stmt::Expr(Expr { kind: call, span: at(6) }));
    }
    stmts.push(Stmt::Expr(out(7)));
    ExprKind::Block(Block { stmts, span })
}

/// Puts the generic arguments of an alias into the type it stands for.
fn substitute(ty: &mut Type, map: &HashMap<&str, &Type>) {
    match &mut ty.kind {
        TypeKind::Path(path) => {
            if path.segments.len() == 1 && path.generics.is_empty() {
                if let Some(arg) = map.get(path.segments[0].as_str()) {
                    *ty = (*arg).clone();
                    return;
                }
            }
            for arg in &mut path.generics {
                substitute(arg, map);
            }
        }
        TypeKind::Failable(inner)
        | TypeKind::Heap(inner)
        | TypeKind::Ptr(inner)
        | TypeKind::Slice(inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayNamed(inner, _)
        | TypeKind::Ref { inner, .. }
        | TypeKind::Borrow { inner, .. } => substitute(inner, map),
        TypeKind::Errorable(value, error) => {
            substitute(value, map);
            if let Some(error) = error {
                substitute(error, map);
            }
        }
        TypeKind::Dynamic(items) | TypeKind::Tuple(items) => items.iter_mut().for_each(|item| substitute(item, map)),
        TypeKind::Function { params, ret, .. } => {
            params.iter_mut().for_each(|(_, param)| substitute(param, map));
            substitute(ret, map);
        }
        TypeKind::Prim(_) | TypeKind::Lifetime(_) => {}
    }
}

/// Gives a type and everything in it the position where the alias was used, so that
/// messages point there and not at the declaration of the alias.
fn retarget(ty: &mut Type, span: Span) {
    ty.span = span;
    match &mut ty.kind {
        TypeKind::Path(path) => path.generics.iter_mut().for_each(|arg| retarget(arg, span)),
        TypeKind::Failable(inner)
        | TypeKind::Heap(inner)
        | TypeKind::Ptr(inner)
        | TypeKind::Slice(inner)
        | TypeKind::Array(inner, _)
        | TypeKind::ArrayNamed(inner, _)
        | TypeKind::Ref { inner, .. }
        | TypeKind::Borrow { inner, .. } => retarget(inner, span),
        TypeKind::Errorable(value, error) => {
            retarget(value, span);
            if let Some(error) = error {
                retarget(error, span);
            }
        }
        TypeKind::Dynamic(items) | TypeKind::Tuple(items) => items.iter_mut().for_each(|item| retarget(item, span)),
        TypeKind::Function { params, ret, .. } => {
            params.iter_mut().for_each(|(_, param)| retarget(param, span));
            retarget(ret, span);
        }
        TypeKind::Prim(_) | TypeKind::Lifetime(_) => {}
    }
}
