//! Tasks: `invoke` and `wait`.
//!
//! An `invoke` does not make the call it names. It puts the arguments into a record
//! on the heap and writes a small function, the task, that takes them out again, makes
//! the call, and puts the result where it belongs. The runtime starts that function on
//! a thread of its own.

use std::collections::HashMap;

use crate::ast::*;
use crate::token::{PrimTy, Span};
use crate::typeck::{strip, void, InvokeKind, Ty};

use super::shared::is_void;
use super::{immediate, nothing, place, Gen, Local, Val};

/// A call that was not written out, because an `invoke` starts it as a task.
pub(super) struct Captured {
    /// The name of the function in the output, with the `@` in front. For a routine
    /// that is kept as a value: the pointer to its code.
    pub(super) callee: String,
    pub(super) indirect: bool,
    pub(super) params: Vec<Ty>,
    pub(super) ret: Ty,
    /// The arguments, worked out where the `invoke` is written.
    pub(super) ops: Vec<String>,
}

fn group_ty() -> Ty {
    Ty::Named("Group".to_string(), Vec::new())
}

/// Whether a block has an `invoke` without a group: one whose task belongs to the
/// function the block is in. What a closure in it does is the closure's business.
fn starts_own_tasks(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Let(decl) => decl.init.as_ref().is_some_and(own_task_in),
        Stmt::Expr(expr) => own_task_in(expr),
    })
}

fn own_task_in(expr: &Expr) -> bool {
    let any = |items: &[Expr]| items.iter().any(own_task_in);
    match &expr.kind {
        // `wait invoke ...` waits right there: nothing is left for the function.
        ExprKind::Wait(inner) => match &inner.kind {
            ExprKind::Invoke { call, group, lives } => any(lives) || own_task_in(call) || group.as_ref().is_some_and(|g| own_task_in(g)),
            _ => own_task_in(inner),
        },
        ExprKind::Invoke { call, group, lives } => group.is_none() || any(lives) || own_task_in(call) || group.as_ref().is_some_and(|g| own_task_in(g)),
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Path(_)
        | ExprKind::SelfValue
        | ExprKind::Break
        | ExprKind::Continue
        | ExprKind::Return(None)
        | ExprKind::Format(_) => false,
        ExprKind::New { args, .. } | ExprKind::Tuple(args) | ExprKind::Array(args) => any(args),
        ExprKind::Init { fields, .. } => fields.iter().any(|field| own_task_in(&field.value)),
        ExprKind::Call { callee, args } => own_task_in(callee) || any(args),
        ExprKind::MethodCall { recv, args, .. } => own_task_in(recv) || any(args),
        ExprKind::Field { recv: inner, .. }
        | ExprKind::TupleField { recv: inner, .. }
        | ExprKind::Try(inner)
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Mode { expr: inner, .. }
        | ExprKind::Heap(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Return(Some(inner)) => own_task_in(inner),
        ExprKind::Index { recv: a, index: b }
        | ExprKind::Binary { lhs: a, rhs: b, .. }
        | ExprKind::Assign { target: a, value: b, .. }
        | ExprKind::Repeat { value: a, count: b }
        | ExprKind::Range { lo: a, hi: b } => own_task_in(a) || own_task_in(b),
        ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } | ExprKind::FieldLoop { body: block, .. } => {
            starts_own_tasks(block)
        }
        ExprKind::If { cond, then, els } => own_task_in(cond) || starts_own_tasks(then) || els.as_ref().is_some_and(|e| own_task_in(e)),
        ExprKind::While { cond, body } => own_task_in(cond) || starts_own_tasks(body),
        ExprKind::For { iter, body, .. } => own_task_in(iter) || starts_own_tasks(body),
        ExprKind::Switch { subject, arms } => own_task_in(subject) || arms.iter().any(|arm| own_task_in(&arm.body)),
        ExprKind::Closure(closure) => any(&closure.captures),
    }
}

impl<'a> Gen<'a> {
    // ----- the tasks of a function -----

    /// At the start of a function: if its body starts tasks without naming a group,
    /// they go into a group of the function. It is made when the first one starts.
    pub(super) fn own_tasks(&mut self, body: &Block) {
        if !starts_own_tasks(body) {
            return;
        }
        let ll = self.ll(&group_ty(), body.span);
        let slot = self.alloca(&ll);
        let made = self.flag(false);
        self.fn_group = Some((slot, made));
    }

    /// Before a function is left: its own tasks are waited for.
    pub(super) fn end_own_tasks(&mut self) {
        let Some((slot, made)) = self.fn_group.clone() else { return };
        let f = self.drop_fn(&group_ty(), Span::default());
        let p = self.p();
        let still = self.load("i1", &made);
        self.when(&still, |g| {
            g.call("void", &format!("@{f}"), &[(p.to_string(), slot.clone())]);
            g.store("i1", "false", &made);
        });
    }

    /// Where a function is left because something failed: its own tasks are asked to stop.
    pub(super) fn cancel_own_tasks(&mut self) {
        let Some((slot, made)) = self.fn_group.clone() else { return };
        let Some(stop) = self.find_method(&group_ty(), "stop", &HashMap::new(), Span::default()) else { return };
        let p = self.p();
        let still = self.load("i1", &made);
        self.when(&still, |g| {
            g.call("void", &format!("@{}", stop.c), &[(p.to_string(), slot.clone())]);
        });
    }

    /// Before the variables of a scope are released: a group among them waits for
    /// its tasks, which may still write to the others.
    pub(super) fn join_group(&mut self, local: &Local) {
        if local.ty != group_ty() {
            return;
        }
        let Some(live) = &local.live else { return };
        let Some(join) = self.find_method(&group_ty(), "join", &HashMap::new(), Span::default()) else { return };
        let p = self.p();
        let still = self.load("i1", live);
        self.when(&still, |g| {
            g.call("void", &format!("@{}", join.c), &[(p.to_string(), local.c.clone())]);
        });
    }

    /// A pointer to the group of the function's own tasks, which is made if it is not there yet.
    fn own_group(&mut self, span: Span) -> String {
        let Some((slot, made)) = self.fn_group.clone() else {
            self.unsupported("a task without a group here", span);
            return "null".to_string();
        };
        let Some(new) = self.find_method(&group_ty(), "new", &HashMap::new(), span) else {
            self.unsupported("tasks, which need the standard library", span);
            return "null".to_string();
        };
        let ll = self.ll(&group_ty(), span);
        let there = self.load("i1", &made);
        let missing = self.def(format!("xor i1 {there}, true"));
        self.when(&missing, |g| {
            let group = g.call(&ll, &format!("@{}", new.c), &[]);
            g.store(&ll, &group, &slot);
            g.store("i1", "true", &made);
        });
        slot
    }

    // ----- invoke -----

    /// Before a task is told to write its result to a place: what the place holds
    /// now is released, and the place counts as filled from here on.
    pub(super) fn release_for_task(&mut self, target: &'a Expr, target_val: &Val, span: Span) {
        if !self.droppable(&target_val.ty) || self.through_ptr(target) {
            return;
        }
        let f = self.drop_fn(&target_val.ty, span);
        let p = self.p();
        let local = match &target.kind {
            ExprKind::Path(segments) if segments.len() == 1 => self.local(&segments[0].name),
            _ => None,
        };
        let release = [(p.to_string(), target_val.op.clone())];
        match local.and_then(|l| l.live) {
            Some(live) => {
                let still = self.load("i1", &live);
                self.when(&still, |g| {
                    g.call("void", &format!("@{f}"), &release);
                });
                self.store("i1", "true", &live);
            }
            None => {
                self.call("void", &format!("@{f}"), &release);
            }
        }
        let ll = self.ll(&target_val.ty, span);
        self.store(&ll, "zeroinitializer", &target_val.op);
    }

    /// `invoke work(1) in tasks`. `dest` is the place the result goes to, with its
    /// type, where the `invoke` is assigned to one.
    pub(super) fn invoke(&mut self, expr: &'a Expr, dest: Option<(String, Ty)>, want: bool) -> Val {
        let ExprKind::Invoke { call, group, lives } = &expr.kind else { return nothing() };
        let span = expr.span;
        let kind = self.info.invokes.get(&span).copied().unwrap_or(InvokeKind::Discard);
        let p = self.p();

        // The arguments are worked out here; the call itself is kept for the task.
        self.capture_span = Some(call.span);
        self.captured = None;
        self.expr(call, true);
        self.capture_span = None;
        let Some(captured) = self.captured.take() else {
            self.unsupported("starting this as a task: only a routine that is named right there can be started", call.span);
            return nothing();
        };
        let ret = captured.ret.clone();
        let ret_ll = self.ll(&ret, span);
        let routine = self.instances.get(captured.callee.trim_start_matches('@')).copied().and_then(|decl| decl.routine.as_ref());
        let stack = routine.and_then(|routine| routine.stack.as_deref()).and_then(crate::expand::stack_size).unwrap_or(0);
        // A routine that is kept as a value brings the size of its stack along.
        let stack = match self.value_stack.take() {
            Some(asked) if captured.indirect => asked,
            _ => stack.to_string(),
        };

        // The live values: where the caller keeps each one, or nothing. One that is
        // named has its starting value from here on.
        let mut shown: Vec<(String, Option<Ty>)> = Vec::new();
        for (i, declared) in routine.map_or(&[][..], |routine| &routine.lives[..]).iter().enumerate() {
            let Some(named) = lives.get(i) else {
                shown.push(("null".to_string(), None));
                continue;
            };
            let kept = self.expr(named, true);
            let live_ty = strip(&kept.ty).clone();
            let Ty::Named(_, inside) = &live_ty else {
                self.unsupported("this place for a live value", named.span);
                shown.push(("null".to_string(), None));
                continue;
            };
            let value_ty = inside.first().cloned().unwrap_or(Ty::Unknown);
            let pointer = self.coerce(kept, &Ty::Ref(Box::new(live_ty.clone())), named.span);
            let start = self.expr(&declared.init, true);
            let start = self.coerce(start, &value_ty, declared.init.span);
            if let Some(attach) = self.find_method(&live_ty, "attach", &HashMap::new(), named.span) {
                let value_ll = self.ll(&value_ty, named.span);
                self.call("void", &format!("@{}", attach.c), &[(p.to_string(), pointer.clone()), (value_ll, start)]);
            }
            shown.push((pointer, Some(live_ty)));
        }

        // Where the result goes.
        let (target, target_ty) = match (kind, dest) {
            (InvokeKind::Place, Some((ptr, ty))) => (ptr, ty),
            (InvokeKind::Handle, _) => {
                let size = self.size_of(&ret_ll);
                (self.call(p, "@hkl_f_hkl_task_block", &[("i64".to_string(), size)]), ret.clone())
            }
            (InvokeKind::Sync, _) if !is_void(&ret) => (self.alloca(&ret_ll), ret.clone()),
            _ => ("null".to_string(), ret.clone()),
        };

        // The record: every argument, then where the result goes. A text or a number
        // that is passed by `ref` is copied in, so the task does not depend on where
        // the caller kept it.
        let mut parts: Vec<String> = Vec::new();
        let mut copied: Vec<Option<Ty>> = Vec::new();
        for param in &captured.params {
            let inside = match param {
                Ty::Ref(inner) if matches!(**inner, Ty::Prim(_) | Ty::Slice(_)) => Some((**inner).clone()),
                _ => None,
            };
            parts.push(match &inside {
                Some(inner) => self.ll(inner, span),
                None => self.ll(param, span),
            });
            copied.push(inside);
        }
        parts.push(p.to_string());
        let last = parts.len() - 1;
        for _ in &shown {
            parts.push(p.to_string());
        }
        // For a routine that is kept as a value: its code.
        if captured.indirect {
            parts.push(p.to_string());
        }
        let record_ll = format!("{{ {} }}", parts.join(", "));
        let size = self.size_of(&record_ll);
        let record = self.call(p, "@hkl_f_hkl_alloc", &[("i64".to_string(), size)]);
        for (i, op) in captured.ops.iter().enumerate() {
            let at = self.field(&record_ll, &record, i, &parts[i]);
            if copied[i].is_some() {
                let value = self.load(&parts[i], op);
                self.store(&parts[i], &value, &at);
            } else {
                self.store(&parts[i], op, &at);
            }
        }
        let at = self.field(&record_ll, &record, last, p);
        self.store(p, &target, &at);
        for (i, (pointer, _)) in shown.iter().enumerate() {
            let at = self.field(&record_ll, &record, last + 1 + i, p);
            self.store(p, pointer, &at);
        }
        if captured.indirect {
            let at = self.field(&record_ll, &record, last + 1 + shown.len(), p);
            self.store(p, &captured.callee, &at);
        }

        // The task.
        self.tasks += 1;
        let name = format!("hkl_task_{}", self.tasks);
        let saved = self.enter_fn(void());
        self.call("void", "@hkl_task_start", &[]);
        let mut args: Vec<(String, String)> = Vec::new();
        for i in 0..captured.params.len() {
            let at = self.field(&record_ll, "%record", i, &parts[i]);
            if copied[i].is_some() {
                args.push((p.to_string(), at));
            } else {
                args.push((parts[i].clone(), self.load(&parts[i], &at)));
            }
        }
        let at = self.field(&record_ll, "%record", last, p);
        let goal = self.load(p, &at);
        let mut kept: Vec<String> = Vec::new();
        for i in 0..shown.len() {
            let at = self.field(&record_ll, "%record", last + 1 + i, p);
            let pointer = self.load(p, &at);
            args.push((p.to_string(), pointer.clone()));
            kept.push(pointer);
        }
        let result = if captured.indirect {
            let at = self.field(&record_ll, "%record", last + 1 + shown.len(), p);
            let code = self.load(p, &at);
            self.call_pointer(&ret_ll, &code, &args)
        } else {
            self.call(&ret_ll, &captured.callee, &args)
        };
        // Whoever waits for the next change of a live value finds out that there is none.
        for (pointer, (_, live_ty)) in kept.iter().zip(&shown) {
            let Some(live_ty) = live_ty else { continue };
            if let Some(finish) = self.find_method(live_ty, "finish", &HashMap::new(), span) {
                self.call("void", &format!("@{}", finish.c), &[(p.to_string(), pointer.clone())]);
            }
        }
        match kind {
            _ if is_void(&ret) => {}
            InvokeKind::Place | InvokeKind::Sync => {
                let op = self.coerce(immediate(result, ret.clone()), &target_ty, span);
                let ll = self.ll(&target_ty, span);
                self.store(&ll, &op, &goal);
            }
            InvokeKind::Handle => {
                let at = self.element("i8", &goal, "8");
                self.store(&ret_ll, &result, &at);
                self.call("void", "@hkl_f_hkl_task_done", &[(p.to_string(), goal.clone())]);
            }
            InvokeKind::Discard => {
                if self.droppable(&ret) {
                    let slot = self.temp(&result, &ret, span);
                    let f = self.drop_fn(&ret, span);
                    self.call("void", &format!("@{f}"), &[(p.to_string(), slot)]);
                }
            }
        }
        self.call("void", "@hkl_f_hkl_dealloc", &[(p.to_string(), "%record".to_string())]);
        self.call("void", "@hkl_task_end", &[]);
        let text = self.leave_fn(saved, &format!("define internal void @{name}({p} %env, {p} %record)"), "void");
        self.code.push_str(&text);

        // The start.
        let pair = format!("{{ {p}, {p} }}");
        let code = self.fn_pointer(&name, "void", &[p.to_string(), p.to_string()]);
        let work = format!("{{ {p} null, {p} {code} }}");
        let stack = ("i64".to_string(), stack);
        if kind == InvokeKind::Sync {
            self.call("void", "@hkl_f_hkl_run_now", &[(pair, work), (p.to_string(), record), stack]);
            if is_void(&ret) {
                return nothing();
            }
            self.own(&target, &ret);
            return place(target, ret);
        }
        let tasks = match group {
            Some(group) => {
                let value = self.expr(group, true);
                self.coerce(value, &Ty::Ref(Box::new(group_ty())), group.span)
            }
            None => self.own_group(span),
        };
        self.call("void", "@hkl_f_hkl_group_start", &[(p.to_string(), tasks), (pair, work), (p.to_string(), record), stack]);
        if kind != InvokeKind::Handle || !want {
            if kind == InvokeKind::Handle {
                // A handle nobody keeps: its result goes when the task is done.
                self.unsupported("an `invoke` whose handle is not kept", span);
            }
            return nothing();
        }
        let ty = Ty::Named("Task".to_string(), vec![ret]);
        let ll = self.ll(&ty, span);
        let handle = self.def(format!("insertvalue {ll} zeroinitializer, {p} {target}, 0"));
        let slot = self.temp(&handle, &ty, span);
        self.own(&slot, &ty);
        place(slot, ty)
    }

    // ----- live values -----

    /// How many live values the function with this name in the output has.
    pub(super) fn live_count(&self, callee: &str) -> usize {
        let decl = self.instances.get(callee.trim_start_matches('@'));
        decl.and_then(|decl| decl.routine.as_ref()).map_or(0, |routine| routine.lives.len())
    }

    /// After a variable was assigned to: if it is a live value of the routine and the
    /// caller keeps it somewhere, the new value goes there.
    pub(super) fn publish(&mut self, slot: &str, span: Span) {
        let Some((shown, ty)) = self.publishers.get(slot).cloned() else { return };
        let live_ty = Ty::Named("Live".to_string(), vec![ty.clone()]);
        let Some(publish) = self.find_method(&live_ty, "publish", &HashMap::new(), span) else { return };
        let p = self.p();
        let ll = self.ll(&ty, span);
        let keeper = self.load(p, &shown);
        let named = self.def(format!("icmp ne {p} {keeper}, null"));
        self.when(&named, |g| {
            let value = g.load(&ll, slot);
            g.call("void", &format!("@{}", publish.c), &[(p.to_string(), keeper.clone()), (ll.clone(), value)]);
        });
    }

    /// A place of type `live<T>` that is read like a `T`: a copy of the value as it is now.
    pub(super) fn live_read(&mut self, expr: &'a Expr) -> Val {
        let span = expr.span;
        let kept = self.expr_inner(expr, true);
        let live_ty = strip(&kept.ty).clone();
        let Some(get) = self.find_method(&live_ty, "get", &HashMap::new(), span) else {
            self.unsupported(&format!("reading a `{live_ty}`"), span);
            return nothing();
        };
        let (_, ret) = self.signature(get.decl, get.self_ty.as_ref(), &get.map);
        let pointer = self.coerce(kept, &Ty::Ref(Box::new(live_ty)), span);
        let p = self.p();
        let ret_ll = self.ll(&ret, span);
        let value = self.call(&ret_ll, &format!("@{}", get.c), &[(p.to_string(), pointer)]);
        immediate(value, ret)
    }

    // ----- wait -----

    /// `wait tasks`, `wait handle`, `wait invoke work(1)`.
    pub(super) fn wait(&mut self, inner: &'a Expr, expr: &'a Expr, want: bool) -> Val {
        let span = expr.span;
        if matches!(inner.kind, ExprKind::Invoke { .. }) {
            return self.invoke(inner, None, want);
        }
        let waited = self.expr(inner, true);
        let p = self.p();
        if *strip(&waited.ty) == group_ty() {
            let Some(join) = self.find_method(&group_ty(), "join", &HashMap::new(), span) else {
                self.unsupported("tasks, which need the standard library", span);
                return nothing();
            };
            let pointer = self.coerce(waited, &Ty::Ref(Box::new(group_ty())), inner.span);
            self.call("void", &format!("@{}", join.c), &[(p.to_string(), pointer)]);
            return nothing();
        }
        // A handle: it gives the result of its task, and is empty from then on.
        let Some(join) = self.find_method(&waited.ty, "join", &HashMap::new(), span) else {
            self.unsupported(&format!("`wait` on a `{}`", waited.ty), span);
            return nothing();
        };
        let (expected, ret) = self.signature(join.decl, join.self_ty.as_ref(), &join.map);
        let op = self.coerce(waited, &expected[0], inner.span);
        let typed = vec![(self.ll(&expected[0], span), op)];
        let ret_ll = self.ll(&ret, span);
        let result = self.call(&ret_ll, &format!("@{}", join.c), &typed);
        if !want || is_void(&ret) {
            if !is_void(&ret) && self.droppable(&ret) {
                let slot = self.temp(&result, &ret, span);
                let f = self.drop_fn(&ret, span);
                self.call("void", &format!("@{f}"), &[(p.to_string(), slot)]);
            }
            return nothing();
        }
        let slot = self.temp(&result, &ret, span);
        self.own(&slot, &ret);
        let _ = PrimTy::Bool;
        place(slot, ret)
    }
}
