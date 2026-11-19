//! Whole functions: the ones the program declares, the ones that release, copy and
//! compare values, how C functions are declared and called, and the start of the program.

use std::collections::HashMap;

use crate::ast::*;
use crate::token::{PrimTy, Span};
use crate::typeck::{void, Ty};

use super::shared::{is_void, type_param_names};
use super::{num, Gen, Instance, Local, Num};

impl<'a> Gen<'a> {
    // ----- parts of values -----

    /// The parts a value of this type is made of, in the order they are stored.
    /// `None` for a type that is not a struct underneath.
    pub(super) fn parts_of(&self, ty: &Ty) -> Option<Vec<Ty>> {
        let int = Ty::Prim(PrimTy::Int64);
        let pointer = |to: &Ty| Ty::Ptr(Box::new(to.clone()));
        match ty {
            Ty::Named(..) => self.fields_of(ty).map(|fields| fields.into_iter().map(|(_, t)| t).collect()),
            Ty::Tuple(parts) => Some(parts.clone()),
            Ty::Failable(inner) => Some(vec![Ty::Prim(PrimTy::Bool), (**inner).clone()]),
            Ty::Errorable(value, error) => {
                let mut parts = vec![Ty::Prim(PrimTy::Bool)];
                if !is_void(value) {
                    parts.push((**value).clone());
                }
                parts.push((**error).clone());
                Some(parts)
            }
            Ty::Prim(PrimTy::Str) => Some(vec![pointer(&Ty::Prim(PrimTy::Uint8)), int]),
            Ty::Slice(inner) => Some(vec![pointer(inner), int]),
            Ty::Function(..) => Some(vec![pointer(&void()), pointer(&void())]),
            _ => None,
        }
    }

    /// Where the error of a `T!` is stored: after the value, if there is one.
    pub(super) fn error_index(value: &Ty) -> usize {
        if is_void(value) { 1 } else { 2 }
    }

    /// A pointer to part `index` of the value of type `ty` at `ptr`, and the type of
    /// that part.
    pub(super) fn part_ptr(&mut self, ty: &Ty, ptr: &str, index: usize, span: Span) -> (String, Ty) {
        let parts = self.parts_of(ty).unwrap_or_default();
        let Some(part) = parts.get(index).cloned() else {
            self.unsupported(&format!("a part of a `{ty}`"), span);
            return (ptr.to_string(), Ty::Unknown);
        };
        let ll = self.ll(ty, span);
        let part_ll = self.ll(&part, span);
        (self.field(&ll, ptr, index, &part_ll), part)
    }

    /// A pointer to the tag of the enum value at `ptr`.
    pub(super) fn tag_ptr(&mut self, ty: &Ty, ptr: &str, span: Span) -> String {
        let ll = self.ll(ty, span);
        self.field(&ll, ptr, 0, "i32")
    }

    /// The tag of the enum value at `ptr`.
    pub(super) fn tag_of(&mut self, ty: &Ty, ptr: &str, span: Span) -> String {
        let tag = self.tag_ptr(ty, ptr, span);
        self.load("i32", &tag)
    }

    /// A pointer to part `index` of what a variant carries, in the enum value at `ptr`.
    pub(super) fn payload_ptr(&mut self, ty: &Ty, ptr: &str, payload: &[Ty], index: usize, span: Span) -> String {
        let ll = self.ll(ty, span);
        let words = self.enum_words(&Self::whole(ty));
        let room = self.field(&ll, ptr, 1, &format!("[{words} x i64]"));
        let variant = self.struct_ll(payload, span);
        let part = self.ll(&payload[index], span);
        self.field(&variant, &room, index, &part)
    }

    /// Runs `body` only if `cond` holds.
    pub(super) fn when(&mut self, cond: &str, body: impl FnOnce(&mut Self)) {
        let yes = self.fresh("then");
        let end = self.fresh("end");
        self.cond_br(cond, &yes, &end);
        self.start(&yes);
        body(self);
        self.start(&end);
    }

    /// Runs `body` for every number from 0 up to `len`, which it gets as an `i64`.
    pub(super) fn count_up(&mut self, len: &str, body: impl FnOnce(&mut Self, &str)) {
        let slot = self.alloca("i64");
        self.store("i64", "0", &slot);
        let (head, inside, end) = (self.fresh("loop"), self.fresh("body"), self.fresh("end"));
        self.start(&head);
        let i = self.load("i64", &slot);
        let more = self.def(format!("icmp slt i64 {i}, {len}"));
        self.cond_br(&more, &inside, &end);
        self.start(&inside);
        body(self, &i);
        let next = self.def(format!("add i64 {i}, 1"));
        self.store("i64", &next, &slot);
        self.br(&head);
        self.start(&end);
    }

    // ----- releasing -----

    /// The function that releases a value of this type, written on first use. It takes
    /// a pointer to the value.
    pub(super) fn drop_fn(&mut self, ty: &Ty, span: Span) -> String {
        let ty = Self::whole(ty);
        let name = format!("hkl_drop_{}", self.mangle(&ty));
        if !self.emitted.insert(name.clone()) {
            return name;
        }
        let p = self.p();
        let saved = self.enter_fn(void());
        let v = "%v";
        let release = |g: &mut Self, part: &Ty, ptr: &str| {
            if g.droppable(part) {
                let f = g.drop_fn(part, span);
                g.call("void", &format!("@{f}"), &[(p.to_string(), ptr.to_string())]);
            }
        };
        match &ty {
            Ty::Named(type_name, _) => {
                // The type's own destructor runs first, then its parts are released.
                if self.impls.contains(&(type_name.clone(), "Drop".to_string())) {
                    if let Some(instance) = self.find_method(&ty, "drop", &HashMap::new(), span) {
                        self.call("void", &format!("@{}", instance.c), &[(p.to_string(), v.to_string())]);
                    }
                }
                if let Some(fields) = self.fields_of(&ty) {
                    for (i, (_, field_ty)) in fields.iter().enumerate() {
                        if self.droppable(field_ty) {
                            let (ptr, _) = self.part_ptr(&ty, v, i, span);
                            release(self, field_ty, &ptr);
                        }
                    }
                } else if let Some(variants) = self.variants_of(&ty) {
                    for (tag, (_, payload)) in variants.iter().enumerate() {
                        if !payload.iter().any(|t| self.droppable(t)) {
                            continue;
                        }
                        let found = self.tag_of(&ty, v, span);
                        let is = self.def(format!("icmp eq i32 {found}, {tag}"));
                        self.when(&is, |g| {
                            for (i, payload_ty) in payload.iter().enumerate() {
                                if g.droppable(payload_ty) {
                                    let ptr = g.payload_ptr(&ty, v, payload, i, span);
                                    release(g, payload_ty, &ptr);
                                }
                            }
                        });
                    }
                }
            }
            Ty::Failable(inner) => {
                let (has, _) = self.part_ptr(&ty, v, 0, span);
                let has = self.load("i1", &has);
                self.when(&has, |g| {
                    let (ptr, _) = g.part_ptr(&ty, v, 1, span);
                    release(g, inner, &ptr);
                });
            }
            Ty::Errorable(value, error) => {
                let (ok, _) = self.part_ptr(&ty, v, 0, span);
                let ok = self.load("i1", &ok);
                if self.droppable(value) {
                    self.when(&ok, |g| {
                        let (ptr, _) = g.part_ptr(&ty, v, 1, span);
                        release(g, value, &ptr);
                    });
                }
                if self.droppable(error) {
                    let failed = self.def(format!("xor i1 {ok}, true"));
                    self.when(&failed, |g| {
                        let (ptr, _) = g.part_ptr(&ty, v, Self::error_index(value), span);
                        release(g, error, &ptr);
                    });
                }
            }
            // A value of an interface: its table says how the value behind it is released.
            Ty::Heap(_) if self.object_of(&ty).is_some() => {
                let pair = format!("{{ {p}, {p} }}");
                let value = self.load(&pair, v);
                let held = self.def(format!("extractvalue {pair} {value}, 0"));
                let table = self.def(format!("extractvalue {pair} {value}, 1"));
                let release = self.load(p, &table);
                self.call_pointer("void", &release, &[(p.to_string(), held)]);
            }
            Ty::Heap(inner) => {
                let held = self.load(p, v);
                if matches!(**inner, Ty::Function(..)) {
                    // A closure made with `heap` says how its captures are released.
                    let pair = self.ll(inner, span);
                    let room = format!("{{ {pair}, {p} }}");
                    let at = self.field(&room, &held, 1, p);
                    let dropper = self.load(p, &at);
                    let any = self.def(format!("icmp ne {p} {dropper}, null"));
                    self.when(&any, |g| {
                        g.call_pointer("void", &dropper, &[(p.to_string(), held.clone())]);
                    });
                }
                release(self, inner, &held);
                self.call("void", "@hkl_f_hkl_dealloc", &[(p.to_string(), held)]);
            }
            Ty::Tuple(parts) => {
                for (i, part) in parts.iter().enumerate() {
                    if self.droppable(part) {
                        let (ptr, _) = self.part_ptr(&ty, v, i, span);
                        release(self, part, &ptr);
                    }
                }
            }
            Ty::Array(inner, len) => {
                let inner_ll = self.ll(inner, span);
                self.count_up(&len.to_string(), |g, i| {
                    let ptr = g.element(&inner_ll, v, i);
                    release(g, inner, &ptr);
                });
            }
            _ => {}
        }
        let text = self.leave_fn(saved, &format!("define internal void @{name}({p} %v)"), "void");
        self.glue.push_str(&text);
        name
    }

    /// The function that deep-copies a value: a `type` or `enum` instance, or something
    /// that holds one, like a `heap<T>` or a `T?`. It takes a pointer to the value and
    /// returns the copy.
    pub(super) fn deep_fn(&mut self, ty: &Ty, span: Span) -> String {
        // Only a `type` or `enum` has a `deepcopy` of its own; a `heap<T>` is copied here.
        if matches!(ty, Ty::Named(..)) {
            if let Some(instance) = self.find_method(ty, "deepcopy", &HashMap::new(), span) {
                return instance.c;
            }
        }
        let name = format!("hkl_deep_{}", self.mangle(ty));
        if !self.emitted.insert(name.clone()) {
            return name;
        }
        let p = self.p();
        let ll = self.ll(ty, span);
        let saved = self.enter_fn(ty.clone());
        let v = "%v";
        // Start from a plain copy, then replace every part that owns something.
        let result = self.alloca(&ll);
        let plain = self.load(&ll, v);
        self.store(&ll, &plain, &result);
        let copy_part = |g: &mut Self, part: &Ty, from: &str, to: &str| {
            if matches!(part, Ty::Named(..)) || g.droppable(part) {
                let f = g.deep_fn(part, span);
                let part_ll = g.ll(part, span);
                let copied = g.call(&part_ll, &format!("@{f}"), &[(p.to_string(), from.to_string())]);
                g.store(&part_ll, &copied, to);
            }
        };
        if let Ty::Failable(inner) = ty {
            let (has, _) = self.part_ptr(ty, v, 0, span);
            let has = self.load("i1", &has);
            self.when(&has, |g| {
                let (from, _) = g.part_ptr(ty, v, 1, span);
                let (to, _) = g.part_ptr(ty, &result, 1, span);
                copy_part(g, inner, &from, &to);
            });
        } else if let Ty::Errorable(value, error) = ty {
            let (ok, _) = self.part_ptr(ty, v, 0, span);
            let ok = self.load("i1", &ok);
            if self.droppable(value) {
                self.when(&ok, |g| {
                    let (from, _) = g.part_ptr(ty, v, 1, span);
                    let (to, _) = g.part_ptr(ty, &result, 1, span);
                    copy_part(g, value, &from, &to);
                });
            }
            if self.droppable(error) {
                let failed = self.def(format!("xor i1 {ok}, true"));
                self.when(&failed, |g| {
                    let (from, _) = g.part_ptr(ty, v, Self::error_index(value), span);
                    let (to, _) = g.part_ptr(ty, &result, Self::error_index(value), span);
                    copy_part(g, error, &from, &to);
                });
            }
        } else if let Ty::Heap(inner) = ty {
            if self.object_of(ty).is_some() || matches!(**inner, Ty::Function(..)) {
                self.unsupported(&format!("deep-copying a `{ty}`"), span);
            } else {
                // A new allocation that holds a deep copy of what the old one holds.
                let held = self.load(p, v);
                let inner_ll = self.ll(inner, span);
                let size = self.size_of(&inner_ll);
                let room = self.call(p, "@hkl_f_hkl_alloc", &[("i64".to_string(), size)]);
                let plain = self.load(&inner_ll, &held);
                self.store(&inner_ll, &plain, &room);
                copy_part(self, inner, &held, &room);
                self.store(p, &room, &result);
            }
        } else if let Ty::Tuple(parts) = ty {
            for (i, part) in parts.iter().enumerate() {
                let (from, _) = self.part_ptr(ty, v, i, span);
                let (to, _) = self.part_ptr(ty, &result, i, span);
                copy_part(self, part, &from, &to);
            }
        } else if let Ty::Array(inner, len) = ty {
            let inner_ll = self.ll(inner, span);
            self.count_up(&len.to_string(), |g, i| {
                let from = g.element(&inner_ll, v, i);
                let to = g.element(&inner_ll, &result, i);
                copy_part(g, inner, &from, &to);
            });
        } else if !matches!(ty, Ty::Named(..)) {
            self.unsupported(&format!("deep-copying a `{ty}`"), span);
        } else if let Some(fields) = self.fields_of(ty) {
            for (i, (_, field_ty)) in fields.iter().enumerate() {
                if matches!(field_ty, Ty::Named(..)) || self.droppable(field_ty) {
                    let (from, _) = self.part_ptr(ty, v, i, span);
                    let (to, _) = self.part_ptr(ty, &result, i, span);
                    copy_part(self, field_ty, &from, &to);
                }
            }
        } else if let Some(variants) = self.variants_of(ty) {
            for (tag, (_, payload)) in variants.iter().enumerate() {
                if !payload.iter().any(|t| matches!(t, Ty::Named(..)) || self.droppable(t)) {
                    continue;
                }
                let found = self.tag_of(ty, v, span);
                let is = self.def(format!("icmp eq i32 {found}, {tag}"));
                self.when(&is, |g| {
                    for (i, payload_ty) in payload.iter().enumerate() {
                        let from = g.payload_ptr(ty, v, payload, i, span);
                        let to = g.payload_ptr(ty, &result, payload, i, span);
                        copy_part(g, payload_ty, &from, &to);
                    }
                });
            }
        }
        let copied = self.load(&ll, &result);
        self.ret(&format!("{ll} {copied}"));
        let text = self.leave_fn(saved, &format!("define internal {ll} @{name}({p} %v)"), &ll);
        self.glue.push_str(&text);
        name
    }

    // ----- comparing -----

    /// Whether the values of type `ty` at `a` and `b` are equal, as an `i1`.
    pub(super) fn eq_at(&mut self, a: &str, b: &str, ty: &Ty, span: Span) -> String {
        let p = self.p();
        let pair = [(p.to_string(), a.to_string()), (p.to_string(), b.to_string())];
        match ty {
            Ty::Prim(PrimTy::Str) => self.call("i1", "@hkl_f_hkl_str_eq", &pair),
            Ty::Ptr(_) | Ty::Ref(_) | Ty::Borrow(_) => {
                let (x, y) = (self.load(p, a), self.load(p, b));
                self.def(format!("icmp eq {p} {x}, {y}"))
            }
            // The same function, with the same captured values.
            Ty::Function(..) => {
                let ll = self.ll(ty, span);
                let (x, y) = (self.load(&ll, a), self.load(&ll, b));
                let mut same = Vec::new();
                for part in 0..2 {
                    let left = self.def(format!("extractvalue {ll} {x}, {part}"));
                    let right = self.def(format!("extractvalue {ll} {y}, {part}"));
                    same.push(self.def(format!("icmp eq {p} {left}, {right}")));
                }
                self.def(format!("and i1 {}, {}", same[0], same[1]))
            }
            other => match num(other) {
                Some(n) => {
                    let ll = self.ll(other, span);
                    let (x, y) = (self.load(&ll, a), self.load(&ll, b));
                    let op = if matches!(n, Num::Float { .. }) { "fcmp oeq" } else { "icmp eq" };
                    self.def(format!("{op} {ll} {x}, {y}"))
                }
                None => {
                    let f = self.eq_fn(other, span);
                    self.call("i1", &format!("@{f}"), &pair)
                }
            },
        }
    }

    /// The function that compares two values of a `type`, `enum`, tuple, array, `T?` or
    /// `T!`. It takes pointers to both. A type that implements `Equal` decides for
    /// itself; otherwise every part is compared.
    fn eq_fn(&mut self, ty: &Ty, span: Span) -> String {
        let ty = Self::whole(ty);
        let name = format!("hkl_eq_{}", self.mangle(&ty));
        if !self.emitted.insert(name.clone()) {
            return name;
        }
        let p = self.p();
        let saved = self.enter_fn(Ty::Prim(PrimTy::Bool));
        let (a, b) = ("%a", "%b");
        let differ = self.fresh("differ");
        // Goes on only if `same` holds; otherwise the values differ.
        let need = |g: &mut Self, same: &str| {
            let next = g.fresh("same");
            g.cond_br(same, &next, &differ);
            g.start(&next);
        };
        // Compares part `index` of both values.
        let part = |g: &mut Self, index: usize| {
            let (x, part_ty) = g.part_ptr(&ty, a, index, span);
            let (y, _) = g.part_ptr(&ty, b, index, span);
            let same = g.eq_at(&x, &y, &part_ty, span);
            need(g, &same);
        };
        match &ty {
            Ty::Named(type_name, _) => {
                let own = self.impls.contains(&(type_name.clone(), "Equal".to_string()));
                let equal = if own { self.find_method(&ty, "equal", &HashMap::new(), span) } else { None };
                if let Some(equal) = equal {
                    let args = [(p.to_string(), a.to_string()), (p.to_string(), b.to_string())];
                    let same = self.call("i1", &format!("@{}", equal.c), &args);
                    need(self, &same);
                } else if let Some(fields) = self.fields_of(&ty) {
                    for i in 0..fields.len() {
                        part(self, i);
                    }
                } else if let Some(variants) = self.variants_of(&ty) {
                    let (x, y) = (self.tag_of(&ty, a, span), self.tag_of(&ty, b, span));
                    let same = self.def(format!("icmp eq i32 {x}, {y}"));
                    need(self, &same);
                    for (tag, (_, payload)) in variants.iter().enumerate() {
                        if payload.is_empty() {
                            continue;
                        }
                        let is = self.def(format!("icmp eq i32 {x}, {tag}"));
                        self.when(&is, |g| {
                            for (i, payload_ty) in payload.iter().enumerate() {
                                let left = g.payload_ptr(&ty, a, payload, i, span);
                                let right = g.payload_ptr(&ty, b, payload, i, span);
                                let same = g.eq_at(&left, &right, payload_ty, span);
                                need(g, &same);
                            }
                        });
                    }
                }
            }
            Ty::Tuple(parts) => {
                for i in 0..parts.len() {
                    part(self, i);
                }
            }
            Ty::Array(inner, len) => {
                let inner_ll = self.ll(inner, span);
                self.count_up(&len.to_string(), |g, i| {
                    let (x, y) = (g.element(&inner_ll, a, i), g.element(&inner_ll, b, i));
                    let same = g.eq_at(&x, &y, inner, span);
                    need(g, &same);
                });
            }
            Ty::Failable(_) => {
                part(self, 0);
                let (has, _) = self.part_ptr(&ty, a, 0, span);
                let has = self.load("i1", &has);
                self.when(&has, |g| part(g, 1));
            }
            Ty::Errorable(value, _) => {
                part(self, 0);
                let (ok, _) = self.part_ptr(&ty, a, 0, span);
                let ok = self.load("i1", &ok);
                if !is_void(value) {
                    self.when(&ok, |g| part(g, 1));
                }
                let failed = self.def(format!("xor i1 {ok}, true"));
                self.when(&failed, |g| part(g, Self::error_index(value)));
            }
            // Two `heap<T>` are equal when what they hold is.
            Ty::Heap(inner) if self.object_of(&ty).is_none() && !matches!(**inner, Ty::Function(..)) => {
                let p = self.p();
                let (x, y) = (self.load(p, a), self.load(p, b));
                let same = self.eq_at(&x, &y, inner, span);
                need(self, &same);
            }
            other => self.unsupported(&format!("comparing two `{other}` values"), span),
        }
        self.ret("i1 true");
        self.start(&differ);
        self.ret("i1 false");
        let text = self.leave_fn(saved, &format!("define internal i1 @{name}({p} %a, {p} %b)"), "i1");
        self.glue.push_str(&text);
        name
    }

    // ----- values of interfaces -----

    /// The table that goes with a value of type `ty` when it is used as a value of
    /// `interface`: first what releases a `heap` value of that type, then the type's
    /// method for every method of the interface, in the order the interface declares
    /// them. Returns a pointer to it.
    pub(super) fn method_table(&mut self, ty: &Ty, interface: &str, span: Span) -> String {
        let p = self.p();
        let name = format!("hkl_table_{}_{interface}", self.mangle(ty));
        let Some(decl) = self.interfaces.get(interface).copied() else {
            self.unsupported(&format!("a value of the interface `{interface}`"), span);
            return "null".to_string();
        };
        let entries = decl.methods.len() + 1;
        let table_ll = format!("[{entries} x {p}]");
        if !self.emitted.insert(name.clone()) {
            return self.global_pointer(&name, &table_ll);
        }
        // What releases the value and the allocation it lives in.
        let release = format!("hkl_release_{}", self.mangle(ty));
        if self.emitted.insert(release.clone()) {
            let saved = self.enter_fn(void());
            if self.droppable(ty) {
                let f = self.drop_fn(ty, span);
                self.call("void", &format!("@{f}"), &[(p.to_string(), "%v".to_string())]);
            }
            self.call("void", "@hkl_f_hkl_dealloc", &[(p.to_string(), "%v".to_string())]);
            let text = self.leave_fn(saved, &format!("define internal void @{release}({p} %v)"), "void");
            self.glue.push_str(&text);
        }
        let mut pointers = vec![format!("{p} {}", self.fn_pointer(&release, "void", &[p.to_string()]))];
        for f in &decl.methods {
            let found = self.find_method(ty, &f.name, &HashMap::new(), span);
            let pointer = match found {
                Some(method) if type_param_names(&method.decl.generics).is_empty() => {
                    let (params, ret) = self.signature(method.decl, method.self_ty.as_ref(), &method.map);
                    let ret_ll = self.ll(&ret, span);
                    let types: Vec<String> = params.iter().map(|param| self.ll(param, span)).collect();
                    self.fn_pointer(&method.c, &ret_ll, &types)
                }
                _ => "null".to_string(),
            };
            pointers.push(format!("{p} {pointer}"));
        }
        self.globals_ll.push_str(&format!("@{name} = internal constant {table_ll} [{}]\n", pointers.join(", ")));
        self.global_pointer(&name, &table_ll)
    }

    // ----- C functions -----

    /// Whether a value of this type goes to and from C as it is: a number or a pointer.
    /// Everything else is handed over through a pointer.
    pub(super) fn is_scalar(ty: &Ty) -> bool {
        num(ty).is_some() || matches!(ty, Ty::Ptr(_) | Ty::Ref(_) | Ty::Borrow(_) | Ty::Heap(_))
    }

    /// How C wants a small whole number widened.
    fn widening(ty: &Ty) -> &'static str {
        match num(ty) {
            Some(Num::Int { bits, signed }) if bits < 32 => if signed { "signext" } else { "zeroext" },
            _ => "",
        }
    }

    /// The result and parameter types of a C function as they are written in a
    /// declaration or a call, and whether the result is written through a pointer that
    /// is passed first.
    pub(super) fn extern_types(&mut self, params: &[Ty], ret: &Ty, span: Span) -> (String, Vec<String>, bool) {
        let p = self.p();
        let mut list = Vec::new();
        for param in params {
            if Self::is_scalar(param) {
                let ll = self.ll(param, span);
                let wide = Self::widening(param);
                list.push(if wide.is_empty() { ll } else { format!("{ll} {wide}") });
            } else {
                // A function goes to C as a plain function pointer; everything else as
                // a pointer to a copy.
                list.push(p.to_string());
            }
        }
        if is_void(ret) {
            return ("void".to_string(), list, false);
        }
        if Self::is_scalar(ret) {
            let ll = self.ll(ret, span);
            let wide = Self::widening(ret);
            return (if wide.is_empty() { ll } else { format!("{wide} {ll}") }, list, false);
        }
        list.insert(0, p.to_string());
        ("void".to_string(), list, true)
    }

    /// Declares a C function.
    fn declare_extern(&mut self, f: &FnDecl, c_name: &str) {
        let (params, ret) = self.signature(f, None, &HashMap::new());
        let (ret_ll, mut list, _) = self.extern_types(&params, &ret, f.span);
        if f.variadic {
            list.push("...".to_string());
        }
        self.externs.push_str(&format!("declare {ret_ll} @{c_name}({})\n", list.join(", ")));
    }

    // ----- declarations -----

    pub(super) fn module(&mut self, module: &'a Module) {
        let none = HashMap::new();
        // Everything without generic parameters is generated; the rest follows from its uses.
        for item in &module.items {
            match &item.kind {
                ItemKind::Fn(f) if self.options.everything && type_param_names(&f.generics).is_empty() && !Self::has_dynamic(f) => {
                    self.request(Instance { decl: f, c: format!("hkl_f_{}", f.name), self_ty: None, map: none.clone(), narrow: Vec::new() });
                }
                ItemKind::Extern(block) => {
                    for f in &block.fns {
                        // Several files may declare the same C function; it is declared once.
                        let c_name = f.c_name.as_deref().unwrap_or(&f.name);
                        if self.emitted.insert(format!("extern {c_name}")) {
                            self.declare_extern(f, c_name);
                        }
                    }
                }
                ItemKind::Extend(ext) if self.options.everything && type_param_names(&ext.generics).is_empty() => {
                    let self_ty = self.lower(&ext.target, None, &none);
                    if let ExtendBody::Methods(methods) = &ext.body {
                        for f in methods.iter().filter(|f| type_param_names(&f.generics).is_empty()) {
                            let c = format!("hkl_m_{}_{}", self.mangle(&self_ty), f.name);
                            self.request(Instance { decl: f, c, self_ty: Some(self_ty.clone()), map: none.clone(), narrow: Vec::new() });
                        }
                    }
                }
                ItemKind::Global(v) => {
                    let ty = self.lower(&v.ty, None, &none);
                    let ll = self.ll(&ty, v.span);
                    // A `mut` one exists once for every task.
                    let kind = if v.mutable { "thread_local global" } else { "global" };
                    self.globals_ll.push_str(&format!("@hkl_g_{} = internal {kind} {ll} zeroinitializer\n", v.name));
                }
                _ => {}
            }
        }
        // A program is `main` and what it reaches. The checks of whole-number
        // arithmetic are part of every program.
        for name in ["main", "hkl_overflow", "hkl_div_zero"] {
            self.reach(name);
        }
        // Generate in the order the instances were asked for.
        while !self.pending.is_empty() {
            let instance = self.pending.remove(0);
            self.function(&instance);
        }

        // Module-level variables get their values when the program starts, in the order
        // they are declared, and are released when it ends, last one first.
        self.globals_start(module, false, "hkl_start", "hkl_end");
        // A task has its own `mut` ones: they get their values when it starts.
        self.globals_start(module, true, "hkl_task_start", "hkl_task_end");
        let p = self.p();
        // What the starting values use may itself be new.
        while !self.pending.is_empty() {
            let instance = self.pending.remove(0);
            self.function(&instance);
        }

        if let Some((main, _)) = self.fns.get("main").copied() {
            let ret = self.lower(&main.ret, None, &none);
            let saved = self.enter_fn(Ty::Prim(PrimTy::Int32));
            // The module-level variables first: the runtime keeps the arguments in some.
            self.call("void", "@hkl_start", &[]);
            self.call("void", "@hkl_f_hkl_set_args", &[("i32".to_string(), "%argc".to_string()), (p.to_string(), "%argv".to_string())]);
            let int32 = Ty::Prim(PrimTy::Int32);
            // `main` may take the arguments of the program: `int main(copy str[] args)`.
            let (params, _) = self.signature(main, None, &none);
            let texts = Ty::Slice(Box::new(Ty::Prim(PrimTy::Str)));
            let mut args: Vec<(String, String)> = Vec::new();
            let mut fits = params.is_empty();
            if let [param] = params.as_slice() {
                if *crate::typeck::strip(param) == texts {
                    fits = true;
                    let ll = self.ll(&texts, main.span);
                    let list = self.call(p, "@hkl_f_hkl_arg_list", &[]);
                    let count = self.call("i64", "@hkl_f_hkl_arg_count", &[]);
                    let view = self.def(format!("insertvalue {ll} zeroinitializer, {p} {list}, 0"));
                    let view = self.def(format!("insertvalue {ll} {view}, i64 {count}, 1"));
                    // By value, or as a reference to a slot that holds it.
                    args.push(if matches!(param, Ty::Ref(_) | Ty::Borrow(_)) {
                        let slot = self.alloca(&ll);
                        self.store(&ll, &view, &slot);
                        (p.to_string(), slot)
                    } else {
                        (ll, view)
                    });
                }
            }
            match &ret {
                _ if !fits => self.unsupported(
                    "this `main`: it takes no parameters, or the arguments of the program as `copy str[] args`",
                    main.span,
                ),
                Ty::Errorable(value, error) => {
                    let ll = self.ll(&ret, main.span);
                    let result = self.call(&ll, "@hkl_f_main", &args);
                    self.call("void", "@hkl_end", &[]);
                    let ok = self.def(format!("extractvalue {ll} {result}, 0"));
                    let failed = self.def(format!("xor i1 {ok}, true"));
                    self.when(&failed, |g| {
                        // For the built-in `Error`, the message names which one it was.
                        let which = if **error == Ty::Named("Error".into(), Vec::new()) {
                            let tag = g.def(format!("extractvalue {ll} {result}, {}, 0", Self::error_index(value)));
                            g.def(format!("sext i32 {tag} to i64"))
                        } else {
                            "-1".to_string()
                        };
                        g.call("void", "@hkl_f_hkl_main_failed", &[("i64".to_string(), which)]);
                        g.ret("i32 1");
                    });
                    if is_void(value) {
                        self.ret("i32 0");
                    } else {
                        let code = self.def(format!("extractvalue {ll} {result}, 1"));
                        let code = self.convert(code, value, &int32);
                        self.ret(&format!("i32 {code}"));
                    }
                }
                other if is_void(other) => {
                    self.call("void", "@hkl_f_main", &args);
                    self.call("void", "@hkl_end", &[]);
                    self.ret("i32 0");
                }
                Ty::Prim(_) => {
                    let ll = self.ll(&ret, main.span);
                    let code = self.call(&ll, "@hkl_f_main", &args);
                    self.call("void", "@hkl_end", &[]);
                    let code = self.convert(code, &ret, &int32);
                    self.ret(&format!("i32 {code}"));
                }
                other => self.unsupported(&format!("a `main` function that returns `{other}`"), main.span),
            }
            let text = self.leave_fn(saved, &format!("define i32 @main(i32 %argc, {p} %argv)"), "i32");
            self.code.push_str(&text);
        }
        // What the start of the program calls.
        while !self.pending.is_empty() {
            let instance = self.pending.remove(0);
            self.function(&instance);
        }
    }

    /// Writes the function `start` that gives the module-level variables their values,
    /// and the function `end` that releases them. With `tasks` only the `mut` ones,
    /// which every task has for itself.
    fn globals_start(&mut self, module: &'a Module, tasks: bool, start: &str, end: &str) {
        let none = HashMap::new();
        self.self_ty = None;
        self.subst = HashMap::new();
        let p = self.p();
        let saved = self.enter_fn(void());
        let mut release = String::new();
        for item in &module.items {
            let ItemKind::Global(v) = &item.kind else { continue };
            if tasks && !v.mutable {
                continue;
            }
            let ty = self.lower(&v.ty, None, &none);
            let ll = self.ll(&ty, v.span);
            let pointer = self.global_pointer(&format!("hkl_g_{}", v.name), &ll);
            if let Some(init) = &v.init {
                let mark = self.scopes[0].len();
                let value = self.expr(init, true);
                let op = self.coerce(value, &ty, init.span);
                self.store(&ll, &op, &pointer);
                self.end_statement(mark);
            }
            if self.droppable(&ty) {
                let f = self.drop_fn(&ty, v.span);
                release = format!("  call void @{f}({p} {pointer})\n{release}");
            }
        }
        let start = self.leave_fn(saved, &format!("define internal void @{start}()"), "void");
        self.code.push_str(&start);
        self.code.push_str(&format!("define internal void @{end}() {{\n{release}  ret void\n}}\n\n"));
    }

    /// Makes sure the function `name` of the program is generated, if there is one
    /// that can be generated as it stands.
    pub(super) fn reach(&mut self, name: &str) {
        if let Some((decl, false)) = self.fns.get(name).copied() {
            if type_param_names(&decl.generics).is_empty() && !Self::has_dynamic(decl) {
                self.request(Instance { decl, c: format!("hkl_f_{name}"), self_ty: None, map: HashMap::new(), narrow: Vec::new() });
            }
        }
    }

    /// Writes one function or method, for the types it is used with.
    fn function(&mut self, instance: &Instance<'a>) {
        let f = instance.decl;
        let Some(body) = &f.body else { return };
        self.self_ty = instance.self_ty.clone();
        self.subst = instance.map.clone();
        let (params, ret) = self.signature(f, instance.self_ty.as_ref(), &instance.map);
        let ret_ll = self.ll(&ret, f.ret.span);
        let saved = self.enter_fn(ret);
        self.dbg_function(&f.name, f.span);
        self.own_tasks(body);

        let mut list = Vec::new();
        for (param, ty) in f.params.iter().zip(params) {
            let name = match &param.kind {
                ParamKind::SelfParam => "self".to_string(),
                ParamKind::Named { name, .. } => name.clone(),
            };
            let variant = instance.narrow.iter().find(|(param, _)| *param == name).map(|(_, v)| v.clone());
            let ll = self.ll(&ty, param.span);
            list.push(self.parameter(name, ty, &ll, variant, param.span));
        }
        // The live values of a routine: after the parameters comes, for each, where
        // the caller keeps it, or nothing. Inside, each is a variable.
        if let Some(routine) = &f.routine {
            let p = self.p();
            for live in &routine.lives {
                let ty = self.lower(&live.ty, instance.self_ty.as_ref(), &instance.map);
                let ll = self.ll(&ty, live.span);
                let arg = format!("%{}", self.fresh("arg"));
                let shown = self.alloca(p);
                self.store(p, &arg, &shown);
                list.push(format!("{p} {arg}"));
                let value = self.expr(&live.init, true);
                let op = self.coerce(value, &ty, live.init.span);
                let slot = self.alloca(&ll);
                self.store(&ll, &op, &slot);
                self.dbg_variable(&live.name, &slot, &ty, live.span);
                self.scopes[0].push(Local { name: live.name.clone(), c: slot.clone(), ty: ty.clone(), live: None, heap: false, variant: None });
                self.publishers.insert(slot, (shown, ty));
            }
        }
        self.stmts(&body.stmts, None);
        self.drops_down_to(0);
        let head = format!("define internal {ret_ll} @{}({})", instance.c, list.join(", "));
        let text = self.leave_fn(saved, &head, &ret_ll);
        self.code.push_str(&text);
    }

    /// Makes a parameter a variable of the function being written. Returns how it is
    /// written in the function's first line.
    pub(super) fn parameter(&mut self, name: String, ty: Ty, ll: &str, variant: Option<String>, span: Span) -> String {
        let arg = format!("%{}", self.fresh("arg"));
        let slot = self.alloca(ll);
        self.store(ll, &arg, &slot);
        self.dbg_variable(&name, &slot, &ty, span);
        // A parameter passed by value belongs to this function, which releases it.
        let live = if self.droppable(&ty) { Some(self.flag(true)) } else { None };
        self.scopes[0].push(Local { name, c: slot, ty, live, heap: false, variant });
        format!("{ll} {arg}")
    }

    /// A new flag that says whether something still owns its value.
    pub(super) fn flag(&mut self, value: bool) -> String {
        let slot = self.flag_slot();
        if value {
            self.store("i1", "true", &slot);
        }
        slot
    }
}
