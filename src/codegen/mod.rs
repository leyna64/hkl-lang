//! Code generation. It runs after the type checker and the borrow checker and turns a
//! checked module into LLVM IR, as text. clang compiles that text.
//!
//! Generic code is compiled once per set of type arguments it is used with. A function,
//! method or type together with its type arguments is an "instance"; instances are
//! generated on demand, starting from the non-generic functions.
//!
//! How values are represented:
//!
//! - Every variable and every temporary that owns something lives in a stack slot
//!   (`alloca`), all of them made at the start of the function. Plain intermediate
//!   values are SSA values. clang's optimiser turns the slots into registers.
//! - A `type` is an LLVM struct. An `enum` is `{ i32 tag, [n x i64] }`: the second part
//!   is room for the largest variant, read through a pointer to that variant's struct.
//! - `ref`, `borrow`, `ptr<T>` and `heap<T>` are pointers. `T?` is `{ i1, T }`, `T!` is
//!   `{ i1, T, E }`, a slice and a `str` are `{ pointer, i64 }`, a function value is
//!   `{ captured values, code }`.
//! - hkl functions pass and return all of these by value. Across `extern "C"` only
//!   numbers and pointers go by value: anything else is handed over as a pointer to a
//!   copy, and a result that is not a number or pointer is written through a pointer
//!   passed in front of the other arguments.
//!
//! The text is written for one of two LLVM dialects: with `ptr` for every pointer (LLVM
//! 15 and later) or with `i8*` and casts where a pointer is used (before that).

mod build;
mod debug;
mod expr;
mod glue;
mod shared;
mod stmt;
mod task;

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{PrimTy, Span};
use crate::typeck::{void, Ty, TypeInfo};

type TypeMap = HashMap<String, Ty>;

/// One source file, for a debugger: where it is, and where each of its lines starts.
pub struct DebugFile {
    /// The position at which the file starts within the whole program.
    pub start: u32,
    /// The path a debugger opens.
    pub path: String,
    /// The position of the first character of every line.
    pub line_starts: Vec<u32>,
}

/// How the program is to be built.
pub struct Options {
    /// Write `ptr` for every pointer type, as LLVM 15 and later want it. Otherwise
    /// pointers are `i8*` and cast where they are used, which older versions need.
    pub opaque_pointers: bool,
    /// Leave out the checks for overflow and division by zero.
    pub release: bool,
    /// With files given, every statement carries the hkl line it comes from, so a
    /// debugger shows and steps through the hkl source.
    pub debug: Vec<DebugFile>,
    /// Generate every function of the program. Otherwise only what `main` and the
    /// values of the module-level variables reach is generated, which is all a program
    /// needs; a tool that wants to know whether everything can be built asks for all.
    pub everything: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { opaque_pointers: true, release: false, debug: Vec::new(), everything: true }
    }
}

pub fn generate(module: &Module, info: &TypeInfo, block_modes: &HashMap<Span, Mode>) -> Result<String, Vec<Diag>> {
    generate_with(module, info, block_modes, Options::default())
}

pub fn generate_with(
    module: &Module,
    info: &TypeInfo,
    block_modes: &HashMap<Span, Mode>,
    options: Options,
) -> Result<String, Vec<Diag>> {
    let mut g = Gen {
        structs: HashMap::new(),
        enums: HashMap::new(),
        interfaces: HashMap::new(),
        fns: HashMap::new(),
        methods: HashMap::new(),
        globals: HashMap::new(),
        impls: HashSet::new(),
        info,
        block_modes,
        diags: Vec::new(),
        options,
        decls: String::new(),
        strings: String::new(),
        string_names: HashMap::new(),
        globals_ll: String::new(),
        externs: String::new(),
        glue: String::new(),
        code: String::new(),
        emitted: HashSet::new(),
        pending: Vec::new(),
        out: String::new(),
        allocas: String::new(),
        terminated: false,
        counter: 0,
        closures: 0,
        scopes: Vec::new(),
        loops: Vec::new(),
        ret: void(),
        self_ty: None,
        subst: HashMap::new(),
        owned: HashMap::new(),
        defer: None,
        call_consumes: Vec::new(),
        instances: HashMap::new(),
        capture_span: None,
        captured: None,
        fn_group: None,
        tasks: 0,
        publishers: HashMap::new(),
        value_stack: None,
        meta: Vec::new(),
        dbg_files: HashMap::new(),
        dbg_types: HashMap::new(),
        dbg_scope: None,
        dbg_loc: None,
        dbg_line: 0,
    };
    g.collect(module);
    g.module(module);
    if !g.diags.is_empty() {
        g.diags.sort_by_key(|d| d.span.start);
        g.diags.dedup();
        return Err(g.diags);
    }
    let preamble = g.preamble();
    let metadata = g.metadata();
    let preamble = if metadata.is_empty() { preamble } else { format!("{preamble}declare void @llvm.dbg.declare(metadata, metadata, metadata)
") };
    Ok(format!(
        "; Generated by hklc.\n\n{}\n{}\n{}\n{}\n{preamble}\n{}\n{}\n{metadata}",
        g.decls, g.strings, g.globals_ll, g.externs, g.glue, g.code
    ))
}

/// A value while it is being generated.
#[derive(Clone)]
struct Val {
    /// With `mem`: a pointer to where the value is. Otherwise the value itself.
    op: String,
    ty: Ty,
    mem: bool,
    /// The value is in a place that has a name or is part of one: a variable, a
    /// temporary, a field. Without it the value was just made and nothing else has it.
    lvalue: bool,
    /// For a part of a value: what it is a part of.
    root: Option<Root>,
}

/// Where a part of a value comes from: `base` is the slot of the whole value, `steps`
/// the fields from there to the part.
#[derive(Clone)]
struct Root {
    base: String,
    steps: Vec<String>,
    /// The way to the part goes through a pointer.
    arrow: bool,
}

fn nothing() -> Val {
    Val { op: String::new(), ty: void(), mem: false, lvalue: false, root: None }
}

fn never() -> Val {
    Val { op: String::new(), ty: Ty::Never, mem: false, lvalue: false, root: None }
}

/// A value that is not in memory.
fn immediate(op: impl Into<String>, ty: Ty) -> Val {
    Val { op: op.into(), ty, mem: false, lvalue: false, root: None }
}

/// A value in a place that has a name.
fn place(ptr: impl Into<String>, ty: Ty) -> Val {
    Val { op: ptr.into(), ty, mem: true, lvalue: true, root: None }
}

/// Where the value of a block, `if` or `switch by` goes.
struct Dest {
    ptr: String,
    ty: Ty,
}

#[derive(Clone)]
struct Local {
    name: String,
    /// The pointer to the value: a stack slot, or the allocation of a `heap` variable.
    c: String,
    ty: Ty,
    /// The slot of the flag that is true while this local still owns its value.
    live: Option<String>,
    /// The value lives in a heap allocation, which is given back at the end.
    heap: bool,
    /// The enum variant this local is known to hold while compiling, if any.
    variant: Option<String>,
}

/// A loop around the current point.
struct Loop {
    /// The number of scopes that were open outside it.
    depth: usize,
    /// Where `continue` and `break` go.
    next: String,
    end: String,
}

/// A function declared in an `extend` block.
#[derive(Clone)]
struct Method<'a> {
    decl: &'a FnDecl,
    /// The extended type, written with the block's generic parameters: `List<T>`.
    pattern: Ty,
    /// The generic parameters of the `extend` block.
    tparams: Vec<String>,
}

/// A function or method together with the types its generic parameters stand for.
#[derive(Clone)]
struct Instance<'a> {
    decl: &'a FnDecl,
    c: String,
    self_ty: Option<Ty>,
    map: TypeMap,
    /// For `dynamic` parameters: the variant each one is known to hold in this copy.
    narrow: Vec<(String, String)>,
}

/// The function that is being written, set aside while another one is written.
struct FnState {
    out: String,
    allocas: String,
    terminated: bool,
    scopes: Vec<Vec<Local>>,
    loops: Vec<Loop>,
    ret: Ty,
    owned: HashMap<String, String>,
    defer: Option<Vec<String>>,
    call_consumes: Vec<String>,
    fn_group: Option<(String, String)>,
    publishers: HashMap<String, (String, Ty)>,
    dbg_scope: Option<String>,
    dbg_loc: Option<String>,
    dbg_line: u64,
}

struct Gen<'a> {
    structs: HashMap<&'a str, &'a TypeDecl>,
    enums: HashMap<&'a str, &'a EnumDecl>,
    interfaces: HashMap<&'a str, &'a InterfaceDecl>,
    /// Top-level functions, with whether they are `extern`.
    fns: HashMap<&'a str, (&'a FnDecl, bool)>,
    methods: HashMap<String, Vec<Method<'a>>>,
    globals: HashMap<&'a str, Ty>,
    impls: HashSet<(String, String)>,
    info: &'a TypeInfo,
    block_modes: &'a HashMap<Span, Mode>,
    diags: Vec<Diag>,
    options: Options,

    // Sections of the output, in order.
    /// The named types.
    decls: String,
    /// The bytes of the texts written in the program.
    strings: String,
    string_names: HashMap<String, String>,
    /// The module-level variables.
    globals_ll: String,
    /// The C functions the program declares.
    externs: String,
    /// Functions that release, copy and compare values.
    glue: String,
    code: String,
    /// Names of the types and functions already written or queued.
    emitted: HashSet<String>,
    /// Instances that are used but not generated yet.
    pending: Vec<Instance<'a>>,

    // The function being generated.
    out: String,
    /// The stack slots of the function. They go in front of everything else.
    allocas: String,
    /// The current block has ended with a jump or a return.
    terminated: bool,
    counter: u32,
    /// How many closures were written so far.
    closures: u32,
    scopes: Vec<Vec<Local>>,
    loops: Vec<Loop>,
    ret: Ty,
    self_ty: Option<Ty>,
    /// The types the generic parameters stand for in this instance.
    subst: TypeMap,
    /// Temporaries that own their value: the slot of each, and the slot of its flag.
    owned: HashMap<String, String>,
    /// While the arguments of a call are converted: the temporaries they take over.
    defer: Option<Vec<String>>,
    /// The temporaries that the next call takes over.
    call_consumes: Vec<String>,

    // Tasks.
    /// The declaration behind every function that was asked for, by its name in the output.
    instances: HashMap<String, &'a FnDecl>,
    /// The call that is not written out but kept, because an `invoke` starts it as a task.
    capture_span: Option<Span>,
    captured: Option<task::Captured>,
    /// The group of the tasks that belong to the function being generated: its slot,
    /// and the flag that says whether it was made.
    fn_group: Option<(String, String)>,
    /// How many tasks were written so far.
    tasks: u32,
    /// The live values of the routine being generated: for the slot of each, the slot
    /// that holds where the caller keeps it, and its type.
    publishers: HashMap<String, (String, Ty)>,
    /// The size of the stack that the routine value called last asks for.
    value_stack: Option<String>,

    // For a debugger.
    /// The metadata nodes, in order: node `i` is `!i`.
    meta: Vec<String>,
    /// The node of each source file, by its start.
    dbg_files: HashMap<u32, String>,
    /// The node that describes each type, by the name of the type.
    dbg_types: HashMap<String, String>,
    /// The node of the function being generated.
    dbg_scope: Option<String>,
    /// The node of the line being generated.
    dbg_loc: Option<String>,
    dbg_line: u64,
}

/// What kind of number a type is.
#[derive(Clone, Copy, PartialEq)]
enum Num {
    Int { bits: u32, signed: bool },
    Float { bits: u32 },
}

fn num(ty: &Ty) -> Option<Num> {
    let int = |bits, signed| Some(Num::Int { bits, signed });
    match ty {
        Ty::IntLit => int(64, true),
        Ty::FloatLit => Some(Num::Float { bits: 64 }),
        Ty::Prim(prim) => match prim {
            PrimTy::Int8 => int(8, true),
            PrimTy::Int16 => int(16, true),
            PrimTy::Int32 => int(32, true),
            PrimTy::Int | PrimTy::Int64 => int(64, true),
            PrimTy::Uint8 => int(8, false),
            PrimTy::Uint16 => int(16, false),
            PrimTy::Uint32 | PrimTy::Char => int(32, false),
            PrimTy::Uint64 => int(64, false),
            PrimTy::Bool => int(1, false),
            PrimTy::Float32 => Some(Num::Float { bits: 32 }),
            PrimTy::Float | PrimTy::Float64 => Some(Num::Float { bits: 64 }),
            _ => None,
        },
        _ => None,
    }
}

fn num_ll(n: Num) -> String {
    match n {
        Num::Int { bits, .. } => format!("i{bits}"),
        Num::Float { bits: 32 } => "float".to_string(),
        Num::Float { .. } => "double".to_string(),
    }
}

/// A floating-point number as LLVM writes it: the bits of the `double`.
fn float_const(value: f64) -> String {
    format!("0x{:016X}", value.to_bits())
}

impl<'a> Gen<'a> {
    fn unsupported(&mut self, what: &str, span: Span) {
        self.diags.push(Diag::new(format!("not supported by the code generator yet: {what}"), span));
    }

    /// A name that nothing else in the output has.
    fn fresh(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}_{}", self.counter)
    }

    /// How a pointer is written.
    fn p(&self) -> &'static str {
        if self.options.opaque_pointers { "ptr" } else { "i8*" }
    }

    // ----- types -----

    /// The room a value of this type takes, and how it is aligned, in bytes. Follows
    /// the rules LLVM and C use on 64-bit machines.
    fn layout(&self, ty: &Ty) -> (u64, u64) {
        if let Some(n) = num(ty) {
            let bytes = match n {
                Num::Int { bits, .. } | Num::Float { bits } => (bits as u64).div_ceil(8),
            };
            return (bytes, bytes);
        }
        match ty {
            Ty::Prim(PrimTy::Str) | Ty::Slice(_) | Ty::Function(..) => (16, 8),
            Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_) if self.object_of(ty).is_some() => (16, 8),
            Ty::Ptr(_) | Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_) => (8, 8),
            Ty::Failable(inner) => self.struct_layout(&[Ty::Prim(PrimTy::Bool), (**inner).clone()]),
            Ty::Errorable(value, error) => {
                let mut parts = vec![Ty::Prim(PrimTy::Bool)];
                if !shared::is_void(value) {
                    parts.push((**value).clone());
                }
                parts.push((**error).clone());
                self.struct_layout(&parts)
            }
            Ty::Tuple(parts) => self.struct_layout(parts),
            Ty::Array(inner, len) => {
                let (size, align) = self.layout(inner);
                (size * *len as u64, align)
            }
            Ty::Variant(..) | Ty::Dynamic(_) => self.layout(&Self::whole(ty)),
            Ty::Named(..) => {
                if let Some(fields) = self.fields_of(ty) {
                    if fields.is_empty() {
                        return (1, 1);
                    }
                    let parts: Vec<Ty> = fields.into_iter().map(|(_, t)| t).collect();
                    self.struct_layout(&parts)
                } else if self.variants_of(ty).is_some() {
                    match self.enum_words(ty) {
                        0 => (4, 4),
                        words => (8 + 8 * words, 8),
                    }
                } else {
                    (8, 8)
                }
            }
            _ => (8, 8),
        }
    }

    fn struct_layout(&self, parts: &[Ty]) -> (u64, u64) {
        let mut size = 0u64;
        let mut align = 1u64;
        for part in parts {
            let (part_size, part_align) = self.layout(part);
            size = size.div_ceil(part_align) * part_align + part_size;
            align = align.max(part_align);
        }
        (size.div_ceil(align) * align, align)
    }

    /// How many 8-byte words the largest variant of an enum needs for what it carries.
    fn enum_words(&self, ty: &Ty) -> u64 {
        let variants = self.variants_of(ty).unwrap_or_default();
        variants.iter().map(|(_, payload)| self.struct_layout(payload).0.div_ceil(8)).max().unwrap_or(0)
    }

    /// The LLVM type for an hkl type. Writes the definition of a `type` or `enum` on
    /// first use.
    fn ll(&mut self, ty: &Ty, span: Span) -> String {
        if let Some(n) = num(ty) {
            return num_ll(n);
        }
        let p = self.p();
        match ty {
            Ty::Prim(PrimTy::Void) | Ty::Never => "void".to_string(),
            Ty::Prim(PrimTy::Str) => format!("{{ {p}, i64 }}"),
            Ty::Prim(prim) => {
                self.unsupported(&format!("the type `{}`", prim.as_str()), span);
                "double".to_string()
            }
            Ty::Named(name, _) => {
                let known = self.structs.contains_key(name.as_str()) || self.enums.contains_key(name.as_str());
                if !known {
                    self.unsupported(&format!("the type `{name}`, which needs the standard library"), span);
                    return "i64".into();
                }
                if !shared::is_concrete(ty) {
                    self.unsupported(
                        &format!("the type `{ty}`, whose generic arguments are not all known: write them out"),
                        span,
                    );
                    return "i64".into();
                }
                self.define_named(ty, span);
                format!("%hkl_{}", self.mangle(ty))
            }
            Ty::Variant(..) | Ty::Dynamic(_) => {
                let whole = Self::whole(ty);
                self.ll(&whole, span)
            }
            // A value of an interface: the value, and how its type does what the
            // interface asks.
            Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_) if self.object_of(ty).is_some() => format!("{{ {p}, {p} }}"),
            Ty::Ptr(_) | Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_) => p.to_string(),
            Ty::Failable(inner) => format!("{{ i1, {} }}", self.ll(inner, span)),
            Ty::Errorable(value, error) => {
                let error = self.ll(error, span);
                if shared::is_void(value) {
                    format!("{{ i1, {error} }}")
                } else {
                    format!("{{ i1, {}, {error} }}", self.ll(value, span))
                }
            }
            Ty::Array(inner, len) => format!("[{len} x {}]", self.ll(inner, span)),
            Ty::Slice(_) => format!("{{ {p}, i64 }}"),
            // What it captured, and its code.
            Ty::Function(..) => format!("{{ {p}, {p} }}"),
            Ty::Tuple(parts) if !parts.is_empty() => self.struct_ll(parts, span),
            Ty::Unknown => {
                self.unsupported("a value whose type is not known", span);
                "i64".into()
            }
            other => {
                self.unsupported(&format!("the type `{other}`"), span);
                "i64".into()
            }
        }
    }

    /// Whether a type is an interface: something that stands for any type implementing it.
    fn is_interface(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named(name, _) if self.interfaces.contains_key(name.as_str()) && !self.structs.contains_key(name.as_str()) && !self.enums.contains_key(name.as_str()))
    }

    /// For `heap<Shape>`, `ref Shape` and `borrow Shape`, where `Shape` is an
    /// interface: the interface.
    fn object_of(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Heap(inner) | Ty::Ref(inner) | Ty::Borrow(inner) => match &**inner {
                Ty::Named(name, _) if self.is_interface(inner) => Some(name.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The struct type that holds these parts one after the other.
    fn struct_ll(&mut self, parts: &[Ty], span: Span) -> String {
        let parts: Vec<String> = parts.iter().map(|part| self.ll(part, span)).collect();
        format!("{{ {} }}", parts.join(", "))
    }

    /// Writes the definition of a `type` or `enum` instance.
    fn define_named(&mut self, ty: &Ty, span: Span) {
        let name = format!("%hkl_{}", self.mangle(ty));
        if !self.emitted.insert(name.clone()) {
            return;
        }
        let body = if let Some(fields) = self.fields_of(ty) {
            if fields.is_empty() {
                "{ i8 }".to_string()
            } else {
                let parts: Vec<Ty> = fields.into_iter().map(|(_, t)| t).collect();
                self.struct_ll(&parts, span)
            }
        } else {
            // The variants are checked here, so a type that cannot be built is reported.
            for (_, payload) in self.variants_of(ty).unwrap_or_default() {
                for part in &payload {
                    self.ll(part, span);
                }
            }
            match self.enum_words(ty) {
                0 => "{ i32 }".to_string(),
                words => format!("{{ i32, [{words} x i64] }}"),
            }
        };
        self.decls.push_str(&format!("{name} = type {body}\n"));
    }

    /// The type of a function, for a call through a pointer.
    fn fn_ll(&self, ret: &str, params: &[String]) -> String {
        format!("{ret} ({})", params.join(", "))
    }

    // ----- numbers -----

    /// Turns a number of type `from` into one of type `to`. Anything that is not a
    /// number, or already has the right form, is handed back as it is.
    fn convert(&mut self, op: String, from: &Ty, to: &Ty) -> String {
        let (Some(a), Some(b)) = (num(from), num(to)) else { return op };
        let (from_ll, to_ll) = (num_ll(a), num_ll(b));
        if from_ll == to_ll {
            return op;
        }
        let how = match (a, b) {
            // Anything but zero is true.
            (Num::Int { .. }, Num::Int { bits: 1, .. }) => return self.def(format!("icmp ne {from_ll} {op}, 0")),
            (Num::Float { .. }, Num::Int { bits: 1, .. }) => return self.def(format!("fcmp une {from_ll} {op}, 0.0")),
            (Num::Int { bits: x, signed }, Num::Int { bits: y, .. }) => {
                if x > y {
                    "trunc"
                } else if signed {
                    "sext"
                } else {
                    "zext"
                }
            }
            (Num::Int { signed: true, .. }, Num::Float { .. }) => "sitofp",
            (Num::Int { signed: false, .. }, Num::Float { .. }) => "uitofp",
            (Num::Float { .. }, Num::Int { signed: true, .. }) => "fptosi",
            (Num::Float { .. }, Num::Int { signed: false, .. }) => "fptoui",
            (Num::Float { bits: x }, Num::Float { bits: y }) => {
                if x > y { "fptrunc" } else { "fpext" }
            }
        };
        self.def(format!("{how} {from_ll} {op} to {to_ll}"))
    }

    /// The type two numbers are brought to before they are compared.
    fn common(left: &Ty, right: &Ty) -> Ty {
        let literal = |t: &Ty| matches!(t, Ty::IntLit | Ty::FloatLit);
        match (num(left), num(right)) {
            (Some(a), Some(b)) => {
                if literal(left) && !literal(right) {
                    return right.clone();
                }
                if literal(right) && !literal(left) {
                    return left.clone();
                }
                match (a, b) {
                    (Num::Float { bits: x }, Num::Float { bits: y }) => if x >= y { left.clone() } else { right.clone() },
                    (Num::Float { .. }, _) => left.clone(),
                    (_, Num::Float { .. }) => right.clone(),
                    (Num::Int { bits: x, .. }, Num::Int { bits: y, .. }) => if x >= y { left.clone() } else { right.clone() },
                }
            }
            _ => left.clone(),
        }
    }
}
