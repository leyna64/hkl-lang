//! Constants and type aliases. This pass runs after name resolution and before the
//! type checker. It works out the value of every `const`, puts that value wherever the
//! constant is used (also as the length of an array type), and replaces every use of a
//! type alias by the type it stands for. The stages after it never see either.

use std::collections::{HashMap, HashSet};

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
    let mut expander = Expander { aliases, consts, values: HashMap::new(), working: Vec::new(), locals: HashSet::new(), diags: Vec::new() };
    write_autos(module, &mut expander.diags);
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
    /// The names of the parameters and variables of the function being gone through.
    /// Such a name is the variable, even if a constant in a file that this one
    /// cannot see has the same name.
    locals: HashSet<String>,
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
            // A character written out can be the value of a whole-number constant: the
            // number of the character. For a byte, that is a character of one byte.
            (Value::Char(c), Some((lo, hi)), _) => {
                let code = c as i128;
                if code < lo || code > hi || (hi <= 255 && code >= 128) {
                    self.err(format!("`{c}` does not fit in a `{}`", prim.as_str()), span);
                    return None;
                }
                Some(Value::Int(code))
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
            ExprKind::Path(segments) if segments.len() == 1 && self.consts.contains_key(&segments[0].name) && !self.locals.contains(&segments[0].name) => {
                Some(segments[0].name.clone())
            }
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
        self.locals.clear();
        // The live values of a routine are variables of it.
        if let Some(routine) = &mut f.routine {
            for live in &mut routine.lives {
                self.ty(&mut live.ty);
                self.expr(&mut live.init);
            }
            for live in &routine.lives {
                self.locals.insert(live.name.clone());
            }
        }
        // The size of the stack of a routine is a number from here on.
        if let Some(stack) = f.routine.as_mut().and_then(|routine| routine.stack.as_mut()) {
            self.expr(stack);
            if stack_size(stack).is_none() {
                self.err("the size of the stack is a whole number that is known when the program is compiled: a number or a constant", stack.span);
            }
        }
        self.ty(&mut f.ret);
        for param in &mut f.params {
            if let ParamKind::Named { ty, name } = &mut param.kind {
                self.ty(ty);
                self.locals.insert(name.clone());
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
                    self.locals.insert(decl.name.clone());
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
            ExprKind::Wait(inner) => self.expr(inner),
            ExprKind::Invoke { call, group, lives } => {
                self.exprs(lives);
                self.expr(call);
                if let Some(group) = group {
                    self.expr(group);
                }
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
            ExprKind::For { ty, var, iter, body, .. } => {
                self.ty(ty);
                self.expr(iter);
                self.locals.insert(var.clone());
                self.block(body);
            }
            ExprKind::Switch { subject, arms } => {
                self.expr(subject);
                for arm in arms {
                    self.pattern(&mut arm.pattern);
                    pattern_names(&arm.pattern, &mut self.locals);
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
            ExprKind::FieldLoop { .. } => self.err("`for field in self` belongs in an `auto` method of an interface", span),
            ExprKind::Closure(closure) => {
                self.ty(&mut closure.ret);
                for param in &mut closure.params {
                    if let ParamKind::Named { ty, name } = &mut param.kind {
                        self.ty(ty);
                        self.locals.insert(name.clone());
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

// ----- `extend Type with Interface auto;` -----

/// What an `auto` method is written for.
enum Shape<'d> {
    Fields(&'d TypeDecl),
    Variants(&'d EnumDecl),
}

/// Writes the methods of every `extend Type with Interface auto;` whose interface says
/// how: the `auto` methods of the interface, with their loops over the fields replaced
/// by one copy of the body for every field of the type.
fn write_autos(module: &mut Module, diags: &mut Vec<Diag>) {
    let mut interfaces: HashMap<String, InterfaceDecl> = HashMap::new();
    let mut types: HashMap<String, TypeDecl> = HashMap::new();
    let mut enums: HashMap<String, EnumDecl> = HashMap::new();
    for item in &module.items {
        match &item.kind {
            ItemKind::Interface(decl) if !decl.autos.is_empty() => {
                interfaces.insert(decl.name.clone(), decl.clone());
            }
            ItemKind::Type(decl) => {
                types.insert(decl.name.clone(), decl.clone());
            }
            ItemKind::Enum(decl) => {
                enums.insert(decl.name.clone(), decl.clone());
            }
            _ => {}
        }
    }
    if interfaces.is_empty() {
        return;
    }
    let mut pieces: Vec<Written> = Vec::new();
    for item in &mut module.items {
        let span = item.span;
        let ItemKind::Extend(ext) = &mut item.kind else { continue };
        if !matches!(ext.body, ExtendBody::Auto) {
            continue;
        }
        let Some(Type { kind: TypeKind::Path(wanted), .. }) = &ext.interface else { continue };
        let Some(interface) = interfaces.get(&wanted.segments[0]) else { continue };
        let TypeKind::Path(target) = &ext.target.kind else {
            diags.push(Diag::new(format!("`{}` can only be written out for a `type` or an `enum`", interface.name), span));
            continue;
        };
        let name = &target.segments[0];
        let shape = match (types.get(name), enums.get(name)) {
            (Some(decl), _) => Shape::Fields(decl),
            (_, Some(decl)) => Shape::Variants(decl),
            _ => {
                diags.push(Diag::new(format!("`{}` can only be written out for a `type` or an `enum`", interface.name), span));
                continue;
            }
        };
        let mut methods = Vec::new();
        for method in &interface.methods {
            match interface.autos.iter().find(|auto| auto.name == method.name) {
                Some(auto) => {
                    let mut written = auto.clone();
                    // The method counts as written where the `extend` is: it may use
                    // the fields of the type like any other method of it.
                    written.span = span;
                    if let Some(body) = &mut written.body {
                        instantiate(body, &shape, &shown_name(name), span, &mut pieces, diags);
                    }
                    methods.push(written);
                }
                // A method with a body in the interface is used as it is.
                None if method.body.is_some() => {}
                None => diags.push(Diag::new(
                    format!("`{}` does not say how `{}` is written for a type: it has no `auto` version of it", interface.name, method.name),
                    span,
                )),
            }
        }
        ext.body = ExtendBody::Methods(methods);
    }
    module.written = pieces;
}

/// The name of a type as it is written in the program.
fn shown_name(name: &str) -> String {
    match name.rfind("__m") {
        Some(at) if name[at + 3..].chars().all(|c| c.is_ascii_digit()) && at + 3 < name.len() => name[..at].to_string(),
        _ => name.to_string(),
    }
}

fn text(value: &str, span: Span) -> ExprKind {
    let _ = span;
    ExprKind::Str(value.to_string())
}

fn itself(span: Span) -> Expr {
    Expr { kind: ExprKind::SelfValue, span }
}

/// Turns the body of an `auto` method into the body for one type.
fn instantiate(body: &mut Block, shape: &Shape, type_name: &str, at: Span, written: &mut Vec<Written>, diags: &mut Vec<Diag>) {
    // Every loop over the fields becomes its body, once per field.
    in_block(body, &mut |expr| {
        let ExprKind::FieldLoop { var, body: inner } = &expr.kind else { return false };
        let span = expr.span;
        let copy_for = |place: Expr, label: String, what: String, written: &mut Vec<Written>, diags: &mut Vec<Diag>| {
            let mut copy = inner.clone();
            in_block(&mut copy, &mut |part| {
                let ExprKind::Field { recv, name } = &part.kind else { return false };
                if !matches!(&recv.kind, ExprKind::Path(s) if s.len() == 1 && s[0].name == *var) {
                    return false;
                }
                match name.as_str() {
                    "name" => part.kind = ExprKind::Str(label.clone()),
                    "value" => part.kind = place.kind.clone(),
                    other => diags.push(Diag::new(format!("a field has a `name` and a `value`, but no `{other}`"), part.span)),
                }
                true
            });
            written.push(Written { span: at, what });
            respan_block(&mut copy, written.len() as u32);
            Stmt::Expr(Expr { kind: ExprKind::Block(copy), span })
        };
        expr.kind = match shape {
            Shape::Fields(decl) => {
                let stmts = decl
                    .fields
                    .iter()
                    .map(|field| {
                        let place = Expr { kind: ExprKind::Field { recv: Box::new(itself(span)), name: field.name.clone() }, span };
                        copy_for(place, field.name.clone(), format!("the field `{}` of `{type_name}`", field.name), written, diags)
                    })
                    .collect();
                ExprKind::Block(Block { stmts, span })
            }
            // For an enum: what the variant the value is in carries.
            Shape::Variants(decl) => {
                let arms = decl
                    .variants
                    .iter()
                    .map(|variant| {
                        let names: Vec<String> = (0..variant.payload.len()).map(|k| format!("field__{k}")).collect();
                        let parts = names.iter().map(|name| Pattern { kind: PatternKind::Binding(name.clone()), span }).collect();
                        let stmts = names
                            .iter()
                            .enumerate()
                            .map(|(k, name)| {
                                let place = Expr { kind: ExprKind::Path(vec![PathSegment { name: name.clone(), generics: Vec::new() }]), span };
                                copy_for(place, k.to_string(), format!("what `{type_name}::{}` carries", variant.name), written, diags)
                            })
                            .collect();
                        let path = TypePath { segments: vec![decl.name.clone(), variant.name.clone()], generics: Vec::new() };
                        Arm {
                            pattern: Pattern { kind: PatternKind::Variant { path, parts }, span },
                            body: Expr { kind: ExprKind::Block(Block { stmts, span }), span },
                            span,
                        }
                    })
                    .collect();
                ExprKind::Switch { subject: Box::new(itself(span)), arms }
            }
        };
        true
    });
    // The names the method knows the type by.
    in_block(body, &mut |expr| {
        let ExprKind::Path(segments) = &expr.kind else { return false };
        if segments.len() != 1 {
            return false;
        }
        let span = expr.span;
        match segments[0].name.as_str() {
            "type_name" => expr.kind = text(type_name, span),
            "variant_name" => {
                expr.kind = match shape {
                    Shape::Fields(_) => text("", span),
                    Shape::Variants(decl) => {
                        let arms = decl
                            .variants
                            .iter()
                            .map(|variant| {
                                let path = TypePath { segments: vec![decl.name.clone(), variant.name.clone()], generics: Vec::new() };
                                Arm {
                                    pattern: Pattern { kind: PatternKind::Variant { path, parts: Vec::new() }, span },
                                    body: Expr { kind: text(&variant.name, span), span },
                                    span,
                                }
                            })
                            .collect();
                        ExprKind::Switch { subject: Box::new(itself(span)), arms }
                    }
                }
            }
            _ => return false,
        }
        true
    });
    written.push(Written { span: at, what: format!("`{type_name}`") });
    respan_block(body, written.len() as u32);
}

/// Messages about code that `extend ... auto;` wrote point into the `auto` method of
/// the interface, which the reader of the message did not write. They are moved to the
/// `extend`, and say which part of the type they are about.
pub fn relocate(module: &Module, diags: &mut [Diag]) {
    for diag in diags {
        let copy = (diag.span.end.saturating_sub(diag.span.start) >> 20) as usize;
        if let Some(piece) = copy.checked_sub(1).and_then(|index| module.written.get(index)) {
            diag.msg = format!("{}, in what `auto` writes for {}", diag.msg, piece.what);
            diag.span = piece.span;
        }
    }
}

/// The stages after this one tell expressions apart by where they are. A copy of a
/// method body would be in the same place as every other copy, so each one is moved:
/// its expressions keep where they start, which is what messages show, and end
/// somewhere no real expression ends.
fn respan_block(block: &mut Block, copy: u32) {
    const MARK: u32 = 1 << 20;
    in_block(block, &mut |expr| {
        if expr.span.end.saturating_sub(expr.span.start) < MARK {
            expr.span.end = expr.span.end.saturating_add(copy.saturating_mul(MARK));
        }
        false
    });
}

/// Calls `f` for every expression in a block, outer ones first. Where `f` says it
/// replaced the expression, what is inside it is not visited.
fn in_block(block: &mut Block, f: &mut dyn FnMut(&mut Expr) -> bool) {
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let(decl) => {
                if let Some(init) = &mut decl.init {
                    in_expr(init, f);
                }
            }
            Stmt::Expr(expr) => in_expr(expr, f),
        }
    }
}

fn in_pattern(pattern: &mut Pattern, f: &mut dyn FnMut(&mut Expr) -> bool) {
    match &mut pattern.kind {
        PatternKind::Variant { parts, .. } => parts.iter_mut().for_each(|part| in_pattern(part, f)),
        PatternKind::Outcome { inner: Some(inner), .. } => in_pattern(inner, f),
        PatternKind::Literal(literal) => in_expr(literal, f),
        _ => {}
    }
}

fn in_expr(expr: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> bool) {
    if f(expr) {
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
        | ExprKind::Path(_)
        | ExprKind::Break
        | ExprKind::Continue
        | ExprKind::Return(None) => {}
        ExprKind::New { args: items, .. } | ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter_mut().for_each(|item| in_expr(item, f)),
        ExprKind::Init { fields, .. } => fields.iter_mut().for_each(|field| in_expr(&mut field.value, f)),
        ExprKind::Call { callee, args } => {
            in_expr(callee, f);
            args.iter_mut().for_each(|arg| in_expr(arg, f));
        }
        ExprKind::MethodCall { recv, args, .. } => {
            in_expr(recv, f);
            args.iter_mut().for_each(|arg| in_expr(arg, f));
        }
        ExprKind::Field { recv: inner, .. }
        | ExprKind::TupleField { recv: inner, .. }
        | ExprKind::Try(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Mode { expr: inner, .. }
        | ExprKind::Heap(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Wait(inner)
        | ExprKind::Return(Some(inner)) => in_expr(inner, f),
        ExprKind::Invoke { call, group, lives } => {
            for live in lives {
                in_expr(live, f);
            }
            in_expr(call, f);
            if let Some(group) = group {
                in_expr(group, f);
            }
        }
        ExprKind::Index { recv: a, index: b }
        | ExprKind::Binary { lhs: a, rhs: b, .. }
        | ExprKind::Assign { target: a, value: b, .. }
        | ExprKind::Repeat { value: a, count: b }
        | ExprKind::Range { lo: a, hi: b } => {
            in_expr(a, f);
            in_expr(b, f);
        }
        ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } | ExprKind::FieldLoop { body: block, .. } => {
            in_block(block, f)
        }
        ExprKind::If { cond, then, els } => {
            in_expr(cond, f);
            in_block(then, f);
            if let Some(els) = els {
                in_expr(els, f);
            }
        }
        ExprKind::While { cond, body } => {
            in_expr(cond, f);
            in_block(body, f);
        }
        ExprKind::For { iter, body, .. } => {
            in_expr(iter, f);
            in_block(body, f);
        }
        ExprKind::Switch { subject, arms } => {
            in_expr(subject, f);
            for arm in arms {
                in_pattern(&mut arm.pattern, f);
                in_expr(&mut arm.body, f);
            }
        }
        ExprKind::Closure(closure) => {
            closure.captures.iter_mut().for_each(|capture| in_expr(capture, f));
            in_block(&mut closure.body, f);
        }
        ExprKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(value) = part {
                    in_expr(value, f);
                }
            }
        }
    }
}

/// The names a pattern gives to parts of the value it matches.
fn pattern_names(pattern: &Pattern, out: &mut HashSet<String>) {
    match &pattern.kind {
        PatternKind::Binding(name) => {
            out.insert(name.clone());
        }
        PatternKind::Variant { parts, .. } => {
            for part in parts {
                pattern_names(part, out);
            }
        }
        PatternKind::Outcome { inner: Some(inner), .. } => pattern_names(inner, out),
        _ => {}
    }
}

/// The size a routine asks for its stack, in kilobytes, once constants are put in.
pub fn stack_size(stack: &Expr) -> Option<u64> {
    match &stack.kind {
        ExprKind::Int(size) => Some(*size),
        // A constant is its value with the type it was declared with.
        ExprKind::Cast { expr, .. } => stack_size(expr),
        _ => None,
    }
}
