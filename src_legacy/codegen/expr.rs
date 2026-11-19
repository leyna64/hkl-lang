//! Expressions: literals, places, calls, closures, operators, indexing and loops.

use std::collections::HashMap;

use crate::ast::*;
use crate::token::{PrimTy, Span};
use crate::typeck::{strip, void, with_mode, Ty};

use super::shared::{is_void, type_param_names};
use super::{float_const, immediate, never, nothing, num, place, Dest, Gen, Instance, Local, Loop, Num, Root, TypeMap, Val};

impl<'a> Gen<'a> {
    /// Generates an expression. With `want` false the value is not needed.
    pub(super) fn expr(&mut self, expr: &'a Expr, want: bool) -> Val {
        // A `live<T>` that is read like a `T`.
        if self.info.live_reads.contains(&expr.span) {
            return self.live_read(expr);
        }
        // A `mode` block gives this variable a mode that was not written out.
        if let Some(mode) = self.block_modes.get(&expr.span).copied() {
            if !matches!(expr.kind, ExprKind::Mode { .. }) {
                let value = self.expr_inner(expr, true);
                return self.apply_mode(mode, value, expr, expr.span);
            }
        }
        self.expr_inner(expr, want)
    }

    fn literal(&mut self, expr: &Expr) -> Val {
        match &expr.kind {
            ExprKind::Int(v) => immediate(v.to_string(), Ty::IntLit),
            ExprKind::Float(v) => immediate(float_const(*v), Ty::FloatLit),
            ExprKind::Bool(v) => immediate(v.to_string(), Ty::Prim(PrimTy::Bool)),
            ExprKind::Char(c) => immediate((*c as u32).to_string(), Ty::Prim(PrimTy::Char)),
            ExprKind::Str(text) => immediate(self.str_const(text), Ty::Prim(PrimTy::Str)),
            _ => immediate("zeroinitializer", Ty::NoneLit),
        }
    }

    /// The arguments of a call, each with its type, as a call wants them.
    fn typed(&mut self, params: &[Ty], ops: Vec<String>, span: Span) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (param, op) in params.iter().zip(ops) {
            out.push((self.ll(param, span), op));
        }
        out
    }

    /// A struct value built from its parts, in order.
    fn build(&mut self, ll: &str, parts: &[(String, String)]) -> String {
        let mut value = "zeroinitializer".to_string();
        for (index, (part_ll, op)) in parts.iter().enumerate() {
            value = self.def(format!("insertvalue {ll} {value}, {part_ll} {op}, {index}"));
        }
        value
    }

    pub(super) fn expr_inner(&mut self, expr: &'a Expr, want: bool) -> Val {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::None => self.literal(expr),
            ExprKind::SelfValue => match self.local("self") {
                Some(local) => place(local.c, local.ty),
                None => nothing(),
            },
            ExprKind::Path(segments) => self.path_value(segments, expr),
            ExprKind::New { ty, args } => self.new_value(ty, args, expr, want),
            ExprKind::Init { ty, fields } => {
                let made = self.lower_here(ty);
                let ll = self.ll(&made, span);
                let declared = self.fields_of(&made).unwrap_or_default();
                let mut value = "zeroinitializer".to_string();
                for field in fields {
                    let given = self.expr(&field.value, true);
                    let Some(index) = declared.iter().position(|(name, _)| *name == field.name) else { continue };
                    let field_ty = declared[index].1.clone();
                    let op = self.coerce(given, &field_ty, field.span);
                    let field_ll = self.ll(&field_ty, field.span);
                    value = self.def(format!("insertvalue {ll} {value}, {field_ll} {op}, {index}"));
                }
                immediate(value, made)
            }
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Path(segments) => self.call_path(segments, args, expr, want),
                _ => {
                    let callee = self.expr(callee, true);
                    self.call_value(callee, args, want, span)
                }
            },
            ExprKind::MethodCall { recv, name, args } => {
                let recv_val = self.expr(recv, true);
                if name == "len" {
                    // Arrays and slices know their length.
                    match strip(&recv_val.ty).clone() {
                        Ty::Array(_, len) => return immediate(len.to_string(), Ty::Prim(PrimTy::Int64)),
                        Ty::Slice(_) => {
                            let slice = self.deref(recv_val);
                            let len = self.part(&slice, 1, span);
                            return immediate(self.operand(&len, span), Ty::Prim(PrimTy::Int64));
                        }
                        _ => {}
                    }
                }
                // A method of an interface, called on a value of the interface: which
                // code runs is looked up in the table that came with the value.
                let behind = match strip(&recv_val.ty) {
                    Ty::Heap(inner) => strip(inner).clone(),
                    other => other.clone(),
                };
                if self.is_interface(&behind) {
                    let Ty::Named(interface, _) = &behind else { return nothing() };
                    let Some(decl) = self.interfaces.get(interface.as_str()).copied() else { return nothing() };
                    let Some(index) = decl.methods.iter().position(|f| f.name == *name) else {
                        self.unsupported(&format!("the method `{name}` on a value of the interface `{interface}`"), span);
                        return nothing();
                    };
                    let (expected, ret) = self.signature(&decl.methods[index], Some(&behind), &HashMap::new());
                    let value = self.coerce(recv_val, &Ty::Ref(Box::new(behind.clone())), recv.span);
                    let p = self.p();
                    let pair = format!("{{ {p}, {p} }}");
                    let held = self.def(format!("extractvalue {pair} {value}, 0"));
                    let table = self.def(format!("extractvalue {pair} {value}, 1"));
                    let slot = self.element(p, &table, &(index + 1).to_string());
                    let code = self.load(p, &slot);
                    let mut ops = vec![held];
                    ops.extend(self.args(args, &expected[1..]));
                    // The method takes the value behind the interface, as a plain pointer.
                    let mut types = vec![Ty::Ptr(Box::new(void()))];
                    types.extend(expected[1..].iter().cloned());
                    return self.emit_call(&code, true, &types, ret, ops, want, span);
                }
                let given = self.call_map(span);
                let Some(instance) = self.find_method(&recv_val.ty, name, &given, span) else {
                    self.unsupported(
                        &format!("the method `{name}` of a `{}`, which needs the standard library", strip(&recv_val.ty)),
                        span,
                    );
                    return nothing();
                };
                let (expected, ret) = self.signature(instance.decl, instance.self_ty.as_ref(), &instance.map);
                let mut ops = vec![self.coerce(recv_val, &expected[0], recv.span)];
                ops.extend(self.args(args, &expected[1..]));
                self.emit_call(&format!("@{}", instance.c), false, &expected, ret, ops, want, span)
            }
            ExprKind::Field { recv, name } => {
                let recv = self.expr(recv, true);
                let recv = match recv.ty.clone() {
                    // One level of pointer is followed here; deeper ones first.
                    Ty::Ref(inner) | Ty::Borrow(inner) if matches!(*inner, Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_)) => {
                        self.deref(recv)
                    }
                    _ => recv,
                };
                let whole = match recv.ty.clone() {
                    Ty::Ref(inner) | Ty::Borrow(inner) | Ty::Heap(inner) => {
                        let pointer = self.operand(&recv, span);
                        let mut behind = place(pointer, *inner);
                        if recv.mem {
                            // For `take_part`: the part is reached through this pointer.
                            let mut root = recv.root.clone().unwrap_or(Root { base: recv.op.clone(), steps: Vec::new(), arrow: false });
                            root.arrow = true;
                            behind.root = Some(root);
                        }
                        behind
                    }
                    _ => recv,
                };
                let index = self.fields_of(&whole.ty).and_then(|fields| fields.iter().position(|(field, _)| field == name));
                let Some(index) = index else {
                    self.unsupported(&format!("the field `{name}` of a `{}`", whole.ty), span);
                    return nothing();
                };
                let arrow = whole.root.as_ref().is_some_and(|root| root.arrow);
                self.named_part(&whole, index, name, arrow, span)
            }
            ExprKind::Try(inner) => self.try_value(inner, span),
            ExprKind::Cast { expr: inner, ty } => {
                let to = self.lower_here(ty);
                // `(ref place) as ptr<T>` is the address of the place.
                if matches!(to, Ty::Ptr(_)) && matches!(inner.kind, ExprKind::Mode { mode: Mode::Ref | Mode::Borrow, .. }) {
                    let reference = self.expr(inner, true);
                    return immediate(self.operand(&reference, span), to);
                }
                let value = self.value(inner);
                let op = self.operand(&value, span);
                let op = self.cast(op, &value.ty, &to, span);
                immediate(op, to)
            }
            ExprKind::Mode { mode, expr: inner } => {
                let value = self.expr(inner, true);
                self.apply_mode(*mode, value, inner, span)
            }
            ExprKind::Heap(inner) => self.heap_value(inner, expr),
            ExprKind::Unary { op, expr: inner } => {
                let value = self.value(inner);
                let ty = self.ty_of(expr);
                let operand = self.operand(&value, span);
                match op {
                    UnOp::Neg if num(&ty).is_none() => {
                        // Anything but a number is negated by the type itself.
                        let Some(method) = self.find_method(&value.ty, "negate", &HashMap::new(), span) else {
                            self.unsupported(&format!("`-` on a `{}`", value.ty), span);
                            return nothing();
                        };
                        let (expected, ret) = self.signature(method.decl, method.self_ty.as_ref(), &method.map);
                        let pointer = self.coerce(value, &expected[0], span);
                        return self.emit_call(&format!("@{}", method.c), false, &expected, ret, vec![pointer], true, span);
                    }
                    UnOp::Neg => {
                        let operand = self.convert(operand, &value.ty, &ty);
                        let ll = self.ll(&ty, span);
                        // The smallest number of a type has no positive counterpart.
                        let negated = match (self.checked_op(BinOp::Sub, &ty), num(&ty)) {
                            (Some(checked), _) => self.call(&ll, &format!("@{checked}"), &[(ll.clone(), "0".to_string()), (ll.clone(), operand)]),
                            (None, Some(Num::Float { .. })) => self.def(format!("fneg {ll} {operand}")),
                            _ => self.def(format!("sub {ll} 0, {operand}")),
                        };
                        immediate(negated, ty)
                    }
                    UnOp::Not => immediate(self.def(format!("xor i1 {operand}, true")), ty),
                    UnOp::BitNot => {
                        let operand = self.convert(operand, &value.ty, &ty);
                        let ll = self.ll(&ty, span);
                        immediate(self.def(format!("xor {ll} {operand}, -1")), ty)
                    }
                    UnOp::Deref => place(operand, ty),
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, expr),
            ExprKind::Assign { op, target, value } => {
                self.assign(*op, target, value, span);
                nothing()
            }
            ExprKind::Block(_) | ExprKind::Unsafe(_) | ExprKind::ModeBlock { .. } | ExprKind::If { .. } | ExprKind::Switch { .. } => {
                let ty = self.ty_of(expr);
                if !want || is_void(&ty) {
                    self.control(expr, None);
                    return if ty == Ty::Never { never() } else { nothing() };
                }
                let ll = self.ll(&ty, span);
                let slot = self.alloca(&ll);
                self.control(expr, Some(&Dest { ptr: slot.clone(), ty: ty.clone() }));
                self.own(&slot, &ty);
                place(slot, ty)
            }
            ExprKind::While { cond, body } => {
                let (head, inside, leave, end) = (self.fresh("while"), self.fresh("body"), self.fresh("leave"), self.fresh("end"));
                self.start(&head);
                self.loops.push(Loop { depth: self.scopes.len(), next: head.clone(), end: end.clone() });
                self.open_scope();
                let cond = self.value(cond);
                let cond = self.operand(&cond, span);
                self.cond_br(&cond, &inside, &leave);
                // What the condition made is released before the loop is left.
                self.start(&leave);
                let depth = self.scopes.len() - 1;
                self.drops_down_to(depth);
                self.br(&end);
                self.start(&inside);
                self.stmts(&body.stmts, None);
                self.close_scope();
                self.br(&head);
                self.loops.pop();
                self.start(&end);
                nothing()
            }
            ExprKind::For { ty, var, iter, body, .. } => {
                let ExprKind::Range { lo, hi } = &iter.kind else {
                    return self.for_each(ty, var, iter, body);
                };
                let var_ty = self.lower_here(ty);
                let ll = self.ll(&var_ty, ty.span);
                let lo = self.value(lo);
                let from = self.operand(&lo, span);
                let from = self.convert(from, &lo.ty, &var_ty);
                let hi = self.value(hi);
                let to = self.operand(&hi, span);
                let to = self.convert(to, &hi.ty, &var_ty);
                let slot = self.temp(&from, &var_ty, span);
                self.dbg_variable(var, &slot, &var_ty, span);
                let (head, inside, step, end) = (self.fresh("for"), self.fresh("body"), self.fresh("step"), self.fresh("end"));
                self.start(&head);
                let at = self.load(&ll, &slot);
                let less = if matches!(num(&var_ty), Some(Num::Int { signed: false, .. })) { "ult" } else { "slt" };
                let more = self.def(format!("icmp {less} {ll} {at}, {to}"));
                self.cond_br(&more, &inside, &end);
                self.start(&inside);
                self.loops.push(Loop { depth: self.scopes.len(), next: step.clone(), end: end.clone() });
                self.open_scope();
                self.declare(Local { name: var.clone(), c: slot.clone(), ty: var_ty, live: None, heap: false, variant: None });
                self.stmts(&body.stmts, None);
                self.close_scope();
                self.loops.pop();
                self.start(&step);
                let at = self.load(&ll, &slot);
                let next = self.def(format!("add {ll} {at}, 1"));
                self.store(&ll, &next, &slot);
                self.br(&head);
                self.start(&end);
                nothing()
            }
            ExprKind::Return(value) => {
                self.return_stmt(value.as_deref(), span);
                never()
            }
            ExprKind::Closure(closure) => self.closure(closure, expr, None),
            ExprKind::Invoke { .. } => self.invoke(expr, None, want),
            ExprKind::Wait(inner) => self.wait(inner, expr, want),
            ExprKind::Format(_) | ExprKind::FieldLoop { .. } => {
                self.unsupported("this", span);
                nothing()
            }
            ExprKind::Break | ExprKind::Continue => {
                let (depth, target) = match self.loops.last() {
                    Some(around) => (around.depth, if matches!(expr.kind, ExprKind::Break) { around.end.clone() } else { around.next.clone() }),
                    None => return never(),
                };
                self.drops_down_to(depth);
                self.br(&target);
                never()
            }
            ExprKind::Range { .. } => {
                self.unsupported("a range outside a `for` loop", span);
                nothing()
            }
            ExprKind::Tuple(items) => {
                let ty = self.ty_of(expr);
                let Ty::Tuple(parts) = &ty else {
                    self.unsupported("this tuple", span);
                    return nothing();
                };
                let ll = self.ll(&ty, span);
                let mut built = Vec::new();
                for (item, part) in items.iter().zip(parts) {
                    let value = self.expr(item, true);
                    let op = self.coerce(value, part, item.span);
                    built.push((self.ll(part, item.span), op));
                }
                immediate(self.build(&ll, &built), ty)
            }
            ExprKind::TupleField { recv, index } => {
                let recv = self.value(recv);
                self.named_part(&recv, *index as usize, &format!("_{index}"), false, span)
            }
            ExprKind::Array(items) => self.array_literal(items, expr),
            ExprKind::Repeat { value, .. } => {
                let ty = self.ty_of(expr);
                let Ty::Array(element, places) = &ty else {
                    self.unsupported("this array", span);
                    return nothing();
                };
                let ll = self.ll(&ty, span);
                let element_ll = self.ll(element, span);
                let given = self.expr(value, true);
                let op = self.coerce(given, element, value.span);
                let slot = self.alloca(&ll);
                self.count_up(&places.to_string(), |g, i| {
                    let at = g.element(&element_ll, &slot, i);
                    g.store(&element_ll, &op, &at);
                });
                Val { op: slot, ty, mem: true, lvalue: false, root: None }
            }
            ExprKind::Index { recv, index } => self.index(recv, index, expr),
        }
    }

    /// `value as Type`.
    fn cast(&mut self, op: String, from: &Ty, to: &Ty, span: Span) -> String {
        let pointer = |t: &Ty| matches!(t, Ty::Ptr(_) | Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_));
        let p = self.p();
        match (num(from), num(to)) {
            (Some(_), Some(_)) => self.convert(op, from, to),
            (Some(_), None) if pointer(to) => {
                let wide = self.convert(op, from, &Ty::Prim(PrimTy::Int64));
                self.def(format!("inttoptr i64 {wide} to {p}"))
            }
            (None, Some(_)) if pointer(from) => {
                let wide = self.def(format!("ptrtoint {p} {op} to i64"));
                self.convert(wide, &Ty::Prim(PrimTy::Int64), to)
            }
            _ => {
                let (a, b) = (self.ll(from, span), self.ll(to, span));
                if a != b {
                    self.unsupported(&format!("turning a `{from}` into a `{to}`"), span);
                }
                op
            }
        }
    }

    // ----- dynamic -----

    /// Calls a function that has `dynamic` parameters. There is one compiled copy of the
    /// function per combination of variants. Where the variant of an argument is known
    /// the copy is called directly; otherwise the call branches on the tag once.
    #[allow(clippy::too_many_arguments)]
    fn dynamic_call(
        &mut self,
        decl: &'a FnDecl,
        c: &str,
        map: &TypeMap,
        args: &'a [Expr],
        expected: &[Ty],
        ops: Vec<String>,
        ret: Ty,
        want: bool,
        span: Span,
    ) -> Val {
        // For every `dynamic` parameter: its name, the tag of the argument, the variants
        // it may hold, and the variant if it is known.
        let mut params = Vec::new();
        for (i, ty) in expected.iter().enumerate() {
            if !matches!(strip(ty), Ty::Dynamic(_)) {
                continue;
            }
            let name = match &decl.params[i].kind {
                ParamKind::Named { name, .. } => name.clone(),
                ParamKind::SelfParam => "self".to_string(),
            };
            let known = args.get(i).and_then(|arg| self.known_variant(arg));
            let tag = if known.is_some() {
                String::new()
            } else if matches!(ty, Ty::Ref(_) | Ty::Borrow(_)) {
                self.tag_of(strip(ty), &ops[i], span)
            } else {
                let ll = self.ll(ty, span);
                self.def(format!("extractvalue {ll} {}, 0", ops[i]))
            };
            params.push((name, tag, self.allowed_variants(ty), known));
        }

        self.flush_consumes();
        let ret_ll = self.ll(&ret, span);
        let result = if want && !is_void(&ret) { Some(self.alloca(&ret_ll)) } else { None };
        let call = Instance { decl, c: c.to_string(), self_ty: None, map: map.clone(), narrow: Vec::new() };
        let typed = self.typed(expected, ops, span);
        self.dispatch(&params, 0, call, &typed, &ret_ll, result.as_deref());
        match result {
            Some(slot) => {
                self.own(&slot, &ret);
                place(slot, ret)
            }
            None => nothing(),
        }
    }

    /// Writes the branches for the `dynamic` parameters from `level` on, then the call.
    fn dispatch(
        &mut self,
        params: &[(String, String, Vec<(usize, String)>, Option<String>)],
        level: usize,
        chosen: Instance<'a>,
        args: &[(String, String)],
        ret_ll: &str,
        result: Option<&str>,
    ) {
        let Some((name, tag, allowed, known)) = params.get(level) else {
            let mut instance = chosen;
            for (_, variant) in &instance.narrow {
                instance.c.push_str(&format!("__v_{variant}"));
            }
            let callee = format!("@{}", instance.c);
            self.request(instance);
            let value = self.call(ret_ll, &callee, args);
            if let Some(result) = result {
                self.store(ret_ll, &value, result);
            }
            return;
        };
        let with = |variant: &str| {
            let mut next = chosen.clone();
            next.narrow.push((name.clone(), variant.to_string()));
            next
        };
        if let Some(variant) = known {
            self.dispatch(params, level + 1, with(variant), args, ret_ll, result);
            return;
        }
        let end = self.fresh("end");
        for (variant_tag, variant) in allowed {
            let (yes, next) = (self.fresh("is"), self.fresh("next"));
            let is = self.def(format!("icmp eq i32 {tag}, {variant_tag}"));
            self.cond_br(&is, &yes, &next);
            self.start(&yes);
            self.dispatch(params, level + 1, with(variant), args, ret_ll, result);
            self.br(&end);
            self.start(&next);
        }
        self.start(&end);
    }

    /// Makes a `heap<T>`: a new allocation that holds `value`.
    fn heap_value(&mut self, inner: &'a Expr, expr: &'a Expr) -> Val {
        let span = expr.span;
        let ty = self.ty_of(expr);
        let Ty::Heap(held) = &ty else {
            self.unsupported("this `heap` value", span);
            return nothing();
        };
        if let ExprKind::Closure(closure) = &inner.kind {
            return self.closure(closure, inner, Some(expr));
        }
        let value = self.expr(inner, true);
        let op = self.coerce(value, held, inner.span);
        let ll = self.ll(held, span);
        let p = self.p();
        // The allocation of a function value has room for what releases its captures,
        // like the one of a closure made with `heap`. A plain function has none.
        let room_ll = if matches!(**held, Ty::Function(..)) { format!("{{ {ll}, {p} }}") } else { ll.clone() };
        let size = self.size_of(&room_ll);
        let room = self.call(p, "@hkl_f_hkl_alloc", &[("i64".to_string(), size)]);
        self.store(&ll, &op, &room);
        if room_ll != ll {
            let at = self.field(&room_ll, &room, 1, p);
            self.store(p, "null", &at);
        }
        let slot = self.temp(&room, &ty, span);
        self.own(&slot, &ty);
        place(slot, ty)
    }

    /// The checked arithmetic helper for an operator on a whole-number type, if there is one.
    fn checked_op(&self, op: BinOp, ty: &Ty) -> Option<String> {
        let name = match op {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::Rem => "rem",
            _ => return None,
        };
        match strip(ty) {
            Ty::Prim(
                PrimTy::Int8 | PrimTy::Int16 | PrimTy::Int32 | PrimTy::Int | PrimTy::Int64
                | PrimTy::Uint8 | PrimTy::Uint16 | PrimTy::Uint32 | PrimTy::Uint64,
            ) => Some(format!("hkl_{name}_{}", self.mangle(strip(ty)))),
            _ => None,
        }
    }

    /// `left op right` for two numbers of type `ty`.
    fn arithmetic(&mut self, op: BinOp, ty: &Ty, left: String, right: String, span: Span) -> String {
        let ll = self.ll(ty, span);
        if let Some(checked) = self.checked_op(op, ty) {
            return self.call(&ll, &format!("@{checked}"), &[(ll.clone(), left), (ll.clone(), right)]);
        }
        let float = matches!(num(ty), Some(Num::Float { .. }));
        let signed = !matches!(num(ty), Some(Num::Int { signed: false, .. }));
        let how = match op {
            BinOp::Add => if float { "fadd" } else { "add" },
            BinOp::Sub => if float { "fsub" } else { "sub" },
            BinOp::Mul => if float { "fmul" } else { "mul" },
            BinOp::Div => if float { "fdiv" } else if signed { "sdiv" } else { "udiv" },
            BinOp::Rem => if float { "frem" } else if signed { "srem" } else { "urem" },
            BinOp::BitOr | BinOp::Or => "or",
            BinOp::BitXor => "xor",
            BinOp::BitAnd | BinOp::And => "and",
            BinOp::Shl => "shl",
            BinOp::Shr => if signed { "ashr" } else { "lshr" },
            _ => {
                self.unsupported("this operator", span);
                "add"
            }
        };
        self.def(format!("{how} {ll} {left}, {right}"))
    }

    /// `value[lo..hi]`: a view of a part of an array, a slice or a text.
    fn slice_of(&mut self, recv_val: Val, lo: &'a Expr, hi: &'a Expr, expr: &'a Expr) -> Val {
        let span = expr.span;
        let int = Ty::Prim(PrimTy::Int64);
        let lo_val = self.value(lo);
        let lo = self.operand(&lo_val, span);
        let lo = self.convert(lo, &lo_val.ty, &int);
        let hi_val = self.value(hi);
        let hi = self.operand(&hi_val, span);
        let hi = self.convert(hi, &hi_val.ty, &int);
        // A list hands out a view of its elements, and the range is taken from that.
        let recv_val = match strip(&recv_val.ty).clone() {
            named @ Ty::Named(..) => match self.find_method(&named, "as_slice", &HashMap::new(), span) {
                Some(method) => {
                    let (expected, ret) = self.signature(method.decl, method.self_ty.as_ref(), &method.map);
                    let pointer = self.coerce(recv_val, &expected[0], span);
                    self.emit_call(&format!("@{}", method.c), false, &expected, ret, vec![pointer], true, span)
                }
                None => recv_val,
            },
            _ => recv_val,
        };
        let p = self.p();
        let (base, len, element, ty) = match strip(&recv_val.ty).clone() {
            Ty::Array(inner, len) => {
                let r = self.settled(recv_val, span);
                (r.op, len.to_string(), (*inner).clone(), Ty::Slice(inner))
            }
            ty @ (Ty::Slice(_) | Ty::Prim(PrimTy::Str)) => {
                let r = self.settled(recv_val, span);
                let (start, len) = (self.part(&r, 0, span), self.part(&r, 1, span));
                let element = match &ty {
                    Ty::Slice(inner) => (**inner).clone(),
                    _ => Ty::Prim(PrimTy::Uint8),
                };
                (self.operand(&start, span), self.operand(&len, span), element, ty)
            }
            other => {
                self.unsupported(&format!("taking a range out of a `{other}`"), span);
                return nothing();
            }
        };
        let i64s = |op: &str| ("i64".to_string(), op.to_string());
        self.call("void", "@hkl_f_hkl_range", &[i64s(&lo), i64s(&hi), i64s(&len)]);
        let element_ll = self.ll(&element, span);
        let first = self.element(&element_ll, &base, &lo);
        let count = self.def(format!("sub i64 {hi}, {lo}"));
        let ll = self.ll(&ty, span);
        let view = self.build(&ll, &[(p.to_string(), first), ("i64".to_string(), count)]);
        immediate(view, ty)
    }

    /// The value behind any references, in a place: a value that was just made gets a
    /// slot, and is released with the statement.
    fn settled(&mut self, value: Val, span: Span) -> Val {
        let value = self.deref(value);
        if value.lvalue && value.mem {
            return value;
        }
        let slot = self.address(&value, span);
        self.own(&slot, &value.ty);
        place(slot, value.ty)
    }

    fn array_literal(&mut self, items: &'a [Expr], expr: &'a Expr) -> Val {
        let ty = self.ty_of(expr);
        let Ty::Array(element, _) = &ty else {
            self.unsupported("this array", expr.span);
            return nothing();
        };
        let ll = self.ll(&ty, expr.span);
        let element_ll = self.ll(element, expr.span);
        let slot = self.alloca(&ll);
        for (i, item) in items.iter().enumerate() {
            let value = self.expr(item, true);
            let op = self.coerce(value, element, item.span);
            let at = self.element(&element_ll, &slot, &i.to_string());
            self.store(&element_ll, &op, &at);
        }
        Val { op: slot, ty, mem: true, lvalue: false, root: None }
    }

    /// `value[index]`. Arrays and slices are checked against their length; a type with an
    /// `at` method is indexed through it; a `ptr` is not checked.
    fn index(&mut self, recv: &'a Expr, index: &'a Expr, expr: &'a Expr) -> Val {
        let span = expr.span;
        let recv_val = self.expr(recv, true);
        if let ExprKind::Range { lo, hi } = &index.kind {
            return self.slice_of(recv_val, lo, hi, expr);
        }
        let index_val = self.expr(index, true);
        let int = Ty::Prim(PrimTy::Int64);
        // The index as a whole number.
        let number = |g: &mut Self, index_val: &Val| {
            let value = g.deref(index_val.clone());
            let op = g.operand(&value, span);
            g.convert(op, &value.ty, &int)
        };
        let i64s = |op: &str| ("i64".to_string(), op.to_string());
        match strip(&recv_val.ty).clone() {
            ty @ (Ty::Prim(PrimTy::Str) | Ty::Slice(_)) => {
                let r = self.settled(recv_val, span);
                let i = number(self, &index_val);
                let (start, len) = (self.part(&r, 0, span), self.part(&r, 1, span));
                let (start, len) = (self.operand(&start, span), self.operand(&len, span));
                let checked = self.call("i64", "@hkl_f_hkl_index", &[i64s(&i), i64s(&len)]);
                match ty {
                    Ty::Slice(inner) => {
                        let ll = self.ll(&inner, span);
                        place(self.element(&ll, &start, &checked), *inner)
                    }
                    _ => {
                        let at = self.element("i8", &start, &checked);
                        immediate(self.load("i8", &at), Ty::Prim(PrimTy::Uint8))
                    }
                }
            }
            Ty::Array(inner, len) => {
                let r = self.settled(recv_val, span);
                let i = number(self, &index_val);
                let checked = self.call("i64", "@hkl_f_hkl_index", &[i64s(&i), i64s(&len.to_string())]);
                let ll = self.ll(&inner, span);
                place(self.element(&ll, &r.op, &checked), *inner)
            }
            Ty::Ptr(inner) => {
                let r = self.deref(recv_val);
                let start = self.operand(&r, span);
                let i = number(self, &index_val);
                let ll = self.ll(&inner, span);
                place(self.element(&ll, &start, &i), *inner)
            }
            ty @ Ty::Named(..) => {
                let Some(at) = self.find_method(&ty, "at", &HashMap::new(), span) else {
                    self.unsupported(&format!("indexing a `{ty}`, which has no `at` method"), span);
                    return nothing();
                };
                let (expected, ret) = self.signature(at.decl, at.self_ty.as_ref(), &at.map);
                let pointer = self.coerce(recv_val, &expected[0], span);
                // A list is indexed by a number, a map by a key that `at` takes by reference.
                let key = match expected.get(1) {
                    Some(wanted) => self.coerce(index_val, wanted, index.span),
                    None => number(self, &index_val),
                };
                let typed = self.typed(&expected, vec![pointer, key], span);
                let ret_ll = self.ll(&ret, span);
                let found = self.call(&ret_ll, &format!("@{}", at.c), &typed);
                place(found, strip(&ret).clone())
            }
            other => {
                self.unsupported(&format!("indexing a `{other}`"), span);
                nothing()
            }
        }
    }

    /// `for` over an array, a slice, or a type with `len` and `at` methods.
    /// `for` over something with a `next` method: the loop takes values until `next`
    /// gives `none`. Each value belongs to the round of the loop it came in.
    fn for_next(&mut self, ty: &'a Type, var: &str, iter: &'a Expr, body: &'a Block) -> Val {
        let span = iter.span;
        let var_ty = self.lower_here(ty);
        let source = self.expr(iter, true);
        let Some(next) = self.find_method(&source.ty, "next", &HashMap::new(), span) else {
            self.unsupported("this `for` loop", span);
            return nothing();
        };
        let (expected, ret) = self.signature(next.decl, next.self_ty.as_ref(), &next.map);
        let Ty::Failable(element) = ret.clone() else {
            self.unsupported("this `for` loop", span);
            return nothing();
        };
        let pointer = self.coerce(source, &expected[0], span);
        let ret_ll = self.ll(&ret, span);
        let slot = self.alloca(&ret_ll);
        let p = self.p();
        let (head, inside, end) = (self.fresh("for"), self.fresh("body"), self.fresh("end"));
        self.start(&head);
        let got = self.call(&ret_ll, &format!("@{}", next.c), &[(p.to_string(), pointer.clone())]);
        self.store(&ret_ll, &got, &slot);
        let answer = place(slot.clone(), ret.clone());
        let has = self.part(&answer, 0, span);
        let has = self.operand(&has, span);
        self.cond_br(&has, &inside, &end);
        self.start(&inside);
        self.loops.push(Loop { depth: self.scopes.len(), next: head.clone(), end: end.clone() });
        self.open_scope();
        let value = self.part(&answer, 1, span);
        let value = self.operand(&value, span);
        let value = self.convert(value, &element, &var_ty);
        let own = self.temp(&value, &var_ty, span);
        self.dbg_variable(var, &own, &var_ty, span);
        let live = if self.droppable(&var_ty) { Some(self.flag(true)) } else { None };
        self.declare(Local { name: var.to_string(), c: own, ty: var_ty, live, heap: false, variant: None });
        self.stmts(&body.stmts, None);
        self.close_scope();
        self.loops.pop();
        self.br(&head);
        self.start(&end);
        nothing()
    }

    fn for_each(&mut self, ty: &'a Type, var: &str, iter: &'a Expr, body: &'a Block) -> Val {
        if self.info.iterations.contains(&iter.span) {
            return self.for_next(ty, var, iter, body);
        }
        let span = iter.span;
        let var_ty = self.lower_here(ty);
        let var_ll = self.ll(&var_ty, ty.span);
        let collection = self.expr(iter, true);
        // How many elements there are, and how the one at an index is found.
        enum Source {
            Elements(String),
            At(String, Vec<Ty>, String),
        }
        let (count, source) = match strip(&collection.ty).clone() {
            Ty::Array(_, len) => {
                let r = self.settled(collection, span);
                (len.to_string(), Source::Elements(r.op))
            }
            Ty::Slice(_) => {
                let r = self.settled(collection, span);
                let (start, len) = (self.part(&r, 0, span), self.part(&r, 1, span));
                (self.operand(&len, span), Source::Elements(self.operand(&start, span)))
            }
            ty @ Ty::Named(..) => {
                let none = HashMap::new();
                let (Some(len), Some(at)) = (self.find_method(&ty, "len", &none, span), self.find_method(&ty, "at", &none, span))
                else {
                    self.unsupported(&format!("a `for` loop over a `{ty}`, which has no `len` and `at` methods"), span);
                    return nothing();
                };
                let reference = Ty::Ref(Box::new(ty));
                let pointer = self.coerce(collection, &reference, span);
                let p = self.p();
                let count = self.call("i64", &format!("@{}", len.c), &[(p.to_string(), pointer.clone())]);
                let (expected, _) = self.signature(at.decl, at.self_ty.as_ref(), &at.map);
                (count, Source::At(at.c, expected, pointer))
            }
            other => {
                self.unsupported(&format!("a `for` loop over a `{other}`"), span);
                return nothing();
            }
        };
        let counter = self.temp("0", &Ty::Prim(PrimTy::Int64), span);
        let (head, inside, step, end) = (self.fresh("for"), self.fresh("body"), self.fresh("step"), self.fresh("end"));
        self.start(&head);
        let i = self.load("i64", &counter);
        let more = self.def(format!("icmp slt i64 {i}, {count}"));
        self.cond_br(&more, &inside, &end);
        self.start(&inside);
        self.loops.push(Loop { depth: self.scopes.len(), next: step.clone(), end: end.clone() });
        self.open_scope();
        let at = match &source {
            Source::Elements(start) => self.element(&var_ll, start, &i),
            Source::At(c, expected, pointer) => {
                let typed = self.typed(expected, vec![pointer.clone(), i.clone()], span);
                let p = self.p();
                self.call(p, &format!("@{c}"), &typed)
            }
        };
        // The loop variable is a view of the element, which the collection keeps owning.
        let seen = self.load(&var_ll, &at);
        let slot = self.temp(&seen, &var_ty, span);
        self.dbg_variable(var, &slot, &var_ty, span);
        self.declare(Local { name: var.to_string(), c: slot, ty: var_ty, live: None, heap: false, variant: None });
        self.stmts(&body.stmts, None);
        self.close_scope();
        self.loops.pop();
        self.start(&step);
        let i = self.load("i64", &counter);
        let next = self.def(format!("add i64 {i}, 1"));
        self.store("i64", &next, &counter);
        self.br(&head);
        self.start(&end);
        nothing()
    }

    fn path_value(&mut self, segments: &'a [PathSegment], expr: &'a Expr) -> Val {
        let first = segments[0].name.as_str();
        let span = expr.span;
        if segments.len() == 1 {
            if let Some(local) = self.local(first) {
                return place(local.c, local.ty);
            }
            if let Some(ty) = self.globals.get(first).cloned() {
                let ll = self.ll(&ty, span);
                return place(self.global_pointer(&format!("hkl_g_{first}"), &ll), ty);
            }
            // The name of a function, without a call: the function as a value.
            if let Some((decl, false)) = self.fns.get(first).copied() {
                if type_param_names(&decl.generics).is_empty() && !Self::has_dynamic(decl) {
                    let c = format!("hkl_f_{first}");
                    self.request(Instance { decl, c: c.clone(), self_ty: None, map: HashMap::new(), narrow: Vec::new() });
                    let whole = self.ty_of(expr);
                    // A routine as a value is the function and the stack it asks for.
                    let ty = match &whole {
                        Ty::Named(_, inside) if super::stmt::is_routine_value(&whole) => inside[0].clone(),
                        _ => whole.clone(),
                    };
                    let Ty::Function(params, ret) = ty.clone() else {
                        self.unsupported("this function used as a value", span);
                        return nothing();
                    };
                    // A function value is called with what it captured in front of its
                    // arguments. A plain function captured nothing, so this passes the rest on.
                    let p = self.p();
                    let thunk = format!("hkl_thunk_{first}");
                    let ret_ll = self.ll(&ret, span);
                    let mut types = vec![p.to_string()];
                    for param in &params {
                        types.push(self.ll(param, span));
                    }
                    if self.emitted.insert(thunk.clone()) {
                        let mut list = vec![format!("{p} %env")];
                        let mut passed = Vec::new();
                        for (i, ll) in types.iter().enumerate().skip(1) {
                            list.push(format!("{ll} %a{i}"));
                            passed.push(format!("{ll} %a{i}"));
                        }
                        // Called through a function value, nobody looks at its live values.
                        for _ in 0..decl.routine.as_ref().map_or(0, |routine| routine.lives.len()) {
                            passed.push(format!("{p} null"));
                        }
                        let body = if ret_ll == "void" {
                            format!("  call void @{c}({})\n  ret void\n", passed.join(", "))
                        } else {
                            format!("  %r = call {ret_ll} @{c}({})\n  ret {ret_ll} %r\n", passed.join(", "))
                        };
                        self.code.push_str(&format!("define internal {ret_ll} @{thunk}({}) {{\n{body}}}\n\n", list.join(", ")));
                    }
                    let code = self.fn_pointer(&thunk, &ret_ll, &types);
                    let function = format!("{{ {p} null, {p} {code} }}");
                    if whole != ty {
                        let stack = decl.routine.as_ref().and_then(|routine| routine.stack.as_deref()).and_then(crate::expand::stack_size).unwrap_or(0);
                        let ll = self.ll(&whole, span);
                        let pair = self.ll(&ty, span);
                        let with_code = self.def(format!("insertvalue {ll} zeroinitializer, {pair} {function}, 0"));
                        return immediate(self.def(format!("insertvalue {ll} {with_code}, i64 {stack}, 1")), whole);
                    }
                    return immediate(function, ty);
                }
                self.unsupported("a function with `dynamic` parameters used as a value", span);
                return nothing();
            }
        } else if let Some((ty, variants)) = self.enum_instance(expr, first) {
            if let Some(tag) = variants.iter().position(|(name, _)| *name == segments[1].name) {
                let ll = self.ll(&ty, span);
                return immediate(self.def(format!("insertvalue {ll} zeroinitializer, i32 {tag}, 0")), ty);
            }
        }
        self.unsupported("this name used as a value", span);
        nothing()
    }

    fn args(&mut self, args: &'a [Expr], expected: &[Ty]) -> Vec<String> {
        let mut ops = Vec::new();
        // A temporary passed by value belongs to the callee from the call on, not from
        // the moment the argument is computed: a later argument may still leave early.
        let mut taken = Vec::new();
        for (arg, ty) in args.iter().zip(expected) {
            let value = self.expr(arg, true);
            let outer = std::mem::replace(&mut self.defer, Some(std::mem::take(&mut taken)));
            ops.push(self.coerce(value, ty, arg.span));
            taken = std::mem::replace(&mut self.defer, outer).unwrap_or_default();
        }
        self.call_consumes.extend(taken);
        ops
    }

    /// Calls a function value.
    fn call_value(&mut self, callee: Val, args: &'a [Expr], want: bool, span: Span) -> Val {
        let mut callee = self.deref(callee);
        // A routine as a value: the function, and the size of the stack it asks for.
        if super::stmt::is_routine_value(&callee.ty) {
            let stack = self.part(&callee, 1, span);
            self.value_stack = Some(self.operand(&stack, span));
            callee = self.part(&callee, 0, span);
        }
        // A closure made with `heap`: the function value is at the start of its allocation.
        let callee = match callee.ty.clone() {
            Ty::Heap(inner) if matches!(*inner, Ty::Function(..)) => {
                let block = self.operand(&callee, span);
                place(block, *inner)
            }
            _ => callee,
        };
        let Ty::Function(params, ret) = callee.ty.clone() else {
            self.unsupported("this call", span);
            return nothing();
        };
        let (env, code) = (self.part(&callee, 0, span), self.part(&callee, 1, span));
        let (env, code) = (self.operand(&env, span), self.operand(&code, span));
        let mut ops = vec![env];
        ops.extend(self.args(args, &params));
        let mut all = vec![Ty::Ptr(Box::new(void()))];
        all.extend(params);
        self.emit_call(&code, true, &all, *ret, ops, want, span)
    }

    /// A closure: writes its body as a function of its own, stores what it captures,
    /// and gives the pair of both. What it captures is kept in a slot of the function
    /// around it, or, for a closure made with `heap`, in an allocation the closure
    /// owns; `boxed` is that `heap` expression.
    fn closure(&mut self, closure: &'a Closure, expr: &'a Expr, boxed: Option<&'a Expr>) -> Val {
        let span = expr.span;
        let fn_ty = self.ty_of(expr);
        let Ty::Function(param_tys, ret) = fn_ty.clone() else {
            self.unsupported("this closure", span);
            return nothing();
        };
        let p = self.p();
        self.closures += 1;
        let name = format!("hkl_closure_{}", self.closures);
        let pair = format!("{{ {p}, {p} }}");

        // What it captures is worked out here, in the function around it.
        let mut captured: Vec<(String, Ty, String, bool)> = Vec::new();
        let mut ops = Vec::new();
        for capture in &closure.captures {
            let Some((mode, capture_name)) = capture_of(capture) else { continue };
            let ty = with_mode(mode, strip(&self.ty_of(capture)).clone());
            let ll = self.ll(&ty, capture.span);
            let value = self.expr(capture, true);
            ops.push(self.coerce(value, &ty, capture.span));
            captured.push((capture_name.to_string(), ty, ll, mode == Mode::Move));
        }
        let parts: Vec<String> = captured.iter().map(|(_, _, ll, _)| ll.clone()).collect();
        let env_ll = format!("{{ {} }}", parts.join(", "));
        // The allocation of a `heap` closure: the function value, what releases the
        // captures, and the captures.
        let block_ll = format!("{{ {pair}, {p}, {env_ll} }}");
        let mut env = "null".to_string();
        let mut block = String::new();
        if boxed.is_some() {
            let size = self.size_of(&block_ll);
            block = self.call(p, "@hkl_f_hkl_alloc", &[("i64".to_string(), size)]);
            env = self.field(&block_ll, &block, 2, &env_ll);
        } else if !captured.is_empty() {
            env = self.alloca(&env_ll);
        }
        for (k, op) in ops.iter().enumerate() {
            let at = self.field(&env_ll, &env, k, &parts[k]);
            self.store(&parts[k], op, &at);
        }

        // What releases the captures of a `heap` closure when it dies.
        let mut dropper = "null".to_string();
        if boxed.is_some() && captured.iter().any(|(_, ty, _, owned)| *owned && self.droppable(ty)) {
            let saved = self.enter_fn(void());
            let inside = self.field(&block_ll, "%block", 2, &env_ll);
            for (k, (_, ty, ll, owned)) in captured.iter().enumerate() {
                if *owned && self.droppable(ty) {
                    let f = self.drop_fn(ty, span);
                    let at = self.field(&env_ll, &inside, k, ll);
                    self.call("void", &format!("@{f}"), &[(p.to_string(), at)]);
                }
            }
            let text = self.leave_fn(saved, &format!("define internal void @{name}_drop({p} %block)"), "void");
            self.code.push_str(&text);
            dropper = self.fn_pointer(&format!("{name}_drop"), "void", &[p.to_string()]);
        }

        // The body is a function of its own.
        let ret_ll = self.ll(&ret, closure.ret.span);
        let saved = self.enter_fn((*ret).clone());
        self.dbg_function("closure", span);
        self.own_tasks(&closure.body);
        let mut list = vec![format!("{p} %env")];
        let mut types = vec![p.to_string()];
        for (k, (capture_name, ty, ll, owned)) in captured.into_iter().enumerate() {
            let at = self.field(&env_ll, "%env", k, &ll);
            // What the closure owns stays where it is; anything else is copied out.
            let slot = if owned {
                at
            } else {
                let held = self.load(&ll, &at);
                self.temp(&held, &ty, span)
            };
            self.dbg_variable(&capture_name, &slot, &ty, span);
            self.scopes[0].push(Local { name: capture_name, c: slot, ty, live: None, heap: false, variant: None });
        }
        let named = closure.params.iter().filter_map(|param| match &param.kind {
            ParamKind::Named { name, .. } => Some((name.clone(), param.span)),
            ParamKind::SelfParam => None,
        });
        for ((param_name, param_span), ty) in named.zip(param_tys) {
            let ll = self.ll(&ty, param_span);
            types.push(ll.clone());
            list.push(self.parameter(param_name, ty, &ll, None, param_span));
        }
        self.stmts(&closure.body.stmts, None);
        self.drops_down_to(0);
        let head = format!("define internal {ret_ll} @{name}({})", list.join(", "));
        let text = self.leave_fn(saved, &head, &ret_ll);
        self.code.push_str(&text);

        let code = self.fn_pointer(&name, &ret_ll, &types);
        let value = self.build(&pair, &[(p.to_string(), env), (p.to_string(), code)]);
        let Some(boxed) = boxed else { return immediate(value, fn_ty) };
        let at = self.field(&block_ll, &block, 0, &pair);
        self.store(&pair, &value, &at);
        let at = self.field(&block_ll, &block, 1, p);
        self.store(p, &dropper, &at);
        let ty = self.ty_of(boxed);
        let slot = self.temp(&block, &ty, span);
        self.own(&slot, &ty);
        place(slot, ty)
    }

    /// Writes a call and returns its result. `callee` is the name of a function, or
    /// with `indirect` a pointer to one. `params` are the types of all arguments.
    #[allow(clippy::too_many_arguments)]
    fn emit_call(&mut self, callee: &str, indirect: bool, params: &[Ty], ret: Ty, ops: Vec<String>, want: bool, span: Span) -> Val {
        self.flush_consumes();
        // The call an `invoke` starts as a task is not made here: the task makes it.
        if self.capture_span == Some(span) {
            self.capture_span = None;
            self.captured = Some(super::task::Captured { callee: callee.to_string(), indirect, params: params.to_vec(), ret, ops });
            return nothing();
        }
        let mut typed = self.typed(params, ops, span);
        // In an ordinary call nobody looks at the live values of a routine.
        if !indirect {
            let p = self.p();
            for _ in 0..self.live_count(callee) {
                typed.push((p.to_string(), "null".to_string()));
            }
        }
        let ret_ll = self.ll(&ret, span);
        let result = if indirect { self.call_pointer(&ret_ll, callee, &typed) } else { self.call(&ret_ll, callee, &typed) };
        self.call_result(result, ret, want, span)
    }

    /// What becomes of the result of a call.
    fn call_result(&mut self, result: String, ret: Ty, want: bool, span: Span) -> Val {
        if is_void(&ret) {
            return nothing();
        }
        if !want {
            // A result nobody takes is released right away.
            if self.droppable(&ret) {
                let slot = self.temp(&result, &ret, span);
                let f = self.drop_fn(&ret, span);
                let p = self.p();
                self.call("void", &format!("@{f}"), &[(p.to_string(), slot)]);
            }
            return nothing();
        }
        let slot = self.temp(&result, &ret, span);
        self.own(&slot, &ret);
        place(slot, ret)
    }

    /// A function as C wants it: a pointer to its code. That works for a function that
    /// is named right here and whose parameters and result are numbers and pointers,
    /// because those are passed the same way in hkl and in C.
    fn c_callback(&mut self, arg: &'a Expr, params: &[Ty], ret: &Ty) -> String {
        let span = arg.span;
        let named = match &arg.kind {
            ExprKind::Path(segments) if segments.len() == 1 && self.local(&segments[0].name).is_none() => {
                self.fns.get(segments[0].name.as_str()).copied().map(|(decl, _)| (segments[0].name.as_str(), decl))
            }
            _ => None,
        };
        let Some((name, decl)) = named else {
            self.unsupported(
                "handing this to a C function: only a function named right here can be handed to C, not a closure or a variable that holds a function",
                span,
            );
            return "null".to_string();
        };
        if !params.iter().all(Self::is_scalar) || !(is_void(ret) || Self::is_scalar(ret)) {
            self.unsupported(
                &format!("handing `{name}` to a C function: its parameters and its result have to be numbers and pointers"),
                span,
            );
            return "null".to_string();
        }
        let c = format!("hkl_f_{name}");
        self.request(Instance { decl, c: c.clone(), self_ty: None, map: HashMap::new(), narrow: Vec::new() });
        let ret_ll = self.ll(ret, span);
        let types: Vec<String> = params.iter().map(|param| self.ll(param, span)).collect();
        self.fn_pointer(&c, &ret_ll, &types)
    }

    /// Calls a C function. Numbers and pointers go as they are; anything else is
    /// handed over through a pointer, and comes back through one passed first.
    fn extern_call(&mut self, name: &str, params: &[Ty], ret: Ty, ops: Vec<String>, more: Option<Vec<(String, String)>>, want: bool, span: Span) -> Val {
        self.flush_consumes();
        let (ret_ll, list, through) = self.extern_types(params, &ret, span);
        let p = self.p();
        let mut typed = Vec::new();
        let written = if through { &list[1..] } else { &list[..] };
        for ((param, op), ll) in params.iter().zip(ops).zip(written) {
            if Self::is_scalar(param) || matches!(param, Ty::Function(..)) {
                typed.push((ll.clone(), op));
            } else {
                typed.push((p.to_string(), self.temp(&op, param, span)));
            }
        }
        let result = if through {
            let ll = self.ll(&ret, span);
            let out = self.alloca(&ll);
            typed.insert(0, (p.to_string(), out.clone()));
            self.call("void", &format!("@{name}"), &typed);
            self.load(&ll, &out)
        } else if let Some(more) = more {
            // A function like `printf`: the call says what the declared parameters are.
            let mut declared = list.clone();
            declared.push("...".to_string());
            typed.extend(more);
            let args: Vec<String> = typed.iter().map(|(ll, op)| format!("{ll} {op}")).collect();
            let call = format!("call {ret_ll} ({}) @{name}({})", declared.join(", "), args.join(", "));
            if ret_ll == "void" {
                self.ins(call);
                String::new()
            } else {
                self.def(call)
            }
        } else {
            self.call(&ret_ll, &format!("@{name}"), &typed)
        };
        self.call_result(result, ret, want, span)
    }

    fn call_path(&mut self, segments: &'a [PathSegment], args: &'a [Expr], expr: &'a Expr, want: bool) -> Val {
        let span = expr.span;
        let first = segments[0].name.as_str();
        if segments.len() == 1 {
            // A variable that holds a function.
            if let Some(local) = self.local(first) {
                return self.call_value(place(local.c, local.ty), args, want, span);
            }
            // A module-level variable that holds a function.
            if !self.fns.contains_key(first) {
                if let Some(ty) = self.globals.get(first).cloned() {
                    let ll = self.ll(&ty, span);
                    let pointer = self.global_pointer(&format!("hkl_g_{first}"), &ll);
                    return self.call_value(place(pointer, ty), args, want, span);
                }
            }
            let Some((decl, is_extern)) = self.fns.get(first).copied() else {
                self.unsupported("this call", span);
                return nothing();
            };
            let map = self.call_map(span);
            // `size_of::<T>()` is answered here.
            if first == "size_of" && args.is_empty() {
                if let Some(ty) = map.get("T") {
                    let ll = self.ll(ty, span);
                    return immediate(self.size_of(&ll), Ty::Prim(PrimTy::Int64));
                }
            }
            // The few functions of the built-in file that only the compiler can write.
            if !is_extern && self.local(first).is_none() {
                let int = Ty::Prim(PrimTy::Int64);
                let text = Ty::Prim(PrimTy::Str);
                match (first, args.len()) {
                    ("str_start" | "str_length", 1) => {
                        let (expected, _) = self.signature(decl, None, &map);
                        let ops = self.args(args, &expected);
                        self.flush_consumes();
                        let index = if first == "str_start" { 0 } else { 1 };
                        let (at, part) = self.part_ptr(&text, &ops[0], index, span);
                        let ll = self.ll(&part, span);
                        return immediate(self.load(&ll, &at), part);
                    }
                    ("str_from", 2) => {
                        let (expected, _) = self.signature(decl, None, &map);
                        let ops = self.args(args, &expected);
                        self.flush_consumes();
                        let ll = self.ll(&text, span);
                        let p = self.p();
                        let view = self.build(&ll, &[(p.to_string(), ops[0].clone()), ("i64".to_string(), ops[1].clone())]);
                        return immediate(view, text);
                    }
                    ("wrapping_add" | "wrapping_sub" | "wrapping_mul", 2) => {
                        let (expected, ret) = self.signature(decl, None, &map);
                        let ops = self.args(args, &expected);
                        self.flush_consumes();
                        let how = &first["wrapping_".len()..];
                        return immediate(self.def(format!("{how} i64 {}, {}", ops[0], ops[1])), ret);
                    }
                    // `replace(borrow place, value)`: the new value goes in, the old one comes out.
                    ("replace", 2) => {
                        let (expected, ret) = self.signature(decl, None, &map);
                        let ops = self.args(args, &expected);
                        self.flush_consumes();
                        let ll = self.ll(&ret, span);
                        let old = self.load(&ll, &ops[0]);
                        self.store(&ll, &ops[1], &ops[0]);
                        let slot = self.temp(&old, &ret, span);
                        self.own(&slot, &ret);
                        return place(slot, ret);
                    }
                    // Reading and changing a whole number that several tasks use at once.
                    ("atomic_load", 1) | ("atomic_store" | "atomic_add" | "atomic_swap", 2) | ("atomic_replace", 3) => {
                        let (expected, ret) = self.signature(decl, None, &map);
                        let ops = self.args(args, &expected);
                        self.flush_consumes();
                        let at = self.typed_pointer(&ops[0], "i64");
                        let pointer = if self.options.opaque_pointers { "ptr" } else { "i64*" };
                        return match first {
                            "atomic_load" => immediate(self.def(format!("load atomic i64, {pointer} {at} seq_cst, align 8")), ret),
                            "atomic_store" => {
                                self.ins(format!("store atomic i64 {}, {pointer} {at} seq_cst, align 8", ops[1]));
                                nothing()
                            }
                            "atomic_add" => immediate(self.def(format!("atomicrmw add {pointer} {at}, i64 {} seq_cst", ops[1])), ret),
                            "atomic_swap" => immediate(self.def(format!("atomicrmw xchg {pointer} {at}, i64 {} seq_cst", ops[1])), ret),
                            _ => {
                                let both = self.def(format!("cmpxchg {pointer} {at}, i64 {}, i64 {} seq_cst seq_cst", ops[1], ops[2]));
                                immediate(self.def(format!("extractvalue {{ i64, i1 }} {both}, 1")), ret)
                            }
                        };
                    }
                    // A value with nothing in it.
                    ("hkl_empty", 0) if map.contains_key("T") => {
                        return immediate("zeroinitializer", map["T"].clone());
                    }
                    ("on_windows", 0) => return immediate(cfg!(windows).to_string(), Ty::Prim(PrimTy::Bool)),
                    ("on_macos", 0) => return immediate(cfg!(target_os = "macos").to_string(), Ty::Prim(PrimTy::Bool)),
                    _ => {}
                }
                let _ = int;
            }
            // `slice_of::<T>(data, len)` is a view of `len` elements starting at `data`.
            if first == "slice_of" && args.len() == 2 {
                if let Some(element) = map.get("T").cloned() {
                    let (expected, _) = self.signature(decl, None, &map);
                    let ops = self.args(args, &expected);
                    self.flush_consumes();
                    let ty = Ty::Slice(Box::new(element));
                    let ll = self.ll(&ty, span);
                    let p = self.p();
                    let view = self.build(&ll, &[(p.to_string(), ops[0].clone()), ("i64".to_string(), ops[1].clone())]);
                    return immediate(view, ty);
                }
            }
            let (expected, ret) = self.signature(decl, None, &map);
            let mut ops = self.args(args, &expected);
            if is_extern {
                // A function handed to C goes as a plain function pointer.
                for (i, (arg, param)) in args.iter().zip(&expected).enumerate() {
                    if let Ty::Function(params, result) = param {
                        ops[i] = self.c_callback(arg, params, result);
                    }
                }
                let name = decl.c_name.clone().unwrap_or_else(|| first.to_string());
                // What goes after the declared parameters is widened the way C does it.
                let more = if decl.variadic {
                    let mut more = Vec::new();
                    for arg in args.iter().skip(expected.len()) {
                        let value = self.value(arg);
                        let op = self.operand(&value, arg.span);
                        let wide = match num(&value.ty) {
                            Some(Num::Float { .. }) => Ty::Prim(PrimTy::Float64),
                            Some(Num::Int { bits, signed }) if bits < 32 => Ty::Prim(if signed { PrimTy::Int32 } else { PrimTy::Uint32 }),
                            _ => value.ty.clone(),
                        };
                        let op = self.convert(op, &value.ty, &wide);
                        more.push((self.ll(&wide, arg.span), op));
                    }
                    Some(more)
                } else {
                    None
                };
                return self.extern_call(&name, &expected, ret, ops, more, want, span);
            }
            let c = format!("hkl_f_{first}{}", self.suffix(&type_param_names(&decl.generics), &map, span));
            if Self::has_dynamic(decl) {
                return self.dynamic_call(decl, &c, &map, args, &expected, ops, ret, want, span);
            }
            self.request(Instance { decl, c: c.clone(), self_ty: None, map: map.clone(), narrow: Vec::new() });
            return self.emit_call(&format!("@{c}"), false, &expected, ret, ops, want, span);
        }

        let member = segments[1].name.as_str();
        if let Some((ty, variants)) = self.enum_instance(expr, first) {
            if let Some((tag, (_, payload))) = variants.iter().enumerate().find(|(_, (name, _))| name == member) {
                let ops = self.args(args, payload);
                self.flush_consumes();
                let ll = self.ll(&ty, span);
                let slot = self.alloca(&ll);
                self.store(&ll, "zeroinitializer", &slot);
                let at = self.tag_ptr(&ty, &slot, span);
                self.store("i32", &tag.to_string(), &at);
                for (k, op) in ops.iter().enumerate().take(payload.len()) {
                    let at = self.payload_ptr(&ty, &slot, payload, k, span);
                    let part_ll = self.ll(&payload[k], span);
                    self.store(&part_ll, op, &at);
                }
                return Val { op: slot, ty, mem: true, lvalue: false, root: None };
            }
        }

        // `Type::function(...)`. Generic arguments come from `Type<int>::...` or from the call.
        let written: Vec<Ty> = segments[0].generics.iter().map(|g| self.lower_here(g)).collect();
        let recv = Ty::Named(self.type_name(first), written);
        let given = self.call_map(span);
        let Some(instance) = self.find_method(&recv, member, &given, span) else {
            self.unsupported(&format!("the function `{first}::{member}`, which needs the standard library"), span);
            return nothing();
        };
        let (expected, ret) = self.signature(instance.decl, instance.self_ty.as_ref(), &instance.map);
        let ops = self.args(args, &expected);
        self.emit_call(&format!("@{}", instance.c), false, &expected, ret, ops, want, span)
    }

    fn new_value(&mut self, ty: &'a Type, args: &'a [Expr], expr: &'a Expr, want: bool) -> Val {
        let span = expr.span;
        let mut made = self.lower_here(ty);
        let given = self.call_map(span);

        if let Some(instance) = self.find_method(&made, "new", &given, span) {
            let (expected, ret) = self.signature(instance.decl, instance.self_ty.as_ref(), &instance.map);
            let ops = self.args(args, &expected);
            return self.emit_call(&format!("@{}", instance.c), false, &expected, ret, ops, want, span);
        }

        // `new Pair(1, true)`: the generic arguments follow from the values.
        let found = self.ty_of(expr);
        if let (Ty::Named(name, written), Ty::Named(other, _)) = (&made, &found) {
            if written.is_empty() && name == other {
                made = found;
            }
        }
        let Some(fields) = self.fields_of(&made) else {
            self.unsupported(&format!("`new` for a `{made}`, which needs the standard library"), span);
            return nothing();
        };
        let ll = self.ll(&made, span);
        let expected: Vec<Ty> = fields.iter().map(|(_, t)| t.clone()).collect();
        let ops = self.args(args, &expected);
        self.flush_consumes();
        let typed = self.typed(&expected, ops, span);
        immediate(self.build(&ll, &typed), made)
    }

    fn binary(&mut self, op: BinOp, lhs: &'a Expr, rhs: &'a Expr, expr: &'a Expr) -> Val {
        let span = expr.span;
        let ty = self.ty_of(expr);
        let left = self.value(lhs);

        if matches!(op, BinOp::And | BinOp::Or) {
            // The right side must only run when the left side does not decide the result.
            let decided = self.operand(&left, span);
            let slot = self.temp(&decided, &Ty::Prim(PrimTy::Bool), span);
            let (other, end) = (self.fresh("rhs"), self.fresh("end"));
            if op == BinOp::And {
                self.cond_br(&decided, &other, &end);
            } else {
                self.cond_br(&decided, &end, &other);
            }
            self.start(&other);
            let right = self.value(rhs);
            let right = self.operand(&right, span);
            self.store("i1", &right, &slot);
            self.start(&end);
            return place(slot, ty);
        }

        let right = self.value(rhs);
        if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) {
            let plain = |t: &Ty| matches!(t, Ty::Prim(p) if *p != PrimTy::Str) || matches!(t, Ty::IntLit | Ty::FloatLit);
            if !plain(&left.ty) || !plain(&right.ty) {
                // Anything but a number or a character is ordered by its `less`.
                let compared = if plain(&left.ty) { right.ty.clone() } else { left.ty.clone() };
                let Some(less) = self.find_method(&compared, "less", &HashMap::new(), span) else {
                    self.unsupported(&format!("ordering two `{compared}` values"), span);
                    return nothing();
                };
                let (expected, ret) = self.signature(less.decl, less.self_ty.as_ref(), &less.map);
                let a = self.coerce(left, &expected[0], span);
                let b = self.coerce(right, &expected[1], span);
                // `a > b` is `b < a`; `a <= b` is "not `b < a`"; `a >= b` is "not `a < b`".
                let (first, second, not) = match op {
                    BinOp::Lt => (a, b, false),
                    BinOp::Gt => (b, a, false),
                    BinOp::Le => (b, a, true),
                    _ => (a, b, true),
                };
                let result = self.emit_call(&format!("@{}", less.c), false, &expected, ret, vec![first, second], true, span);
                let result = self.operand(&result, span);
                return immediate(if not { self.def(format!("xor i1 {result}, true")) } else { result }, ty);
            }
            let compared = Self::common(&left.ty, &right.ty);
            let (a, b) = (self.operand(&left, span), self.operand(&right, span));
            let (a, b) = (self.convert(a, &left.ty, &compared), self.convert(b, &right.ty, &compared));
            let ll = self.ll(&compared, span);
            let how = match (num(&compared), op) {
                (Some(Num::Float { .. }), BinOp::Lt) => "fcmp olt",
                (Some(Num::Float { .. }), BinOp::Gt) => "fcmp ogt",
                (Some(Num::Float { .. }), BinOp::Le) => "fcmp ole",
                (Some(Num::Float { .. }), _) => "fcmp oge",
                (Some(Num::Int { signed: false, .. }), BinOp::Lt) => "icmp ult",
                (Some(Num::Int { signed: false, .. }), BinOp::Gt) => "icmp ugt",
                (Some(Num::Int { signed: false, .. }), BinOp::Le) => "icmp ule",
                (Some(Num::Int { signed: false, .. }), _) => "icmp uge",
                (_, BinOp::Lt) => "icmp slt",
                (_, BinOp::Gt) => "icmp sgt",
                (_, BinOp::Le) => "icmp sle",
                _ => "icmp sge",
            };
            return immediate(self.def(format!("{how} {ll} {a}, {b}")), ty);
        }
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let scalar = |t: &Ty| matches!(t, Ty::Prim(_) | Ty::IntLit | Ty::FloatLit | Ty::Ptr(_));
            let text = Ty::Prim(PrimTy::Str);
            let same = if left.ty == text || right.ty == text {
                let (a, b) = (self.address(&left, span), self.address(&right, span));
                self.eq_at(&a, &b, &text, span)
            } else if !scalar(&left.ty) || !scalar(&right.ty) {
                // Compared part by part, or by the type's own `equal`.
                let compared = if scalar(&left.ty) { right.ty.clone() } else { left.ty.clone() };
                // Both sides become values of the compared type first: `some == 3` wraps the 3.
                let side = |g: &mut Self, value: Val| {
                    // A side that is a temporary stays one, and is released after the comparison.
                    let fresh = !value.lvalue || g.owned.contains_key(&value.op);
                    let op = g.coerce(value, &compared, span);
                    let slot = g.temp(&op, &compared, span);
                    if fresh {
                        g.own(&slot, &compared);
                    }
                    slot
                };
                let a = side(self, left);
                let b = side(self, right);
                self.eq_at(&a, &b, &compared, span)
            } else if matches!(left.ty, Ty::Ptr(_)) || matches!(right.ty, Ty::Ptr(_)) {
                let (a, b) = (self.operand(&left, span), self.operand(&right, span));
                let p = self.p();
                self.def(format!("icmp eq {p} {a}, {b}"))
            } else {
                let compared = Self::common(&left.ty, &right.ty);
                let (a, b) = (self.operand(&left, span), self.operand(&right, span));
                let (a, b) = (self.convert(a, &left.ty, &compared), self.convert(b, &right.ty, &compared));
                let ll = self.ll(&compared, span);
                let how = if matches!(num(&compared), Some(Num::Float { .. })) { "fcmp oeq" } else { "icmp eq" };
                self.def(format!("{how} {ll} {a}, {b}"))
            };
            return immediate(if op == BinOp::Ne { self.def(format!("xor i1 {same}, true")) } else { same }, ty);
        }
        if num(&left.ty).is_none() && num(&right.ty).is_none() {
            // Anything but a number is worked out by the type itself.
            return self.operator(op, left, right, span);
        }
        let (a, b) = (self.operand(&left, span), self.operand(&right, span));
        let (a, b) = (self.convert(a, &left.ty, &ty), self.convert(b, &right.ty, &ty));
        immediate(self.arithmetic(op, &ty, a, b, span), ty)
    }

    /// `left op right` on a type that implements the operator: a call of its method.
    fn operator(&mut self, op: BinOp, left: Val, right: Val, span: Span) -> Val {
        let name = match op {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            _ => "rem",
        };
        let Some(method) = self.find_method(&left.ty, name, &HashMap::new(), span) else {
            self.unsupported(&format!("this operator on a `{}`", left.ty), span);
            return nothing();
        };
        let (expected, ret) = self.signature(method.decl, method.self_ty.as_ref(), &method.map);
        let a = self.coerce(left, &expected[0], span);
        let b = self.coerce(right, &expected[1], span);
        self.emit_call(&format!("@{}", method.c), false, &expected, ret, vec![a, b], true, span)
    }

    fn assign(&mut self, op: Option<BinOp>, target: &'a Expr, value: &'a Expr, span: Span) {
        // Assigning to a copy changes nothing; the value is still computed for its effects.
        if let ExprKind::Mode { mode: Mode::Copy | Mode::Deep, .. } = &target.kind {
            self.expr(value, false);
            return;
        }
        let target_val = self.value(target);
        // `total = invoke work();`: the task writes `total` when it is done.
        if op.is_none() && self.info.invokes.get(&value.span) == Some(&crate::typeck::InvokeKind::Place) {
            self.release_for_task(target, &target_val, span);
            self.invoke(value, Some((target_val.op.clone(), target_val.ty.clone())), false);
            return;
        }
        let ll = self.ll(&target_val.ty, span);
        if let Some(op) = op.filter(|_| num(&target_val.ty).is_none()) {
            // `a += b` on a type of its own: `a = a + b`, through the type's method.
            let value = self.value(value);
            let result = self.operator(op, target_val.clone(), value, span);
            let new_value = self.coerce(result, &target_val.ty, span);
            self.replace(target, &target_val, &new_value, span);
            self.publish(&target_val.op, span);
            return;
        }
        if let Some(op) = op {
            let value = self.value(value);
            let right = self.operand(&value, span);
            let right = self.convert(right, &value.ty, &target_val.ty);
            let left = self.load(&ll, &target_val.op);
            let result = self.arithmetic(op, &target_val.ty, left, right, span);
            self.store(&ll, &result, &target_val.op);
            self.publish(&target_val.op, span);
            return;
        }

        let value_val = self.expr(value, true);
        let new_value = self.coerce(value_val, &target_val.ty, value.span);
        self.replace(target, &target_val, &new_value, span);
        self.publish(&target_val.op, span);
    }

    /// Puts a new value into a place. The old value is released first.
    fn replace(&mut self, target: &'a Expr, target_val: &Val, new_value: &str, span: Span) {
        let ll = self.ll(&target_val.ty, span);
        if !self.droppable(&target_val.ty) || self.through_ptr(target) {
            self.store(&ll, new_value, &target_val.op);
            return;
        }

        // The old value is released before the new one takes its place.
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
                self.store(&ll, new_value, &target_val.op);
                self.store("i1", "true", &live);
            }
            None => {
                self.call("void", &format!("@{f}"), &release);
                self.store(&ll, new_value, &target_val.op);
            }
        }
    }

    fn return_stmt(&mut self, value: Option<&'a Expr>, span: Span) {
        let ret = self.ret.clone();
        let ret_ll = self.ll(&ret, span);
        let Some(value) = value else {
            if is_void(&ret) {
                self.drops_down_to(0);
                self.ret("void");
            } else {
                // `return;` in a function that returns `void!`.
                let op = self.coerce(nothing(), &ret, span);
                self.drops_down_to(0);
                self.ret(&format!("{ret_ll} {op}"));
            }
            return;
        };

        let result = self.expr(value, true);
        if result.ty == Ty::Never {
            return;
        }
        // A returned local hands its value to the caller instead of releasing it.
        if !matches!(ret, Ty::Ref(_) | Ty::Borrow(_)) {
            if let ExprKind::Path(segments) = &value.kind {
                if segments.len() == 1 {
                    if let Some(live) = self.local(&segments[0].name).and_then(|l| l.live) {
                        self.store("i1", "false", &live);
                    }
                }
            }
        }
        if is_void(&ret) {
            self.drops_down_to(0);
            self.ret("void");
            return;
        }
        let op = self.coerce(result, &ret, value.span);
        self.drops_down_to(0);
        self.ret(&format!("{ret_ll} {op}"));
    }

    /// Postfix `?`: hands an empty value or an error to the caller.
    fn try_value(&mut self, inner: &'a Expr, span: Span) -> Val {
        let value = self.value(inner);
        // The value moves into the check. A variable or temporary it came from no longer
        // releases it; what is taken out of it becomes a temporary instead.
        let from_local = match &inner.kind {
            ExprKind::Path(segments) if segments.len() == 1 => self.local(&segments[0].name).and_then(|l| l.live),
            _ => None,
        };
        let fresh = !value.lvalue || self.owned.contains_key(&value.op) || from_local.is_some();
        if value.mem {
            self.consume(&value.op);
        }
        if let Some(live) = from_local {
            self.store("i1", "false", &live);
        }
        let ret = self.ret.clone();
        let ret_ll = self.ll(&ret, span);
        let op = self.operand(&value, span);
        let checked = place(self.temp(&op, &value.ty, span), value.ty.clone());
        let flag = self.part(&checked, 0, span);
        let good = self.operand(&flag, span);
        let bad = self.def(format!("xor i1 {good}, true"));
        match value.ty.clone() {
            Ty::Failable(inner_ty) => {
                self.when(&bad, |g| {
                    g.cancel_own_tasks();
                    g.drops_down_to(0);
                    g.ret(&format!("{ret_ll} zeroinitializer"));
                });
                self.payload(&checked, &inner_ty, fresh, span)
            }
            Ty::Errorable(value_ty, error_ty) => {
                let (wanted, at) = match strip(&ret) {
                    Ty::Errorable(ok, wanted) => ((**wanted).clone(), Self::error_index(ok)),
                    _ => ((*error_ty).clone(), Self::error_index(&value_ty)),
                };
                self.when(&bad, |g| {
                    let error = g.part(&checked, Self::error_index(&value_ty), span);
                    let error = g.operand(&error, span);
                    let error = g.convert_error(error, &error_ty, &wanted, span);
                    let wanted_ll = g.ll(&wanted, span);
                    let failed = g.def(format!("insertvalue {ret_ll} zeroinitializer, {wanted_ll} {error}, {at}"));
                    g.cancel_own_tasks();
                    g.drops_down_to(0);
                    g.ret(&format!("{ret_ll} {failed}"));
                });
                self.payload(&checked, &value_ty, fresh, span)
            }
            other => {
                self.unsupported(&format!("`?` on a `{other}`"), span);
                nothing()
            }
        }
    }

    /// Turns an error into the error type the function returns, through `From`.
    fn convert_error(&mut self, op: String, from: &Ty, to: &Ty, span: Span) -> String {
        if from == to {
            return op;
        }
        let (from_ll, to_ll) = (self.ll(from, span), self.ll(to, span));
        if let Some(instance) = self.find_method(to, "from", &HashMap::new(), span) {
            return self.call(&to_ll, &format!("@{}", instance.c), &[(from_ll, op)]);
        }
        // `extend E with From<X> auto;` wraps the error in the variant that carries it.
        let wrapping = self.variants_of(to).and_then(|variants| {
            variants.into_iter().enumerate().find(|(_, (_, payload))| payload.len() == 1 && payload[0] == *from)
        });
        match wrapping {
            Some((tag, (_, payload))) => {
                let slot = self.alloca(&to_ll);
                self.store(&to_ll, "zeroinitializer", &slot);
                let at = self.tag_ptr(to, &slot, span);
                self.store("i32", &tag.to_string(), &at);
                let at = self.payload_ptr(to, &slot, &payload, 0, span);
                self.store(&from_ll, &op, &at);
                self.load(&to_ll, &slot)
            }
            None => {
                self.unsupported("this error conversion", span);
                op
            }
        }
    }
}
