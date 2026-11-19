//! Statements, scopes, the temporaries that own values, `switch by`, and turning a value
//! into the form the place it goes to wants.

use crate::ast::*;
use crate::token::{PrimTy, Span};
use crate::typeck::{assignable, strip, InvokeKind, Naming, Ty};

use super::shared::{is_control, is_void};
use super::{immediate, nothing, place, Dest, Gen, Local, Root, Val};

impl<'a> Gen<'a> {
    // ----- values -----

    /// The value itself: read from memory if that is where it is.
    pub(super) fn operand(&mut self, value: &Val, span: Span) -> String {
        if !value.mem {
            return value.op.clone();
        }
        let ll = self.ll(&value.ty, span);
        self.load(&ll, &value.op)
    }

    /// A pointer to the value: where it is, or a new slot that holds it.
    pub(super) fn address(&mut self, value: &Val, span: Span) -> String {
        if value.mem {
            return value.op.clone();
        }
        self.temp(&value.op, &value.ty, span)
    }

    /// Stores a value in a new slot and returns the pointer to it.
    pub(super) fn temp(&mut self, op: &str, ty: &Ty, span: Span) -> String {
        let ll = self.ll(ty, span);
        let slot = self.alloca(&ll);
        self.store(&ll, op, &slot);
        slot
    }

    /// Part `index` of a struct value, with the type it has.
    pub(super) fn part(&mut self, value: &Val, index: usize, span: Span) -> Val {
        if value.mem {
            let (ptr, ty) = self.part_ptr(&value.ty, &value.op, index, span);
            return Val { op: ptr, ty, mem: true, lvalue: value.lvalue, root: None };
        }
        let Some(ty) = self.parts_of(&value.ty).and_then(|parts| parts.get(index).cloned()) else {
            self.unsupported(&format!("a part of a `{}`", value.ty), span);
            return nothing();
        };
        let ll = self.ll(&value.ty, span);
        immediate(self.def(format!("extractvalue {ll} {}, {index}", value.op)), ty)
    }

    // ----- scopes -----

    /// Releases one local: runs its destructor if it still owns its value.
    fn drop_local(&mut self, local: &Local, span: Span) {
        if let Some(live) = &local.live {
            let f = self.drop_fn(&local.ty, span);
            let p = self.p();
            let still = self.load("i1", live);
            self.when(&still, |g| {
                g.call("void", &format!("@{f}"), &[(p.to_string(), local.c.clone())]);
                // Released once: code that runs again, like the body of a loop, may
                // come past here without having made the value anew.
                g.store("i1", "false", live);
            });
        }
        if local.heap {
            let p = self.p();
            self.call("void", "@hkl_f_hkl_dealloc", &[(p.to_string(), local.c.clone())]);
        }
    }

    /// Releases the locals of every scope from the innermost down to `depth`,
    /// without closing the scopes. Used before `return`, `break` and `continue`.
    pub(super) fn drops_down_to(&mut self, depth: usize) {
        // No task runs on when what it works with is gone: the tasks of the function,
        // and the ones of every group that dies here, are waited for first.
        if depth == 0 {
            self.end_own_tasks();
        }
        let locals: Vec<Local> = self.scopes[depth..].iter().rev().flat_map(|scope| scope.iter().rev()).cloned().collect();
        for local in &locals {
            self.join_group(local);
        }
        for local in locals {
            self.drop_local(&local, Span::default());
        }
    }

    pub(super) fn open_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    pub(super) fn close_scope(&mut self) {
        let depth = self.scopes.len() - 1;
        self.drops_down_to(depth);
        self.scopes.pop();
    }

    // ----- temporaries -----
    //
    // A value that owns something and is not stored in a variable is a temporary: the
    // result of a call, a deep copy, a value made only to be passed by reference. Each
    // one gets a flag, like a variable, and is released at the end of its statement
    // unless something took it over by value before that.

    /// Makes the value in the slot `ptr` a temporary that is released at the end of
    /// the statement.
    pub(super) fn own(&mut self, ptr: &str, ty: &Ty) {
        if !self.droppable(ty) {
            return;
        }
        let live = self.flag(true);
        self.owned.insert(ptr.to_string(), live.clone());
        self.declare(Local { name: String::new(), c: ptr.to_string(), ty: ty.clone(), live: Some(live), heap: false, variant: None });
    }

    /// Records that the temporary in `ptr` was taken over by value, so that the end of
    /// the statement no longer releases it. For the arguments of a call this takes
    /// effect at the call itself.
    pub(super) fn consume(&mut self, ptr: &str) {
        let Some(flag) = self.owned.get(ptr).cloned() else { return };
        match &mut self.defer {
            Some(list) => list.push(flag),
            None => self.store("i1", "false", &flag),
        }
    }

    /// Hands the arguments of the call that is about to be written over to the callee.
    pub(super) fn flush_consumes(&mut self) {
        for flag in std::mem::take(&mut self.call_consumes) {
            self.store("i1", "false", &flag);
        }
    }

    /// Releases the temporaries made since the scope had `mark` entries.
    pub(super) fn end_statement(&mut self, mark: usize) {
        let Some(scope) = self.scopes.last() else { return };
        let temps: Vec<Local> = scope.iter().skip(mark).filter(|l| l.name.is_empty()).cloned().collect();
        for local in temps.iter().rev() {
            self.drop_local(local, Span::default());
        }
        if let Some(scope) = self.scopes.last_mut() {
            let mut index = 0;
            scope.retain(|l| {
                index += 1;
                index <= mark || !l.name.is_empty()
            });
        }
    }

    /// `make_person().name`, used by value: moves a part that owns something out of a
    /// temporary. The part becomes a temporary of its own and everything else in the old
    /// one is released right away. A value that is not such a part is returned unchanged.
    fn take_part(&mut self, value: Val, span: Span) -> Val {
        let Some(root) = value.root.clone().filter(|root| self.owned.contains_key(&root.base)) else { return value };
        let owner = self.scopes.iter().rev().flat_map(|scope| scope.iter().rev()).find(|l| l.name.is_empty() && l.c == root.base).cloned();
        let Some(owner) = owner.filter(|_| !root.arrow) else {
            self.unsupported(
                "taking a part that owns something out of a `heap` value that is not stored in a variable: store the value first",
                span,
            );
            return value;
        };

        // Walk from the temporary down to the part, collecting everything beside the way.
        let mut at = root.base.clone();
        let mut ty = owner.ty.clone();
        let mut beside: Vec<(String, Ty)> = Vec::new();
        for step in &root.steps {
            let fields: Option<Vec<(String, Ty)>> = match &ty {
                // A type with its own destructor expects to be whole when it runs.
                Ty::Named(name, _) if self.impls.contains(&(name.clone(), "Drop".to_string())) => {
                    self.unsupported(
                        &format!("taking a part out of a `{name}` that is not stored in a variable: `{name}` has its own `drop`, which needs the whole value"),
                        span,
                    );
                    return value;
                }
                Ty::Named(..) => self.fields_of(&ty),
                Ty::Tuple(parts) => Some(parts.iter().enumerate().map(|(i, t)| (format!("_{i}"), t.clone())).collect()),
                _ => None,
            };
            let index = fields.as_ref().and_then(|fields| fields.iter().position(|(name, _)| name == step));
            let (Some(fields), Some(index)) = (fields, index) else {
                self.unsupported(
                    "taking this part out of a value that is not stored in a variable: store the value first",
                    span,
                );
                return value;
            };
            for (i, (_, field_ty)) in fields.iter().enumerate() {
                if i != index && self.droppable(field_ty) {
                    let (ptr, _) = self.part_ptr(&ty, &at, i, span);
                    beside.push((ptr, field_ty.clone()));
                }
            }
            let (next, next_ty) = self.part_ptr(&ty, &at, index, span);
            at = next;
            ty = next_ty;
        }

        let op = self.operand(&value, span);
        let part = self.temp(&op, &value.ty, span);
        self.own(&part, &value.ty);
        let p = self.p();
        for (ptr, field_ty) in beside {
            let f = self.drop_fn(&field_ty, span);
            self.call("void", &format!("@{f}"), &[(p.to_string(), ptr)]);
        }
        if let Some(live) = owner.live {
            self.store("i1", "false", &live);
        }
        place(part, value.ty)
    }

    /// Generates an expression whose value nobody takes.
    fn discard(&mut self, expr: &'a Expr) {
        let value = self.expr(expr, false);
        // A value that was made and not passed on is released with its statement.
        if !value.op.is_empty() && !value.lvalue && !is_void(&value.ty) && self.droppable(&value.ty) {
            let slot = self.address(&value, expr.span);
            self.own(&slot, &value.ty);
        }
    }

    /// The value inside a checked `T?` or `T!` that is stored at `checked`. If the
    /// checked value was a temporary, what is inside it is one too.
    pub(super) fn payload(&mut self, checked: &Val, ty: &Ty, fresh: bool, span: Span) -> Val {
        if is_void(ty) {
            return nothing();
        }
        let inside = self.part(checked, 1, span);
        if fresh {
            self.own(&inside.op, &inside.ty);
        }
        place(inside.op, inside.ty)
    }

    // ----- statements -----

    /// Generates statements. The value of the last one goes to `dest`, if there is one.
    pub(super) fn stmts(&mut self, stmts: &'a [Stmt], dest: Option<&Dest>) {
        for (i, stmt) in stmts.iter().enumerate() {
            let mark = self.scopes.last().map_or(0, |scope| scope.len());
            self.mark_line(match stmt {
                Stmt::Let(decl) => decl.span,
                Stmt::Expr(expr) => expr.span,
            });
            match stmt {
                // What a declaration refers to must stay: `ref Res r = ref make();`.
                // Its temporaries live to the end of the block.
                Stmt::Let(decl) => {
                    self.let_stmt(decl);
                    continue;
                }
                Stmt::Expr(expr) if i + 1 == stmts.len() => self.into(expr, dest),
                Stmt::Expr(expr) => self.discard(expr),
            }
            self.end_statement(mark);
        }
    }

    fn let_stmt(&mut self, decl: &'a VarDecl) {
        let ty = self.lower_here(&decl.ty);
        let ll = self.ll(&ty, decl.ty.span);
        let heap = decl.storage == Storage::Heap;

        // `int n = invoke work();`: the task writes `n` when it is done.
        let task = decl.init.as_ref().filter(|init| self.info.invokes.get(&init.span) == Some(&InvokeKind::Place));
        let init = decl.init.as_ref().filter(|_| task.is_none()).map(|init| {
            let value = self.expr(init, true);
            self.coerce(value, &ty, init.span)
        });
        let c = if heap {
            let size = self.size_of(&ll);
            let p = self.p();
            self.call(p, "@hkl_f_hkl_alloc", &[("i64".to_string(), size)])
        } else {
            self.alloca(&ll)
        };
        if let Some(init) = &init {
            self.store(&ll, init, &c);
        }
        if !heap {
            self.dbg_variable(&decl.name, &c, &ty, decl.span);
        }
        if let Some(init) = task {
            self.store(&ll, "zeroinitializer", &c);
            self.invoke(init, Some((c.clone(), ty.clone())), false);
        }
        let live = if self.droppable(&ty) { Some(self.flag(init.is_some() || task.is_some())) } else { None };
        // `dynamic<Shape::Circle> c = ...` can only hold that one variant.
        let variant = match &ty {
            Ty::Dynamic(options) => match options.as_slice() {
                [Ty::Variant(_, only)] => Some(only.clone()),
                _ => None,
            },
            _ => None,
        };
        self.declare(Local { name: decl.name.clone(), c, ty, live, heap, variant });
    }

    /// Generates `expr` and stores its value in `dest`, if there is one.
    pub(super) fn into(&mut self, expr: &'a Expr, dest: Option<&Dest>) {
        let Some(dest) = dest else {
            self.discard(expr);
            return;
        };
        if is_control(expr) {
            self.control(expr, Some(dest));
            return;
        }
        let value = self.expr(expr, true);
        if !is_void(&value.ty) {
            let op = self.coerce(value, &dest.ty, expr.span);
            let ll = self.ll(&dest.ty, expr.span);
            self.store(&ll, &op, &dest.ptr);
            // A variable used as the value of a block is handed on, not copied.
            if let ExprKind::Path(segments) = &expr.kind {
                let moded = self.block_modes.contains_key(&expr.span);
                if let (1, false, Some(live)) = (segments.len(), moded, self.local(&segments[0].name).and_then(|l| l.live)) {
                    self.store("i1", "false", &live);
                }
            }
        }
    }

    /// Blocks, `if` and `switch by`: their value, if any, goes to `dest`.
    pub(super) fn control(&mut self, expr: &'a Expr, dest: Option<&Dest>) {
        match &expr.kind {
            ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } => {
                self.open_scope();
                self.stmts(&block.stmts, dest);
                self.close_scope();
            }
            ExprKind::If { cond, then, els } => {
                // What depends on the system the program is built for is decided here:
                // the other side is not generated, so it may call what only exists there.
                if let Some(holds) = self.platform_test(cond) {
                    if holds {
                        self.open_scope();
                        self.stmts(&then.stmts, dest);
                        self.close_scope();
                    } else if let Some(els) = els {
                        self.open_scope();
                        self.into(els, dest);
                        self.close_scope();
                    }
                    return;
                }
                let cond = self.value(cond);
                let cond = self.operand(&cond, expr.span);
                let (yes, no, end) = (self.fresh("then"), self.fresh("else"), self.fresh("end"));
                self.cond_br(&cond, &yes, if els.is_some() { &no } else { &end });
                self.start(&yes);
                self.open_scope();
                self.stmts(&then.stmts, dest);
                self.close_scope();
                if let Some(els) = els {
                    self.br(&end);
                    self.start(&no);
                    self.open_scope();
                    self.into(els, dest);
                    self.close_scope();
                }
                self.start(&end);
            }
            ExprKind::Switch { subject, arms } => self.switch(subject, arms, dest),
            _ => unreachable!("not a control expression"),
        }
    }

    /// For a condition that is `on_windows()` or `on_macos()`, or `!` in front of one:
    /// whether it holds.
    fn platform_test(&self, cond: &Expr) -> Option<bool> {
        match &cond.kind {
            ExprKind::Unary { op: UnOp::Not, expr } => self.platform_test(expr).map(|holds| !holds),
            ExprKind::Call { callee, args } if args.is_empty() => {
                let ExprKind::Path(segments) = &callee.kind else { return None };
                if segments.len() != 1 || self.local(&segments[0].name).is_some() {
                    return None;
                }
                match segments[0].name.as_str() {
                    "on_windows" => Some(cfg!(windows)),
                    "on_macos" => Some(cfg!(target_os = "macos")),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn switch(&mut self, subject: &'a Expr, arms: &'a [Arm], dest: Option<&Dest>) {
        let subject_val = self.expr(subject, true);
        let subject_ty = strip(&subject_val.ty).clone();
        // The value is looked at through a pointer, so matching copies nothing.
        let handle = self.coerce(subject_val, &Ty::Ref(Box::new(subject_ty.clone())), subject.span);
        let naming = self.info.switches.get(&subject.span).copied().unwrap_or_default();
        // A value handed over to the `switch by` belongs to the arm that takes it:
        // its names own what they name, and the arm releases the rest.
        if naming == Naming::Own {
            if let Some(flag) = self.owned.get(&handle).cloned() {
                self.store("i1", "false", &flag);
            }
        }

        // Arms are tried in the order they are written; the one that takes everything
        // else goes last.
        let takes_rest = |arm: &&'a Arm| matches!(arm.pattern.kind, PatternKind::Default | PatternKind::Binding(_));
        let mut ordered: Vec<&'a Arm> = arms.iter().filter(|arm| !takes_rest(arm)).collect();
        ordered.extend(arms.iter().filter(takes_rest));

        // In a copy of a function made for one variant, arms for other variants are left out.
        if let Some(variant) = self.known_variant(subject) {
            ordered.retain(|arm| match &arm.pattern.kind {
                PatternKind::Variant { path, .. } => path.segments.last() == Some(&variant),
                PatternKind::Default | PatternKind::Binding(_) => true,
                _ => false,
            });
        }

        let end = self.fresh("end");
        for arm in &ordered {
            // Where to go on when this arm does not match.
            let next = self.fresh("arm");
            let mut names: Vec<(String, Ty, String)> = Vec::new();
            self.pattern(&arm.pattern, &handle, &subject_ty, &next, &mut names);
            self.open_scope();
            for (name, ty, source) in names {
                if naming != Naming::Own {
                    // The name is a reference to the value inside the subject, which
                    // keeps owning it.
                    let ty = if naming == Naming::Change { Ty::Borrow(Box::new(ty)) } else { Ty::Ref(Box::new(ty)) };
                    let slot = self.temp(&source, &ty, arm.pattern.span);
                    self.dbg_variable(&name, &slot, &ty, arm.pattern.span);
                    self.declare(Local { name, c: slot, ty, live: None, heap: false, variant: None });
                    continue;
                }
                let ll = self.ll(&ty, arm.pattern.span);
                let seen = self.load(&ll, &source);
                let slot = self.temp(&seen, &ty, arm.pattern.span);
                self.dbg_variable(&name, &slot, &ty, arm.pattern.span);
                // The subject was handed over: the name owns the value.
                let live = if self.droppable(&ty) { Some(self.flag(true)) } else { None };
                self.declare(Local { name, c: slot, ty, live, heap: false, variant: None });
            }
            if naming == Naming::Own {
                self.release_rest(&arm.pattern, &handle, &subject_ty);
            }
            self.into(&arm.body, dest);
            self.close_scope();
            self.br(&end);
            self.start(&next);
        }
        self.start(&end);
    }

    /// Releases the value of type `ty` at `ptr`, if it owns anything.
    fn release_at(&mut self, ptr: &str, ty: &Ty, span: Span) {
        if self.droppable(ty) {
            let f = self.drop_fn(ty, span);
            let p = self.p();
            self.call("void", &format!("@{f}"), &[(p.to_string(), ptr.to_string())]);
        }
    }

    /// After a pattern matched a value that was handed over: releases every part of
    /// the value that the pattern gives no name. The named parts belong to their names.
    fn release_rest(&mut self, pattern: &'a Pattern, ptr: &str, ty: &Ty) {
        let span = pattern.span;
        match &pattern.kind {
            PatternKind::Binding(name) if name != "_" => {}
            PatternKind::Default | PatternKind::Binding(_) | PatternKind::Literal(_) => self.release_at(ptr, ty, span),
            PatternKind::Variant { path, parts } => {
                // A value behind a `heap<T>` is taken out of its allocation, which goes.
                let (ptr, ty, allocation) = match ty {
                    Ty::Heap(inner) => {
                        let held = self.load(self.p(), ptr);
                        (held.clone(), (**inner).clone(), Some(held))
                    }
                    other => (ptr.to_string(), other.clone(), None),
                };
                let variant_name = path.segments.last().map_or("", |s| s.as_str());
                let found = self.variants_of(&ty).and_then(|variants| variants.into_iter().find(|(name, _)| name == variant_name));
                if let Some((_, payload)) = found {
                    for (k, part_ty) in payload.iter().enumerate() {
                        let inside = self.payload_ptr(&ty, &ptr, &payload, k, span);
                        if parts.len() == payload.len() {
                            self.release_rest(&parts[k], &inside, part_ty);
                        } else {
                            self.release_at(&inside, part_ty, span);
                        }
                    }
                }
                if let Some(held) = allocation {
                    let p = self.p();
                    self.call("void", "@hkl_f_hkl_dealloc", &[(p.to_string(), held)]);
                }
            }
            PatternKind::Outcome { case, inner } => {
                let index = match (case, ty) {
                    (Outcome::Some, Ty::Failable(_)) => Some(1),
                    (Outcome::Ok, Ty::Errorable(value, _)) if !is_void(value) => Some(1),
                    (Outcome::Error, Ty::Errorable(value, _)) => Some(Self::error_index(value)),
                    _ => None,
                };
                if let Some(index) = index {
                    let (inside, carried) = self.part_ptr(ty, ptr, index, span);
                    match inner {
                        Some(inner) => self.release_rest(inner, &inside, &carried),
                        None => self.release_at(&inside, &carried, span),
                    }
                }
            }
        }
    }

    /// Tests a pattern against the value of type `ty` at `ptr`. Where a test fails,
    /// control goes to `miss`. What the pattern names goes to `names`, each with its
    /// type and where it is found.
    fn pattern(&mut self, pattern: &'a Pattern, ptr: &str, ty: &Ty, miss: &str, names: &mut Vec<(String, Ty, String)>) {
        // Goes on only if `holds`.
        let need = |g: &mut Self, holds: &str| {
            let next = g.fresh("match");
            g.cond_br(holds, &next, miss);
            g.start(&next);
        };
        match &pattern.kind {
            PatternKind::Default => {}
            PatternKind::Binding(name) => {
                if name != "_" {
                    names.push((name.clone(), ty.clone(), ptr.to_string()));
                }
            }
            PatternKind::Literal(literal) => {
                let literal = self.value(literal);
                let same = if *ty == Ty::Prim(PrimTy::Str) {
                    let other = self.address(&literal, pattern.span);
                    self.eq_at(ptr, &other, ty, pattern.span)
                } else {
                    let op = self.operand(&literal, pattern.span);
                    let op = self.convert(op, &literal.ty, ty);
                    let other = self.temp(&op, ty, pattern.span);
                    self.eq_at(ptr, &other, ty, pattern.span)
                };
                need(self, &same);
            }
            PatternKind::Variant { path, parts } => {
                // A value behind a `heap<T>` is matched as the `T` it holds.
                let (ptr, ty) = match ty {
                    Ty::Heap(inner) => (self.load(self.p(), ptr), (**inner).clone()),
                    other => (ptr.to_string(), other.clone()),
                };
                let variant_name = path.segments.last().map_or("", |s| s.as_str());
                let found = self.variants_of(&ty).and_then(|variants| {
                    variants.into_iter().enumerate().find(|(_, (name, _))| name == variant_name)
                });
                let Some((tag, (_, payload))) = found else {
                    self.unsupported("this pattern", pattern.span);
                    return;
                };
                let actual = self.tag_of(&ty, &ptr, pattern.span);
                let is = self.def(format!("icmp eq i32 {actual}, {tag}"));
                need(self, &is);
                if parts.len() == payload.len() {
                    for (k, (part, part_ty)) in parts.iter().zip(&payload).enumerate() {
                        let inside = self.payload_ptr(&ty, &ptr, &payload, k, pattern.span);
                        self.pattern(part, &inside, part_ty, miss, names);
                    }
                }
            }
            PatternKind::Outcome { case, inner } => {
                let (flag, _) = self.part_ptr(ty, ptr, 0, pattern.span);
                let (wanted, index) = match (case, ty) {
                    (Outcome::Some, Ty::Failable(_)) => (true, Some(1)),
                    (Outcome::None, Ty::Failable(_)) => (false, None),
                    (Outcome::Ok, Ty::Errorable(..)) => (true, Some(1)),
                    (Outcome::Error, Ty::Errorable(value, _)) => (false, Some(Self::error_index(value))),
                    _ => {
                        self.unsupported("this pattern", pattern.span);
                        return;
                    }
                };
                let set = self.load("i1", &flag);
                let holds = if wanted { set } else { self.def(format!("xor i1 {set}, true")) };
                need(self, &holds);
                if let (Some(inner), Some(index)) = (inner, index) {
                    let (inside, carried) = self.part_ptr(ty, ptr, index, pattern.span);
                    self.pattern(inner, &inside, &carried, miss, names);
                }
            }
        }
    }

    // ----- conversions -----

    /// The value behind a reference.
    pub(super) fn deref(&mut self, value: Val) -> Val {
        match value.ty.clone() {
            // A value of an interface is used as it is: what is behind it has no type here.
            Ty::Ref(inner) | Ty::Borrow(inner) if self.is_interface(&inner) => value,
            Ty::Ref(inner) | Ty::Borrow(inner) => {
                let pointer = self.operand(&value, Span::default());
                self.deref(Val { op: pointer, ty: *inner, mem: true, lvalue: true, root: None })
            }
            _ => value,
        }
    }

    /// Generates an expression and follows references to the value itself.
    pub(super) fn value(&mut self, expr: &'a Expr) -> Val {
        let value = self.expr(expr, true);
        self.deref(value)
    }

    /// Turns `value` into a value of type `to` and returns it: follows or takes
    /// references, wraps plain values into `T?` and `T!`, and widens numbers.
    pub(super) fn coerce(&mut self, value: Val, to: &Ty, span: Span) -> String {
        // A routine used as a plain function: the function inside it.
        if matches!(strip(to), Ty::Function(..)) && is_routine_value(strip(&value.ty)) {
            let held = self.deref(value);
            let function = self.part(&held, 0, span);
            return self.coerce(function, to, span);
        }
        // Used by value, a temporary is taken over: it is not released at the end of
        // the statement.
        let by_value = !matches!(to, Ty::Ref(_) | Ty::Borrow(_)) && !matches!(value.ty, Ty::Ref(_) | Ty::Borrow(_));
        let value = if by_value && self.droppable(&value.ty) { self.take_part(value, span) } else { value };
        if by_value && value.mem {
            self.consume(&value.op);
        }
        // A value of a type that implements an interface, used as a value of the
        // interface: it goes together with the table of that type's methods.
        if let Some(interface) = self.object_of(to) {
            let concrete = match strip(&value.ty) {
                Ty::Heap(inner) => strip(inner).clone(),
                other => other.clone(),
            };
            if !self.is_interface(&concrete) {
                let thin = match to {
                    Ty::Heap(_) => {
                        let held = self.deref(value);
                        self.operand(&held, span)
                    }
                    _ => self.coerce(value, &Ty::Ref(Box::new(concrete.clone())), span),
                };
                let table = self.method_table(&concrete, &interface, span);
                let p = self.p();
                let pair = format!("{{ {p}, {p} }}");
                let with_value = self.def(format!("insertvalue {pair} zeroinitializer, {p} {thin}, 0"));
                return self.def(format!("insertvalue {pair} {with_value}, {p} {table}, 1"));
            }
        }
        match to {
            Ty::Ref(inner) | Ty::Borrow(inner) => {
                // A reference to a `String` used as a reference to its text: the view
                // gets a slot of its own.
                let text = Ty::Prim(PrimTy::Str);
                let owned = strip(&value.ty).clone();
                if *strip(inner) == text && matches!(&owned, Ty::Named(name, _) if name == "String") {
                    if let Some(as_str) = self.find_method(&owned, "as_str", &std::collections::HashMap::new(), span) {
                        let pointer = self.coerce(value, &Ty::Ref(Box::new(owned)), span);
                        let p = self.p();
                        let ll = self.ll(&text, span);
                        let view = self.call(&ll, &format!("@{}", as_str.c), &[(p.to_string(), pointer)]);
                        return self.temp(&view, &text, span);
                    }
                }
                // A `heap<T>` already is a pointer to its `T`.
                if matches!(strip(&value.ty), Ty::Heap(_)) && !matches!(strip(inner), Ty::Heap(_)) {
                    let held = self.deref(value);
                    return self.operand(&held, span);
                }
                // A reference to an array is not a reference to a slice: the array has to be
                // turned into a view first.
                let converts = matches!((strip(inner), strip(&value.ty)), (Ty::Slice(_), Ty::Array(..)));
                if matches!(value.ty, Ty::Ref(_) | Ty::Borrow(_)) && !converts {
                    return self.operand(&value, span);
                }
                let value = if converts { self.deref(value) } else { value };
                let wraps = matches!(
                    (strip(inner), &value.ty),
                    (Ty::Failable(_), other) if !matches!(other, Ty::Failable(_))
                ) || matches!(
                    (strip(inner), &value.ty),
                    (Ty::Errorable(..), other) if !matches!(other, Ty::Errorable(..))
                );
                // An array passed as a slice is converted, not pointed at.
                let wraps = wraps || matches!((strip(inner), &value.ty), (Ty::Slice(_), Ty::Array(..)));
                if value.lvalue && value.mem && !wraps {
                    return value.op;
                }
                // A temporary needs a slot before its address can be taken.
                let fresh = !value.lvalue || self.owned.contains_key(&value.op);
                let op = self.coerce(value, inner, span);
                let slot = self.temp(&op, inner, span);
                if fresh {
                    self.own(&slot, inner);
                }
                slot
            }
            Ty::Failable(inner) => {
                let ll = self.ll(to, span);
                let value = self.deref(value);
                match &value.ty {
                    Ty::Failable(_) => self.operand(&value, span),
                    Ty::NoneLit => "zeroinitializer".to_string(),
                    _ => {
                        let op = self.coerce(value, inner, span);
                        let inner_ll = self.ll(inner, span);
                        let some = self.def(format!("insertvalue {ll} zeroinitializer, i1 true, 0"));
                        self.def(format!("insertvalue {ll} {some}, {inner_ll} {op}, 1"))
                    }
                }
            }
            Ty::Errorable(ok, error) => {
                let ll = self.ll(to, span);
                if is_void(&value.ty) {
                    return self.def(format!("insertvalue {ll} zeroinitializer, i1 true, 0"));
                }
                let value = self.deref(value);
                if matches!(value.ty, Ty::Errorable(..)) {
                    return self.operand(&value, span);
                }
                if !is_void(ok) && assignable(ok, &value.ty) {
                    let op = self.coerce(value, ok, span);
                    let ok_ll = self.ll(ok, span);
                    let good = self.def(format!("insertvalue {ll} zeroinitializer, i1 true, 0"));
                    self.def(format!("insertvalue {ll} {good}, {ok_ll} {op}, 1"))
                } else {
                    let op = self.coerce(value, error, span);
                    let error_ll = self.ll(error, span);
                    self.def(format!("insertvalue {ll} zeroinitializer, {error_ll} {op}, {}", Self::error_index(ok)))
                }
            }
            Ty::Slice(_) => {
                let value = self.deref(value);
                match value.ty.clone() {
                    // An array becomes a view of all its elements.
                    Ty::Array(_, len) => {
                        let ll = self.ll(to, span);
                        let p = self.p();
                        let source = self.address(&value, span);
                        let view = self.def(format!("insertvalue {ll} zeroinitializer, {p} {source}, 0"));
                        self.def(format!("insertvalue {ll} {view}, i64 {len}, 1"))
                    }
                    _ => self.operand(&value, span),
                }
            }
            _ => {
                let value = self.deref(value);
                let op = self.operand(&value, span);
                self.convert(op, &value.ty, to)
            }
        }
    }

    /// Applies a passing mode to a value.
    pub(super) fn apply_mode(&mut self, mode: Mode, value: Val, at: &'a Expr, span: Span) -> Val {
        match mode {
            Mode::Ref | Mode::Borrow => {
                let target = strip(&value.ty).clone();
                let ty = if mode == Mode::Ref { Ty::Ref(Box::new(target.clone())) } else { Ty::Borrow(Box::new(target.clone())) };
                let pointer = self.coerce(value, &Ty::Ref(Box::new(target)), span);
                immediate(pointer, ty)
            }
            Mode::Copy => self.deref(value),
            Mode::Deep => {
                let value = self.deref(value);
                match value.ty.clone() {
                    Ty::Named(..) => {
                        let f = self.deep_fn(&value.ty, span);
                        let pointer = self.coerce(value.clone(), &Ty::Ref(Box::new(value.ty.clone())), span);
                        let ll = self.ll(&value.ty, span);
                        let p = self.p();
                        let copied = self.call(&ll, &format!("@{f}"), &[(p.to_string(), pointer)]);
                        let slot = self.temp(&copied, &value.ty, span);
                        self.own(&slot, &value.ty);
                        place(slot, value.ty)
                    }
                    other if self.droppable(&other) => {
                        self.unsupported(&format!("deep-copying a `{other}`"), span);
                        value
                    }
                    _ => value,
                }
            }
            Mode::Move => {
                self.moved(at, &value.ty, span);
                value
            }
        }
    }

    /// Records that a value was moved out of `at`, so its old owner no longer releases it.
    pub(super) fn moved(&mut self, at: &'a Expr, ty: &Ty, span: Span) {
        if !self.droppable(strip(ty)) || matches!(ty, Ty::Ref(_) | Ty::Borrow(_)) || self.through_ptr(at) {
            return;
        }
        let local = match &at.kind {
            ExprKind::Path(segments) if segments.len() == 1 => self.local(&segments[0].name),
            _ => None,
        };
        match local.and_then(|l| l.live) {
            Some(live) => self.store("i1", "false", &live),
            None => self.unsupported("moving a part out of a value that has a destructor", span),
        }
    }

    /// A part of a value that has a name: a field, or an element of a tuple. Keeps
    /// track of what it is a part of, for `take_part`.
    pub(super) fn named_part(&mut self, whole: &Val, index: usize, step: &str, arrow: bool, span: Span) -> Val {
        let mut found = self.part(whole, index, span);
        if whole.mem {
            let mut root = whole.root.clone().unwrap_or(Root { base: whole.op.clone(), steps: Vec::new(), arrow: false });
            root.steps.push(step.to_string());
            root.arrow |= arrow;
            found.root = Some(root);
        }
        found
    }
}

/// Whether a type is a routine as a value: `routine function<...>`.
pub(super) fn is_routine_value(ty: &Ty) -> bool {
    matches!(ty, Ty::Named(name, inside) if name == "RoutineFn" && inside.len() == 1)
}
