//! Prints a syntax tree in a fixed form: one line per node, children indented below
//! it. The compiler written in hkl prints the same, which is how its parser is kept in
//! step with this one.

use crate::ast::*;
use crate::diag::Diag;
use crate::token::Span;

/// The tree of a module, then one line per error.
pub fn tree(module: &Module, diags: &[Diag]) -> String {
    let mut d = Dump { out: String::new() };
    d.line(0, "module".to_string());
    for item in &module.items {
        d.item(1, item);
    }
    for diag in diags {
        d.line(0, format!("error {} {}", at(diag.span), diag.msg));
    }
    d.out
}

/// The files of a program, what each imports, and the tree of all of them put
/// together; or the errors that kept them from being put together.
pub fn linked(files: &[(String, u32)], result: &Result<Module, Vec<Diag>>) -> String {
    let mut out = String::new();
    for (index, (name, start)) in files.iter().enumerate() {
        out.push_str(&format!("file {index} {} start={start}\n", name.replace('\\', "/")));
    }
    match result {
        Ok(module) => {
            for (index, imports) in module.file_imports.iter().enumerate() {
                for import in imports {
                    let names = match &import.names {
                        Some(names) => names.join(","),
                        None => "*".to_string(),
                    };
                    out.push_str(&format!("import {index} from {} names={names}\n", import.file));
                }
            }
            match module.builtin_file {
                Some(index) => out.push_str(&format!("builtin {index}\n")),
                None => out.push_str("builtin none\n"),
            }
            out.push_str(&tree(module, &[]));
        }
        Err(diags) => {
            for diag in diags {
                out.push_str(&format!("error {} {}\n", at(diag.span), diag.msg));
            }
        }
    }
    out
}

fn at(span: Span) -> String {
    format!("{}..{}", span.start, span.end)
}

/// The bytes of a text as hex digits, or `-` for an empty text.
pub fn hex_bytes(text: &str) -> String {
    if text.is_empty() {
        return "-".to_string();
    }
    text.bytes().map(|b| format!("{b:02x}")).collect()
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

fn or_dash(name: &Option<String>) -> &str {
    name.as_deref().unwrap_or("-")
}

fn flag(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

fn binop_word(op: BinOp) -> &'static str {
    match op {
        BinOp::Or => "or",
        BinOp::And => "and",
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => "lt",
        BinOp::Gt => "gt",
        BinOp::Le => "le",
        BinOp::Ge => "ge",
        BinOp::BitOr => "bitor",
        BinOp::BitXor => "bitxor",
        BinOp::BitAnd => "bitand",
        BinOp::Shl => "shl",
        BinOp::Shr => "shr",
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
    }
}

struct Dump {
    out: String,
}

impl Dump {
    fn line(&mut self, depth: usize, text: String) {
        for _ in 0..depth {
            self.out.push_str("  ");
        }
        self.out.push_str(&text);
        self.out.push('\n');
    }

    fn item(&mut self, depth: usize, item: &Item) {
        self.line(depth, format!("item public={} {}", flag(item.public), at(item.span)));
        let depth = depth + 1;
        match &item.kind {
            ItemKind::Import(import) => {
                let names = match &import.names {
                    Some(names) => names.join(","),
                    None => "*".to_string(),
                };
                self.line(depth, format!("import {} alias={} names={}", import.path.join("::"), or_dash(&import.alias), names));
            }
            ItemKind::Alias(alias) => {
                self.line(depth, format!("alias {}", alias.name));
                self.generics(depth + 1, &alias.generics);
                self.ty(depth + 1, &alias.target);
            }
            ItemKind::Type(decl) => {
                self.line(depth, format!("type {}", decl.name));
                self.generics(depth + 1, &decl.generics);
                for field in &decl.fields {
                    self.line(depth + 1, format!("field {} public={} {}", field.name, flag(field.public), at(field.span)));
                    self.ty(depth + 2, &field.ty);
                }
            }
            ItemKind::Enum(decl) => {
                self.line(depth, format!("enum {}", decl.name));
                self.generics(depth + 1, &decl.generics);
                for variant in &decl.variants {
                    self.line(depth + 1, format!("variant {} {}", variant.name, at(variant.span)));
                    for ty in &variant.payload {
                        self.ty(depth + 2, ty);
                    }
                }
            }
            ItemKind::Interface(decl) => {
                self.line(depth, format!("interface {}", decl.name));
                self.generics(depth + 1, &decl.generics);
                self.line(depth + 1, "supers".to_string());
                for ty in &decl.supers {
                    self.ty(depth + 2, ty);
                }
                self.line(depth + 1, "methods".to_string());
                for method in &decl.methods {
                    self.function(depth + 2, method);
                }
                self.line(depth + 1, "autos".to_string());
                for method in &decl.autos {
                    self.function(depth + 2, method);
                }
            }
            ItemKind::Extend(decl) => {
                self.line(depth, "extend".to_string());
                self.generics(depth + 1, &decl.generics);
                self.ty(depth + 1, &decl.target);
                match &decl.interface {
                    Some(interface) => {
                        self.line(depth + 1, "with".to_string());
                        self.ty(depth + 2, interface);
                    }
                    None => self.line(depth + 1, "alone".to_string()),
                }
                match &decl.body {
                    ExtendBody::Auto => self.line(depth + 1, "auto".to_string()),
                    ExtendBody::Methods(methods) => {
                        self.line(depth + 1, "methods".to_string());
                        for method in methods {
                            self.function(depth + 2, method);
                        }
                    }
                }
            }
            ItemKind::Fn(decl) => self.function(depth, decl),
            ItemKind::Global(decl) => self.var(depth, decl),
            ItemKind::Extern(block) => {
                self.line(depth, format!("extern {}", hex_bytes(&block.abi)));
                for decl in &block.fns {
                    self.function(depth + 1, decl);
                }
            }
        }
    }

    fn generics(&mut self, depth: usize, generics: &[GenericParam]) {
        for generic in generics {
            match &generic.kind {
                GenericParamKind::Lifetime => self.line(depth, format!("generic {} lifetime {}", generic.name, at(generic.span))),
                GenericParamKind::Type { bounds } => {
                    self.line(depth, format!("generic {} type {}", generic.name, at(generic.span)));
                    for bound in bounds {
                        self.ty(depth + 1, bound);
                    }
                }
            }
        }
    }

    fn function(&mut self, depth: usize, decl: &FnDecl) {
        let c_name = match &decl.c_name {
            Some(name) => hex_bytes(name),
            None => "none".to_string(),
        };
        self.line(
            depth,
            format!(
                "fn {} public={} ret={} lifetime={} c_name={} variadic={} {}",
                decl.name,
                flag(decl.public),
                mode_word(decl.ret_mode),
                or_dash(&decl.ret_lifetime),
                c_name,
                flag(decl.variadic),
                at(decl.span)
            ),
        );
        if let Some(routine) = &decl.routine {
            self.line(depth + 1, "routine".to_string());
            for live in &routine.lives {
                self.line(depth + 2, format!("live {} {}", live.name, at(live.span)));
                self.ty(depth + 3, &live.ty);
                self.expr(depth + 3, &live.init);
            }
            if let Some(stack) = &routine.stack {
                self.expr(depth + 2, stack);
            }
        }
        self.ty(depth + 1, &decl.ret);
        self.generics(depth + 1, &decl.generics);
        for param in &decl.params {
            self.param(depth + 1, param);
        }
        match &decl.body {
            Some(body) => self.block(depth + 1, body),
            None => self.line(depth + 1, "nobody".to_string()),
        }
    }

    fn param(&mut self, depth: usize, param: &Param) {
        match &param.kind {
            ParamKind::SelfParam => {
                self.line(depth, format!("param {} lifetime={} self {}", mode_word(param.mode), or_dash(&param.lifetime), at(param.span)));
            }
            ParamKind::Named { ty, name } => {
                self.line(depth, format!("param {} lifetime={} name {name} {}", mode_word(param.mode), or_dash(&param.lifetime), at(param.span)));
                self.ty(depth + 1, ty);
            }
        }
    }

    fn ty(&mut self, depth: usize, ty: &Type) {
        let span = at(ty.span);
        match &ty.kind {
            TypeKind::Prim(prim) => self.line(depth, format!("ty prim {} {span}", prim.as_str())),
            TypeKind::Path(path) => {
                self.line(depth, format!("ty path {} {span}", path.segments.join("::")));
                for generic in &path.generics {
                    self.ty(depth + 1, generic);
                }
            }
            TypeKind::Failable(inner) => {
                self.line(depth, format!("ty failable {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::Errorable(value, error) => {
                self.line(depth, format!("ty errorable {span}"));
                self.ty(depth + 1, value);
                if let Some(error) = error {
                    self.ty(depth + 1, error);
                }
            }
            TypeKind::Heap(inner) => {
                self.line(depth, format!("ty heap {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::Ptr(inner) => {
                self.line(depth, format!("ty ptr {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::Dynamic(types) => {
                self.line(depth, format!("ty dynamic {span}"));
                for ty in types {
                    self.ty(depth + 1, ty);
                }
            }
            TypeKind::Tuple(types) => {
                self.line(depth, format!("ty tuple {span}"));
                for ty in types {
                    self.ty(depth + 1, ty);
                }
            }
            TypeKind::Array(inner, len) => {
                self.line(depth, format!("ty array {len} {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::ArrayNamed(inner, name) => {
                self.line(depth, format!("ty arraynamed {name} {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::Slice(inner) => {
                self.line(depth, format!("ty slice {span}"));
                self.ty(depth + 1, inner);
            }
            TypeKind::Ref { lifetime, inner } => {
                self.line(depth, format!("ty ref lifetime={} {span}", or_dash(lifetime)));
                self.ty(depth + 1, inner);
            }
            TypeKind::Borrow { lifetime, inner } => {
                self.line(depth, format!("ty borrow lifetime={} {span}", or_dash(lifetime)));
                self.ty(depth + 1, inner);
            }
            TypeKind::Function { params, ret_mode, ret } => {
                self.line(depth, format!("ty function ret={} {span}", mode_word(*ret_mode)));
                self.ty(depth + 1, ret);
                for (mode, ty) in params {
                    self.line(depth + 1, format!("takes {}", mode_word(*mode)));
                    self.ty(depth + 2, ty);
                }
            }
            TypeKind::Lifetime(name) => self.line(depth, format!("ty lifetime {name} {span}")),
        }
    }

    fn block(&mut self, depth: usize, block: &Block) {
        self.line(depth, format!("block {}", at(block.span)));
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let(decl) => self.var(depth + 1, decl),
                Stmt::Expr(expr) => self.expr(depth + 1, expr),
            }
        }
    }

    fn var(&mut self, depth: usize, decl: &VarDecl) {
        let storage = match decl.storage {
            Storage::Auto => "auto",
            Storage::Stack => "stack",
            Storage::Heap => "heap",
        };
        self.line(
            depth,
            format!("var {} const={} mut={} storage={storage} {}", decl.name, flag(decl.constant), flag(decl.mutable), at(decl.span)),
        );
        self.ty(depth + 1, &decl.ty);
        if let Some(init) = &decl.init {
            self.expr(depth + 1, init);
        }
    }

    fn exprs(&mut self, depth: usize, exprs: &[Expr]) {
        for expr in exprs {
            self.expr(depth, expr);
        }
    }

    fn expr(&mut self, depth: usize, expr: &Expr) {
        let span = at(expr.span);
        let inner = depth + 1;
        match &expr.kind {
            ExprKind::Int(value) => self.line(depth, format!("int {value} {span}")),
            ExprKind::Float(value) => self.line(depth, format!("float {:016x} {span}", value.to_bits())),
            ExprKind::Str(value) => self.line(depth, format!("str {} {span}", hex_bytes(value))),
            ExprKind::Char(value) => self.line(depth, format!("char {} {span}", *value as u32)),
            ExprKind::Bool(value) => self.line(depth, format!("bool {} {span}", flag(*value))),
            ExprKind::None => self.line(depth, format!("none {span}")),
            ExprKind::Path(segments) => {
                self.line(depth, format!("path {span}"));
                for segment in segments {
                    self.line(inner, format!("seg {}", segment.name));
                    for generic in &segment.generics {
                        self.ty(inner + 1, generic);
                    }
                }
            }
            ExprKind::SelfValue => self.line(depth, format!("self {span}")),
            ExprKind::New { ty, args } => {
                self.line(depth, format!("new {span}"));
                self.ty(inner, ty);
                self.exprs(inner, args);
            }
            ExprKind::Init { ty, fields } => {
                self.line(depth, format!("init {span}"));
                self.ty(inner, ty);
                for field in fields {
                    self.line(inner, format!("set {} {}", field.name, at(field.span)));
                    self.expr(inner + 1, &field.value);
                }
            }
            ExprKind::Call { callee, args } => {
                self.line(depth, format!("call {span}"));
                self.expr(inner, callee);
                self.exprs(inner, args);
            }
            ExprKind::MethodCall { recv, name, args } => {
                self.line(depth, format!("methodcall {name} {span}"));
                self.expr(inner, recv);
                self.exprs(inner, args);
            }
            ExprKind::Field { recv, name } => {
                self.line(depth, format!("field {name} {span}"));
                self.expr(inner, recv);
            }
            ExprKind::TupleField { recv, index } => {
                self.line(depth, format!("tuplefield {index} {span}"));
                self.expr(inner, recv);
            }
            ExprKind::Index { recv, index } => {
                self.line(depth, format!("index {span}"));
                self.expr(inner, recv);
                self.expr(inner, index);
            }
            ExprKind::Try(value) => {
                self.line(depth, format!("try {span}"));
                self.expr(inner, value);
            }
            ExprKind::Cast { expr, ty } => {
                self.line(depth, format!("cast {span}"));
                self.expr(inner, expr);
                self.ty(inner, ty);
            }
            ExprKind::Mode { mode, expr } => {
                self.line(depth, format!("mode {} {span}", mode_word(*mode)));
                self.expr(inner, expr);
            }
            ExprKind::Heap(value) => {
                self.line(depth, format!("heap {span}"));
                self.expr(inner, value);
            }
            ExprKind::Invoke { call, group, lives } => {
                self.line(depth, format!("invoke group={} lives={} {span}", flag(group.is_some()), lives.len()));
                self.exprs(inner, lives);
                self.expr(inner, call);
                if let Some(group) = group {
                    self.expr(inner, group);
                }
            }
            ExprKind::Wait(value) => {
                self.line(depth, format!("wait {span}"));
                self.expr(inner, value);
            }
            ExprKind::Unary { op, expr } => {
                let word = match op {
                    UnOp::Neg => "neg",
                    UnOp::Not => "not",
                    UnOp::BitNot => "bitnot",
                    UnOp::Deref => "deref",
                };
                self.line(depth, format!("unary {word} {span}"));
                self.expr(inner, expr);
            }
            ExprKind::Binary { op, lhs, rhs } => {
                self.line(depth, format!("binary {} {span}", binop_word(*op)));
                self.expr(inner, lhs);
                self.expr(inner, rhs);
            }
            ExprKind::Assign { op, target, value } => {
                self.line(depth, format!("assign {} {span}", op.map_or("set", binop_word)));
                self.expr(inner, target);
                self.expr(inner, value);
            }
            ExprKind::Range { lo, hi } => {
                self.line(depth, format!("range {span}"));
                self.expr(inner, lo);
                self.expr(inner, hi);
            }
            ExprKind::Tuple(items) => {
                self.line(depth, format!("tuple {span}"));
                self.exprs(inner, items);
            }
            ExprKind::Array(items) => {
                self.line(depth, format!("array {span}"));
                self.exprs(inner, items);
            }
            ExprKind::Repeat { value, count } => {
                self.line(depth, format!("repeat {span}"));
                self.expr(inner, value);
                self.expr(inner, count);
            }
            ExprKind::Block(block) => {
                self.line(depth, format!("blockexpr {span}"));
                self.block(inner, block);
            }
            ExprKind::Unsafe(block) => {
                self.line(depth, format!("unsafe {span}"));
                self.block(inner, block);
            }
            ExprKind::ModeBlock { mode, vars, body } => {
                let vars = match vars {
                    Some(vars) => vars.join(","),
                    None => "*".to_string(),
                };
                self.line(depth, format!("modeblock {} vars={vars} {span}", mode_word(*mode)));
                self.block(inner, body);
            }
            ExprKind::If { cond, then, els } => {
                self.line(depth, format!("if {span}"));
                self.expr(inner, cond);
                self.block(inner, then);
                if let Some(els) = els {
                    self.expr(inner, els);
                }
            }
            ExprKind::While { cond, body } => {
                self.line(depth, format!("while {span}"));
                self.expr(inner, cond);
                self.block(inner, body);
            }
            ExprKind::For { mutable, ty, var, iter, body } => {
                self.line(depth, format!("for {var} mut={} {span}", flag(*mutable)));
                self.ty(inner, ty);
                self.expr(inner, iter);
                self.block(inner, body);
            }
            ExprKind::Switch { subject, arms } => {
                self.line(depth, format!("switch {span}"));
                self.expr(inner, subject);
                for arm in arms {
                    self.line(inner, format!("arm {}", at(arm.span)));
                    self.pattern(inner + 1, &arm.pattern);
                    self.expr(inner + 1, &arm.body);
                }
            }
            ExprKind::Return(value) => {
                self.line(depth, format!("return {span}"));
                if let Some(value) = value {
                    self.expr(inner, value);
                }
            }
            ExprKind::Break => self.line(depth, format!("break {span}")),
            ExprKind::Continue => self.line(depth, format!("continue {span}")),
            ExprKind::Closure(closure) => {
                self.line(depth, format!("closure ret={} owning={} {span}", mode_word(closure.ret_mode), flag(closure.owning)));
                self.ty(inner, &closure.ret);
                for param in &closure.params {
                    self.param(inner, param);
                }
                self.line(inner, "captures".to_string());
                self.exprs(inner + 1, &closure.captures);
                self.block(inner, &closure.body);
            }
            ExprKind::FieldLoop { var, body } => {
                self.line(depth, format!("fieldloop {var} {span}"));
                self.block(inner, body);
            }
            ExprKind::Format(parts) => {
                self.line(depth, format!("format {span}"));
                for part in parts {
                    match part {
                        FormatPart::Text(text) => self.line(inner, format!("text {}", hex_bytes(text))),
                        FormatPart::Value(value) => self.expr(inner, value),
                    }
                }
            }
        }
    }

    fn pattern(&mut self, depth: usize, pattern: &Pattern) {
        let span = at(pattern.span);
        match &pattern.kind {
            PatternKind::Default => self.line(depth, format!("pat default {span}")),
            PatternKind::Literal(value) => {
                self.line(depth, format!("pat literal {span}"));
                self.expr(depth + 1, value);
            }
            PatternKind::Binding(name) => self.line(depth, format!("pat binding {name} {span}")),
            PatternKind::Variant { path, parts } => {
                self.line(depth, format!("pat variant {} {span}", path.segments.join("::")));
                for generic in &path.generics {
                    self.ty(depth + 1, generic);
                }
                for part in parts {
                    self.pattern(depth + 1, part);
                }
            }
            PatternKind::Outcome { case, inner } => {
                self.line(depth, format!("pat outcome {} {span}", case.word()));
                if let Some(inner) = inner {
                    self.pattern(depth + 1, inner);
                }
            }
        }
    }
}
