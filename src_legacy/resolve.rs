//! Name resolution: checks that every name refers to something that exists
//! and is used the way it was declared. It does not compute types yet.
//!
//! Checked here: unknown and duplicate names, generic argument counts,
//! lifetimes, `self` / `Self`, enum variants in patterns, argument counts,
//! passing modes at call sites, interface conformance, field initialisers,
//! and `break` / `continue` outside a loop.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{PrimTy, Span};

/// Reports every resolution error in the module, in source order.
pub fn resolve(module: &Module) -> Vec<Diag> {
    resolve_modes(module).0
}

/// Like `resolve`, and also returns the modes that `mode` blocks give to variables
/// written without one, keyed by the span of the variable expression.
pub fn resolve_modes(module: &Module) -> (Vec<Diag>, HashMap<Span, Mode>) {
    let mut r = Resolver {
        types: HashMap::new(),
        values: HashMap::new(),
        methods: HashMap::new(),
        diags: Vec::new(),
        type_params: Vec::new(),
        lifetimes: Vec::new(),
        scopes: Vec::new(),
        self_ty: None,
        in_interface: false,
        in_auto: false,
        field_vars: Vec::new(),
        in_pattern: false,
        has_self: false,
        in_routine: false,
        mut_globals: HashSet::new(),
        own_copies: HashSet::new(),
        outer_locals: Vec::new(),
        loops: 0,
        mode_blocks: Vec::new(),
        block_modes: HashMap::new(),
        file_starts: &module.file_starts,
        imports: &module.file_imports,
        file_names: &module.file_names,
        builtin_file: module.builtin_file,
        current_file: 0,
        homes: HashMap::new(),
    };
    r.collect(module);
    for item in &module.items {
        r.item(item);
    }
    r.diags.sort_by_key(|d| d.span.start);
    (r.diags, r.block_modes)
}

#[derive(Clone, Copy)]
enum TypeDef<'a> {
    Struct(&'a TypeDecl),
    Enum(&'a EnumDecl),
    Interface(&'a InterfaceDecl),
    /// Another name for a type. What it stands for is put in after name resolution.
    Alias(&'a AliasDecl),
    /// Provided by the compiler until the standard library exists.
    /// `methods` is set for interfaces and lists the methods to implement.
    Builtin { params: usize, methods: Option<&'static [&'static str]> },
}

#[derive(Clone, Copy)]
enum ValueDef<'a> {
    Fn(&'a FnDecl),
    Global,
    /// A `const`. It is a value, not a place: it needs no passing mode.
    Const,
}

/// What a type path refers to.
enum Found<'a> {
    Struct(&'a TypeDecl),
    Enum,
    Variant(&'a Variant),
    Interface,
    /// A generic parameter, `Self` in an interface, or a built-in type: nothing more is known.
    Opaque,
}

struct Resolver<'a> {
    types: HashMap<&'a str, TypeDef<'a>>,
    values: HashMap<&'a str, ValueDef<'a>>,
    /// Functions declared in `extend` blocks, by the name of the extended type.
    methods: HashMap<String, Vec<&'a FnDecl>>,
    diags: Vec<Diag>,
    type_params: Vec<&'a str>,
    lifetimes: Vec<&'a str>,
    /// Local variables, innermost scope last.
    scopes: Vec<HashSet<&'a str>>,
    /// Name of the type being extended, if any.
    self_ty: Option<String>,
    in_interface: bool,
    /// Inside an `auto` method of an interface: `type_name` and `variant_name` are known.
    in_auto: bool,
    /// The names of the `for field in self` loops around the current point.
    field_vars: Vec<&'a str>,
    /// True while resolving a `switch by` pattern, which never repeats generic arguments:
    /// the value being switched over decides them.
    in_pattern: bool,
    /// Whether the current function has a `self` parameter.
    has_self: bool,
    /// The function being looked at is a routine.
    in_routine: bool,
    /// The module-level variables that are `mut`.
    mut_globals: HashSet<&'a str>,
    /// The ones the routine being looked at was warned about already.
    own_copies: HashSet<&'a str>,
    /// Inside a closure: the variables of the functions around it. They are out of
    /// reach unless captured.
    outer_locals: Vec<&'a str>,
    loops: u32,
    /// Enclosing `mode` blocks, innermost last: the mode and the variables it covers
    /// (`None` covers all).
    mode_blocks: Vec<(Mode, Option<Vec<&'a str>>)>,
    /// The modes that `mode` blocks supplied, for the type checker.
    block_modes: HashMap<Span, Mode>,
    file_starts: &'a [u32],
    /// For each file, the files it imports.
    imports: &'a [Vec<FileImport>],
    file_names: &'a [String],
    builtin_file: Option<usize>,
    /// The file of the declaration being checked.
    current_file: usize,
    /// For every module-level name: the file it is declared in and whether it is `public`.
    homes: HashMap<&'a str, (usize, bool)>,
}

/// For a name of the standard library that is used without its import: what to add.
fn std_hint(name: &str) -> &'static str {
    match name {
        "List" => ": add `import std::list;`",
        "String" => ": add `import std::string;`",
        "Map" => ": add `import std::map;`",
        "print" | "println" | "print_int" | "print_float" | "print_char" | "eprint" | "eprintln" | "read_line" => ": add `import std::io;`",
        _ => "",
    }
}

fn is_upper(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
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

/// Whether an argument passed with mode `arg` is accepted by a parameter declared `param`.
/// A `move` parameter also takes a copy, which leaves the caller's value intact.
fn mode_fits(param: Mode, arg: Mode) -> bool {
    param == arg || (param == Mode::Move && matches!(arg, Mode::Copy | Mode::Deep))
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// The variable a place starts from: `a` in `a.b[0]`.
fn root(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::SelfValue => Some("self"),
        ExprKind::Path(segments) => Some(segments[0].name.as_str()),
        ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } | ExprKind::Index { recv, .. } => root(recv),
        _ => None,
    }
}

/// The name under which the methods of an extended type are stored.
fn type_key(ty: &Type) -> Option<String> {
    match &ty.kind {
        TypeKind::Path(path) if path.segments.len() == 1 => Some(path.segments[0].clone()),
        TypeKind::Prim(prim) => Some(prim.as_str().to_string()),
        _ => None,
    }
}

impl<'a> Resolver<'a> {
    fn err(&mut self, msg: impl Into<String>, span: Span) {
        self.diags.push(Diag::new(msg, span));
    }

    // ----- collecting declarations -----

    fn collect(&mut self, module: &'a Module) {
        for item in &module.items {
            let home = (file_index(self.file_starts, item.span), item.public);
            let names: Vec<&'a str> = match &item.kind {
                ItemKind::Type(d) => vec![&d.name],
                ItemKind::Enum(d) => vec![&d.name],
                ItemKind::Interface(d) => vec![&d.name],
                ItemKind::Alias(d) => vec![&d.name],
                ItemKind::Fn(f) => vec![&f.name],
                ItemKind::Global(v) => vec![&v.name],
                ItemKind::Extern(block) => block.fns.iter().map(|f| f.name.as_str()).collect(),
                ItemKind::Import(_) | ItemKind::Extend(_) => Vec::new(),
            };
            for name in names {
                self.homes.entry(name).or_insert(home);
            }
        }
        let builtins: [(&str, usize, Option<&'static [&'static str]>); 4] = [
            ("Error", 0, None),
            ("Drop", 0, Some(&["drop"])),
            ("Deepcopy", 0, Some(&["deepcopy"])),
            ("From", 1, Some(&["from"])),
        ];
        for (name, params, methods) in builtins {
            self.types.insert(name, TypeDef::Builtin { params, methods });
        }

        for item in &module.items {
            match &item.kind {
                ItemKind::Type(d) => self.declare_type(&d.name, TypeDef::Struct(d), item.span),
                ItemKind::Enum(d) => self.declare_type(&d.name, TypeDef::Enum(d), item.span),
                ItemKind::Interface(d) => self.declare_type(&d.name, TypeDef::Interface(d), item.span),
                ItemKind::Fn(f) => self.declare_value(&f.name, ValueDef::Fn(f), item.span),
                ItemKind::Alias(d) => self.declare_type(&d.name, TypeDef::Alias(d), item.span),
                ItemKind::Global(v) if v.constant => self.declare_value(&v.name, ValueDef::Const, item.span),
                ItemKind::Global(v) => {
                    if v.mutable {
                        self.mut_globals.insert(&v.name);
                    }
                    self.declare_value(&v.name, ValueDef::Global, item.span)
                }
                ItemKind::Extern(block) => {
                    for f in &block.fns {
                        self.declare_value(&f.name, ValueDef::Fn(f), f.span);
                    }
                }
                ItemKind::Import(_) | ItemKind::Extend(_) => {}
            }
        }

        // Methods, once all types are known.
        let mut inherent: HashSet<(String, &str)> = HashSet::new();
        for item in &module.items {
            let ItemKind::Extend(ext) = &item.kind else { continue };
            let (Some(key), ExtendBody::Methods(methods)) = (type_key(&ext.target), &ext.body) else { continue };
            for f in methods {
                if ext.interface.is_none() && !inherent.insert((key.clone(), f.name.as_str())) {
                    self.err(format!("`{key}` already has a function named `{}`", f.name), f.span);
                }
                self.methods.entry(key.clone()).or_default().push(f);
            }
        }
    }

    fn declare_type(&mut self, name: &'a str, def: TypeDef<'a>, span: Span) {
        // A declaration may replace a built-in stand-in, as the built-in file does for `Error`.
        if matches!(self.types.insert(name, def), Some(old) if !matches!(old, TypeDef::Builtin { .. })) {
            self.err(format!("the type name `{name}` is already used"), span);
        }
    }

    fn declare_value(&mut self, name: &'a str, def: ValueDef<'a>, span: Span) {
        if self.values.insert(name, def).is_some() {
            self.err(format!("the name `{name}` is already used"), span);
        }
    }

    // ----- declarations -----

    /// Whether a module-level name is declared in another file without `public`.
    /// Why a module-level name cannot be used in the current file, if it cannot: it is
    /// private to another file, or it belongs to a module this file does not import.
    fn out_of_reach(&self, name: &str) -> Option<String> {
        let (file, public) = *self.homes.get(name)?;
        if file == self.current_file {
            return None;
        }
        // The internal name of a declaration that shares its name with others ends in `__m<file>`.
        let shown = name.split("__m").next().unwrap_or(name);
        if !public {
            return Some(format!("`{shown}` is private to its file: declare it `public` to use it here"));
        }
        if Some(file) == self.builtin_file {
            return None;
        }
        let Some(imports) = self.imports.get(self.current_file) else { return None };
        let of_file: Vec<&FileImport> = imports.iter().filter(|import| import.file == file).collect();
        if of_file.iter().any(|import| import.names.as_ref().is_none_or(|names| names.iter().any(|n| n == shown))) {
            return None;
        }
        if !of_file.is_empty() {
            return Some(format!("`{shown}` is not among the names this file imports from its module: add it to the list in `{{ ... }}`"));
        }
        let module = self.file_names.get(file).map(|n| n.trim_end_matches(".hkl").replace(['/', '\\'], "::"));
        Some(match module {
            Some(module) => format!("`{shown}` is declared in a module this file does not import: add `import {module};`"),
            None => format!("`{shown}` is declared in a module this file does not import"),
        })
    }

    fn item(&mut self, item: &'a Item) {
        self.current_file = file_index(self.file_starts, item.span);
        let (types, lifetimes) = (self.type_params.len(), self.lifetimes.len());
        match &item.kind {
            ItemKind::Import(import) => {
                self.err(
                    format!("cannot find module `{}`", import.path.join("::")),
                    item.span,
                );
            }
            ItemKind::Type(d) => {
                self.generics(&d.generics);
                let mut seen = HashSet::new();
                for field in &d.fields {
                    if !seen.insert(field.name.as_str()) {
                        self.err(format!("`{}` already has a field named `{}`", d.name, field.name), field.span);
                    }
                    self.ty(&field.ty);
                }
            }
            ItemKind::Enum(d) => {
                self.generics(&d.generics);
                let mut seen = HashSet::new();
                for variant in &d.variants {
                    if !seen.insert(variant.name.as_str()) {
                        self.err(format!("`{}` already has a variant named `{}`", d.name, variant.name), variant.span);
                    }
                    for ty in &variant.payload {
                        self.ty(ty);
                    }
                }
            }
            ItemKind::Interface(d) => {
                self.generics(&d.generics);
                for sup in &d.supers {
                    self.interface(sup);
                }
                self.in_interface = true;
                let mut seen = HashSet::new();
                for f in &d.methods {
                    if !seen.insert(f.name.as_str()) {
                        self.err(format!("`{}` already has a method named `{}`", d.name, f.name), f.span);
                    }
                    self.function(f);
                }
                for f in &d.autos {
                    if !d.methods.iter().any(|m| m.name == f.name) {
                        self.err(format!("`{}` has no method `{}` that this could be the `auto` version of", d.name, f.name), f.span);
                    }
                    self.in_auto = true;
                    self.function(f);
                    self.in_auto = false;
                }
                self.in_interface = false;
            }
            ItemKind::Extend(ext) => self.extend(ext),
            ItemKind::Fn(f) => self.function(f),
            ItemKind::Alias(d) => {
                let (types, lifetimes) = (self.type_params.len(), self.lifetimes.len());
                self.generics(&d.generics);
                self.ty(&d.target);
                self.type_params.truncate(types);
                self.lifetimes.truncate(lifetimes);
            }
            ItemKind::Global(v) => {
                self.ty(&v.ty);
                if let Some(init) = &v.init {
                    self.stored(init);
                }
            }
            ItemKind::Extern(block) => {
                for f in &block.fns {
                    self.function(f);
                }
            }
        }
        self.type_params.truncate(types);
        self.lifetimes.truncate(lifetimes);
    }

    fn generics(&mut self, generics: &'a [GenericParam]) {
        for g in generics {
            let taken = self.type_params.contains(&g.name.as_str()) || self.lifetimes.contains(&g.name.as_str());
            if taken {
                self.err(format!("the generic parameter `{}` is already declared", g.name), g.span);
            }
            match &g.kind {
                GenericParamKind::Lifetime => self.lifetimes.push(&g.name),
                GenericParamKind::Type { .. } => self.type_params.push(&g.name),
            }
        }
        // Bounds may mention any parameter of the same list.
        for g in generics {
            if let GenericParamKind::Type { bounds } = &g.kind {
                for bound in bounds {
                    self.interface(bound);
                }
            }
        }
    }

    fn extend(&mut self, ext: &'a ExtendDecl) {
        self.generics(&ext.generics);
        self.ty(&ext.target);
        let key = type_key(&ext.target);
        match &key {
            None => self.err("only a named type can be extended", ext.target.span),
            Some(name) if self.type_params.contains(&name.as_str()) => {
                self.err("a generic parameter cannot be extended; extend a concrete type", ext.target.span)
            }
            Some(_) => {}
        }

        if let Some(interface) = &ext.interface {
            self.interface(interface);
            if let ExtendBody::Methods(methods) = &ext.body {
                self.conformance(interface, methods, ext.target.span);
            }
        }

        if let ExtendBody::Methods(methods) = &ext.body {
            self.self_ty = key;
            for f in methods {
                self.function(f);
            }
            self.self_ty = None;
        }
    }

    /// Checks that `methods` are exactly the ones the interface asks for.
    fn conformance(&mut self, interface: &'a Type, methods: &'a [FnDecl], at: Span) {
        let TypeKind::Path(path) = &interface.kind else { return };
        let name = path.segments[0].as_str();
        let (allowed, required): (Vec<&str>, Vec<&str>) = match self.types.get(name) {
            Some(TypeDef::Interface(d)) => (
                d.methods.iter().map(|m| m.name.as_str()).collect(),
                d.methods.iter().filter(|m| m.body.is_none()).map(|m| m.name.as_str()).collect(),
            ),
            Some(TypeDef::Builtin { methods: Some(list), .. }) => (list.to_vec(), list.to_vec()),
            _ => return,
        };
        for f in methods {
            if !allowed.contains(&f.name.as_str()) {
                self.err(format!("the interface `{name}` has no method `{}`", f.name), f.span);
            }
        }
        let missing: Vec<String> = required
            .iter()
            .filter(|r| !methods.iter().any(|f| f.name == **r))
            .map(|r| format!("`{r}`"))
            .collect();
        if !missing.is_empty() {
            self.err(format!("this does not implement all of `{name}`: missing {}", missing.join(", ")), at);
        }
    }

    fn function(&mut self, f: &'a FnDecl) {
        let (types, lifetimes) = (self.type_params.len(), self.lifetimes.len());
        self.generics(&f.generics);
        if let Some(lifetime) = &f.ret_lifetime {
            self.lifetime(lifetime, f.ret.span);
        }
        self.moded_ty(f.ret_mode, &f.ret);

        let mut scope = HashSet::new();
        self.has_self = false;
        self.in_routine = f.routine.is_some();
        self.own_copies.clear();
        for (i, param) in f.params.iter().enumerate() {
            if let Some(lifetime) = &param.lifetime {
                self.lifetime(lifetime, param.span);
            }
            match &param.kind {
                ParamKind::SelfParam => {
                    if self.self_ty.is_none() && !self.in_interface {
                        self.err("`self` is only available in functions inside `extend` or `interface`", param.span);
                    } else if i != 0 {
                        self.err("`self` must be the first parameter", param.span);
                    }
                    self.has_self = true;
                }
                ParamKind::Named { ty, name } => {
                    self.moded_ty(param.mode, ty);
                    if matches!(self.values.get(name.as_str()), Some(ValueDef::Const)) && self.out_of_reach(name).is_none() {
                        self.err(format!("`{name}` is a constant: a parameter cannot have its name"), param.span);
                    }
                    if !scope.insert(name.as_str()) {
                        self.err(format!("the parameter `{name}` is declared twice"), param.span);
                    }
                }
            }
        }

        // The live values of a routine are variables of it.
        if let Some(routine) = &f.routine {
            for live in &routine.lives {
                self.ty(&live.ty);
                self.expr(&live.init);
                if !scope.insert(live.name.as_str()) {
                    self.err(format!("`{}` is already a parameter or a live value of this routine", live.name), live.span);
                }
            }
        }

        if let Some(body) = &f.body {
            let outer_loops = std::mem::replace(&mut self.loops, 0);
            let outer_scopes = std::mem::replace(&mut self.scopes, vec![scope]);
            let outer_modes = std::mem::take(&mut self.mode_blocks);
            self.block(body);
            self.mode_blocks = outer_modes;
            self.scopes = outer_scopes;
            self.loops = outer_loops;
        }
        self.has_self = false;
        self.type_params.truncate(types);
        self.lifetimes.truncate(lifetimes);
    }

    // ----- types -----

    fn lifetime(&mut self, name: &str, span: Span) {
        if !self.lifetimes.contains(&name) {
            self.err(
                format!("the lifetime `{name}` is not declared: add it to the generic parameters, like `<{name}>`"),
                span,
            );
        }
    }

    /// Resolves a type path. Reports an error and returns `None` if it names nothing.
    fn lookup(&mut self, path: &'a TypePath, span: Span) -> Option<Found<'a>> {
        for arg in &path.generics {
            self.ty(arg);
        }

        let first = path.segments[0].as_str();
        let extra = path.segments.len() - 1;
        if !is_upper(first) {
            self.err(format!("cannot find module `{first}`: modules are not implemented yet"), span);
            return None;
        }
        if self.type_params.contains(&first) {
            if extra > 0 || !path.generics.is_empty() {
                self.err(format!("the generic parameter `{first}` cannot be followed by `::` or `<`"), span);
                return None;
            }
            return Some(Found::Opaque);
        }

        let name = if first == "Self" {
            match &self.self_ty {
                Some(key) => key.clone(),
                None if self.in_interface => return Some(Found::Opaque),
                None => {
                    self.err("`Self` is only available inside `extend` or `interface`", span);
                    return None;
                }
            }
        } else {
            first.to_string()
        };

        let Some(def) = self.types.get(name.as_str()).copied() else {
            // `Self` in `extend int { ... }`.
            if PrimTy::from_word(&name).is_some() {
                return Some(Found::Opaque);
            }
            self.err(format!("cannot find the type `{name}`{}", std_hint(&name)), span);
            return None;
        };
        if let Some(msg) = self.out_of_reach(&name) {
            self.err(msg, span);
            return None;
        }

        if first != "Self" && !(self.in_pattern && path.generics.is_empty()) {
            let (type_params, all_params) = match def {
                TypeDef::Struct(d) => count_generics(&d.generics),
                TypeDef::Enum(d) => count_generics(&d.generics),
                TypeDef::Interface(d) => count_generics(&d.generics),
                TypeDef::Alias(d) => count_generics(&d.generics),
                TypeDef::Builtin { params, .. } => (params, params),
            };
            // Lifetime arguments may be left out.
            let given = path.generics.len();
            if given != type_params && given != all_params {
                self.err(
                    format!("`{name}` takes {}, but {given} were given", plural(type_params, "generic argument")),
                    span,
                );
            }
        }

        match def {
            TypeDef::Struct(d) if extra == 0 => Some(Found::Struct(d)),
            TypeDef::Enum(_) if extra == 0 => Some(Found::Enum),
            TypeDef::Enum(d) if extra == 1 => {
                let wanted = &path.segments[1];
                match d.variants.iter().find(|v| v.name == *wanted) {
                    Some(variant) => Some(Found::Variant(variant)),
                    None => {
                        self.err(format!("the enum `{name}` has no variant `{wanted}`"), span);
                        None
                    }
                }
            }
            TypeDef::Interface(_) | TypeDef::Builtin { methods: Some(_), .. } if extra == 0 => Some(Found::Interface),
            // `Error::NotFound`: the variants of the built-in enum are not fixed yet.
            TypeDef::Builtin { methods: None, .. } if extra <= 1 => Some(Found::Opaque),
            // What an alias stands for is checked once it has been put in.
            TypeDef::Alias(_) if extra <= 1 => Some(Found::Opaque),
            _ => {
                self.err(format!("`{}` is not a type", path.segments.join("::")), span);
                None
            }
        }
    }

    fn ty(&mut self, ty: &'a Type) {
        match &ty.kind {
            TypeKind::Prim(_) => {}
            TypeKind::Path(path) => {
                if let Some(Found::Interface) = self.lookup(path, ty.span) {
                    let name = &path.segments[0];
                    self.err(
                        format!("`{name}` is an interface: a value of it is written `heap<{name}>`, `ref {name}` or `borrow {name}`; or use a generic parameter, like `<T: {name}>`"),
                        ty.span,
                    );
                }
            }
            TypeKind::Heap(inner) => self.pointee(inner),
            TypeKind::Failable(inner) | TypeKind::Ptr(inner) | TypeKind::Slice(inner) | TypeKind::Array(inner, _) => self.ty(inner),
            TypeKind::ArrayNamed(inner, name) => {
                self.ty(inner);
                if let Some(msg) = self.out_of_reach(name) {
                    self.err(msg, ty.span);
                } else if !matches!(self.values.get(name.as_str()), Some(ValueDef::Const)) {
                    self.err(format!("the length of an array is a whole number or a constant, and `{name}` is not a constant"), ty.span);
                }
            }
            TypeKind::Errorable(value, error) => {
                self.ty(value);
                if let Some(error) = error {
                    self.ty(error);
                }
            }
            TypeKind::Dynamic(options) => {
                for option in options {
                    let ok = match &option.kind {
                        TypeKind::Path(path) => match self.lookup(path, option.span) {
                            Some(Found::Enum | Found::Variant(_) | Found::Opaque) | None => true,
                            Some(Found::Struct(_) | Found::Interface) => false,
                        },
                        _ => false,
                    };
                    if !ok {
                        self.err("`dynamic` only takes enums and enum variants", option.span);
                    }
                }
            }
            TypeKind::Tuple(items) => {
                for item in items {
                    self.ty(item);
                }
            }
            TypeKind::Ref { lifetime, inner } | TypeKind::Borrow { lifetime, inner } => {
                if let Some(lifetime) = lifetime {
                    self.lifetime(lifetime, ty.span);
                }
                self.pointee(inner);
            }
            TypeKind::Function { params, ret_mode, ret } => {
                for (mode, param) in params {
                    self.moded_ty(*mode, param);
                }
                self.moded_ty(*ret_mode, ret);
            }
            TypeKind::Lifetime(name) => self.lifetime(name, ty.span),
        }
    }

    /// The type behind `heap`, `ref` or `borrow`. There an interface may stand: the
    /// value is then any value whose type implements it.
    fn pointee(&mut self, ty: &'a Type) {
        match &ty.kind {
            TypeKind::Path(path) => {
                self.lookup(path, ty.span);
            }
            _ => self.ty(ty),
        }
    }

    /// The type of a parameter or a result that is passed with `mode`.
    fn moded_ty(&mut self, mode: Mode, ty: &'a Type) {
        if matches!(mode, Mode::Ref | Mode::Borrow) { self.pointee(ty) } else { self.ty(ty) }
    }

    /// A type used where an interface is expected: after `with`, or as a bound.
    fn interface(&mut self, ty: &'a Type) {
        let TypeKind::Path(path) = &ty.kind else {
            self.err("expected the name of an interface", ty.span);
            return;
        };
        match self.lookup(path, ty.span) {
            Some(Found::Interface) | None => {}
            Some(_) => self.err(format!("`{}` is not an interface", path.segments.join("::")), ty.span),
        }
    }

    // ----- statements -----

    fn is_local(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    fn declare_local(&mut self, name: &'a str, span: Span) {
        if name == "_" {
            return;
        }
        // A constant this file cannot see is no obstacle: the variable is all the name means here.
        if matches!(self.values.get(name), Some(ValueDef::Const)) && self.out_of_reach(name).is_none() {
            self.err(format!("`{name}` is a constant: a variable cannot have its name"), span);
            return;
        }
        let scope = self.scopes.last_mut().expect("locals are only declared inside functions");
        if !scope.insert(name) {
            self.err(format!("`{name}` is already declared in this block"), span);
        }
    }

    fn block(&mut self, block: &'a Block) {
        self.scopes.push(HashSet::new());
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let(decl) => {
                    self.ty(&decl.ty);
                    // The value is checked first: `int x = x;` must not see the new `x`.
                    if let Some(init) = &decl.init {
                        self.stored(init);
                    }
                    self.declare_local(&decl.name, decl.span);
                }
                Stmt::Expr(expr) => self.expr(expr),
            }
        }
        self.scopes.pop();
    }

    // ----- expressions -----

    /// A variable, or a part of one: these need a passing mode when handed to a function.
    fn is_place(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::SelfValue => true,
            ExprKind::Path(segments) => {
                let name = segments[0].name.as_str();
                segments.len() == 1
                    && (self.is_local(name) || matches!(self.values.get(name), Some(ValueDef::Global)))
            }
            // `field.value` in an `auto` method is a field of the value; `field.name` is a text.
            ExprKind::Field { recv, name } if matches!(&recv.kind, ExprKind::Path(s) if s.len() == 1 && self.field_vars.contains(&s[0].name.as_str())) => {
                name == "value"
            }
            // `xs[1..3]` makes a new view; it is not a part of the variable.
            ExprKind::Index { index, .. } if matches!(index.kind, ExprKind::Range { .. }) => false,
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } | ExprKind::Index { recv, .. } => {
                self.is_place(recv)
            }
            _ => false,
        }
    }

    /// The mode an enclosing `mode` block gives to a variable written without one.
    /// The innermost block that covers the variable wins.
    fn block_mode(&self, expr: &Expr) -> Option<Mode> {
        let name = root(expr)?;
        self.mode_blocks
            .iter()
            .rev()
            .find(|(_, vars)| vars.as_ref().is_none_or(|vars| vars.contains(&name)))
            .map(|(mode, _)| *mode)
    }

    /// A variable written without a mode, outside any `mode` block that covers it.
    fn lacks_mode(&self, expr: &Expr) -> bool {
        self.is_place(expr) && self.block_mode(expr).is_none()
    }

    /// Remembers the mode a `mode` block gives to `expr`, if it is a covered variable.
    fn record(&mut self, expr: &Expr) {
        if self.is_place(expr) {
            if let Some(mode) = self.block_mode(expr) {
                self.block_modes.insert(expr.span, mode);
            }
        }
    }

    /// A variable that is stored somewhere else must say how: `Memory b = move a;`.
    fn stored(&mut self, value: &'a Expr) {
        self.record(value);
        if self.lacks_mode(value) {
            self.err("a variable needs a mode here: write `move`, `copy`, `deep`, `ref` or `borrow` in front of it", value.span);
        }
        self.expr(value);
    }

    /// Checks call arguments. `params` is the callee's parameter list, when it is known.
    fn args(&mut self, args: &'a [Expr], params: Option<&'a [Param]>) {
        for (i, arg) in args.iter().enumerate() {
            let param_mode = params.and_then(|p| p.get(i)).map(|p| p.mode);
            self.record(arg);
            // The mode the argument is passed with, and whether a `mode` block supplied it.
            let given = match &arg.kind {
                ExprKind::Mode { mode, .. } => Some((*mode, false)),
                _ if self.is_place(arg) => self.block_mode(arg).map(|mode| (mode, true)),
                _ => None,
            };
            if self.lacks_mode(arg) {
                let hint = match param_mode {
                    Some(mode) => format!("this parameter is declared `{}`", mode_word(mode)),
                    None => "write `copy`, `deep`, `ref`, `borrow` or `move` in front of it".to_string(),
                };
                self.err(format!("a variable must be passed with a mode: {hint}"), arg.span);
            } else if let (Some((mode, from_block)), Some(param_mode)) = (given, param_mode) {
                if !mode_fits(param_mode, mode) {
                    let source = if from_block { "the enclosing `mode` block passes it" } else { "the argument is passed" };
                    self.err(
                        format!(
                            "this parameter is declared `{}`, but {source} with `{}`",
                            mode_word(param_mode),
                            mode_word(mode)
                        ),
                        arg.span,
                    );
                }
            }
            self.expr(arg);
        }
    }

    fn arg_count(&mut self, what: &str, expected: usize, given: usize, span: Span) {
        if expected != given {
            self.err(
                format!("{what} takes {}, but {given} were given", plural(expected, "argument")),
                span,
            );
        }
    }

    fn expr(&mut self, expr: &'a Expr) {
        match &expr.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None => {}
            ExprKind::Path(segments) => {
                self.value_path(segments, expr.span, None);
            }
            ExprKind::SelfValue => {
                if !self.has_self {
                    self.err("`self` is not available here: the function has no `self` parameter", expr.span);
                }
            }
            ExprKind::New { ty, args } => {
                self.ty(ty);
                let mut params = None;
                if let TypeKind::Path(path) = &ty.kind {
                    let name = path.segments[0].as_str();
                    let name = if name == "Self" { self.self_ty.clone().unwrap_or_default() } else { name.to_string() };
                    let custom = self.methods.get(&name).and_then(|m| m.iter().find(|f| f.name == "new")).copied();
                    if let Some(constructor) = custom {
                        self.arg_count(&format!("the constructor of `{name}`"), constructor.params.len(), args.len(), expr.span);
                        params = Some(constructor.params.as_slice());
                    } else if let Some(TypeDef::Struct(decl)) = self.types.get(name.as_str()).copied() {
                        self.arg_count(
                            &format!("`{name}` has {} and its constructor", plural(decl.fields.len(), "field")),
                            decl.fields.len(),
                            args.len(),
                            expr.span,
                        );
                    } else if let Some(TypeDef::Enum(_)) = self.types.get(name.as_str()) {
                        self.err(
                            format!("an enum value is made from a variant, like `{name}::Variant(...)`, not with `new`"),
                            expr.span,
                        );
                    }
                }
                self.args(args, params);
            }
            ExprKind::Init { ty, fields } => self.init(ty, fields, expr.span),
            ExprKind::Call { callee, args } => {
                let params = match &callee.kind {
                    ExprKind::Path(segments) => self.value_path(segments, callee.span, Some(args.len())),
                    _ => {
                        self.expr(callee);
                        None
                    }
                };
                self.args(args, params);
            }
            ExprKind::MethodCall { recv, args, .. } => {
                self.record(recv);
                if self.lacks_mode(recv) {
                    self.err(
                        "a variable must be passed with a mode: write `(ref x).method()` or `(borrow x).method()`",
                        recv.span,
                    );
                }
                self.expr(recv);
                self.args(args, None);
            }
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => self.expr(recv),
            ExprKind::Index { recv, index } => {
                self.expr(recv);
                self.expr(index);
            }
            ExprKind::Wait(inner) => self.expr(inner),
            ExprKind::Invoke { call, group, lives } => {
                for live in lives {
                    self.expr(live);
                }
                self.expr(call);
                if let Some(group) = group {
                    self.expr(group);
                }
            }
            ExprKind::Try(inner) | ExprKind::Mode { expr: inner, .. } | ExprKind::Unary { expr: inner, .. } => {
                self.expr(inner)
            }
            // The value moves into the allocation, so a variable says how: `heap move x`.
            ExprKind::Heap(inner) => self.stored(inner),
            ExprKind::Cast { expr: inner, ty } => {
                self.expr(inner);
                self.ty(ty);
            }
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Range { lo: lhs, hi: rhs } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Assign { op, target, value } => {
                let target_mode = match &target.kind {
                    ExprKind::Mode { mode, expr } if self.is_place(expr) => Some(*mode),
                    _ if self.is_place(target) => self.block_mode(target),
                    _ => None,
                };
                if let Some(Mode::Copy | Mode::Deep) = target_mode {
                    self.diags.push(Diag::warning(
                        "this assigns to a copy, which is dropped right away: the variable itself does not change",
                        target.span,
                    ));
                }
                self.expr(target);
                // `c += a` only reads `a`; plain `c = a` stores it.
                match op {
                    None => self.stored(value),
                    Some(_) => self.expr(value),
                }
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => {
                for item in items {
                    self.expr(item);
                }
            }
            ExprKind::Repeat { value, count } => {
                self.expr(value);
                self.expr(count);
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) => self.block(block),
            ExprKind::ModeBlock { mode, vars, body } => {
                if let Some(vars) = vars {
                    for name in vars {
                        let known = match name.as_str() {
                            "self" => self.has_self,
                            name => self.is_local(name) || matches!(self.values.get(name), Some(ValueDef::Global)),
                        };
                        if !known {
                            self.err(format!("cannot find the variable `{name}`"), expr.span);
                        }
                    }
                }
                let covered = vars.as_ref().map(|vars| vars.iter().map(String::as_str).collect());
                self.mode_blocks.push((*mode, covered));
                self.block(body);
                self.mode_blocks.pop();
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                if let Some(els) = els {
                    self.expr(els);
                }
            }
            ExprKind::While { cond, body } => {
                self.expr(cond);
                self.loops += 1;
                self.block(body);
                self.loops -= 1;
            }
            ExprKind::For { ty, var, iter, body, .. } => {
                self.ty(ty);
                self.record(iter);
                if self.lacks_mode(iter) {
                    self.err("the collection of a `for` loop needs a mode, like `for (T x in ref xs)`", iter.span);
                }
                self.expr(iter);
                self.scopes.push(HashSet::new());
                self.declare_local(var, expr.span);
                self.loops += 1;
                self.block(body);
                self.loops -= 1;
                self.scopes.pop();
            }
            ExprKind::Switch { subject, arms } => {
                self.expr(subject);
                for arm in arms {
                    self.scopes.push(HashSet::new());
                    self.pattern(&arm.pattern);
                    self.expr(&arm.body);
                    self.scopes.pop();
                }
            }
            ExprKind::Return(value) => {
                if let Some(value) = value {
                    self.expr(value);
                }
            }
            ExprKind::Break | ExprKind::Continue => {
                if self.loops == 0 {
                    self.err("`break` and `continue` are only allowed inside a loop", expr.span);
                }
            }
            ExprKind::Closure(closure) => self.closure(closure),
            ExprKind::FieldLoop { var, body } => {
                if !self.in_auto {
                    self.err("`for field in self` walks the fields of a type: it belongs in an `auto` method of an interface", expr.span);
                } else if !self.field_vars.is_empty() {
                    self.err("a loop over the fields cannot be inside another one", expr.span);
                }
                self.field_vars.push(var.as_str());
                self.block(body);
                self.field_vars.pop();
            }
            ExprKind::Format(parts) => {
                // The result is a `String`, which the file has to know.
                if !self.types.contains_key("String") || self.out_of_reach("String").is_some() {
                    self.err("`format` makes a `String`: add `import std::string;`", expr.span);
                }
                for part in parts {
                    if let FormatPart::Value(value) = part {
                        self.expr(value);
                    }
                }
            }
        }
    }

    fn closure(&mut self, closure: &'a Closure) {
        self.moded_ty(closure.ret_mode, &closure.ret);
        // The body sees its parameters and what it captures, nothing else of the
        // function around it.
        let mut scope = HashSet::new();
        let mut has_self = false;
        for capture in &closure.captures {
            let Some((mode, name)) = capture_of(capture) else { continue };
            if mode == Mode::Move && !closure.owning {
                self.err(
                    format!("this closure keeps what it captures in the function that makes it, so it cannot take `{name}` over: make the closure with `heap function ...`, or capture with `copy`, `ref` or `borrow`"),
                    capture.span,
                );
            }
            if name == "self" {
                has_self = true;
            } else if !self.is_local(name) {
                let msg = if self.values.contains_key(name) {
                    format!("`{name}` is not a local variable: the closure can use it without capturing it")
                } else {
                    format!("cannot find `{name}`")
                };
                self.err(msg, capture.span);
                continue;
            }
            self.expr(capture);
            if !scope.insert(name) {
                self.err(format!("`{name}` is captured twice"), capture.span);
            }
        }
        for param in &closure.params {
            if let ParamKind::Named { ty, name } = &param.kind {
                self.moded_ty(param.mode, ty);
                if matches!(self.values.get(name.as_str()), Some(ValueDef::Const)) && self.out_of_reach(name).is_none() {
                    self.err(format!("`{name}` is a constant: a parameter cannot have its name"), param.span);
                }
                if !scope.insert(name.as_str()) {
                    self.err(format!("`{name}` is already a parameter or a captured variable of this closure"), param.span);
                }
            }
        }
        let reachable = self.outer_locals.len();
        let visible: Vec<&'a str> = self.scopes.iter().flat_map(|scope| scope.iter().copied()).collect();
        self.outer_locals.extend(visible);
        let outer_loops = std::mem::replace(&mut self.loops, 0);
        let outer_scopes = std::mem::replace(&mut self.scopes, vec![scope]);
        let outer_modes = std::mem::take(&mut self.mode_blocks);
        let outer_self = std::mem::replace(&mut self.has_self, has_self);
        self.block(&closure.body);
        self.has_self = outer_self;
        self.mode_blocks = outer_modes;
        self.scopes = outer_scopes;
        self.loops = outer_loops;
        self.outer_locals.truncate(reachable);
    }

    fn init(&mut self, ty: &'a Type, fields: &'a [FieldInit], span: Span) {
        for field in fields {
            self.stored(&field.value);
        }
        let TypeKind::Path(path) = &ty.kind else { return };
        let decl = match self.lookup(path, ty.span) {
            Some(Found::Struct(decl)) => decl,
            Some(_) => {
                self.err("only a `type` can be built field by field", ty.span);
                return;
            }
            None => return,
        };
        if self.self_ty.as_deref() != Some(decl.name.as_str()) {
            self.err(
                format!(
                    "`{name}` can only be built field by field inside `extend {name}`; use `new {name}(...)` here",
                    name = decl.name
                ),
                span,
            );
        }

        let mut seen = HashSet::new();
        for field in fields {
            if !decl.fields.iter().any(|f| f.name == field.name) {
                self.err(format!("`{}` has no field named `{}`", decl.name, field.name), field.span);
            } else if !seen.insert(field.name.as_str()) {
                self.err(format!("the field `{}` is set twice", field.name), field.span);
            }
        }
        let missing: Vec<String> = decl
            .fields
            .iter()
            .filter(|f| !seen.contains(f.name.as_str()))
            .map(|f| format!("`{}`", f.name))
            .collect();
        if !missing.is_empty() {
            self.err(format!("every field must be set: missing {}", missing.join(", ")), span);
        }
    }

    /// Resolves a name used as a value. `call` is the number of arguments when the
    /// name is being called. Returns the parameter list when the callee is known.
    fn value_path(&mut self, segments: &'a [PathSegment], span: Span, call: Option<usize>) -> Option<&'a [Param]> {
        for segment in segments {
            for arg in &segment.generics {
                self.ty(arg);
            }
        }

        let first = segments[0].name.as_str();
        if !is_upper(first) {
            if segments.len() > 1 {
                self.err(format!("cannot find module `{first}`: modules are not implemented yet"), span);
                return None;
            }
            if self.is_local(first) {
                return None;
            }
            // What an `auto` method knows about the type it is written for.
            if self.field_vars.contains(&first) || (self.in_auto && matches!(first, "type_name" | "variant_name")) {
                return None;
            }
            if let Some(msg) = self.out_of_reach(first) {
                self.err(msg, span);
                return None;
            }
            return match self.values.get(first).copied() {
                Some(ValueDef::Fn(f)) => {
                    match call {
                        // A C function like `printf` takes any number of further arguments.
                        Some(given) if f.variadic && given >= f.params.len() => {}
                        Some(given) => self.arg_count(&format!("`{first}`"), f.params.len(), given, span),
                        // Named without a call, a function is a value that can be passed on.
                        None => {}
                    }
                    Some(f.params.as_slice())
                }
                Some(ValueDef::Global | ValueDef::Const) => {
                    // Every task has its own copy of a `mut` module-level variable.
                    if self.in_routine {
                        if let Some(name) = self.mut_globals.get(first).copied() {
                            if self.own_copies.insert(name) {
                                self.diags.push(Diag::warning(
                                    format!("`{name}` is a `mut` module-level variable, and every task has its own: what this routine does to it is not seen by other tasks"),
                                    span,
                                ));
                            }
                        }
                    }
                    None
                }
                None if self.outer_locals.contains(&first) => {
                    self.err(
                        format!("`{first}` belongs to the function around this closure: capture it, as in `with (copy {first})` or `with (ref {first})`"),
                        span,
                    );
                    None
                }
                None => {
                    self.err(format!("cannot find `{first}`{}", std_hint(first)), span);
                    None
                }
            };
        }

        // `Type::name` or `Enum::Variant`.
        if self.type_params.contains(&first) {
            return None;
        }
        let type_name = if first == "Self" {
            match &self.self_ty {
                Some(key) => key.clone(),
                None if self.in_interface => return None,
                None => {
                    self.err("`Self` is only available inside `extend` or `interface`", span);
                    return None;
                }
            }
        } else {
            first.to_string()
        };
        let def = self.types.get(type_name.as_str()).copied();
        if let Some(msg) = self.out_of_reach(&type_name) {
            self.err(msg, span);
            return None;
        }
        if def.is_none() && PrimTy::from_word(&type_name).is_none() {
            self.err(format!("cannot find the type `{type_name}`{}", std_hint(&type_name)), span);
            return None;
        }
        if segments.len() != 2 {
            let msg = if segments.len() == 1 {
                format!("`{type_name}` is a type, not a value")
            } else {
                "expected `Type::name`".to_string()
            };
            self.err(msg, span);
            return None;
        }
        let member = segments[1].name.as_str();

        if let Some(TypeDef::Enum(decl)) = def {
            if let Some(variant) = decl.variants.iter().find(|v| v.name == member) {
                let full = format!("{type_name}::{member}");
                let wanted = variant.payload.len();
                match call {
                    Some(given) if wanted == 0 => {
                        self.err(format!("`{full}` carries no value: write it without `({given} ...)`"), span)
                    }
                    Some(given) if given != wanted => {
                        self.err(format!("`{full}` carries {}, but {given} were given", plural(wanted, "value")), span)
                    }
                    None if wanted > 0 => {
                        self.err(format!("`{full}` carries {}: write `{full}(...)`", plural(wanted, "value")), span)
                    }
                    _ => {}
                }
                return None;
            }
            if is_upper(member) {
                self.err(format!("the enum `{type_name}` has no variant `{member}`"), span);
                return None;
            }
        }

        // What an alias stands for is checked once it has been put in.
        if matches!(def, Some(TypeDef::Builtin { .. } | TypeDef::Alias(_))) {
            return None;
        }
        let method = self.methods.get(&type_name).and_then(|m| m.iter().find(|f| f.name == member)).copied();
        match method {
            Some(f) => {
                match call {
                    Some(given) => self.arg_count(&format!("`{type_name}::{member}`"), f.params.len(), given, span),
                    None => self.err(format!("`{type_name}::{member}` is a function: call it with `(...)`"), span),
                }
                Some(f.params.as_slice())
            }
            None => {
                self.err(format!("`{type_name}` has no function named `{member}`"), span);
                None
            }
        }
    }

    fn pattern(&mut self, pattern: &'a Pattern) {
        match &pattern.kind {
            PatternKind::Default => {}
            PatternKind::Binding(name) => self.declare_local(name, pattern.span),
            PatternKind::Outcome { inner, .. } => {
                if let Some(inner) = inner {
                    self.pattern(inner);
                }
            }
            PatternKind::Literal(literal) => self.expr(literal),
            PatternKind::Variant { path, parts } => {
                self.in_pattern = true;
                let found = self.lookup(path, pattern.span);
                self.in_pattern = false;
                match found {
                    Some(Found::Variant(variant)) => {
                        // Leaving the parts out ignores what the variant carries.
                        if !parts.is_empty() && parts.len() != variant.payload.len() {
                            self.err(
                                format!(
                                    "`{}` carries {}, but {} were named",
                                    path.segments.join("::"),
                                    plural(variant.payload.len(), "value"),
                                    parts.len()
                                ),
                                pattern.span,
                            );
                        }
                    }
                    Some(Found::Opaque) | None => {}
                    Some(_) => self.err("a pattern must name an enum variant, like `Shape::Circle`", pattern.span),
                }
                for part in parts {
                    self.pattern(part);
                }
            }
        }
    }
}

/// Number of type parameters, and number of all parameters including lifetimes.
fn count_generics(generics: &[GenericParam]) -> (usize, usize) {
    let types = generics.iter().filter(|g| matches!(g.kind, GenericParamKind::Type { .. })).count();
    (types, generics.len())
}
