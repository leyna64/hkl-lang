//! Linking: makes the files of a program fit into one set of names.
//!
//! Each file sees its own declarations, the public declarations of the files it
//! imports, and the built-in declarations. Two files may use the same name for different things.
//! The stages after this one work with a single set of names, so this pass gives
//! every name that is declared in more than one file a distinct internal name, and
//! rewrites each mention to the declaration it means in its file. It also resolves
//! qualified names such as `shapes::area` to the declaration in that module.
//!
//! Names that are declared only once are left alone; whether a file may use them is
//! checked during name resolution.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Diag;
use crate::token::Span;

/// One file of the program.
pub struct LinkFile {
    pub items: Vec<Item>,
    pub imports: Vec<LinkImport>,
}

/// One `import` of a file.
#[derive(Clone)]
pub struct LinkImport {
    /// How the module is named in front of its names: the path as written, or the name
    /// given with `as`.
    pub qualifier: Vec<String>,
    /// The index of the imported file.
    pub target: usize,
    /// The names taken from the module, if only some are.
    pub names: Option<Vec<String>>,
    pub span: Span,
}

/// What a name means in one file.
enum Meaning {
    One(String),
    /// Several imported modules declare it; the mention has to say which.
    Ambiguous,
}

pub fn link(files: &mut [LinkFile], builtin: Option<usize>) -> Vec<Diag> {
    // The module-level names of every file, with whether they are public.
    let declared: Vec<HashMap<String, bool>> = files.iter().map(|file| declarations(&file.items)).collect();
    let mut owners: HashMap<&str, usize> = HashMap::new();
    for names in &declared {
        for name in names.keys() {
            *owners.entry(name).or_insert(0) += 1;
        }
    }
    let shared: HashSet<String> = owners.iter().filter(|(_, count)| **count > 1).map(|(name, _)| name.to_string()).collect();

    let mut diags = Vec::new();
    for index in 0..files.len() {
        // An import that lists names must list names the module really has.
        for import in &files[index].imports {
            for name in import.names.iter().flatten() {
                if declared[import.target].get(name) != Some(&true) {
                    diags.push(Diag::new(format!("the imported module has no public `{name}`"), import.span));
                }
            }
        }

        let mut scope: HashMap<String, Meaning> = HashMap::new();
        for name in &shared {
            if declared[index].contains_key(name) {
                scope.insert(name.clone(), Meaning::One(internal(name, index, builtin)));
                continue;
            }
            // The files whose public `name` this file sees without qualifying it.
            let mut sources: Vec<usize> = files[index]
                .imports
                .iter()
                .filter(|import| import.names.as_ref().is_none_or(|names| names.contains(name)))
                .map(|import| import.target)
                .chain(builtin.filter(|p| *p != index))
                .filter(|v| declared[*v].get(name) == Some(&true))
                .collect();
            sources.sort();
            sources.dedup();
            match sources.as_slice() {
                [] => {}
                [only] => {
                    scope.insert(name.clone(), Meaning::One(internal(name, *only, builtin)));
                }
                _ => {
                    scope.insert(name.clone(), Meaning::Ambiguous);
                }
            }
        }

        let imports = files[index].imports.clone();
        let mut linker = Linker { index, scope, imports, declared: &declared, shared: &shared, builtin, diags: &mut diags };
        for item in &mut files[index].items {
            linker.item(item);
        }
    }
    diags
}

/// The internal name of a declaration whose name is used by more than one file.
/// The built-in file keeps its names as they are: the compiler itself refers to some of them,
/// such as `Error`, `Equal` and `Ordered`.
fn internal(name: &str, file: usize, builtin: Option<usize>) -> String {
    if Some(file) == builtin { name.to_string() } else { format!("{name}__m{file}") }
}

/// The names a file declares at module level that other declarations may share a
/// name with: types, enums, interfaces and functions. Module-level variables are
/// left out; they keep one name across the whole program.
fn declarations(items: &[Item]) -> HashMap<String, bool> {
    let mut names = HashMap::new();
    for item in items {
        match &item.kind {
            ItemKind::Type(d) => {
                names.insert(d.name.clone(), item.public);
            }
            ItemKind::Enum(d) => {
                names.insert(d.name.clone(), item.public);
            }
            ItemKind::Interface(d) => {
                names.insert(d.name.clone(), item.public);
            }
            ItemKind::Alias(d) => {
                names.insert(d.name.clone(), item.public);
            }
            ItemKind::Fn(f) => {
                names.insert(f.name.clone(), item.public);
            }
            ItemKind::Extern(block) => {
                for f in &block.fns {
                    names.insert(f.name.clone(), item.public);
                }
            }
            ItemKind::Global(_) | ItemKind::Import(_) | ItemKind::Extend(_) => {}
        }
    }
    names
}

fn is_lower(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_uppercase())
}

struct Linker<'a> {
    index: usize,
    scope: HashMap<String, Meaning>,
    imports: Vec<LinkImport>,
    declared: &'a [HashMap<String, bool>],
    shared: &'a HashSet<String>,
    builtin: Option<usize>,
    diags: &'a mut Vec<Diag>,
}

impl Linker<'_> {
    /// The name under which the rest of the compiler knows `name` of file `file`.
    fn name_in(&self, name: &str, file: usize) -> String {
        if self.shared.contains(name) { internal(name, file, self.builtin) } else { name.to_string() }
    }

    /// The internal name of one of this file's own declarations.
    fn own(&self, name: &mut String) {
        *name = self.name_in(name, self.index);
    }

    /// An unqualified name: what it means in this file.
    fn plain(&mut self, name: &mut String, span: Span) {
        match self.scope.get(name.as_str()) {
            Some(Meaning::One(internal)) => *name = internal.clone(),
            Some(Meaning::Ambiguous) => self.diags.push(Diag::new(
                format!("`{name}` is declared by more than one imported module: say which one, as in `module::{name}`"),
                span,
            )),
            None => {}
        }
    }

    /// The imported module that a qualifier such as `shapes` or `geometry::shapes` names.
    fn module(&self, qualifier: &[String]) -> Option<LinkImport> {
        self.imports.iter().find(|import| import.qualifier.ends_with(qualifier)).cloned()
    }

    /// `module::name`: the internal name of `name` in that module. Returns `None`, with
    /// the path left as it is, if the qualifier is not an imported module.
    fn qualified(&mut self, qualifier: &[String], name: &str, span: Span) -> Option<String> {
        let import = self.module(qualifier)?;
        let target = import.target;
        if self.declared[target].get(name) != Some(&true) {
            self.diags.push(Diag::new(
                format!("the module `{}` has no public `{name}`", qualifier.join("::")),
                span,
            ));
        } else if import.names.as_ref().is_some_and(|names| !names.iter().any(|n| n == name)) {
            self.diags.push(Diag::new(
                format!("`{name}` is not among the names this file imports from `{}`", qualifier.join("::")),
                span,
            ));
        }
        Some(self.name_in(name, target))
    }

    // ----- declarations -----

    fn item(&mut self, item: &mut Item) {
        match &mut item.kind {
            ItemKind::Import(_) => {}
            ItemKind::Alias(d) => {
                self.own(&mut d.name);
                self.generics(&mut d.generics);
                self.ty(&mut d.target);
            }
            ItemKind::Type(d) => {
                self.own(&mut d.name);
                self.generics(&mut d.generics);
                for field in &mut d.fields {
                    self.ty(&mut field.ty);
                }
            }
            ItemKind::Enum(d) => {
                self.own(&mut d.name);
                self.generics(&mut d.generics);
                for variant in &mut d.variants {
                    for ty in &mut variant.payload {
                        self.ty(ty);
                    }
                }
            }
            ItemKind::Interface(d) => {
                self.own(&mut d.name);
                self.generics(&mut d.generics);
                for sup in &mut d.supers {
                    self.ty(sup);
                }
                for f in d.methods.iter_mut().chain(d.autos.iter_mut()) {
                    self.function(f);
                }
            }
            ItemKind::Extend(ext) => {
                self.generics(&mut ext.generics);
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
            ItemKind::Fn(f) => {
                self.own(&mut f.name);
                self.function(f);
            }
            ItemKind::Global(v) => {
                self.ty(&mut v.ty);
                if let Some(init) = &mut v.init {
                    self.expr(init);
                }
            }
            ItemKind::Extern(block) => {
                for f in &mut block.fns {
                    // The C function keeps its real name, whatever this file's
                    // declaration of it is called inside the compiler.
                    if self.shared.contains(&f.name) && f.c_name.is_none() {
                        f.c_name = Some(f.name.clone());
                    }
                    self.own(&mut f.name);
                    self.function(f);
                }
            }
        }
    }

    fn generics(&mut self, generics: &mut [GenericParam]) {
        for g in generics {
            if let GenericParamKind::Type { bounds } = &mut g.kind {
                for bound in bounds {
                    self.ty(bound);
                }
            }
        }
    }

    fn function(&mut self, f: &mut FnDecl) {
        self.generics(&mut f.generics);
        if let Some(routine) = &mut f.routine {
            for live in &mut routine.lives {
                self.ty(&mut live.ty);
                self.expr(&mut live.init);
            }
            if let Some(stack) = &mut routine.stack {
                self.expr(stack);
            }
        }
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

    // ----- types -----

    fn ty(&mut self, ty: &mut Type) {
        let span = ty.span;
        match &mut ty.kind {
            TypeKind::Path(path) => self.type_path(path, span),
            TypeKind::Failable(inner)
            | TypeKind::Heap(inner)
            | TypeKind::Ptr(inner)
            | TypeKind::Slice(inner)
            | TypeKind::Array(inner, _)
            | TypeKind::ArrayNamed(inner, _)
            | TypeKind::Ref { inner, .. }
            | TypeKind::Borrow { inner, .. } => self.ty(inner),
            TypeKind::Errorable(value, error) => {
                self.ty(value);
                if let Some(error) = error {
                    self.ty(error);
                }
            }
            TypeKind::Dynamic(items) | TypeKind::Tuple(items) => {
                for item in items {
                    self.ty(item);
                }
            }
            TypeKind::Function { params, ret, .. } => {
                for (_, param) in params {
                    self.ty(param);
                }
                self.ty(ret);
            }
            TypeKind::Prim(_) | TypeKind::Lifetime(_) => {}
        }
    }

    fn type_path(&mut self, path: &mut TypePath, span: Span) {
        for arg in &mut path.generics {
            self.ty(arg);
        }
        // `shapes::Rect`: the lowercase names in front say which module.
        let qualifier = path.segments.iter().take_while(|s| is_lower(s)).count();
        if qualifier > 0 && qualifier < path.segments.len() {
            let name = path.segments[qualifier].clone();
            if let Some(internal) = self.qualified(&path.segments[..qualifier].to_vec(), &name, span) {
                path.segments.drain(..qualifier);
                path.segments[0] = internal;
            }
        } else if path.segments[0] != "Self" {
            self.plain(&mut path.segments[0], span);
        }
    }

    // ----- statements and expressions -----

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

    /// A path in an expression. `called` says whether it is the function of a call:
    /// only then can a lone lowercase name be a function rather than a variable.
    fn path(&mut self, segments: &mut Vec<PathSegment>, span: Span, called: bool) {
        for segment in segments.iter_mut() {
            for arg in &mut segment.generics {
                self.ty(arg);
            }
        }
        let lower = segments.iter().take_while(|s| is_lower(&s.name)).count();
        // `shapes::area` is all lowercase: the last name is the function.
        let qualifier = if lower == segments.len() { lower - 1 } else { lower };
        if qualifier > 0 {
            let names: Vec<String> = segments[..qualifier].iter().map(|s| s.name.clone()).collect();
            let name = segments[qualifier].name.clone();
            if let Some(internal) = self.qualified(&names, &name, span) {
                segments.drain(..qualifier);
                segments[0].name = internal;
            }
        } else if !is_lower(&segments[0].name) {
            if segments[0].name != "Self" {
                self.plain(&mut segments[0].name, span);
            }
        } else if called {
            self.plain(&mut segments[0].name, span);
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        let span = pattern.span;
        match &mut pattern.kind {
            PatternKind::Variant { path, parts } => {
                self.type_path(path, span);
                for part in parts {
                    self.pattern(part);
                }
            }
            PatternKind::Outcome { inner, .. } => {
                if let Some(inner) = inner {
                    self.pattern(inner);
                }
            }
            PatternKind::Literal(literal) => self.expr(literal),
            PatternKind::Default | PatternKind::Binding(_) => {}
        }
    }

    fn exprs(&mut self, exprs: &mut [Expr]) {
        for expr in exprs {
            self.expr(expr);
        }
    }

    fn expr(&mut self, expr: &mut Expr) {
        let span = expr.span;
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
            ExprKind::Path(segments) => self.path(segments, span, false),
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
                let callee_span = callee.span;
                match &mut callee.kind {
                    ExprKind::Path(segments) => self.path(segments, callee_span, true),
                    _ => self.expr(callee),
                }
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
            | ExprKind::Wait(inner)
            | ExprKind::Return(Some(inner)) => self.expr(inner),
            ExprKind::Invoke { call, group, lives } => {
                self.exprs(lives);
                self.expr(call);
                if let Some(group) = group {
                    self.expr(group);
                }
            }
            ExprKind::Index { recv: a, index: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Assign { target: a, value: b, .. }
            | ExprKind::Repeat { value: a, count: b }
            | ExprKind::Range { lo: a, hi: b } => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Tuple(items) | ExprKind::Array(items) => self.exprs(items),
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
            ExprKind::FieldLoop { body, .. } => self.block(body),
            ExprKind::Format(parts) => {
                for part in parts {
                    if let FormatPart::Value(value) = part {
                        self.expr(value);
                    }
                }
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
        }
    }
}
