//! Type checking: computes the type of every expression and checks that
//! values are used where their type fits. It runs after name resolution and
//! assumes every name exists.
//!
//! Not covered yet: interface bounds at call sites, the standard library
//! (methods of `String`, `List`, `str` and slices have unknown types), and
//! everything the borrow checker will do. References are transparent here:
//! a `ref T` is accepted wherever a `T` is, and the other way round.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{PrimTy, Span};

/// Reports every type error in the module, in source order. `block_modes` comes
/// from name resolution: the modes that `mode` blocks give to variables.
pub fn check(module: &Module, block_modes: &HashMap<Span, Mode>) -> Vec<Diag> {
    check_types(module, block_modes).0
}

/// What the type checker found out, for the code generator.
#[derive(Default)]
pub struct TypeInfo {
    /// The type of every expression, keyed by its span. Inside a generic function the
    /// types still mention its generic parameters. For a variable that a `mode` block
    /// gives a mode, this is the type before the mode.
    pub types: HashMap<Span, Ty>,
    /// For every call of something generic, the types its generic parameters stand for.
    pub call_maps: HashMap<Span, HashMap<String, Ty>>,
    /// The `move` expressions whose value can be copied. Such a move takes nothing away.
    pub copy_moves: HashSet<Span>,
    /// The collections of the `for` loops that go through a `next` method.
    pub iterations: HashSet<Span>,
    /// How the names in the arms of each `switch by` have what they name, by where
    /// the value that is switched over is written. A `switch by` that is not here
    /// gives its names a view of the value.
    pub switches: HashMap<Span, Naming>,
    /// What becomes of the result of each `invoke`, by where the `invoke` is written.
    pub invokes: HashMap<Span, InvokeKind>,
    /// The places of type `live<T>` that are read like a `T`: what is used there is a
    /// copy of the value as it is at that moment.
    pub live_reads: HashSet<Span>,
}

/// What becomes of the result of the task an `invoke` starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeKind {
    /// It is written to the place the `invoke` is assigned to, when the task is done.
    Place,
    /// The `invoke` gives a handle, a `Task<T>`, that is waited for later.
    Handle,
    /// `wait invoke ...`: the task is waited for right away, and its result is the value.
    Sync,
    /// Nothing takes it.
    Discard,
}

/// How the names in the arms of a `switch by` have what they name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Naming {
    /// The names are views: the value that is switched over keeps what they name.
    #[default]
    View,
    /// `switch by borrow x`: what the names stand for can be changed through them.
    Change,
    /// `switch by move x`, or over a value nothing else keeps: the names own what
    /// they name, and what no name takes is released.
    Own,
}

/// Whether an expression is a value that nothing keeps: the result of a call, a new
/// value, the value of a block. A variable or a part of one is not.
fn is_temporary(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Path(segments) => segments.len() > 1,
        ExprKind::SelfValue
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Mode { .. }
        | ExprKind::Unary { op: UnOp::Deref, .. } => false,
        _ => true,
    }
}

/// Like `check`, and also returns what the code generator needs.
pub fn check_types(module: &Module, block_modes: &HashMap<Span, Mode>) -> (Vec<Diag>, TypeInfo) {
    let mut c = Checker {
        structs: HashMap::new(),
        enums: HashMap::new(),
        interfaces: HashMap::new(),
        fns: HashMap::new(),
        methods: HashMap::new(),
        globals: HashMap::new(),
        impls: HashSet::new(),
        marks: HashMap::new(),
        reach_uses: HashMap::new(),
        reach_calls: HashMap::new(),
        routines: Vec::new(),
        trusted_globals: HashSet::new(),
        called_params: None,
        in_routine: false,
        from_impls: Vec::new(),
        block_modes,
        diags: Vec::new(),
        tparams: Vec::new(),
        bounds: HashMap::new(),
        self_ty: None,
        ret: void(),
        ret_copy: false,
        scopes: Vec::new(),
        unsafe_depth: 0,
        at_index: None,
        current_fn: 0,
        copy_needs: HashSet::new(),
        calls: Vec::new(),
        types: HashMap::new(),
        call_maps: HashMap::new(),
        copy_moves: HashSet::new(),
        iterations: HashSet::new(),
        switches: HashMap::new(),
        invokes: HashMap::new(),
        live_reads: HashSet::new(),
        keep_live: false,
        called_lives: Vec::new(),
        invoke_as: HashMap::new(),
        called_routine: None,
        naming: Naming::View,
        char_literals: HashMap::new(),
        file_starts: &module.file_starts,
        current_file: 0,
        impl_methods: HashSet::new(),
    };
    c.collect(module);
    for item in &module.items {
        c.item(item);
    }
    c.finish_generics();
    c.finish_reach();
    c.diags.sort_by_key(|d| d.span.start);
    (c.diags, TypeInfo { types: c.types, call_maps: c.call_maps, copy_moves: c.copy_moves, iterations: c.iterations, switches: c.switches, invokes: c.invokes, live_reads: c.live_reads })
}

// ----- types -----

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    /// `int` and `float` are stored as `int64` and `float64`.
    Prim(PrimTy),
    /// A `type`, an `enum` or a built-in type, with its generic arguments.
    Named(String, Vec<Ty>),
    /// One variant of an enum, used as a type: `Shape::Circle`.
    Variant(String, String),
    /// A generic parameter.
    Param(String),
    Failable(Box<Ty>),
    Errorable(Box<Ty>, Box<Ty>),
    Heap(Box<Ty>),
    Ptr(Box<Ty>),
    Dynamic(Vec<Ty>),
    Tuple(Vec<Ty>),
    Array(Box<Ty>, u64),
    Slice(Box<Ty>),
    Ref(Box<Ty>),
    Borrow(Box<Ty>),
    Range(Box<Ty>),
    /// A function value: the types of its parameters, and of its result.
    Function(Vec<Ty>, Box<Ty>),
    /// A whole-number literal that has not been given a type yet.
    IntLit,
    /// A decimal literal that has not been given a type yet.
    FloatLit,
    /// `none`.
    NoneLit,
    /// The type of `return`, `break` and `continue`: control never arrives.
    Never,
    /// Not known: after an error, or where the standard library is missing.
    /// It fits everywhere, so one mistake is reported once.
    Unknown,
}

pub fn void() -> Ty {
    Ty::Prim(PrimTy::Void)
}

fn bool_ty() -> Ty {
    Ty::Prim(PrimTy::Bool)
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |items: &[Ty]| items.iter().map(Ty::to_string).collect::<Vec<_>>().join(", ");
        match self {
            Ty::Prim(PrimTy::Int64) => write!(f, "int"),
            Ty::Prim(PrimTy::Float64) => write!(f, "float"),
            Ty::Prim(prim) => write!(f, "{}", prim.as_str()),
            Ty::Named(name, args) if args.is_empty() => write!(f, "{name}"),
            Ty::Named(name, args) => write!(f, "{name}<{}>", list(args)),
            Ty::Variant(name, variant) => write!(f, "{name}::{variant}"),
            Ty::Param(name) => write!(f, "{name}"),
            Ty::Failable(inner) => write!(f, "{inner}?"),
            Ty::Errorable(value, error) if **error == Ty::Named("Error".into(), Vec::new()) => write!(f, "{value}!"),
            Ty::Errorable(value, error) => write!(f, "{value}!{error}"),
            Ty::Heap(inner) => write!(f, "heap<{inner}>"),
            Ty::Ptr(inner) => write!(f, "ptr<{inner}>"),
            Ty::Dynamic(options) => write!(f, "dynamic<{}>", list(options)),
            Ty::Tuple(items) => write!(f, "({})", list(items)),
            Ty::Array(inner, len) => write!(f, "{inner}[{len}]"),
            Ty::Slice(inner) => write!(f, "{inner}[]"),
            Ty::Ref(inner) => write!(f, "ref {inner}"),
            Ty::Borrow(inner) => write!(f, "borrow {inner}"),
            Ty::Range(inner) => write!(f, "range of {inner}"),
            Ty::Function(params, ret) => write!(f, "function<{ret}({})>", list(params)),
            Ty::IntLit => write!(f, "whole number"),
            Ty::FloatLit => write!(f, "decimal number"),
            Ty::NoneLit => write!(f, "none"),
            Ty::Never => write!(f, "never"),
            Ty::Unknown => write!(f, "_"),
        }
    }
}

/// The type behind any number of `ref` and `borrow`.
pub fn strip(ty: &Ty) -> &Ty {
    match ty {
        Ty::Ref(inner) | Ty::Borrow(inner) => strip(inner),
        other => other,
    }
}

pub fn with_mode(mode: Mode, ty: Ty) -> Ty {
    match mode {
        Mode::Ref => Ty::Ref(Box::new(strip(&ty).clone())),
        Mode::Borrow => Ty::Borrow(Box::new(strip(&ty).clone())),
        Mode::Copy | Mode::Deep | Mode::Move => ty,
    }
}

fn normalize(prim: PrimTy) -> PrimTy {
    match prim {
        PrimTy::Int => PrimTy::Int64,
        PrimTy::Float => PrimTy::Float64,
        other => other,
    }
}

/// Signedness and width of an integer type.
fn int_bits(prim: PrimTy) -> Option<(bool, u16)> {
    Some(match prim {
        PrimTy::Int8 => (true, 8),
        PrimTy::Int16 => (true, 16),
        PrimTy::Int32 => (true, 32),
        PrimTy::Int | PrimTy::Int64 => (true, 64),
        PrimTy::Uint8 => (false, 8),
        PrimTy::Uint16 => (false, 16),
        PrimTy::Uint32 => (false, 32),
        PrimTy::Uint64 => (false, 64),
        _ => return None,
    })
}

fn float_bits(prim: PrimTy) -> Option<u16> {
    Some(match prim {
        PrimTy::Float16 => 16,
        PrimTy::Float32 => 32,
        PrimTy::Float | PrimTy::Float64 => 64,
        PrimTy::Float128 => 128,
        PrimTy::Float256 => 256,
        _ => return None,
    })
}

fn is_int(ty: &Ty) -> bool {
    matches!(ty, Ty::IntLit) || matches!(ty, Ty::Prim(p) if int_bits(*p).is_some())
}

fn is_number(ty: &Ty) -> bool {
    is_int(ty) || matches!(ty, Ty::FloatLit) || matches!(ty, Ty::Prim(p) if float_bits(*p).is_some())
}

/// Whether `from` converts to `to` without `as`: same kind of number, not narrower.
fn widens(from: PrimTy, to: PrimTy) -> bool {
    match (int_bits(from), int_bits(to)) {
        (Some((from_signed, from_bits)), Some((to_signed, to_bits))) => {
            return from_signed == to_signed && from_bits <= to_bits;
        }
        _ => {}
    }
    match (float_bits(from), float_bits(to)) {
        (Some(from_bits), Some(to_bits)) => from_bits <= to_bits,
        _ => false,
    }
}

/// Whether a value of type `actual` may be used where `expected` is wanted.
pub fn assignable(expected: &Ty, actual: &Ty) -> bool {
    use Ty::*;
    // A read-only reference cannot stand in for a mutable one.
    if matches!(expected, Borrow(_)) && matches!(actual, Ref(_)) {
        return false;
    }
    let (e, a) = (strip(expected), strip(actual));
    // A reference to a `heap<T>` can be used as a reference to the `T` it holds.
    if let (Ref(_) | Borrow(_), Heap(held)) = (expected, a) {
        if !matches!(e, Heap(_)) {
            return assignable(e, held);
        }
    }
    if e == a {
        return true;
    }
    // A reference to a `String` can be used as a reference to the text in it.
    if matches!(expected, Ref(_)) && *e == Prim(PrimTy::Str) && matches!(actual, Ref(_) | Borrow(_)) {
        if matches!(a, Named(name, args) if name == "String" && args.is_empty()) {
            return true;
        }
    }
    let all = |xs: &[Ty], ys: &[Ty]| xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| assignable(x, y));
    match (e, a) {
        (Unknown, _) | (_, Unknown) | (_, Never) => true,
        (Prim(p), IntLit) => int_bits(*p).is_some() || float_bits(*p).is_some(),
        (Prim(p), FloatLit) => float_bits(*p).is_some(),
        (IntLit, Prim(p)) => int_bits(*p).is_some(),
        (FloatLit, IntLit) => true,
        (FloatLit, Prim(p)) => float_bits(*p).is_some(),
        (Prim(to), Prim(from)) => widens(*from, *to),
        (Failable(_), NoneLit) => true,
        (Failable(inner), Failable(other)) => assignable(inner, other),
        (Failable(inner), _) => assignable(inner, a),
        (Errorable(value, error), Errorable(value2, error2)) => assignable(value, value2) && assignable(error, error2),
        // A function that returns `T!E` may return a `T` or an `E`.
        (Errorable(value, error), _) => assignable(value, a) || assignable(error, a),
        // Generic arguments may be left out where only lifetimes were declared.
        (Named(n, xs), Named(m, ys)) => n == m && (xs.len() != ys.len() || all(xs, ys)),
        (Named(n, _), Variant(m, _)) => n == m,
        (Named(n, _), Dynamic(options)) => options.iter().all(|o| matches!(o, Named(m, _) | Variant(m, _) if m == n)),
        (Dynamic(options), Named(n, _)) => options.iter().any(|o| matches!(o, Named(m, _) | Variant(m, _) if m == n)),
        (Dynamic(options), Variant(n, v)) => options.iter().any(|o| match o {
            Named(m, _) => m == n,
            Variant(m, w) => m == n && w == v,
            _ => false,
        }),
        (Dynamic(_), Dynamic(_)) => true,
        (Tuple(xs), Tuple(ys)) => all(xs, ys),
        (Array(x, n), Array(y, m)) => n == m && assignable(x, y),
        (Slice(x), Slice(y)) | (Slice(x), Array(y, _)) => assignable(x, y),
        (Heap(x), Heap(y)) | (Ptr(x), Ptr(y)) | (Range(x), Range(y)) => assignable(x, y),
        _ => false,
    }
}

/// Whether a type is fully known: no literal without a type and nothing unknown inside.
fn settled(ty: &Ty) -> bool {
    match ty {
        Ty::Unknown | Ty::IntLit | Ty::FloatLit | Ty::NoneLit | Ty::Never => false,
        Ty::Named(_, items) | Ty::Tuple(items) | Ty::Dynamic(items) => items.iter().all(settled),
        Ty::Failable(t) | Ty::Heap(t) | Ty::Ptr(t) | Ty::Slice(t) | Ty::Ref(t) | Ty::Borrow(t) | Ty::Range(t) | Ty::Array(t, _) => {
            settled(t)
        }
        Ty::Errorable(value, error) => settled(value) && settled(error),
        _ => true,
    }
}

/// The common type of two branches, if there is one.
fn unify(a: &Ty, b: &Ty) -> Option<Ty> {
    let is_literal = |t: &Ty| matches!(t, Ty::IntLit | Ty::FloatLit | Ty::NoneLit | Ty::Unknown);
    match (a, b) {
        (Ty::Never, other) | (other, Ty::Never) => Some(other.clone()),
        _ if assignable(b, a) && is_literal(a) => Some(b.clone()),
        _ if assignable(a, b) => Some(a.clone()),
        _ if assignable(b, a) => Some(b.clone()),
        _ => None,
    }
}

/// Replaces generic parameters by the types bound to them.
pub fn subst(ty: &Ty, map: &HashMap<String, Ty>) -> Ty {
    let go = |t: &Ty| Box::new(subst(t, map));
    let each = |ts: &[Ty]| ts.iter().map(|t| subst(t, map)).collect();
    match ty {
        Ty::Param(name) => map.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Ty::Named(name, args) => Ty::Named(name.clone(), each(args)),
        Ty::Failable(t) => Ty::Failable(go(t)),
        Ty::Errorable(v, e) => Ty::Errorable(go(v), go(e)),
        Ty::Heap(t) => Ty::Heap(go(t)),
        Ty::Ptr(t) => Ty::Ptr(go(t)),
        Ty::Dynamic(ts) => Ty::Dynamic(each(ts)),
        Ty::Tuple(ts) => Ty::Tuple(each(ts)),
        Ty::Array(t, n) => Ty::Array(go(t), *n),
        Ty::Slice(t) => Ty::Slice(go(t)),
        Ty::Ref(t) => Ty::Ref(go(t)),
        Ty::Borrow(t) => Ty::Borrow(go(t)),
        Ty::Range(t) => Ty::Range(go(t)),
        Ty::Function(params, ret) => Ty::Function(each(params), go(ret)),
        other => other.clone(),
    }
}

/// Works out generic parameters by matching a declared type against an actual one:
/// matching `List<T>` against `List<int>` binds `T` to `int`.
pub fn bind(pattern: &Ty, actual: &Ty, map: &mut HashMap<String, Ty>) {
    let actual = strip(actual);
    match (pattern, actual) {
        (Ty::Param(name), _) if map.contains_key(name) => {
            if matches!(actual, Ty::Unknown | Ty::Never | Ty::NoneLit) {
                return;
            }
            let current = &map[name];
            let refine = matches!(current, Ty::IntLit | Ty::FloatLit) && matches!(actual, Ty::Prim(_));
            if *current == Ty::Unknown || refine {
                map.insert(name.clone(), actual.clone());
            }
        }
        (Ty::Ref(p) | Ty::Borrow(p), _) => bind(p, actual, map),
        (Ty::Named(n, ps), Ty::Named(m, args)) if n == m => {
            for (p, a) in ps.iter().zip(args) {
                bind(p, a, map);
            }
        }
        (Ty::Tuple(ps), Ty::Tuple(args)) => {
            for (p, a) in ps.iter().zip(args) {
                bind(p, a, map);
            }
        }
        (Ty::Failable(p), Ty::Failable(a)) => bind(p, a, map),
        (Ty::Failable(p), _) => bind(p, actual, map),
        (Ty::Errorable(pv, pe), Ty::Errorable(av, ae)) => {
            bind(pv, av, map);
            bind(pe, ae, map);
        }
        (Ty::Errorable(pv, _), _) => bind(pv, actual, map),
        (Ty::Heap(p), Ty::Heap(a))
        | (Ty::Ptr(p), Ty::Ptr(a))
        | (Ty::Slice(p), Ty::Slice(a))
        | (Ty::Slice(p), Ty::Array(a, _))
        | (Ty::Array(p, _), Ty::Array(a, _))
        | (Ty::Range(p), Ty::Range(a)) => bind(p, a, map),
        (Ty::Function(ps, pr), Ty::Function(args, ar)) => {
            for (p, a) in ps.iter().zip(args) {
                bind(p, a, map);
            }
            bind(pr, ar, map);
        }
        _ => {}
    }
}

/// The name under which the methods of a type are stored.
pub fn key_of(ty: &Ty) -> Option<String> {
    match strip(ty) {
        Ty::Named(name, _) | Ty::Variant(name, _) => Some(name.clone()),
        Ty::Prim(prim) => Some(Ty::Prim(*prim).to_string()),
        Ty::Dynamic(options) => options.first().and_then(key_of),
        _ => None,
    }
}

fn type_param_names(generics: &[GenericParam]) -> Vec<String> {
    generics
        .iter()
        .filter(|g| matches!(g.kind, GenericParamKind::Type { .. }))
        .map(|g| g.name.clone())
        .collect()
}

/// The interfaces each generic parameter must implement.
fn bounds_of(generics: &[GenericParam]) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    for g in generics {
        if let GenericParamKind::Type { bounds } = &g.kind {
            let names = bounds
                .iter()
                .filter_map(|b| match &b.kind {
                    TypeKind::Path(path) => Some(path.segments[0].clone()),
                    _ => None,
                })
                .collect();
            out.insert(g.name.clone(), names);
        }
    }
    out
}

fn mode_word(mode: Mode) -> &'static str {
    match mode {
        Mode::Copy => "copy",
        Mode::Deep => "deep",
        Mode::Ref => "ref",
        Mode::Borrow => "borrow",
        Mode::Move => "move",
    }
}

/// Whether `wanted` appears anywhere inside `ty`.
fn mentions(ty: &Ty, wanted: &Ty) -> bool {
    if ty == wanted {
        return true;
    }
    match ty {
        Ty::Named(_, items) | Ty::Tuple(items) | Ty::Dynamic(items) => items.iter().any(|item| mentions(item, wanted)),
        Ty::Failable(t) | Ty::Heap(t) | Ty::Ptr(t) | Ty::Slice(t) | Ty::Ref(t) | Ty::Borrow(t) | Ty::Range(t) | Ty::Array(t, _) => mentions(t, wanted),
        Ty::Errorable(value, error) => mentions(value, wanted) || mentions(error, wanted),
        Ty::Function(params, ret) => params.iter().any(|p| mentions(p, wanted)) || mentions(ret, wanted),
        _ => false,
    }
}

/// The interface behind an arithmetic operator.
fn operator_interface(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "Add",
        BinOp::Sub => "Sub",
        BinOp::Mul => "Mul",
        BinOp::Div => "Div",
        _ => "Rem",
    }
}

fn op_word(op: BinOp) -> &'static str {
    match op {
        BinOp::Or => "||",
        BinOp::And => "&&",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::BitAnd => "&",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
    }
}

// ----- declarations the checker knows about -----

/// The `extend` or `interface` block a function is declared in.
struct Owner {
    generics: Vec<String>,
    bounds: HashMap<String, Vec<String>>,
    self_ty: Ty,
}

#[derive(Clone)]
struct FnInfo<'a> {
    decl: &'a FnDecl,
    owner: Option<Rc<Owner>>,
    is_extern: bool,
}

/// A function's types, ready to be checked against a call.
struct Sig {
    /// All generic parameters in scope: the owner's first, then the function's own.
    tparams: Vec<String>,
    /// How many of `tparams` belong to the function itself.
    own: usize,
    self_mode: Option<Mode>,
    params: Vec<Ty>,
    ret: Ty,
    is_extern: bool,
    /// A C function that takes more arguments after the declared ones.
    variadic: bool,
    /// Identifies the declaration.
    id: usize,
    /// The function is a `routine`.
    routine: bool,
    /// The types of the live values of a routine.
    lives: Vec<Ty>,
    /// The interfaces each generic parameter must implement.
    bounds: HashMap<String, Vec<String>>,
}

struct CallRecord {
    caller: usize,
    callee: usize,
    /// The types the callee's generic parameters stand for in this call.
    map: HashMap<String, Ty>,
    what: String,
    span: Span,
}

/// The parts of a method signature that an implementation must repeat exactly.
#[derive(PartialEq)]
struct Shape {
    self_mode: Option<Mode>,
    params: Vec<(Mode, Ty)>,
    ret_mode: Mode,
    ret: Ty,
}

impl Shape {
    fn describe(&self, name: &str) -> String {
        let mut params: Vec<String> = self.self_mode.iter().map(|m| format!("{} self", mode_word(*m))).collect();
        params.extend(self.params.iter().map(|(mode, ty)| format!("{} {ty}", mode_word(*mode))));
        let mode = match self.ret_mode {
            Mode::Move => String::new(),
            other => format!("{} ", mode_word(other)),
        };
        format!("{mode}{} {name}({})", self.ret, params.join(", "))
    }
}

/// A literal's type when nothing else decides it.
fn concrete(ty: &Ty) -> Ty {
    match ty {
        Ty::IntLit => Ty::Prim(PrimTy::Int64),
        Ty::FloatLit => Ty::Prim(PrimTy::Float64),
        other => other.clone(),
    }
}

/// Collects the generic parameters mentioned in a type.
fn params_in(ty: &Ty, out: &mut Vec<String>) {
    match ty {
        Ty::Param(name) => out.push(name.clone()),
        Ty::Named(_, items) | Ty::Tuple(items) | Ty::Dynamic(items) => items.iter().for_each(|t| params_in(t, out)),
        Ty::Failable(t) | Ty::Heap(t) | Ty::Borrow(t) | Ty::Range(t) | Ty::Array(t, _) => params_in(t, out),
        // Copying a pointer, a reference or a view copies none of what it leads to.
        Ty::Ptr(_) | Ty::Slice(_) | Ty::Ref(_) => {}
        Ty::Errorable(value, error) => {
            params_in(value, out);
            params_in(error, out);
        }
        // A function value holds no value of the types in its signature.
        _ => {}
    }
}

#[derive(Clone)]
struct Local {
    ty: Ty,
    mutable: bool,
}

struct Checker<'a> {
    structs: HashMap<&'a str, &'a TypeDecl>,
    enums: HashMap<&'a str, &'a EnumDecl>,
    interfaces: HashMap<&'a str, &'a InterfaceDecl>,
    fns: HashMap<&'a str, FnInfo<'a>>,
    /// Functions declared in `extend` blocks, by the name of the extended type.
    methods: HashMap<String, Vec<FnInfo<'a>>>,
    globals: HashMap<&'a str, Local>,
    /// (type, interface) pairs declared with `extend Type with Interface`.
    impls: HashSet<(String, String)>,
    /// The types that say themselves that they can be sent to another task (`Send`)
    /// or shared between tasks (`Share`). For each generic argument of the type:
    /// what the `extend` asks of it.
    marks: HashMap<(String, String), Vec<Vec<String>>>,
    /// For every function: the module-level variables it uses that cannot be shared
    /// between tasks, each with its type.
    reach_uses: HashMap<usize, Vec<(String, Ty)>>,
    /// For every function: the functions it calls, each with how the call names it.
    reach_calls: HashMap<usize, Vec<(usize, String)>>,
    /// Every routine: what identifies it, its name, and where it is declared.
    routines: Vec<(usize, String, Span)>,
    /// The module-level variables of the built-in file. The runtime keeps its own
    /// state in them and changes it in ways that are safe for tasks.
    trusted_globals: HashSet<String>,
    /// What the function that was called last takes, with the generic parameters put
    /// in: its receiver first, if it has one. And whether it is generic.
    called_params: Option<(Vec<Ty>, bool)>,
    /// The function being checked is a routine.
    in_routine: bool,
    /// `extend Target with From<Source>`: (target, source).
    from_impls: Vec<(String, Ty)>,
    block_modes: &'a HashMap<Span, Mode>,
    diags: Vec<Diag>,

    // The function being checked.
    tparams: Vec<String>,
    bounds: HashMap<String, Vec<String>>,
    self_ty: Option<Ty>,
    ret: Ty,
    /// The function is declared `copy T f(...)`: what it returns is a copy.
    ret_copy: bool,
    scopes: Vec<HashMap<String, Local>>,
    unsafe_depth: u32,
    /// Set by `element_of` for a type that is indexed through its `at` method: what
    /// `at` takes as its index. A list takes a whole number, a map takes a key.
    at_index: Option<Ty>,
    /// Identifies the function being checked.
    current_fn: usize,

    /// (function, generic parameter) pairs: the function copies values of that parameter,
    /// so every type it is used with must be copyable.
    copy_needs: HashSet<(usize, String)>,
    /// Every call of a function with generic parameters, checked once all bodies are known.
    calls: Vec<CallRecord>,
    /// The type of every expression, for the code generator.
    types: HashMap<Span, Ty>,
    call_maps: HashMap<Span, HashMap<String, Ty>>,
    copy_moves: HashSet<Span>,
    iterations: HashSet<Span>,
    switches: HashMap<Span, Naming>,
    invokes: HashMap<Span, InvokeKind>,
    live_reads: HashSet<Span>,
    /// The expression checked next is wanted as the `live<T>` it is, not read.
    keep_live: bool,
    /// The types of the live values of the function that was called last.
    called_lives: Vec<Ty>,
    /// What the place an `invoke` stands in makes of its result. One that is not here
    /// gives a handle.
    invoke_as: HashMap<Span, InvokeKind>,
    /// Whether the function that was called last is a routine. `None` if what was
    /// called is not a function that is named there.
    called_routine: Option<bool>,
    /// How the names of the `switch by` arm being checked have what they name.
    naming: Naming,
    /// The character literals of the program, by where they are written.
    char_literals: HashMap<Span, char>,
    file_starts: &'a [u32],
    /// The file of the function being checked.
    current_file: usize,
    /// Methods that implement an interface. They are reachable wherever the interface is.
    impl_methods: HashSet<usize>,
}

/// What a method call resolves to.
enum Method {
    Found(Sig, HashMap<String, Ty>),
    /// The receiver's type is not known well enough; the result is `Unknown`.
    Opaque,
}

impl<'a> Checker<'a> {
    fn err(&mut self, msg: impl Into<String>, span: Span) {
        self.diags.push(Diag::new(msg, span));
    }

    /// Whether a function in an `extend` block is out of reach from the current file.
    fn method_hidden(&self, decl: &FnDecl) -> bool {
        !decl.public
            && !self.impl_methods.contains(&(decl as *const FnDecl as usize))
            && file_index(self.file_starts, decl.span) != self.current_file
    }

    // ----- lowering syntax to types -----

    fn lower(&self, ty: &Type, tparams: &[String], self_ty: Option<&Ty>) -> Ty {
        let go = |t: &Type| Box::new(self.lower(t, tparams, self_ty));
        match &ty.kind {
            TypeKind::Prim(prim) => Ty::Prim(normalize(*prim)),
            TypeKind::Path(path) => {
                let first = &path.segments[0];
                if path.segments.len() == 2 {
                    let owner = match (first.as_str(), self_ty.and_then(key_of)) {
                        ("Self", Some(key)) => key,
                        _ => first.clone(),
                    };
                    return Ty::Variant(owner, path.segments[1].clone());
                }
                if first == "Self" {
                    return self_ty.cloned().unwrap_or(Ty::Unknown);
                }
                if tparams.contains(first) {
                    return Ty::Param(first.clone());
                }
                let args = path
                    .generics
                    .iter()
                    .filter(|g| !matches!(g.kind, TypeKind::Lifetime(_)))
                    .map(|g| self.lower(g, tparams, self_ty))
                    .collect();
                Ty::Named(first.clone(), args)
            }
            TypeKind::Failable(inner) => Ty::Failable(go(inner)),
            TypeKind::Errorable(value, error) => {
                let error = match error {
                    Some(error) => go(error),
                    None => Box::new(Ty::Named("Error".into(), Vec::new())),
                };
                Ty::Errorable(go(value), error)
            }
            TypeKind::Heap(inner) => Ty::Heap(go(inner)),
            TypeKind::Ptr(inner) => Ty::Ptr(go(inner)),
            TypeKind::Dynamic(options) => Ty::Dynamic(options.iter().map(|o| self.lower(o, tparams, self_ty)).collect()),
            TypeKind::Tuple(items) => Ty::Tuple(items.iter().map(|i| self.lower(i, tparams, self_ty)).collect()),
            TypeKind::Array(inner, len) => Ty::Array(go(inner), *len),
            // The length is put in before the type checker runs.
            TypeKind::ArrayNamed(inner, _) => Ty::Array(go(inner), 0),
            TypeKind::Slice(inner) => Ty::Slice(go(inner)),
            TypeKind::Ref { inner, .. } => Ty::Ref(go(inner)),
            TypeKind::Borrow { inner, .. } => Ty::Borrow(go(inner)),
            TypeKind::Function { params, ret_mode, ret } => {
                let params = params.iter().map(|(mode, ty)| with_mode(*mode, self.lower(ty, tparams, self_ty))).collect();
                Ty::Function(params, Box::new(with_mode(*ret_mode, self.lower(ret, tparams, self_ty))))
            }
            TypeKind::Lifetime(_) => Ty::Unknown,
        }
    }

    /// Lowers a type written inside the function being checked.
    fn lower_here(&self, ty: &Type) -> Ty {
        self.lower(ty, &self.tparams, self.self_ty.as_ref())
    }

    /// `self_ty` replaces the owner's own type, for interface methods called on a generic parameter.
    fn sig(&self, info: &FnInfo<'a>, self_ty: Option<&Ty>) -> Sig {
        let (mut tparams, self_ty) = match &info.owner {
            Some(owner) => (owner.generics.clone(), Some(self_ty.unwrap_or(&owner.self_ty).clone())),
            None => (Vec::new(), None),
        };
        let own = type_param_names(&info.decl.generics);
        tparams.extend(own.iter().cloned());

        let mut self_mode = None;
        let mut params = Vec::new();
        for param in &info.decl.params {
            match &param.kind {
                ParamKind::SelfParam => self_mode = Some(param.mode),
                ParamKind::Named { ty, .. } => {
                    params.push(with_mode(param.mode, self.lower(ty, &tparams, self_ty.as_ref())))
                }
            }
        }
        let ret = with_mode(info.decl.ret_mode, self.lower(&info.decl.ret, &tparams, self_ty.as_ref()));
        let mut bounds = bounds_of(&info.decl.generics);
        if let Some(owner) = &info.owner {
            bounds.extend(owner.bounds.clone());
        }
        let id = info.decl as *const FnDecl as usize;
        let routine = info.decl.routine.is_some();
        let lives = match &info.decl.routine {
            Some(routine) => routine.lives.iter().map(|live| self.lower(&live.ty, &tparams, self_ty.as_ref())).collect(),
            None => Vec::new(),
        };
        Sig { tparams, own: own.len(), self_mode, params, ret, is_extern: info.is_extern, variadic: info.decl.variadic, id, routine, lives, bounds }
    }

    // ----- collecting declarations -----

    fn collect(&mut self, module: &'a Module) {
        for item in &module.items {
            match &item.kind {
                ItemKind::Type(d) => {
                    self.structs.insert(&d.name, d);
                }
                ItemKind::Enum(d) => {
                    self.enums.insert(&d.name, d);
                }
                ItemKind::Interface(d) => {
                    self.interfaces.insert(&d.name, d);
                }
                ItemKind::Fn(f) => {
                    self.fns.insert(&f.name, FnInfo { decl: f, owner: None, is_extern: false });
                }
                ItemKind::Extern(block) => {
                    for f in &block.fns {
                        self.fns.insert(&f.name, FnInfo { decl: f, owner: None, is_extern: true });
                    }
                }
                ItemKind::Global(v) => {
                    if module.builtin_file == Some(file_index(&module.file_starts, item.span)) {
                        self.trusted_globals.insert(v.name.clone());
                    }
                    let ty = self.lower(&v.ty, &[], None);
                    self.globals.insert(&v.name, Local { ty, mutable: v.mutable });
                }
                ItemKind::Import(_) | ItemKind::Alias(_) | ItemKind::Extend(_) => {}
            }
        }

        for item in &module.items {
            let ItemKind::Extend(ext) = &item.kind else { continue };
            let generics = type_param_names(&ext.generics);
            let self_ty = self.lower(&ext.target, &generics, None);
            let Some(key) = key_of(&self_ty) else { continue };

            if let Some(Type { kind: TypeKind::Path(path), .. }) = &ext.interface {
                let interface = path.segments[0].clone();
                if interface == "From" {
                    if let Some(source) = path.generics.first() {
                        let source = self.lower(source, &generics, Some(&self_ty));
                        self.from_impls.push((key.clone(), source));
                    }
                }
                if interface == "Send" || interface == "Share" {
                    // `extend<T: Send> Lock<T> with Share`: what each argument must be.
                    let asked = bounds_of(&ext.generics);
                    let per_argument = match &ext.target.kind {
                        TypeKind::Path(target) => target
                            .generics
                            .iter()
                            .map(|argument| match &argument.kind {
                                TypeKind::Path(named) if named.segments.len() == 1 => asked.get(&named.segments[0]).cloned().unwrap_or_default(),
                                _ => Vec::new(),
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    self.marks.insert((key.clone(), interface.clone()), per_argument);
                }
                self.impls.insert((key.clone(), interface));
            }

            if let ExtendBody::Methods(methods) = &ext.body {
                let owner = Rc::new(Owner { generics, bounds: bounds_of(&ext.generics), self_ty });
                for f in methods {
                    if ext.interface.is_some() {
                        self.impl_methods.insert(f as *const FnDecl as usize);
                    }
                    let info = FnInfo { decl: f, owner: Some(owner.clone()), is_extern: false };
                    self.methods.entry(key.clone()).or_default().push(info);
                }
            }
        }
    }

    // ----- checking declarations -----

    fn item(&mut self, item: &'a Item) {
        match &item.kind {
            ItemKind::Fn(f) => {
                let info = FnInfo { decl: f, owner: None, is_extern: false };
                self.function(&info);
            }
            ItemKind::Extend(ext) => {
                let generics = type_param_names(&ext.generics);
                let self_ty = self.lower(&ext.target, &generics, None);
                self.conformance(ext, &self_ty, &generics);
                if let ExtendBody::Methods(methods) = &ext.body {
                    let owner = Rc::new(Owner { generics, bounds: bounds_of(&ext.generics), self_ty });
                    for f in methods {
                        self.function(&FnInfo { decl: f, owner: Some(owner.clone()), is_extern: false });
                    }
                }
            }
            ItemKind::Interface(d) => {
                // A method with a body is checked with `Self` as an unknown type that
                // implements this interface.
                let mut bounds = bounds_of(&d.generics);
                bounds.insert("Self".into(), vec![d.name.clone()]);
                let owner =
                    Rc::new(Owner { generics: type_param_names(&d.generics), bounds, self_ty: Ty::Param("Self".into()) });
                for f in &d.methods {
                    self.function(&FnInfo { decl: f, owner: Some(owner.clone()), is_extern: false });
                }
            }
            ItemKind::Type(d) => {
                let tparams = type_param_names(&d.generics);
                self.bounds = bounds_of(&d.generics);
                for field in &d.fields {
                    let ty = self.lower(&field.ty, &tparams, None);
                    self.type_bounds(&ty, field.span);
                    self.endless(&d.name, &ty, field.span);
                }
            }
            ItemKind::Enum(d) => {
                let tparams = type_param_names(&d.generics);
                for variant in &d.variants {
                    for ty in &variant.payload {
                        let ty = self.lower(ty, &tparams, None);
                        self.endless(&d.name, &ty, variant.span);
                    }
                }
            }
            ItemKind::Global(v) => {
                if let Some(init) = &v.init {
                    self.tparams.clear();
                    self.self_ty = None;
                    self.scopes = vec![HashMap::new()];
                    let expected = self.lower(&v.ty, &[], None);
                    let actual = self.infer(init);
                    self.coerce(&expected, &actual, init.span);
                    self.scopes.clear();
                }
            }
            ItemKind::Import(_) | ItemKind::Alias(_) | ItemKind::Extern(_) => {}
        }
    }

    /// Reports a type that contains itself without a pointer in between.
    fn endless(&mut self, name: &str, field: &Ty, span: Span) {
        if self.holds_inline(field, name, &mut HashSet::new()) {
            self.err(
                format!("`{name}` contains itself, so it would be endlessly large: put this part behind `heap<...>`"),
                span,
            );
        }
    }

    /// Whether a value of type `ty` stores a `target` directly inside itself.
    fn holds_inline(&self, ty: &Ty, target: &str, seen: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Named(name, _) | Ty::Variant(name, _) => {
                if name == target {
                    return true;
                }
                if !seen.insert(name.clone()) {
                    return false;
                }
                let parts: Vec<Ty> = if let Some(decl) = self.structs.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    decl.fields.iter().map(|f| self.lower(&f.ty, &tparams, None)).collect()
                } else if let Some(decl) = self.enums.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    decl.variants.iter().flat_map(|v| &v.payload).map(|t| self.lower(t, &tparams, None)).collect()
                } else {
                    Vec::new()
                };
                parts.iter().any(|part| self.holds_inline(part, target, seen))
            }
            Ty::Failable(inner) | Ty::Array(inner, _) => self.holds_inline(inner, target, seen),
            Ty::Errorable(value, error) => {
                self.holds_inline(value, target, seen) || self.holds_inline(error, target, seen)
            }
            Ty::Tuple(items) => items.iter().any(|item| self.holds_inline(item, target, seen)),
            _ => false,
        }
    }

    fn function(&mut self, info: &FnInfo<'a>) {
        let sig = self.sig(info, None);
        self.in_routine = info.decl.routine.is_some();
        if self.in_routine {
            self.routines.push((sig.id, info.decl.name.clone(), info.decl.span));
        }
        // What a routine takes and gives goes from one task to another.
        if self.in_routine {
            let receiver = info.decl.params.iter().find(|param| matches!(param.kind, ParamKind::SelfParam));
            if let (Some(param), Some(owner)) = (receiver, &info.owner) {
                self.task_fit(&with_mode(param.mode, owner.self_ty.clone()), param.span);
            }
            let named = info.decl.params.iter().filter(|param| !matches!(param.kind, ParamKind::SelfParam));
            for (param, ty) in named.zip(&sig.params) {
                self.task_fit(ty, param.span);
            }
            if !self.fits_task(&sig.ret, false, &mut HashSet::new()) {
                self.err(format!("the result of a routine goes to another task, and a `{}` cannot be sent to one", sig.ret), info.decl.ret.span);
            }
        }

        self.tparams = sig.tparams.clone();
        self.bounds = sig.bounds.clone();
        self.self_ty = info.owner.as_ref().map(|owner| owner.self_ty.clone());
        self.ret = sig.ret.clone();
        self.ret_copy = info.decl.ret_mode == Mode::Copy;
        self.unsafe_depth = 0;
        self.current_fn = sig.id;
        self.current_file = file_index(self.file_starts, info.decl.span);
        self.type_bounds(&sig.ret, info.decl.ret.span);

        let mut scope = HashMap::new();
        let mut types = sig.params.into_iter();
        for param in &info.decl.params {
            match &param.kind {
                ParamKind::SelfParam => {
                    let ty = with_mode(param.mode, self.self_ty.clone().unwrap_or(Ty::Unknown));
                    scope.insert("self".to_string(), Local { ty, mutable: false });
                }
                ParamKind::Named { name, .. } => {
                    let ty = types.next().unwrap_or(Ty::Unknown);
                    self.type_bounds(&ty, param.span);
                    self.param_mode(param.mode, &ty, param.span);
                    scope.insert(name.clone(), Local { ty, mutable: false });
                }
            }
        }
        let Some(body) = &info.decl.body else { return };
        self.scopes = vec![scope];
        // The live values of a routine are variables of it that can be assigned to.
        if let Some(routine) = &info.decl.routine {
            for (live, ty) in routine.lives.iter().zip(&sig.lives) {
                self.type_bounds(ty, live.ty.span);
                let actual = self.infer(&live.init);
                self.coerce(ty, &actual, live.init.span);
                if !self.plainly_copyable(ty) {
                    self.err(
                        format!("whoever looks at a live value gets a copy of it, so its type must be one that can be copied, and `{ty}` is not"),
                        live.ty.span,
                    );
                }
                self.declare(&live.name, ty.clone(), true);
            }
        }

        let end = self.block(body);
        let wanted = strip(&self.ret).clone();
        if end != Ty::Never && wanted != void() && wanted != Ty::Unknown {
            self.err(
                format!("`{}` must end with `return`: it has to hand back a `{wanted}`", info.decl.name),
                Span { start: body.span.end.saturating_sub(1), end: body.span.end },
            );
        }
        self.scopes.clear();
    }

    // ----- statements -----

    fn local(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name)).or_else(|| self.globals.get(name))
    }

    fn declare(&mut self, name: &str, ty: Ty, mutable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), Local { ty, mutable });
        }
    }

    /// Checks a block and returns the type of its last statement.
    fn block(&mut self, block: &'a Block) -> Ty {
        self.scopes.push(HashMap::new());
        let mut last = void();
        for stmt in &block.stmts {
            last = match stmt {
                Stmt::Let(decl) => {
                    let declared = self.lower_here(&decl.ty);
                    self.type_bounds(&declared, decl.ty.span);
                    // A variable without a value may be assigned once later, so it counts as `mut`.
                    let mut mutable = decl.mutable || decl.init.is_none();
                    if let Some(init) = &decl.init {
                        // `int n = invoke work();`: the result goes to `n` when the task is done.
                        if matches!(init.kind, ExprKind::Invoke { .. }) && !is_task(&declared) {
                            self.invoke_as.insert(init.span, InvokeKind::Place);
                        }
                        let actual = self.infer(init);
                        self.coerce(&declared, &actual, init.span);
                        mutable = decl.mutable;
                    }
                    self.declare(&decl.name, declared, mutable);
                    void()
                }
                Stmt::Expr(expr) => {
                    if matches!(expr.kind, ExprKind::Invoke { .. }) {
                        self.invoke_as.insert(expr.span, InvokeKind::Discard);
                    }
                    self.infer(expr)
                }
            };
        }
        self.scopes.pop();
        last
    }

    /// Reports a parameter of a routine whose type cannot go to another task the way
    /// it is passed.
    fn task_fit(&mut self, param: &Ty, span: Span) {
        match param {
            // The borrow checker keeps everything else away from the value.
            Ty::Borrow(_) => {}
            Ty::Ref(inner) => {
                if !self.fits_task(inner, true, &mut HashSet::new()) {
                    self.err(format!("a routine cannot take a `{inner}` by `ref`: it cannot be shared between tasks"), span);
                }
            }
            other => {
                if !self.fits_task(other, false, &mut HashSet::new()) {
                    self.err(format!("a routine cannot take a `{other}`: it cannot be sent to another task"), span);
                }
            }
        }
    }

    /// Whether a value of this type can be sent to another task, or with `share`,
    /// whether tasks can use one such value together. It follows from what the type
    /// is made of; a type that is built on `ptr` says so itself with
    /// `extend ... with Send` and `extend ... with Share`.
    fn fits_task(&self, ty: &Ty, share: bool, seen: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Ptr(_) | Ty::Function(..) => false,
            // A reference lets its holder read: that is sharing.
            Ty::Ref(inner) | Ty::Slice(inner) => self.fits_task(inner, true, seen),
            Ty::Borrow(inner) => !share && self.fits_task(inner, false, seen),
            Ty::Heap(inner) | Ty::Failable(inner) | Ty::Array(inner, _) | Ty::Range(inner) => self.fits_task(inner, share, seen),
            Ty::Errorable(value, error) => self.fits_task(value, share, seen) && self.fits_task(error, share, seen),
            Ty::Tuple(items) => items.iter().all(|item| self.fits_task(item, share, seen)),
            Ty::Variant(name, _) => self.fits_task(&Ty::Named(name.clone(), Vec::new()), share, seen),
            Ty::Dynamic(options) => options.iter().all(|option| self.fits_task(option, share, seen)),
            Ty::Named(name, args) => {
                let which = if share { "Share" } else { "Send" };
                if let Some(asked) = self.marks.get(&(name.clone(), which.to_string())) {
                    return args.iter().enumerate().all(|(i, arg)| {
                        asked.get(i).is_none_or(|bounds| {
                            bounds.iter().all(|bound| match bound.as_str() {
                                "Send" => self.fits_task(arg, false, seen),
                                "Share" => self.fits_task(arg, true, seen),
                                _ => true,
                            })
                        })
                    });
                }
                // The one type that is changed through a `ref`.
                if name == "Cell" {
                    return !share && args.iter().all(|arg| self.fits_task(arg, false, seen));
                }
                if !seen.insert(format!("{ty} {share}")) {
                    return true;
                }
                if let Some(decl) = self.structs.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    let map = self.struct_map(decl, args);
                    decl.fields.iter().all(|f| self.fits_task(&subst(&self.lower(&f.ty, &tparams, None), &map), share, seen))
                } else if let Some(decl) = self.enums.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    let map: HashMap<String, Ty> = if args.len() == tparams.len() {
                        tparams.iter().cloned().zip(args.iter().cloned()).collect()
                    } else {
                        HashMap::new()
                    };
                    let mut payloads = decl.variants.iter().flat_map(|v| &v.payload);
                    payloads.all(|t| self.fits_task(&subst(&self.lower(t, &tparams, None), &map), share, seen))
                } else {
                    // A value of an interface: nothing says what is behind it.
                    false
                }
            }
            // Numbers, texts, and what is not known yet: a generic parameter is
            // checked where the routine is used.
            _ => true,
        }
    }

    /// `invoke work(1) in tasks`: starts the call of a routine as a task.
    fn invoke(&mut self, call: &'a Expr, group: Option<&'a Expr>, lives: &'a [Expr], span: Span) -> Ty {
        let kind = self.invoke_as.remove(&span).unwrap_or(InvokeKind::Handle);
        self.called_routine = None;
        self.called_params = None;
        self.called_lives = Vec::new();
        let ret = self.infer(call);
        // `invoke<progress> work()`: where the live values of the task are kept.
        let shown = std::mem::take(&mut self.called_lives);
        if !lives.is_empty() && lives.len() != shown.len() {
            let plural = if shown.len() == 1 { "" } else { "s" };
            self.err(format!("this routine has {} live value{plural}, but {} were named", shown.len(), lives.len()), call.span);
        }
        for (i, live) in lives.iter().enumerate() {
            self.keep_live = true;
            let found = self.infer(live);
            let Some(wanted) = shown.get(i) else { continue };
            let fits = matches!(strip(&found), Ty::Named(name, args) if name == "Live" && args.len() == 1 && assignable(&args[0], wanted) && assignable(wanted, &args[0]));
            if !fits && *strip(&found) != Ty::Unknown {
                self.err(format!("this live value is a `{wanted}`, so it is kept in a `live<{wanted}>`, not in a `{}`", strip(&found)), live.span);
            }
        }
        // A generic routine is checked here, where the types it is used with are known.
        if let Some((params, true)) = self.called_params.take() {
            for param in &params {
                self.task_fit(param, call.span);
            }
            if !self.fits_task(&ret, false, &mut HashSet::new()) {
                self.err(format!("the result of a routine goes to another task, and a `{ret}` cannot be sent to one"), call.span);
            }
        }
        match self.called_routine.take() {
            Some(true) => {}
            Some(false) => self.err("only a routine can be started as a task: write `routine` in front of the function", call.span),
            None => {
                if ret != Ty::Unknown {
                    self.err("`invoke` starts a routine that is named right there, as in `invoke work(1)`", call.span);
                }
            }
        }
        if let Some(group) = group {
            let found = self.infer(group);
            if !matches!(strip(&found), Ty::Unknown) && !matches!(strip(&found), Ty::Named(name, _) if name == "Group") {
                self.err(format!("a task is put into a `group`, and this is a `{}`", strip(&found)), group.span);
            }
        }
        if matches!(ret, Ty::Ref(_) | Ty::Borrow(_)) {
            self.err("a routine that hands back a reference cannot be started as a task: nothing says how long what it refers to is there", call.span);
        }
        self.invokes.insert(span, kind);
        match kind {
            InvokeKind::Place | InvokeKind::Sync => ret,
            InvokeKind::Discard => {
                if matches!(ret, Ty::Errorable(..)) {
                    self.err(
                        "this routine can fail, so its result must be taken: assign the `invoke` to a place, or `wait` for it",
                        call.span,
                    );
                }
                void()
            }
            InvokeKind::Handle => {
                if ret == void() || ret == Ty::Never {
                    self.err("this routine gives nothing back, so there is no result to wait for: start it with `invoke ...;`", call.span);
                    return Ty::Unknown;
                }
                Ty::Named("Task".to_string(), vec![ret])
            }
        }
    }

    /// A constructor whose generic arguments do not follow from its own arguments takes
    /// them from the type it is stored into: `Maybe<int> m = Maybe::Nothing;`.
    fn refine(&mut self, span: Span, expected: &Ty, actual: &Ty) {
        if settled(actual) {
            return;
        }
        // The declared type may wrap the value: `Maybe<int>? m = Maybe::Nothing;`.
        let mut candidates = vec![strip(expected)];
        while let Some(candidate) = candidates.pop() {
            let same_shape = match (actual, candidate) {
                (Ty::Named(name, _), Ty::Named(other, _)) => name == other,
                (Ty::Tuple(parts), Ty::Tuple(wanted)) => parts.len() == wanted.len(),
                (Ty::Heap(_), Ty::Heap(_)) => true,
                // `int32[3] xs = [1, 2, 3];`: the literal's elements take the declared type.
                (Ty::Array(_, len), Ty::Array(element, _) | Ty::Slice(element)) => {
                    self.types.insert(span, Ty::Array(element.clone(), *len));
                    return;
                }
                _ => false,
            };
            if same_shape {
                self.types.insert(span, candidate.clone());
                return;
            }
            match candidate {
                Ty::Failable(inner) => candidates.push(strip(inner)),
                Ty::Errorable(value, error) => {
                    candidates.push(strip(error));
                    candidates.push(strip(value));
                }
                _ => {}
            }
        }
    }

    /// For `heap<Shape>`, `ref Shape` and `borrow Shape`, where `Shape` is an
    /// interface: the interface.
    fn object_of(&self, ty: &Ty) -> Option<String> {
        let inner = match ty {
            Ty::Heap(inner) | Ty::Ref(inner) | Ty::Borrow(inner) => inner,
            _ => return None,
        };
        match &**inner {
            Ty::Named(name, args) if args.is_empty() && self.interfaces.contains_key(name.as_str()) => Some(name.clone()),
            _ => None,
        }
    }

    /// A character written out, like `'a'`, can stand where a whole number is wanted:
    /// it is then the number of the character. Whether the expression at `span` is
    /// such a literal and `ty` a whole-number type. A character that does not fit the
    /// type is reported; for the 8-bit types that is every character that is more
    /// than one byte in a text.
    fn char_as(&mut self, span: Span, ty: &Ty) -> bool {
        let Some(c) = self.char_literals.get(&span).copied() else { return false };
        // Next to a whole number that is written out: `'a' + 2`.
        if *strip(ty) == Ty::IntLit {
            return true;
        }
        let Ty::Prim(prim) = strip(ty) else { return false };
        let Some((signed, bits)) = int_bits(*prim) else { return false };
        let code = c as u64;
        if bits == 8 && code >= 128 {
            self.err(
                format!("`{c}` is not a single byte: in a text it takes {} bytes, so it does not fit a `{}`", c.len_utf8(), prim.as_str()),
                span,
            );
        } else if code >= 1u64 << (bits - signed as u16).min(63) {
            self.err(format!("`{c}` does not fit a `{}`", prim.as_str()), span);
        }
        true
    }

    fn coerce(&mut self, expected: &Ty, actual: &Ty, span: Span) {
        // A routine fits a plain function of the same parameters and result.
        if let (Ty::Function(..), Ty::Named(name, inside)) = (strip(expected), strip(actual)) {
            if name == "RoutineFn" && inside.len() == 1 {
                let function = inside[0].clone();
                return self.coerce(expected, &function, span);
            }
        }
        if *actual == Ty::Prim(PrimTy::Char) && self.char_as(span, expected) {
            return;
        }
        // A value of any type that implements an interface can be used where a value
        // of the interface is wanted: `heap<Circle>` as `heap<Shape>`, `ref circle` as
        // `ref Shape`.
        if let Some(interface) = self.object_of(expected) {
            let fits = match (expected, actual) {
                (Ty::Heap(_), Ty::Heap(held)) => Some(strip(held).clone()),
                (Ty::Ref(_), Ty::Ref(held) | Ty::Borrow(held)) | (Ty::Borrow(_), Ty::Borrow(held)) => Some(match strip(held) {
                    Ty::Heap(boxed) => strip(boxed).clone(),
                    other => other.clone(),
                }),
                _ => None,
            };
            if let Some(concrete) = fits {
                let is_interface = matches!(&concrete, Ty::Named(name, _) if self.interfaces.contains_key(name.as_str()));
                if !is_interface && !matches!(concrete, Ty::Unknown | Ty::Param(_)) {
                    if !self.implements(&concrete, &interface) {
                        self.err(format!("a `{concrete}` does not implement `{interface}`"), span);
                    }
                    return;
                }
            }
        }
        if assignable(expected, actual) {
            self.refine(span, expected, actual);
            // Using what a reference points at as a value copies it out. That is only
            // possible for a value that owns nothing; otherwise two owners would release it.
            let by_value = !matches!(expected, Ty::Ref(_) | Ty::Borrow(_));
            if by_value && matches!(actual, Ty::Ref(_) | Ty::Borrow(_)) {
                let value = strip(actual).clone();
                if self.copyable(&value, &mut HashSet::new()) {
                    self.needs_copy(&value);
                } else {
                    self.err(
                        format!("a `{value}` cannot be taken out of a reference, because it owns a resource: use `deep`, or pass the reference on"),
                        span,
                    );
                }
            }
            return;
        }
        let (e, a) = (strip(expected), strip(actual));
        let hint = if is_number(e) && is_number(a) {
            ": convert it with `as`"
        } else if *e == Ty::Named("String".into(), Vec::new()) && *a == Ty::Prim(PrimTy::Str) {
            ": make an owned string with `new String(...)`"
        } else if matches!(expected, Ty::Borrow(_)) && matches!(actual, Ty::Ref(_)) {
            ": a `ref` cannot be used to change the value"
        } else {
            ""
        };
        self.err(format!("expected `{expected}`, found `{actual}`{hint}"), span);
    }

    // ----- modes -----

    /// The variable a place starts from, if it is a variable: `a` in `a.b[0]`.
    fn root_local(&self, expr: &Expr) -> Option<(String, Local)> {
        match &expr.kind {
            ExprKind::SelfValue => self.local("self").map(|l| ("self".to_string(), l.clone())),
            ExprKind::Path(segments) if segments.len() == 1 => {
                let name = &segments[0].name;
                self.local(name).map(|l| (name.clone(), l.clone()))
            }
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } | ExprKind::Index { recv, .. } => {
                self.root_local(recv)
            }
            ExprKind::Mode { expr, .. } => self.root_local(expr),
            _ => None,
        }
    }

    /// Whether `ty` can be duplicated bit by bit: it must own no resource.
    fn copyable(&self, ty: &Ty, seen: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Named(name, _) | Ty::Variant(name, _) => {
                if self.impls.contains(&(name.clone(), "Drop".to_string())) {
                    return false;
                }
                if !seen.insert(name.clone()) {
                    return true;
                }
                if let Some(decl) = self.structs.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    decl.fields.iter().all(|f| self.copyable(&self.lower(&f.ty, &tparams, None), seen))
                } else if let Some(decl) = self.enums.get(name.as_str()) {
                    let tparams = type_param_names(&decl.generics);
                    let mut payloads = decl.variants.iter().flat_map(|v| &v.payload);
                    payloads.all(|t| self.copyable(&self.lower(t, &tparams, None), seen))
                } else {
                    // `String`, `List` and `Error` own memory.
                    false
                }
            }
            Ty::Heap(_) | Ty::Borrow(_) => false,
            Ty::Failable(inner) | Ty::Array(inner, _) => self.copyable(inner, seen),
            Ty::Errorable(value, error) => self.copyable(value, seen) && self.copyable(error, seen),
            Ty::Tuple(items) => items.iter().all(|item| self.copyable(item, seen)),
            // A generic parameter is checked when the function is used with a real type.
            _ => true,
        }
    }

    /// Whether a value of this type can be copied whatever the generic parameters in it
    /// stand for. A value of a generic type may own something, so where the code does
    /// not say `copy`, it is moved.
    fn plainly_copyable(&self, ty: &Ty) -> bool {
        let mut params = Vec::new();
        params_in(ty, &mut params);
        params.is_empty() && self.copyable(ty, &mut HashSet::new())
    }

    fn deep_copyable(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Named(name, _) | Ty::Variant(name, _) => {
                let user_type = self.structs.contains_key(name.as_str()) || self.enums.contains_key(name.as_str());
                !user_type || self.impls.contains(&(name.clone(), "Deepcopy".to_string()))
            }
            Ty::Param(name) => self.bounds.get(name).is_some_and(|b| b.iter().any(|i| i == "Deepcopy")),
            Ty::Ptr(_) | Ty::Borrow(_) => false,
            Ty::Failable(inner) | Ty::Array(inner, _) | Ty::Heap(inner) => self.deep_copyable(inner),
            Ty::Errorable(value, error) => self.deep_copyable(value) && self.deep_copyable(error),
            Ty::Tuple(items) => items.iter().all(|item| self.deep_copyable(item)),
            _ => true,
        }
    }

    /// The type of `mode place`, with the checks each mode needs.
    fn apply_mode(&mut self, mode: Mode, place: &Expr, ty: Ty, span: Span) -> Ty {
        let value = strip(&ty).clone();
        match mode {
            Mode::Ref => Ty::Ref(Box::new(value)),
            Mode::Borrow => {
                if let Some((name, local)) = self.root_local(place) {
                    if matches!(local.ty, Ty::Ref(_)) {
                        self.err(format!("`{name}` is a `ref`, so it cannot be borrowed for changing"), span);
                    } else if !local.mutable && !matches!(local.ty, Ty::Borrow(_)) {
                        self.err(format!("cannot borrow `{name}`: it is not declared `mut`"), span);
                    }
                }
                Ty::Borrow(Box::new(value))
            }
            Mode::Copy => {
                if !self.copyable(&value, &mut HashSet::new()) {
                    self.err(
                        format!("a `{value}` owns a resource and cannot be copied: use `deep`, `move` or `ref`"),
                        span,
                    );
                }
                self.needs_copy(&value);
                value
            }
            Mode::Deep => {
                if !self.deep_copyable(&value) {
                    self.err(
                        format!("a `{value}` cannot be deep-copied: it does not implement `Deepcopy`"),
                        span,
                    );
                }
                value
            }
            Mode::Move => {
                if self.plainly_copyable(&value) {
                    self.copy_moves.insert(span);
                }
                ty
            }
        }
    }

    // ----- expressions -----

    fn infer(&mut self, expr: &'a Expr) -> Ty {
        let keep_live = std::mem::replace(&mut self.keep_live, false);
        let mut ty = self.infer_inner(expr);
        self.types.insert(expr.span, ty.clone());
        // Remember which variables and parts of them can simply be copied. Used as the
        // value of a block or a `return`, such a one stays; any other is moved.
        let is_place = matches!(
            expr.kind,
            ExprKind::Path(_) | ExprKind::SelfValue | ExprKind::Field { .. } | ExprKind::TupleField { .. } | ExprKind::Index { .. }
        );
        // A `live<T>` is read like a `T`: what is used is a copy of its value.
        // Not `self`: inside its own methods a `live<T>` is the thing itself.
        if is_place && !keep_live && !matches!(expr.kind, ExprKind::SelfValue) {
            let shown = match strip(&ty) {
                Ty::Named(name, args) if name == "Live" && args.len() == 1 => Some(args[0].clone()),
                _ => None,
            };
            if let Some(shown) = shown {
                self.live_reads.insert(expr.span);
                self.copy_moves.insert(expr.span);
                ty = shown;
            }
        }
        if is_place && self.plainly_copyable(strip(&ty)) {
            self.copy_moves.insert(expr.span);
        }
        // A `mode` block gives this variable a mode that was not written out.
        match self.block_modes.get(&expr.span) {
            Some(mode) if !matches!(expr.kind, ExprKind::Mode { .. }) => self.apply_mode(*mode, expr, ty, expr.span),
            _ => ty,
        }
    }

    fn infer_inner(&mut self, expr: &'a Expr) -> Ty {
        match &expr.kind {
            ExprKind::Int(_) => Ty::IntLit,
            ExprKind::Float(_) => Ty::FloatLit,
            ExprKind::Str(_) => Ty::Prim(PrimTy::Str),
            ExprKind::Char(c) => {
                self.char_literals.insert(expr.span, *c);
                Ty::Prim(PrimTy::Char)
            }
            ExprKind::Bool(_) => bool_ty(),
            ExprKind::None => Ty::NoneLit,
            ExprKind::SelfValue => self.local("self").map_or(Ty::Unknown, |l| l.ty.clone()),
            ExprKind::Path(segments) => self.path_value(segments, expr.span),
            ExprKind::New { ty, args } => self.new_value(ty, args, expr.span),
            ExprKind::Init { ty, fields } => self.init(ty, fields),
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Path(segments) => self.call_path(segments, args, expr.span),
                _ => {
                    let callee_ty = self.infer(callee);
                    self.call_value(&callee_ty, args, expr.span)
                }
            },
            ExprKind::MethodCall { recv, name, args } => self.method_call(recv, name, args, expr.span),
            ExprKind::Field { recv, name } => {
                let recv_ty = self.infer(recv);
                self.field(&recv_ty, name, expr.span)
            }
            ExprKind::TupleField { recv, index } => {
                let recv_ty = self.infer(recv);
                match strip(&recv_ty) {
                    Ty::Tuple(items) => match items.get(*index as usize) {
                        Some(item) => item.clone(),
                        None => {
                            self.err(format!("this tuple has only {} parts", items.len()), expr.span);
                            Ty::Unknown
                        }
                    },
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        let msg = format!("`.{index}` reads a part of a tuple, but this is a `{other}`");
                        self.err(msg, expr.span);
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Index { recv, index } => {
                let recv_ty = self.infer(recv);
                let index_ty = self.infer(index);
                self.index(&recv_ty, &index_ty, expr.span, index.span)
            }
            ExprKind::Try(inner) => {
                let inner_ty = self.infer(inner);
                // `x?` takes the value out of `x`, unless it can simply be copied.
                if self.plainly_copyable(strip(&inner_ty)) {
                    self.copy_moves.insert(expr.span);
                }
                self.try_value(&inner_ty, expr.span)
            }
            ExprKind::Cast { expr: inner, ty } => {
                let from = self.infer(inner);
                let to = self.lower_here(ty);
                // `(ref place) as ptr<T>` is the address of the place.
                let address = matches!(to, Ty::Ptr(_)) && matches!(inner.kind, ExprKind::Mode { mode: Mode::Ref | Mode::Borrow, .. });
                if !address {
                    self.cast(strip(&from), &to, expr.span);
                }
                to
            }
            ExprKind::Mode { mode, expr: inner } => {
                // `ref progress` is the `live<T>` itself.
                self.keep_live = matches!(mode, Mode::Ref | Mode::Borrow);
                let ty = self.infer(inner);
                self.apply_mode(*mode, inner, ty, expr.span)
            }
            ExprKind::Heap(inner) => {
                let ty = self.infer(inner);
                Ty::Heap(Box::new(strip(&ty).clone()))
            }
            ExprKind::Unary { op, expr: inner } => {
                let ty = self.infer(inner);
                self.unary(*op, &ty, expr.span)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let mut left = self.infer(lhs);
                let mut right = self.infer(rhs);
                // `b == 'a'`, `b - '0'`: next to a whole number, a character written out
                // is the number of that character.
                if self.char_as(lhs.span, &right) {
                    left = strip(&right).clone();
                } else if self.char_as(rhs.span, &left) {
                    right = strip(&left).clone();
                }
                self.binary(*op, &left, &right, expr.span)
            }
            ExprKind::Assign { op, target, value } => {
                let target_ty = self.infer(target);
                // `total = invoke work();`: the result goes to `total` when the task is done.
                if matches!(value.kind, ExprKind::Invoke { .. }) && op.is_none() && !is_task(strip(&target_ty)) {
                    self.invoke_as.insert(value.span, InvokeKind::Place);
                }
                let value_ty = self.infer(value);
                self.check_assignable(target);
                let wanted = strip(&target_ty).clone();
                match op {
                    None => self.coerce(&wanted, &value_ty, value.span),
                    Some(op) => {
                        let result = self.binary(*op, &wanted, &value_ty, expr.span);
                        self.coerce(&wanted, &result, value.span);
                    }
                }
                void()
            }
            ExprKind::Range { lo, hi } => {
                let lo_ty = self.infer(lo);
                let hi_ty = self.infer(hi);
                for (ty, span) in [(&lo_ty, lo.span), (&hi_ty, hi.span)] {
                    if !is_int(strip(ty)) && *strip(ty) != Ty::Unknown {
                        self.err(format!("a range needs whole numbers, found `{ty}`"), span);
                        return Ty::Range(Box::new(Ty::Unknown));
                    }
                }
                Ty::Range(Box::new(self.numeric(BinOp::Add, &lo_ty, &hi_ty, expr.span)))
            }
            ExprKind::Tuple(items) => Ty::Tuple(items.iter().map(|item| self.infer(item)).collect()),
            ExprKind::Array(items) => {
                let mut element = Ty::Unknown;
                for item in items {
                    let ty = self.infer(item);
                    match unify(&element, &ty) {
                        Some(common) => element = common,
                        None => self.err(
                            format!("every element must have the same type: expected `{element}`, found `{ty}`"),
                            item.span,
                        ),
                    }
                }
                Ty::Array(Box::new(element), items.len() as u64)
            }
            ExprKind::Repeat { value, count } => {
                let element = self.infer(value);
                let places = match count.kind {
                    ExprKind::Int(places) => places,
                    _ => 0,
                };
                // The value is copied into every place.
                let held = strip(&element).clone();
                if places != 1 && !self.copyable(&held, &mut HashSet::new()) {
                    self.err(
                        format!("a `{held}` owns a resource, so it cannot be copied into every place of the array"),
                        value.span,
                    );
                }
                self.needs_copy(&held);
                Ty::Array(Box::new(held), places)
            }
            ExprKind::Block(block) | ExprKind::ModeBlock { body: block, .. } => self.block(block),
            ExprKind::Unsafe(block) => {
                self.unsafe_depth += 1;
                let ty = self.block(block);
                self.unsafe_depth -= 1;
                ty
            }
            ExprKind::If { cond, then, els } => {
                let cond_ty = self.infer(cond);
                self.coerce(&bool_ty(), &cond_ty, cond.span);
                let then_ty = self.block(then);
                match els {
                    // Branches of different types are fine as long as the value is not used.
                    Some(els) => {
                        let else_ty = self.infer(els);
                        unify(&then_ty, &else_ty).unwrap_or_else(void)
                    }
                    None => void(),
                }
            }
            ExprKind::While { cond, body } => {
                let cond_ty = self.infer(cond);
                self.coerce(&bool_ty(), &cond_ty, cond.span);
                self.block(body);
                void()
            }
            ExprKind::For { mutable, ty, var, iter, body } => {
                let declared = self.lower_here(ty);
                let iter_ty = self.infer(iter);
                let looped = match strip(&iter_ty) {
                    Ty::Range(inner) => Some((**inner).clone()),
                    Ty::Ptr(_) | Ty::Prim(_) | Ty::Param(_) => None,
                    _ => self.element_of(&iter_ty, iter.span),
                };
                // A loop counts through its collection, so `at` must take a whole number by
                // value. A map takes a key by reference, even when the key is a number.
                let counted = self.at_index.take().is_none_or(|index| is_int(&index));
                let looped = looped.filter(|_| counted);
                let element = match looped {
                    Some(element) => element,
                    // Anything with a `next` method hands out its values one by one.
                    None => match self.iterated(&iter_ty, iter.span) {
                        Some(element) => {
                            self.iterations.insert(iter.span);
                            element
                        }
                        None => {
                            let msg = format!(
                                "a `for` loop needs a range, an array, a list, or something with a `next` method, found `{}`",
                                strip(&iter_ty)
                            );
                            self.err(msg, iter.span);
                            Ty::Unknown
                        }
                    },
                };
                self.coerce(&declared, &element, iter.span);
                self.scopes.push(HashMap::new());
                self.declare(var, declared, *mutable);
                self.block(body);
                self.scopes.pop();
                void()
            }
            ExprKind::Switch { subject, arms } => self.switch(subject, arms, expr.span),
            ExprKind::Invoke { call, group, lives } => self.invoke(call, group.as_deref(), lives, expr.span),
            ExprKind::Wait(inner) => {
                // `wait invoke work()` starts the task and waits for it right away.
                if matches!(inner.kind, ExprKind::Invoke { .. }) {
                    self.invoke_as.insert(inner.span, InvokeKind::Sync);
                    return self.infer(inner);
                }
                let ty = self.infer(inner);
                match strip(&ty) {
                    Ty::Unknown => Ty::Unknown,
                    Ty::Named(name, _) if name == "Group" => void(),
                    Ty::Named(name, args) if name == "Task" && args.len() == 1 => {
                        if matches!(ty, Ty::Ref(_) | Ty::Borrow(_)) {
                            self.err("a handle is waited for once, by the one who owns it: this is a reference to one", inner.span);
                        }
                        args[0].clone()
                    }
                    other => {
                        self.err(format!("`wait` takes a group, the handle of a task or an `invoke`, not a `{other}`"), inner.span);
                        Ty::Unknown
                    }
                }
            }
            ExprKind::Return(value) => {
                let ty = match value {
                    Some(value) => self.infer(value),
                    None => void(),
                };
                // A function declared `copy T f(...)` hands back a copy of the place it
                // names, so the place keeps its value. That needs a `T` that can be copied.
                if let (true, Some(value)) = (self.ret_copy, value) {
                    let held = strip(&ty).clone();
                    if self.copyable(&held, &mut HashSet::new()) {
                        self.copy_moves.insert(value.span);
                        self.needs_copy(&held);
                    }
                }
                let wanted = self.ret.clone();
                self.coerce(&wanted, &ty, value.as_ref().map_or(expr.span, |v| v.span));
                Ty::Never
            }
            ExprKind::Break | ExprKind::Continue => Ty::Never,
            ExprKind::Closure(closure) => self.closure(closure),
            // Turned into the calls that build the text before this stage.
            ExprKind::Format(_) | ExprKind::FieldLoop { .. } => Ty::Unknown,
        }
    }

    /// Checks a closure and returns its type: a `function<...>`.
    fn closure(&mut self, closure: &'a Closure) -> Ty {
        let mut scope = HashMap::new();
        for capture in &closure.captures {
            let Some((mode, name)) = capture_of(capture) else { continue };
            let ty = self.infer(capture);
            // Inside, a captured variable is like a parameter passed with that mode.
            scope.insert(name.to_string(), Local { ty: with_mode(mode, strip(&ty).clone()), mutable: false });
        }
        let mut params = Vec::new();
        for param in &closure.params {
            let ParamKind::Named { ty, name } = &param.kind else { continue };
            let ty = with_mode(param.mode, self.lower_here(ty));
            self.type_bounds(&ty, param.span);
            self.param_mode(param.mode, &ty, param.span);
            scope.insert(name.clone(), Local { ty: ty.clone(), mutable: false });
            params.push(ty);
        }
        let ret = with_mode(closure.ret_mode, self.lower_here(&closure.ret));
        self.type_bounds(&ret, closure.ret.span);

        let outer_scopes = std::mem::replace(&mut self.scopes, vec![scope]);
        let outer_ret = std::mem::replace(&mut self.ret, ret.clone());
        let outer_copy = std::mem::replace(&mut self.ret_copy, closure.ret_mode == Mode::Copy);
        let outer_unsafe = std::mem::replace(&mut self.unsafe_depth, 0);
        let end = self.block(&closure.body);
        let wanted = strip(&ret).clone();
        if end != Ty::Never && wanted != void() && wanted != Ty::Unknown {
            let body = closure.body.span;
            self.err(
                format!("this closure must end with `return`: it has to hand back a `{wanted}`"),
                Span { start: body.end.saturating_sub(1), end: body.end },
            );
        }
        self.unsafe_depth = outer_unsafe;
        self.ret = outer_ret;
        self.ret_copy = outer_copy;
        self.scopes = outer_scopes;
        Ty::Function(params, Box::new(ret))
    }

    fn path_value(&mut self, segments: &'a [PathSegment], span: Span) -> Ty {
        let first = segments[0].name.as_str();
        if segments.len() == 1 {
            if let Some(local) = self.local(first) {
                let ty = local.ty.clone();
                // A module-level variable that is not `mut` is one value for all tasks.
                let global = !self.scopes.iter().any(|scope| scope.contains_key(first));
                let unshared = global
                    && !local.mutable
                    && !self.trusted_globals.contains(first)
                    && !self.fits_task(&ty, true, &mut HashSet::new());
                if unshared && self.in_routine {
                    self.err(
                        format!("the module-level variable `{first}` is a `{ty}`, which cannot be shared between tasks, so a routine cannot use it"),
                        span,
                    );
                } else if unshared {
                    // A routine may get here through a call.
                    let uses = self.reach_uses.entry(self.current_fn).or_default();
                    if !uses.iter().any(|(name, _)| name == first) {
                        uses.push((first.to_string(), ty.clone()));
                    }
                }
                return ty;
            }
            // The name of a function, without a call, is that function as a value.
            let Some(info) = self.fns.get(first).cloned() else { return Ty::Unknown };
            let sig = self.sig(&info, None);
            if !sig.tparams.is_empty() {
                self.err(format!("`{first}` is generic, so it cannot be used as a value: wrap it in a function for one type"), span);
                return Ty::Unknown;
            }
            if sig.is_extern {
                self.err(format!("`{first}` is `extern`, so it cannot be used as a value: wrap it in a function"), span);
                return Ty::Unknown;
            }
            let function = Ty::Function(sig.params, Box::new(sig.ret));
            // A routine as a value keeps that it is one.
            if sig.routine {
                return Ty::Named("RoutineFn".to_string(), vec![function]);
            }
            return function;
        }
        // `Enum::Variant` without a payload.
        let name = self.type_name(first);
        if let Some(decl) = self.enums.get(name.as_str()) {
            if decl.variants.iter().any(|v| v.name == segments[1].name) {
                let args = self.explicit_args(&segments[0], decl.generics.as_slice());
                return Ty::Named(name, args);
            }
        }
        if name == "Error" {
            return Ty::Named(name, Vec::new());
        }
        Ty::Unknown
    }

    /// Resolves `Self` to the name of the type being extended.
    fn type_name(&self, name: &str) -> String {
        match (name, self.self_ty.as_ref().and_then(key_of)) {
            ("Self", Some(key)) => key,
            _ => name.to_string(),
        }
    }

    /// The generic arguments written on a path segment, or unknown ones.
    fn explicit_args(&self, segment: &PathSegment, generics: &[GenericParam]) -> Vec<Ty> {
        let wanted = type_param_names(generics).len();
        let given: Vec<Ty> = segment
            .generics
            .iter()
            .filter(|g| !matches!(g.kind, TypeKind::Lifetime(_)))
            .map(|g| self.lower_here(g))
            .collect();
        if given.len() == wanted { given } else { vec![Ty::Unknown; wanted] }
    }

    /// Calls a function value: checks the arguments against its type.
    fn call_value(&mut self, callee: &Ty, args: &'a [Expr], span: Span) -> Ty {
        // A routine that is kept as a value is called like the function it is.
        if let Ty::Named(name, inside) = strip(callee) {
            if name == "RoutineFn" && inside.len() == 1 {
                let function = inside[0].clone();
                let ret = self.call_value(&function, args, span);
                self.called_routine = Some(true);
                return ret;
            }
        }
        // A closure made with `heap` is called like any other function.
        let callee = match strip(callee) {
            Ty::Heap(inner) => strip(inner).clone(),
            other => other.clone(),
        };
        let (params, ret) = match &callee {
            Ty::Function(params, ret) => (params.clone(), (**ret).clone()),
            other => {
                if *other != Ty::Unknown {
                    let msg = format!("a `{other}` is not a function, so it cannot be called");
                    self.err(msg, span);
                }
                for arg in args {
                    self.infer(arg);
                }
                return Ty::Unknown;
            }
        };
        if args.len() != params.len() {
            let plural = if params.len() == 1 { "" } else { "s" };
            self.err(format!("this function takes {} argument{plural}, but {} were given", params.len(), args.len()), span);
        }
        for (i, arg) in args.iter().enumerate() {
            let actual = self.infer(arg);
            if let Some(param) = params.get(i) {
                self.coerce(param, &actual, arg.span);
            }
        }
        ret
    }

    /// Checks the arguments of a call against a signature and returns the result type.
    fn call(&mut self, sig: &Sig, mut map: HashMap<String, Ty>, args: &'a [Expr], what: &str, span: Span) -> Ty {
        for name in &sig.tparams {
            map.entry(name.clone()).or_insert(Ty::Unknown);
        }
        if sig.is_extern && self.unsafe_depth == 0 {
            self.err(format!("{what} is declared `extern`: calling it needs an `unsafe` block"), span);
        }
        if args.len() != sig.params.len() && !(sig.variadic && args.len() > sig.params.len()) {
            let n = sig.params.len();
            let plural = if n == 1 { "" } else { "s" };
            self.err(format!("{what} takes {n} argument{plural}, but {} were given", args.len()), span);
        }
        for (i, arg) in args.iter().enumerate() {
            let actual = self.infer(arg);
            // What a C function takes after its declared parameters: numbers and pointers.
            if sig.variadic && i >= sig.params.len() {
                let value = strip(&actual);
                if !is_number(value) && !matches!(value, Ty::Ptr(_) | Ty::Prim(PrimTy::Bool | PrimTy::Char) | Ty::Unknown) {
                    self.err(format!("only numbers and `ptr` values can be passed here, not a `{value}`"), arg.span);
                }
            }
            if let Some(param) = sig.params.get(i) {
                bind(param, &actual, &mut map);
                let expected = subst(param, &map);
                self.coerce(&expected, &actual, arg.span);
            }
        }
        // In the order of their names, so that the messages come in the same order every time.
        let mut bounded: Vec<(&String, &Vec<String>)> = sig.bounds.iter().collect();
        bounded.sort();
        for (param, interfaces) in bounded {
            let Some(arg) = map.get(param) else { continue };
            for interface in interfaces {
                if !self.implements(arg, interface) {
                    let arg = concrete(arg);
                    let hint = match &arg {
                        Ty::Param(name) => format!(": add the bound `{name}: {interface}`"),
                        _ => String::new(),
                    };
                    self.err(
                        format!("{what} needs `{param}` to implement `{interface}`, but `{arg}` does not{hint}"),
                        span,
                    );
                }
            }
        }
        if !sig.tparams.is_empty() {
            self.call_maps.insert(span, map.clone());
            self.calls.push(CallRecord {
                caller: self.current_fn,
                callee: sig.id,
                map: map.clone(),
                what: what.to_string(),
                span,
            });
        }
        // For an `invoke`: what was called. Set last, after the arguments, which may
        // be calls themselves.
        self.reach_calls.entry(self.current_fn).or_default().push((sig.id, what.to_string()));
        self.called_routine = Some(sig.routine && !sig.is_extern);
        self.called_lives = sig.lives.iter().map(|live| subst(live, &map)).collect();
        self.called_params = Some((sig.params.iter().map(|param| subst(param, &map)).collect(), !sig.tparams.is_empty()));
        subst(&sig.ret, &map)
    }

    /// `name(...)`, `Type::name(...)` or `Enum::Variant(...)`.
    fn call_path(&mut self, segments: &'a [PathSegment], args: &'a [Expr], span: Span) -> Ty {
        let first = segments[0].name.as_str();
        if segments.len() == 1 {
            // A variable that holds a function.
            if let Some(local) = self.local(first) {
                let ty = local.ty.clone();
                return self.call_value(&ty, args, span);
            }
            let Some(info) = self.fns.get(first).cloned() else {
                for arg in args {
                    self.infer(arg);
                }
                return Ty::Unknown;
            };
            let sig = self.sig(&info, None);
            let mut map = HashMap::new();
            // `max::<int>(...)` names the generic arguments.
            let own = &sig.tparams[sig.tparams.len() - sig.own..];
            if segments[0].generics.len() == own.len() {
                for (name, arg) in own.iter().zip(&segments[0].generics) {
                    map.insert(name.clone(), self.lower_here(arg));
                }
            }
            return self.call(&sig, map, args, &format!("`{first}`"), span);
        }

        let name = self.type_name(first);
        let member = segments[1].name.as_str();
        if let Some(decl) = self.enums.get(name.as_str()).copied() {
            if let Some(variant) = decl.variants.iter().find(|v| v.name == member) {
                let tparams = type_param_names(&decl.generics);
                let mut map: HashMap<String, Ty> = tparams
                    .iter()
                    .cloned()
                    .zip(self.explicit_args(&segments[0], &decl.generics))
                    .collect();
                for (payload, arg) in variant.payload.iter().zip(args) {
                    let expected = self.lower(payload, &tparams, None);
                    let actual = self.infer(arg);
                    bind(&expected, &actual, &mut map);
                    let expected = subst(&expected, &map);
                    self.coerce(&expected, &actual, arg.span);
                }
                return Ty::Named(name, tparams.iter().map(|t| map[t].clone()).collect());
            }
        }

        let method = self.methods.get(&name).and_then(|m| m.iter().find(|f| f.decl.name == member)).cloned();
        let Some(info) = method else {
            for arg in args {
                self.infer(arg);
            }
            return Ty::Unknown;
        };
        if self.method_hidden(info.decl) {
            self.err(format!("`{name}::{member}` is private to its file: declare it `public` to use it here"), span);
        }
        let mut sig = self.sig(&info, None);
        let mut map = HashMap::new();
        if let Some(owner) = &info.owner {
            for name in &owner.generics {
                map.insert(name.clone(), Ty::Unknown);
            }
            // `List<int>::name(...)` fixes the type's own generic arguments.
            let written = Ty::Named(name.clone(), segments[0].generics.iter().map(|g| self.lower_here(g)).collect());
            bind(&owner.self_ty, &written, &mut map);
            // Called as `Type::method(receiver, ...)`, the receiver is an ordinary argument.
            if let Some(mode) = sig.self_mode {
                sig.params.insert(0, with_mode(mode, owner.self_ty.clone()));
            }
        }
        self.call(&sig, map, args, &format!("`{name}::{member}`"), span)
    }

    fn new_value(&mut self, ty: &'a Type, args: &'a [Expr], span: Span) -> Ty {
        let made = self.lower_here(ty);
        let Ty::Named(name, type_args) = &made else {
            for arg in args {
                self.infer(arg);
            }
            return made;
        };

        // A custom constructor decides the result type, which may be `T!`.
        let custom = self.methods.get(name).and_then(|m| m.iter().find(|f| f.decl.name == "new")).cloned();
        if let Some(info) = custom {
            if self.method_hidden(info.decl) {
                self.err(format!("the constructor of `{name}` is private to its file: declare it `public` to use it here"), span);
            }
            let sig = self.sig(&info, None);
            let mut map = HashMap::new();
            if let Some(owner) = &info.owner {
                for generic in &owner.generics {
                    map.insert(generic.clone(), Ty::Unknown);
                }
                bind(&owner.self_ty, &made, &mut map);
            }
            return self.call(&sig, map, args, &format!("the constructor of `{name}`"), span);
        }

        if let Some(decl) = self.structs.get(name.as_str()).copied() {
            let elsewhere = decl.fields.first().is_some_and(|f| file_index(self.file_starts, f.span) != self.current_file);
            if elsewhere && decl.fields.iter().any(|f| !f.public) {
                self.err(
                    format!("`{name}` has private fields, so only its own file can make one with `new`: give it a constructor or make its fields `public`"),
                    span,
                );
            }
            let tparams = type_param_names(&decl.generics);
            let mut map: HashMap<String, Ty> = tparams.iter().map(|t| (t.clone(), Ty::Unknown)).collect();
            if type_args.len() == tparams.len() {
                map = tparams.iter().cloned().zip(type_args.iter().cloned()).collect();
            }
            for (field, arg) in decl.fields.iter().zip(args) {
                let expected = self.lower(&field.ty, &tparams, None);
                let actual = self.infer(arg);
                bind(&expected, &actual, &mut map);
                let expected = subst(&expected, &map);
                self.coerce(&expected, &actual, arg.span);
            }
            return Ty::Named(name.clone(), tparams.iter().map(|t| map[t].clone()).collect());
        }

        for arg in args {
            self.infer(arg);
        }
        made
    }

    fn init(&mut self, ty: &'a Type, fields: &'a [FieldInit]) -> Ty {
        let made = self.lower_here(ty);
        let decl = match &made {
            Ty::Named(name, _) => self.structs.get(name.as_str()).copied(),
            _ => None,
        };
        let map = match (&made, decl) {
            (Ty::Named(_, args), Some(decl)) => self.struct_map(decl, args),
            _ => HashMap::new(),
        };
        for field in fields {
            let actual = self.infer(&field.value);
            let Some(decl) = decl else { continue };
            if let Some(declared) = decl.fields.iter().find(|f| f.name == field.name) {
                let tparams = type_param_names(&decl.generics);
                let expected = subst(&self.lower(&declared.ty, &tparams, None), &map);
                self.coerce(&expected, &actual, field.value.span);
            }
        }
        made
    }

    /// Maps the generic parameters of a `type` to the arguments it is used with.
    fn struct_map(&self, decl: &TypeDecl, args: &[Ty]) -> HashMap<String, Ty> {
        let tparams = type_param_names(&decl.generics);
        if args.len() == tparams.len() {
            tparams.into_iter().zip(args.iter().cloned()).collect()
        } else {
            tparams.into_iter().map(|t| (t, Ty::Unknown)).collect()
        }
    }

    fn field(&mut self, recv: &Ty, name: &str, span: Span) -> Ty {
        match strip(recv) {
            Ty::Named(type_name, args) => {
                let Some(decl) = self.structs.get(type_name.as_str()).copied() else {
                    if self.enums.contains_key(type_name.as_str()) {
                        self.err(
                            format!("`{type_name}` is an enum and has no fields: use `switch by` to look inside"),
                            span,
                        );
                    }
                    return Ty::Unknown;
                };
                match decl.fields.iter().find(|f| f.name == name) {
                    Some(field) => {
                        if !field.public && file_index(self.file_starts, field.span) != self.current_file {
                            self.err(
                                format!("the field `{name}` of `{type_name}` is private to its file: declare it `public` to use it here"),
                                span,
                            );
                        }
                        let tparams = type_param_names(&decl.generics);
                        subst(&self.lower(&field.ty, &tparams, None), &self.struct_map(decl, args))
                    }
                    None => {
                        self.err(format!("`{type_name}` has no field named `{name}`"), span);
                        Ty::Unknown
                    }
                }
            }
            Ty::Unknown | Ty::Param(_) => Ty::Unknown,
            // A `heap<T>` is used like the `T` it holds.
            Ty::Heap(inner) => {
                let inner = (**inner).clone();
                self.field(&inner, name, span)
            }
            other => {
                let msg = format!("a `{other}` has no fields");
                self.err(msg, span);
                Ty::Unknown
            }
        }
    }

    /// The type of the elements of something that can be indexed: an array, a slice, a
    /// `ptr`, or a type with an `at` method. `None` if `ty` cannot be indexed.
    fn element_of(&mut self, ty: &Ty, span: Span) -> Option<Ty> {
        self.at_index = None;
        match strip(ty).clone() {
            Ty::Array(inner, _) | Ty::Slice(inner) | Ty::Ptr(inner) => Some(*inner),
            Ty::Unknown | Ty::Param(_) | Ty::Prim(PrimTy::Str) => Some(Ty::Unknown),
            Ty::Named(name, args) => {
                // `value[i]` on a `type` calls its `at` method.
                let has_at = self.methods.get(&name).is_some_and(|m| m.iter().any(|f| f.decl.name == "at"));
                if has_at {
                    if let Method::Found(sig, mut map) = self.find_method(ty, "at", span) {
                        for param in &sig.tparams {
                            map.entry(param.clone()).or_insert(Ty::Unknown);
                        }
                        self.at_index = sig.params.first().map(|param| subst(param, &map));
                        return Some(strip(&subst(&sig.ret, &map)).clone());
                    }
                }
                if name == "List" {
                    return Some(args.first().cloned().unwrap_or(Ty::Unknown));
                }
                let declared = self.structs.contains_key(name.as_str()) || self.enums.contains_key(name.as_str());
                if declared { None } else { Some(Ty::Unknown) }
            }
            _ => None,
        }
    }

    /// What a `for` loop gets from something that has a method
    /// `T? next(borrow self)`: the `T`. `None` if `ty` has no such method.
    fn iterated(&mut self, ty: &Ty, span: Span) -> Option<Ty> {
        let value = match strip(ty) {
            Ty::Heap(inner) => strip(inner).clone(),
            other => other.clone(),
        };
        let key = key_of(&value)?;
        if !self.methods.get(&key).is_some_and(|m| m.iter().any(|f| f.decl.name == "next")) {
            return None;
        }
        let Method::Found(sig, mut map) = self.find_method(ty, "next", span) else { return None };
        for param in &sig.tparams {
            map.entry(param.clone()).or_insert(Ty::Unknown);
        }
        if sig.self_mode != Some(Mode::Borrow) || !sig.params.is_empty() {
            return None;
        }
        let Ty::Failable(element) = strip(&subst(&sig.ret, &map)).clone() else { return None };
        // Taking a value out changes the thing that hands them out.
        if matches!(ty, Ty::Ref(_)) {
            self.err("a loop takes the values out of this one by one, which changes it: write `borrow` instead of `ref`", span);
        }
        Some(*element)
    }

    /// Whether a place is reached through a raw pointer, which the compiler does not track.
    fn through_ptr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Unary { op: UnOp::Deref, .. } => true,
            ExprKind::Index { recv, .. } => {
                matches!(self.types.get(&recv.span).map(strip), Some(Ty::Ptr(_))) || self.through_ptr(recv)
            }
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => self.through_ptr(recv),
            _ => false,
        }
    }

    fn index(&mut self, recv: &Ty, index: &Ty, span: Span, index_span: Span) -> Ty {
        let index = strip(index);
        // Text: one byte, or a part of the text.
        if *strip(recv) == Ty::Prim(PrimTy::Str) {
            return match index {
                Ty::Range(_) => Ty::Prim(PrimTy::Str),
                Ty::Unknown => Ty::Unknown,
                other if is_int(other) => Ty::Prim(PrimTy::Uint8),
                other => {
                    let msg = format!("an index must be a whole number or a range, found `{other}`");
                    self.err(msg, index_span);
                    Ty::Unknown
                }
            };
        }
        let Some(element) = self.element_of(recv, span) else {
            let msg = format!("a `{}` cannot be indexed", strip(recv));
            self.err(msg, span);
            return Ty::Unknown;
        };
        if matches!(strip(recv), Ty::Ptr(_)) && self.unsafe_depth == 0 {
            self.err("indexing a `ptr` needs an `unsafe` block", span);
        }
        // A type whose `at` takes something other than a whole number, like a map.
        if let Some(key) = self.at_index.take() {
            if !is_int(strip(&key)) {
                self.coerce(&key, index, index_span);
                return element;
            }
        }
        match index {
            Ty::Range(_) => Ty::Slice(Box::new(element)),
            Ty::Unknown => element,
            other if is_int(other) => element,
            other => {
                let msg = format!("an index must be a whole number, found `{other}`");
                self.err(msg, index_span);
                element
            }
        }
    }

    fn try_value(&mut self, inner: &Ty, span: Span) -> Ty {
        let ret = strip(&self.ret).clone();
        match strip(inner) {
            Ty::Failable(value) => {
                if !matches!(ret, Ty::Failable(_) | Ty::Unknown) {
                    self.err(
                        format!("`?` hands an empty value to the caller, so this function must return a `T?`, not `{ret}`"),
                        span,
                    );
                }
                (**value).clone()
            }
            Ty::Errorable(value, error) => {
                match &ret {
                    Ty::Errorable(_, wanted) => {
                        if !assignable(wanted, error) && !self.converts(wanted, error) {
                            self.err(
                                format!(
                                    "`?` cannot turn a `{error}` into a `{wanted}`: add `extend {wanted} with From<{error}>`"
                                ),
                                span,
                            );
                        }
                    }
                    Ty::Unknown => {}
                    other => self.err(
                        format!("`?` hands the error to the caller, so this function must return a `T!`, not `{other}`"),
                        span,
                    ),
                }
                (**value).clone()
            }
            Ty::Unknown => Ty::Unknown,
            other => {
                let msg = format!("`?` needs a value that can fail (`T?` or `T!`), found `{other}`");
                self.err(msg, span);
                Ty::Unknown
            }
        }
    }

    /// Whether `extend target with From<source>` exists.
    fn converts(&self, target: &Ty, source: &Ty) -> bool {
        let Some(key) = key_of(target) else { return false };
        self.from_impls.iter().any(|(k, s)| *k == key && assignable(s, source))
    }

    fn cast(&mut self, from: &Ty, to: &Ty, span: Span) {
        let simple = |t: &Ty| is_number(t) || matches!(t, Ty::Prim(PrimTy::Char | PrimTy::Bool));
        let ok = match (from, to) {
            (Ty::Unknown | Ty::Param(_), _) | (_, Ty::Unknown | Ty::Param(_)) => true,
            (Ty::Ptr(_), Ty::Ptr(_)) => true,
            (Ty::Ptr(_), other) | (other, Ty::Ptr(_)) => is_int(other),
            (_, Ty::Prim(PrimTy::Bool)) => *from == bool_ty(),
            (Ty::Prim(PrimTy::Char | PrimTy::Bool), other) => is_int(other),
            (other, Ty::Prim(PrimTy::Char)) => is_int(other),
            _ => simple(from) && simple(to),
        };
        if !ok {
            self.err(format!("`as` cannot convert a `{from}` to a `{to}`"), span);
        }
    }

    fn unary(&mut self, op: UnOp, ty: &Ty, span: Span) -> Ty {
        let value = strip(ty).clone();
        if value == Ty::Unknown {
            return Ty::Unknown;
        }
        match op {
            UnOp::Neg if is_number(&value) => value,
            // Anything but a number is negated by the type itself.
            UnOp::Neg if !matches!(value, Ty::Prim(_)) && self.implements(&value, "Neg") => value,
            UnOp::BitNot if is_int(&value) => value,
            UnOp::Not if value == bool_ty() => value,
            UnOp::Deref => match value {
                Ty::Ptr(inner) => {
                    if self.unsafe_depth == 0 {
                        self.err("reading or writing through a `ptr` needs an `unsafe` block", span);
                    }
                    *inner
                }
                Ty::Heap(inner) => *inner,
                other => {
                    self.err(format!("`*` follows a pointer, but this is a `{other}`"), span);
                    Ty::Unknown
                }
            },
            UnOp::Neg => {
                self.err(format!("`-` needs a number, found `{value}`"), span);
                Ty::Unknown
            }
            UnOp::BitNot => {
                self.err(format!("`~` needs a whole number, found `{value}`"), span);
                Ty::Unknown
            }
            UnOp::Not => {
                self.err(format!("`!` needs a `bool`, found `{value}`"), span);
                Ty::Unknown
            }
        }
    }

    /// The type of two numbers combined by an operator.
    fn numeric(&mut self, op: BinOp, left: &Ty, right: &Ty, span: Span) -> Ty {
        let (l, r) = (strip(left), strip(right));
        if matches!(l, Ty::Unknown | Ty::Param(_)) || matches!(r, Ty::Unknown | Ty::Param(_)) {
            return Ty::Unknown;
        }
        let result = match (l, r) {
            (Ty::IntLit, Ty::IntLit) => Some(Ty::IntLit),
            (Ty::IntLit | Ty::FloatLit, Ty::IntLit | Ty::FloatLit) => Some(Ty::FloatLit),
            (Ty::Prim(p), Ty::IntLit) | (Ty::IntLit, Ty::Prim(p)) if is_number(&Ty::Prim(*p)) => Some(Ty::Prim(*p)),
            (Ty::Prim(p), Ty::FloatLit) | (Ty::FloatLit, Ty::Prim(p)) if float_bits(*p).is_some() => Some(Ty::Prim(*p)),
            (Ty::Prim(a), Ty::Prim(b)) if is_number(l) && is_number(r) => {
                if widens(*b, *a) {
                    Some(Ty::Prim(*a))
                } else if widens(*a, *b) {
                    Some(Ty::Prim(*b))
                } else {
                    None
                }
            }
            _ => None,
        };
        match result {
            Some(ty) => ty,
            None => {
                let hint = if is_number(l) && is_number(r) { ": convert one side with `as`" } else { "" };
                self.err(format!("`{}` cannot combine a `{l}` and a `{r}`{hint}", op_word(op)), span);
                Ty::Unknown
            }
        }
    }

    fn binary(&mut self, op: BinOp, left: &Ty, right: &Ty, span: Span) -> Ty {
        let (l, r) = (strip(left).clone(), strip(right).clone());
        match op {
            BinOp::And | BinOp::Or => {
                for side in [&l, &r] {
                    if !assignable(&bool_ty(), side) {
                        self.err(format!("`{}` needs `bool` on both sides, found `{side}`", op_word(op)), span);
                        break;
                    }
                }
                bool_ty()
            }
            BinOp::Eq | BinOp::Ne => {
                if !assignable(&l, &r) && !assignable(&r, &l) {
                    self.err(format!("a `{l}` cannot be compared with a `{r}`"), span);
                }
                bool_ty()
            }
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                let chars = l == Ty::Prim(PrimTy::Char) && r == Ty::Prim(PrimTy::Char);
                let plain = |t: &Ty| is_number(t) || *t == Ty::Unknown;
                if chars {
                    // Characters compare by their code.
                } else if plain(&l) && plain(&r) {
                    self.numeric(op, &l, &r, span);
                } else if !assignable(&l, &r) && !assignable(&r, &l) {
                    self.err(format!("a `{l}` cannot be compared with a `{r}`"), span);
                } else if !self.implements(&l, "Ordered") {
                    // Anything but a number or a character is ordered by its `less`.
                    let msg = match &l {
                        Ty::Param(name) => format!("`{name}` has no order here: add the bound `{name}: Ordered` to use `{}`", op_word(op)),
                        _ => format!("a `{l}` has no order: implement `Ordered` for it to use `{}`", op_word(op)),
                    };
                    self.err(msg, span);
                }
                bool_ty()
            }
            BinOp::BitOr | BinOp::BitXor | BinOp::BitAnd | BinOp::Shl | BinOp::Shr => {
                let ty = self.numeric(op, &l, &r, span);
                if ty != Ty::Unknown && !is_int(&ty) {
                    self.err(format!("`{}` needs whole numbers, found `{ty}`", op_word(op)), span);
                    return Ty::Unknown;
                }
                ty
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                // Numbers, and what cannot be worked out at all, are handled here.
                if matches!(l, Ty::Prim(_) | Ty::IntLit | Ty::FloatLit | Ty::Unknown) {
                    return self.numeric(op, &l, &r, span);
                }
                // Any other type works it out itself.
                let interface = operator_interface(op);
                if !assignable(&l, &r) {
                    self.err(format!("`{}` needs the same type on both sides, found `{l}` and `{r}`", op_word(op)), span);
                    return Ty::Unknown;
                }
                if !self.implements(&l, interface) {
                    let msg = match &l {
                        Ty::Param(name) => format!("`{name}` has no `{}` here: add the bound `{name}: {interface}`", op_word(op)),
                        _ => format!("a `{l}` has no `{}`: implement `{interface}` for it", op_word(op)),
                    };
                    self.err(msg, span);
                    return Ty::Unknown;
                }
                l
            }
        }
    }

    /// Checks that the target of an assignment may be changed.
    fn check_assignable(&mut self, target: &'a Expr) {
        match &target.kind {
            // Writing through a pointer, or to an explicit `borrow` or copy, is checked elsewhere.
            ExprKind::Unary { op: UnOp::Deref, .. } | ExprKind::Mode { .. } => {}
            ExprKind::Path(_)
            | ExprKind::SelfValue
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. } => {
                // What a raw pointer leads to can always be written; `unsafe` covers it.
                if self.through_ptr(target) {
                    return;
                }
                let Some((name, local)) = self.root_local(target) else { return };
                if matches!(local.ty, Ty::Borrow(_)) || (local.mutable && !matches!(local.ty, Ty::Ref(_))) {
                    return;
                }
                let msg = if matches!(local.ty, Ty::Ref(_)) {
                    format!("`{name}` is a `ref`, so nothing can be changed through it: it would have to be a `borrow`")
                } else {
                    format!("cannot change `{name}`: it is not declared `mut`")
                };
                self.err(msg, target.span);
            }
            _ => self.err("this cannot be assigned to", target.span),
        }
    }


    // ----- interfaces and generics -----

    /// Whether `ty` implements `interface`.
    fn implements(&self, ty: &Ty, interface: &str) -> bool {
        let ty = concrete(strip(ty));
        match &ty {
            Ty::Unknown | Ty::Never | Ty::NoneLit => true,
            // A generic parameter implements what its bounds say, and what those require.
            Ty::Param(param) => self.bounds.get(param).is_some_and(|bounds| {
                bounds.iter().any(|b| b == interface || self.requires(b, interface, &mut HashSet::new()))
            }),
            _ if interface == "Deepcopy" => self.deep_copyable(&ty),
            _ if interface == "Send" => self.fits_task(&ty, false, &mut HashSet::new()),
            _ if interface == "Share" => self.fits_task(&ty, true, &mut HashSet::new()),
            _ => key_of(&ty).is_some_and(|key| self.impls.contains(&(key, interface.to_string()))),
        }
    }

    /// Whether implementing `interface` requires implementing `wanted` as well.
    fn requires(&self, interface: &str, wanted: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(interface.to_string()) {
            return false;
        }
        let Some(decl) = self.interfaces.get(interface) else { return false };
        decl.supers.iter().any(|sup| match &sup.kind {
            TypeKind::Path(path) => path.segments[0] == wanted || self.requires(&path.segments[0], wanted, seen),
            _ => false,
        })
    }

    /// Checks the bounds of generic types used in `ty`: `Sorted<T: Ordered>` needs an ordered `T`.
    fn type_bounds(&mut self, ty: &Ty, span: Span) {
        match ty {
            Ty::Named(name, args) => {
                let generics = match (self.structs.get(name.as_str()).copied(), self.enums.get(name.as_str()).copied()) {
                    (Some(decl), _) => Some(&decl.generics),
                    (_, Some(decl)) => Some(&decl.generics),
                    _ => None,
                };
                if let Some(generics) = generics {
                    let bounds = bounds_of(generics);
                    let names = type_param_names(generics);
                    if names.len() == args.len() {
                        for (param, arg) in names.iter().zip(args) {
                            for interface in bounds.get(param).into_iter().flatten() {
                                if !self.implements(arg, interface) {
                                    self.err(
                                        format!(
                                            "`{name}` needs `{param}` to implement `{interface}`, but `{}` does not",
                                            concrete(arg)
                                        ),
                                        span,
                                    );
                                }
                            }
                        }
                    }
                }
                for arg in args {
                    self.type_bounds(arg, span);
                }
            }
            Ty::Failable(inner)
            | Ty::Heap(inner)
            | Ty::Ptr(inner)
            | Ty::Slice(inner)
            | Ty::Ref(inner)
            | Ty::Borrow(inner)
            | Ty::Range(inner)
            | Ty::Array(inner, _) => self.type_bounds(inner, span),
            Ty::Errorable(value, error) => {
                self.type_bounds(value, span);
                self.type_bounds(error, span);
            }
            Ty::Tuple(items) | Ty::Dynamic(items) => {
                for item in items {
                    self.type_bounds(item, span);
                }
            }
            _ => {}
        }
    }

    /// Checks a parameter's passing mode against its type.
    fn param_mode(&mut self, mode: Mode, ty: &Ty, span: Span) {
        let value = strip(ty);
        match mode {
            Mode::Copy => {
                if !self.copyable(value, &mut HashSet::new()) {
                    self.err(
                        format!("a `{value}` owns a resource and cannot be passed by `copy`: use `ref`, `move` or `deep`"),
                        span,
                    );
                }
                self.needs_copy(value);
            }
            Mode::Deep if !self.deep_copyable(value) => {
                let hint = match value {
                    Ty::Param(name) => format!(": add the bound `{name}: Deepcopy`"),
                    _ => String::new(),
                };
                self.err(format!("a `{value}` cannot be passed by `deep`: it does not implement `Deepcopy`{hint}"), span);
            }
            _ => {}
        }
    }

    /// Remembers that the current function copies values of the generic parameters in `ty`.
    /// Whether the real types can be copied is checked where the function is called.
    fn needs_copy(&mut self, ty: &Ty) {
        let mut params = Vec::new();
        params_in(ty, &mut params);
        for param in params {
            self.copy_needs.insert((self.current_fn, param));
        }
    }

    /// What a routine does, it does in a task, also in the functions it calls: none of
    /// them may use a module-level variable that cannot be shared between tasks.
    fn finish_reach(&mut self) {
        let routines = std::mem::take(&mut self.routines);
        for (id, name, span) in routines {
            let mut seen: HashSet<usize> = HashSet::from([id]);
            let mut said: HashSet<String> = HashSet::new();
            // What is still to look at: a function, and the call in the routine that led to it.
            let mut open: Vec<(usize, String)> = self.reach_calls.get(&id).cloned().unwrap_or_default();
            open.reverse();
            while let Some((callee, through)) = open.pop() {
                if !seen.insert(callee) {
                    continue;
                }
                for (variable, ty) in self.reach_uses.get(&callee).cloned().unwrap_or_default() {
                    if said.insert(variable.clone()) {
                        self.err(
                            format!("the routine `{name}` calls {through}, which gets to the module-level variable `{variable}`: that is a `{ty}`, which cannot be shared between tasks"),
                            span,
                        );
                    }
                }
                let mut further: Vec<(usize, String)> =
                    self.reach_calls.get(&callee).map(|calls| calls.iter().map(|(next, _)| (*next, through.clone())).collect()).unwrap_or_default();
                further.reverse();
                open.extend(further);
            }
        }
    }

    /// Checks every call of a generic function that copies its generic parameters.
    fn finish_generics(&mut self) {
        let calls = std::mem::take(&mut self.calls);
        // A generic function that calls another one with its own parameter inherits the need.
        loop {
            let mut changed = false;
            for call in &calls {
                for (param, arg) in &call.map {
                    if self.copy_needs.contains(&(call.callee, param.clone())) {
                        let mut inner = Vec::new();
                        params_in(arg, &mut inner);
                        for name in inner {
                            changed |= self.copy_needs.insert((call.caller, name));
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for call in &calls {
            let mut bound: Vec<(&String, &Ty)> = call.map.iter().collect();
            bound.sort_by_key(|(param, _)| *param);
            for (param, arg) in bound {
                if self.copy_needs.contains(&(call.callee, param.clone())) && !self.copyable(arg, &mut HashSet::new()) {
                    self.err(
                        format!(
                            "{} copies its `{param}`, but a `{}` owns a resource and cannot be copied",
                            call.what,
                            concrete(arg)
                        ),
                        call.span,
                    );
                }
            }
        }
    }

    /// The parts of a method that an implementation must repeat exactly.
    fn shape(&self, f: &FnDecl, tparams: &[String], self_ty: &Ty, map: &HashMap<String, Ty>) -> Shape {
        let mut shape = Shape {
            self_mode: None,
            params: Vec::new(),
            ret_mode: f.ret_mode,
            ret: subst(&self.lower(&f.ret, tparams, Some(self_ty)), map),
        };
        for param in &f.params {
            match &param.kind {
                ParamKind::SelfParam => shape.self_mode = Some(param.mode),
                ParamKind::Named { ty, .. } => {
                    shape.params.push((param.mode, subst(&self.lower(ty, tparams, Some(self_ty)), map)))
                }
            }
        }
        shape
    }

    /// Checks `extend T with I`: required interfaces, method signatures, and `auto`.
    fn conformance(&mut self, ext: &'a ExtendDecl, self_ty: &Ty, ext_tparams: &[String]) {
        let Some(Type { kind: TypeKind::Path(path), span, .. }) = &ext.interface else { return };
        let name = path.segments[0].as_str();
        let Some(key) = key_of(self_ty) else { return };
        let args: Vec<Ty> = path.generics.iter().map(|g| self.lower(g, ext_tparams, Some(self_ty))).collect();
        self.bounds = bounds_of(&ext.generics);

        let mut expected: Vec<(String, Shape)> = Vec::new();
        let mut all_have_bodies = false;
        if let Some(decl) = self.interfaces.get(name).copied() {
            let tparams = type_param_names(&decl.generics);
            let map: HashMap<String, Ty> = tparams.iter().cloned().zip(args.iter().cloned()).collect();
            for f in decl.methods.iter().filter(|f| f.generics.is_empty()) {
                expected.push((f.name.clone(), self.shape(f, &tparams, self_ty, &map)));
            }
            all_have_bodies = decl.methods.iter().all(|f| f.body.is_some());
            for sup in &decl.supers {
                let TypeKind::Path(sup_path) = &sup.kind else { continue };
                let required = &sup_path.segments[0];
                if !self.impls.contains(&(key.clone(), required.clone())) {
                    self.err(
                        format!("`{name}` requires `{required}`: add `extend {self_ty} with {required}`"),
                        ext.target.span,
                    );
                }
            }
        } else {
            let own = |self_mode, params, ret| Shape { self_mode, params, ret_mode: Mode::Move, ret };
            match name {
                "Drop" => expected.push(("drop".into(), own(Some(Mode::Borrow), Vec::new(), void()))),
                "Deepcopy" => expected.push(("deepcopy".into(), own(Some(Mode::Ref), Vec::new(), self_ty.clone()))),
                "From" => {
                    let source = args.first().cloned().unwrap_or(Ty::Unknown);
                    expected.push(("from".into(), own(None, vec![(Mode::Move, source)], self_ty.clone())));
                }
                _ => {}
            }
        }

        match &ext.body {
            ExtendBody::Methods(methods) => {
                for f in methods {
                    let Some((_, want)) = expected.iter().find(|(n, _)| *n == f.name) else { continue };
                    let mut tparams = ext_tparams.to_vec();
                    tparams.extend(type_param_names(&f.generics));
                    if self.shape(f, &tparams, self_ty, &HashMap::new()) != *want {
                        self.err(
                            format!(
                                "`{}` does not match the interface `{name}`: it must be declared `{}`",
                                f.name,
                                want.describe(&f.name)
                            ),
                            f.span,
                        );
                    }
                }
            }
            ExtendBody::Auto => self.auto(name, &args, self_ty, all_have_bodies, *span),
        }
    }

    /// Checks that `extend T with I auto;` can be generated.
    fn auto(&mut self, interface: &str, args: &[Ty], self_ty: &Ty, all_have_bodies: bool, span: Span) {
        let Ty::Named(type_name, type_args) = self_ty else {
            if !self.interfaces.contains_key(interface) {
                self.err(format!("`{interface}` can only be generated for a `type` or an `enum`"), span);
            }
            return;
        };
        match interface {
            "Deepcopy" => {
                // (description, type) of every part that has to be deep-copied.
                let mut parts: Vec<(String, Ty)> = Vec::new();
                if let Some(decl) = self.structs.get(type_name.as_str()).copied() {
                    let tparams = type_param_names(&decl.generics);
                    let map = self.struct_map(decl, type_args);
                    for field in &decl.fields {
                        parts.push((format!("field `{}`", field.name), subst(&self.lower(&field.ty, &tparams, None), &map)));
                    }
                } else if let Some(decl) = self.enums.get(type_name.as_str()).copied() {
                    let tparams = type_param_names(&decl.generics);
                    for variant in &decl.variants {
                        for payload in &variant.payload {
                            parts.push((format!("variant `{}`", variant.name), self.lower(payload, &tparams, None)));
                        }
                    }
                }
                for (what, ty) in parts {
                    if !self.deep_copyable(&ty) {
                        self.err(
                            format!(
                                "`Deepcopy` cannot be generated for `{type_name}`: its {what} is a `{ty}`, which cannot be deep-copied; write `deepcopy` by hand"
                            ),
                            span,
                        );
                    }
                }
            }
            "Drop" => {}
            "From" => {
                let source = args.first().cloned().unwrap_or(Ty::Unknown);
                let carriers = self.enums.get(type_name.as_str()).copied().map_or(0, |decl| {
                    let tparams = type_param_names(&decl.generics);
                    let carries = |v: &&Variant| v.payload.len() == 1 && self.lower(&v.payload[0], &tparams, None) == source;
                    decl.variants.iter().filter(carries).count()
                });
                if carriers != 1 {
                    self.err(
                        format!(
                            "`From<{source}>` can only be generated for an enum with exactly one variant that carries just a `{source}`; write `from` by hand"
                        ),
                        span,
                    );
                }
            }
            _ if all_have_bodies => {}
            _ => self.err(
                format!("`auto` needs every method of `{interface}` to have a body in the interface"),
                span,
            ),
        }
    }

    // ----- method calls -----

    /// Finds a method of an interface, searching the interfaces it requires as well.
    fn interface_method(&self, interface: &str, name: &str, seen: &mut HashSet<String>) -> Option<(&'a InterfaceDecl, &'a FnDecl)> {
        if !seen.insert(interface.to_string()) {
            return None;
        }
        let decl = *self.interfaces.get(interface)?;
        if let Some(f) = decl.methods.iter().find(|f| f.name == name) {
            return Some((decl, f));
        }
        decl.supers.iter().find_map(|sup| match &sup.kind {
            TypeKind::Path(path) => self.interface_method(&path.segments[0], name, seen),
            _ => None,
        })
    }

    /// The signature of an interface method, with `Self` standing for `self_ty`.
    fn interface_sig(&self, decl: &'a InterfaceDecl, f: &'a FnDecl, self_ty: &Ty) -> Sig {
        let owner = Owner {
            generics: type_param_names(&decl.generics),
            bounds: HashMap::new(),
            self_ty: self_ty.clone(),
        };
        self.sig(&FnInfo { decl: f, owner: Some(Rc::new(owner)), is_extern: false }, None)
    }

    fn find_method(&mut self, recv: &Ty, name: &str, span: Span) -> Method {
        // A `heap<T>` has the methods of the `T` it holds.
        let recv = match strip(recv) {
            Ty::Heap(inner) => strip(inner).clone(),
            other => other.clone(),
        };
        if recv == Ty::Unknown {
            return Method::Opaque;
        }
        // Arrays and slices know their length.
        if matches!(recv, Ty::Array(..) | Ty::Slice(_)) && name == "len" {
            let sig = Sig {
                tparams: Vec::new(),
                own: 0,
                self_mode: Some(Mode::Ref),
                params: Vec::new(),
                ret: Ty::Prim(PrimTy::Int64),
                is_extern: false,
                variadic: false,
                id: 0,
                routine: false,
                lives: Vec::new(),
                bounds: HashMap::new(),
            };
            return Method::Found(sig, HashMap::new());
        }

        // A generic parameter only has the methods of its interfaces.
        if let Ty::Param(param) = &recv {
            let bounds = self.bounds.get(param).cloned().unwrap_or_default();
            for interface in &bounds {
                if let Some((decl, f)) = self.interface_method(interface, name, &mut HashSet::new()) {
                    return Method::Found(self.interface_sig(decl, f, &recv), HashMap::new());
                }
            }
            // Built-in interfaces have no declaration to look at yet.
            if bounds.iter().any(|b| !self.interfaces.contains_key(b.as_str())) {
                return Method::Opaque;
            }
            self.err(
                format!("`{param}` has no method `{name}`: only methods of its interfaces can be called on a generic parameter"),
                span,
            );
            return Method::Opaque;
        }

        // A value of an interface has the methods of the interface. Which code runs is
        // only known while the program runs, so the method cannot depend on the type
        // behind the value.
        if let Ty::Named(interface, _) = &recv {
            if self.interfaces.contains_key(interface.as_str()) {
                let Some((decl, f)) = self.interface_method(interface, name, &mut HashSet::new()) else {
                    self.err(format!("the interface `{interface}` has no method `{name}`"), span);
                    return Method::Opaque;
                };
                let sig = self.interface_sig(decl, f, &recv);
                let uses_self = sig.params.iter().chain([&sig.ret]).any(|t| mentions(t, &recv));
                if sig.own > 0 || uses_self || decl.name != *interface {
                    self.err(
                        format!("`{name}` cannot be called on a value of the interface `{interface}`: it has generic parameters, uses `Self`, or comes from another interface"),
                        span,
                    );
                    return Method::Opaque;
                }
                return Method::Found(sig, HashMap::new());
            }
        }

        let Some(key) = key_of(&recv) else {
            // A pointer, a tuple, a `T?`: these have no methods at all.
            if !matches!(recv, Ty::Unknown | Ty::Never | Ty::NoneLit | Ty::IntLit | Ty::FloatLit | Ty::Param(_)) {
                self.err(format!("a `{recv}` has no method named `{name}`"), span);
            }
            return Method::Opaque;
        };
        let own = self.methods.get(&key).and_then(|m| m.iter().find(|f| f.decl.name == name)).cloned();
        if let Some(info) = own {
            if self.method_hidden(info.decl) {
                self.err(format!("the method `{name}` of `{key}` is private to its file: declare it `public` to use it here"), span);
            }
            let sig = self.sig(&info, None);
            let mut map = HashMap::new();
            if let Some(owner) = &info.owner {
                for generic in &owner.generics {
                    map.insert(generic.clone(), Ty::Unknown);
                }
                bind(&owner.self_ty, &recv, &mut map);
            }
            return Method::Found(sig, map);
        }

        // A method the interface itself provides a body for.
        let mut implemented: Vec<String> =
            self.impls.iter().filter(|(k, _)| *k == key).map(|(_, interface)| interface.clone()).collect();
        implemented.sort();
        for interface in &implemented {
            if let Some((decl, f)) = self.interface_method(interface, name, &mut HashSet::new()) {
                return Method::Found(self.interface_sig(decl, f, &recv), HashMap::new());
            }
        }

        if self.structs.contains_key(key.as_str()) || self.enums.contains_key(key.as_str()) {
            self.err(format!("`{key}` has no method named `{name}`"), span);
        } else if matches!(recv, Ty::Prim(_)) {
            self.err(format!("a `{recv}` has no method named `{name}`"), span);
        }
        Method::Opaque
    }

    fn method_call(&mut self, recv: &'a Expr, name: &str, args: &'a [Expr], span: Span) -> Ty {
        let recv_ty = self.infer(recv);
        let (sig, map) = match self.find_method(&recv_ty, name, span) {
            Method::Found(sig, map) => (sig, map),
            Method::Opaque => {
                for arg in args {
                    self.infer(arg);
                }
                return Ty::Unknown;
            }
        };

        match sig.self_mode {
            None => self.err(
                format!("`{name}` has no `self` parameter: call it as `{}::{name}(...)`", strip(&recv_ty)),
                span,
            ),
            Some(Mode::Borrow) if matches!(recv_ty, Ty::Ref(_)) => self.err(
                format!("`{name}` changes its receiver, so it must be passed with `borrow`, not `ref`"),
                recv.span,
            ),
            Some(mode @ (Mode::Ref | Mode::Borrow)) if matches!(recv.kind, ExprKind::Mode { mode: Mode::Move | Mode::Copy | Mode::Deep, .. }) => {
                self.err(format!("`{name}` takes its receiver by `{}`", mode_word(mode)), recv.span)
            }
            _ => {}
        }
        let ret = self.call(&sig, map, args, &format!("`{name}`"), span);
        // For an `invoke`: the receiver is handed to the task like an argument.
        if let (Some(mode), Some((params, _))) = (sig.self_mode, &mut self.called_params) {
            params.insert(0, with_mode(mode, strip(&recv_ty).clone()));
        }
        ret
    }

    // ----- switch -----

    /// The enum that a value of this type is, its generic arguments, and the variants
    /// the value can hold.
    fn enum_of(&self, ty: &Ty) -> Option<(&'a EnumDecl, Vec<Ty>, Vec<&'a str>)> {
        match ty {
            Ty::Named(name, args) => self
                .enums
                .get(name.as_str())
                .copied()
                .map(|decl| (decl, args.clone(), decl.variants.iter().map(|v| v.name.as_str()).collect())),
            Ty::Variant(name, variant) => self.enums.get(name.as_str()).copied().map(|decl| {
                let only = decl.variants.iter().filter(|v| v.name == *variant).map(|v| v.name.as_str()).collect();
                (decl, Vec::new(), only)
            }),
            Ty::Dynamic(options) => key_of(ty).and_then(|key| self.enums.get(key.as_str()).copied()).map(|decl| {
                let whole = options.iter().any(|o| matches!(o, Ty::Named(..)));
                let listed = decl
                    .variants
                    .iter()
                    .filter(|v| whole || options.iter().any(|o| matches!(o, Ty::Variant(_, w) if *w == v.name)))
                    .map(|v| v.name.as_str())
                    .collect();
                (decl, Vec::new(), listed)
            }),
            _ => None,
        }
    }

    /// Checks a pattern against the type of the value it is matched with, and declares
    /// the names it gives to the parts of that value.
    fn pattern(&mut self, pattern: &'a Pattern, expected: &Ty) {
        // A value behind a `heap<T>` is matched as the `T` it holds.
        let value = match strip(expected) {
            Ty::Heap(inner) => strip(inner).clone(),
            other => other.clone(),
        };
        match &pattern.kind {
            PatternKind::Default => {}
            PatternKind::Binding(name) => {
                if name != "_" {
                    let ty = strip(expected).clone();
                    // A name is a reference to what it names inside the value: a `borrow`
                    // under `switch by borrow`. Where the value was handed over, the
                    // name has the value itself.
                    let ty = match self.naming {
                        Naming::View => Ty::Ref(Box::new(ty)),
                        Naming::Change => Ty::Borrow(Box::new(ty)),
                        Naming::Own => ty,
                    };
                    self.declare(name, ty, false);
                }
            }
            PatternKind::Literal(literal) => {
                let literal_ty = self.infer(literal);
                if self.enum_of(&value).is_some() {
                    self.err(format!("expected a variant of `{value}`, like `{value}::Name`"), pattern.span);
                } else {
                    self.coerce(&value, &literal_ty, pattern.span);
                }
            }
            PatternKind::Variant { path, parts } => {
                let enum_name = self.type_name(&path.segments[0]);
                let variant_name = path.segments.get(1).map_or("", |s| s.as_str());
                let found = self.enum_of(&value);
                match &found {
                    Some((decl, ..)) if decl.name != enum_name => self.err(
                        format!("this is a variant of `{enum_name}`, but the value is a `{}`", decl.name),
                        pattern.span,
                    ),
                    None if value != Ty::Unknown => {
                        self.err(format!("a `{value}` is not an enum, so it has no variants to match"), pattern.span)
                    }
                    _ => {}
                }
                // The parts are matched with what the variant carries.
                let args = found.map(|(_, args, _)| args).unwrap_or_default();
                let Some(decl) = self.enums.get(enum_name.as_str()).copied() else { return };
                let Some(variant) = decl.variants.iter().find(|v| v.name == variant_name) else { return };
                let tparams = type_param_names(&decl.generics);
                let map: HashMap<String, Ty> = if args.len() == tparams.len() {
                    tparams.iter().cloned().zip(args).collect()
                } else {
                    tparams.iter().map(|t| (t.clone(), Ty::Unknown)).collect()
                };
                if parts.len() == variant.payload.len() {
                    for (part, payload) in parts.iter().zip(&variant.payload) {
                        let ty = subst(&self.lower(payload, &tparams, None), &map);
                        self.pattern(part, &ty);
                    }
                }
            }
            PatternKind::Outcome { case, inner } => {
                // The type of the value this case carries, if it carries one.
                let carried = match (&value, case) {
                    (Ty::Failable(held), Outcome::Some) => Some((**held).clone()),
                    (Ty::Failable(_), Outcome::None) => None,
                    (Ty::Errorable(held, _), Outcome::Ok) => Some((**held).clone()),
                    (Ty::Errorable(_, error), Outcome::Error) => Some((**error).clone()),
                    (Ty::Unknown, _) => Some(Ty::Unknown),
                    (Ty::Failable(_), _) => {
                        self.err(format!("a `{value}` is matched with `some` and `none`"), pattern.span);
                        Some(Ty::Unknown)
                    }
                    (Ty::Errorable(..), _) => {
                        self.err(format!("a `{value}` is matched with `ok` and `error`"), pattern.span);
                        Some(Ty::Unknown)
                    }
                    _ => {
                        self.err(
                            format!("`{}` matches a `T?` or `T!`, but the value is a `{value}`", case.word()),
                            pattern.span,
                        );
                        Some(Ty::Unknown)
                    }
                };
                match (inner, carried) {
                    (Some(inner), Some(ty)) if ty != void() => self.pattern(inner, &ty),
                    (Some(_), _) => {
                        self.err(format!("`{}` carries no value here, so there is nothing to match", case.word()), pattern.span)
                    }
                    _ => {}
                }
            }
        }
    }

    fn switch(&mut self, subject: &'a Expr, arms: &'a [Arm], span: Span) -> Ty {
        let written_ty = self.infer(subject);
        let subject_ty = strip(&written_ty).clone();
        let value = match &subject_ty {
            Ty::Heap(inner) => strip(inner).clone(),
            other => other.clone(),
        };
        let cases = self.enum_of(&value);

        // How the names in the arms have what they name.
        let is_reference = matches!(written_ty, Ty::Ref(_) | Ty::Borrow(_));
        // A type with its own `drop` is released whole, so nothing is taken out of it.
        let own_drop = |name: &str| self.impls.contains(&(name.to_string(), "Drop".to_string()));
        let whole = matches!(&value, Ty::Named(name, _) if own_drop(name));
        let naming = match &subject.kind {
            ExprKind::Mode { mode: Mode::Borrow, .. } => Naming::Change,
            ExprKind::Mode { mode: Mode::Move, .. } if !is_reference => {
                if whole {
                    self.err(
                        format!("a `{value}` has its own `drop`, which needs the whole value, so nothing can be taken out of it: switch over `ref` of it"),
                        subject.span,
                    );
                    Naming::View
                } else {
                    Naming::Own
                }
            }
            _ if is_temporary(subject) && !is_reference && !whole => Naming::Own,
            _ => Naming::View,
        };
        if naming != Naming::View {
            self.switches.insert(subject.span, naming);
        }
        let outer_naming = self.naming;

        let mut covered: Vec<&str> = Vec::new();
        let mut outcomes: Vec<Outcome> = Vec::new();
        let mut has_default = false;
        let mut result = Ty::Never;

        for arm in arms {
            self.scopes.push(HashMap::new());
            match &arm.pattern.kind {
                PatternKind::Default | PatternKind::Binding(_) => {
                    if has_default {
                        self.err("there is already an arm that takes everything else", arm.pattern.span);
                    }
                    has_default = true;
                }
                PatternKind::Literal(_) => {}
                PatternKind::Variant { path, parts } => {
                    let enum_name = self.type_name(&path.segments[0]);
                    let variant_name = path.segments.get(1).map_or("", |s| s.as_str());
                    if let Some((decl, _, possible)) = &cases {
                        if decl.name == enum_name {
                            if !possible.contains(&variant_name) {
                                self.err(format!("the value can never be `{enum_name}::{variant_name}` here"), arm.pattern.span);
                            } else if covered.contains(&variant_name) {
                                self.err(format!("`{enum_name}::{variant_name}` is already handled above"), arm.pattern.span);
                            } else if parts.iter().all(takes_all) {
                                if let Some(v) = decl.variants.iter().find(|v| v.name == variant_name) {
                                    covered.push(&v.name);
                                }
                            }
                        }
                    }
                }
                PatternKind::Outcome { case, inner } => {
                    if outcomes.contains(case) {
                        self.err(format!("`{}` is already handled above", case.word()), arm.pattern.span);
                    } else if inner.as_ref().is_none_or(|inner| takes_all(inner)) {
                        outcomes.push(*case);
                    }
                }
            }
            self.naming = naming;
            self.pattern(&arm.pattern, &subject_ty);
            self.naming = outer_naming;
            let body = self.infer(&arm.body);
            // Arms of different types are fine as long as the value is not used.
            result = unify(&result, &body).unwrap_or_else(void);
            self.scopes.pop();
        }

        if has_default {
            return result;
        }
        // Every case the value can be in must be taken by some arm, also where an arm
        // looks further into what its case carries.
        let rows: Vec<Vec<Option<&'a Pattern>>> = arms.iter().map(|arm| vec![Some(&arm.pattern)]).collect();
        match self.cases_of(&value) {
            Some(cases) => {
                let mut missing = Vec::new();
                let mut partly = false;
                for (case, carried) in &cases {
                    let narrowed = narrow(&rows, case, carried.len());
                    if !self.covers(narrowed.clone(), carried.clone()) {
                        missing.push(format!("`{}`", case.shown()));
                        partly |= !narrowed.is_empty();
                    }
                }
                if !missing.is_empty() {
                    let hint = if partly { "; some arms only take part of a case" } else { "" };
                    let them = if missing.len() == 1 { "it" } else { "them" };
                    self.err(
                        format!("not every case is handled: missing {}; add {them} or a `default` arm{hint}", missing.join(", ")),
                        span,
                    );
                }
            }
            None if value == Ty::Unknown => {}
            None => self.err(
                format!("a `switch by` over a `{value}` cannot list every value: add a `default` arm"),
                span,
            ),
        }
        result
    }

    /// The cases a value of this type can be in, each with the types of what it
    /// carries. `None` for a type without a fixed list of cases, like a number.
    fn cases_of(&self, ty: &Ty) -> Option<Vec<(Case, Vec<Ty>)>> {
        let value = match strip(ty) {
            Ty::Heap(inner) => strip(inner),
            other => other,
        };
        match value {
            Ty::Prim(PrimTy::Bool) => Some(vec![(Case::Bool(true), Vec::new()), (Case::Bool(false), Vec::new())]),
            Ty::Failable(held) => Some(vec![(Case::Outcome(Outcome::Some), vec![(**held).clone()]), (Case::Outcome(Outcome::None), Vec::new())]),
            Ty::Errorable(held, error) => {
                let carried = if **held == void() { Vec::new() } else { vec![(**held).clone()] };
                Some(vec![(Case::Outcome(Outcome::Ok), carried), (Case::Outcome(Outcome::Error), vec![(**error).clone()])])
            }
            _ => {
                let (decl, args, possible) = self.enum_of(value)?;
                let tparams = type_param_names(&decl.generics);
                let map: HashMap<String, Ty> = if args.len() == tparams.len() {
                    tparams.iter().cloned().zip(args).collect()
                } else {
                    tparams.iter().map(|t| (t.clone(), Ty::Unknown)).collect()
                };
                let cases = decl
                    .variants
                    .iter()
                    .filter(|v| possible.contains(&v.name.as_str()))
                    .map(|v| {
                        let carried = v.payload.iter().map(|t| subst(&self.lower(t, &tparams, None), &map)).collect();
                        (Case::Variant(decl.name.clone(), v.name.clone()), carried)
                    })
                    .collect();
                Some(cases)
            }
        }
    }

    /// Whether the rows of patterns, taken together, match every combination of values
    /// of the given types. Each row has one pattern per type; `None` matches anything.
    fn covers(&self, rows: Vec<Vec<Option<&'a Pattern>>>, types: Vec<Ty>) -> bool {
        let Some(first) = types.first() else { return !rows.is_empty() };
        let rest = types[1..].to_vec();
        // Only look at the cases of the first type if some row tells them apart.
        let tells_apart = rows.iter().any(|row| row[0].is_some_and(|p| case_of(p).is_some()));
        match self.cases_of(first).filter(|_| tells_apart) {
            Some(cases) => cases.iter().all(|(case, carried)| {
                let mut types = carried.clone();
                types.extend(rest.iter().cloned());
                self.covers(narrow(&rows, case, carried.len()), types)
            }),
            // What remains are the rows that take any value here.
            None => {
                let rows = rows.into_iter().filter(|row| row[0].is_none_or(takes_all)).map(|row| row[1..].to_vec()).collect();
                self.covers(rows, rest)
            }
        }
    }
}

/// One of the cases a value can be in.
#[derive(PartialEq)]
enum Case {
    Variant(String, String),
    Outcome(Outcome),
    Bool(bool),
}

impl Case {
    fn shown(&self) -> String {
        match self {
            Case::Variant(name, variant) => format!("{name}::{variant}"),
            Case::Outcome(outcome) => outcome.word().to_string(),
            Case::Bool(value) => value.to_string(),
        }
    }
}

/// Whether a pattern takes whatever is there.
fn takes_all(pattern: &Pattern) -> bool {
    matches!(pattern.kind, PatternKind::Binding(_) | PatternKind::Default)
}

/// The case a pattern asks for, with the patterns for what the case carries. `None` for
/// a pattern that takes anything, or that asks for one value of an endless type.
fn case_of(pattern: &Pattern) -> Option<(Case, Vec<&Pattern>)> {
    match &pattern.kind {
        PatternKind::Variant { path, parts } => {
            let variant = path.segments.last().cloned().unwrap_or_default();
            Some((Case::Variant(String::new(), variant), parts.iter().collect()))
        }
        PatternKind::Outcome { case, inner } => Some((Case::Outcome(*case), inner.iter().map(|p| &**p).collect())),
        PatternKind::Literal(Expr { kind: ExprKind::Bool(value), .. }) => Some((Case::Bool(*value), Vec::new())),
        _ => None,
    }
}

/// The rows that can match a value in `case`, with the first pattern of each replaced
/// by the patterns for the `arity` things the case carries.
fn narrow<'p>(rows: &[Vec<Option<&'p Pattern>>], case: &Case, arity: usize) -> Vec<Vec<Option<&'p Pattern>>> {
    let mut out = Vec::new();
    for row in rows {
        let parts: Vec<Option<&'p Pattern>> = match row[0] {
            None => vec![None; arity],
            Some(pattern) if takes_all(pattern) => vec![None; arity],
            Some(pattern) => match case_of(pattern) {
                Some((asked, parts)) if same_case(&asked, case) => {
                    // Leaving the parts out ignores what the case carries.
                    if parts.len() == arity { parts.into_iter().map(Some).collect() } else { vec![None; arity] }
                }
                _ => continue,
            },
        };
        let mut narrowed = parts;
        narrowed.extend(row[1..].iter().copied());
        out.push(narrowed);
    }
    out
}

/// A pattern names its variant without the enum's internal name, so only the variant counts.
fn same_case(asked: &Case, case: &Case) -> bool {
    match (asked, case) {
        (Case::Variant(_, a), Case::Variant(_, b)) => a == b,
        _ => asked == case,
    }
}

/// Whether a type is the handle of a task.
fn is_task(ty: &Ty) -> bool {
    matches!(ty, Ty::Named(name, _) if name == "Task")
}
