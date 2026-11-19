//! The parts of code generation that do not depend on what is generated: lowering
//! written types, finding the instances of generic code, and the questions about
//! ownership that decide where values are released.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::token::{PrimTy, Span};
use crate::typeck::{bind, key_of, strip, subst, void, with_mode, Ty};

use super::{Gen, Instance, Local, Method, TypeMap};

pub(super) fn type_param_names(generics: &[GenericParam]) -> Vec<String> {
    generics
        .iter()
        .filter(|g| matches!(g.kind, GenericParamKind::Type { .. }))
        .map(|g| g.name.clone())
        .collect()
}

pub(super) fn is_control(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Block(_) | ExprKind::Unsafe(_) | ExprKind::ModeBlock { .. } | ExprKind::If { .. } | ExprKind::Switch { .. }
    )
}

pub(super) fn is_void(ty: &Ty) -> bool {
    matches!(strip(ty), Ty::Never) || *strip(ty) == void()
}

/// Gives literals inside a type their default types: `Pair<whole number, bool>` is `Pair<int, bool>`.
pub(super) fn settle(ty: &Ty, top: bool) -> Ty {
    let inner = |t: &Ty| Box::new(settle(t, false));
    let each = |ts: &[Ty]| ts.iter().map(|t| settle(t, false)).collect();
    match ty {
        Ty::IntLit if !top => Ty::Prim(PrimTy::Int64),
        Ty::FloatLit if !top => Ty::Prim(PrimTy::Float64),
        Ty::Named(name, args) => Ty::Named(name.clone(), each(args)),
        Ty::Failable(t) => Ty::Failable(inner(t)),
        Ty::Errorable(v, e) => Ty::Errorable(inner(v), inner(e)),
        Ty::Heap(t) => Ty::Heap(inner(t)),
        Ty::Ptr(t) => Ty::Ptr(inner(t)),
        Ty::Tuple(ts) => Ty::Tuple(each(ts)),
        Ty::Array(t, n) => Ty::Array(inner(t), *n),
        Ty::Slice(t) => Ty::Slice(inner(t)),
        Ty::Ref(t) => Ty::Ref(Box::new(settle(t, top))),
        Ty::Borrow(t) => Ty::Borrow(Box::new(settle(t, top))),
        other => other.clone(),
    }
}

/// Whether nothing in the type is left open.
pub(super) fn is_concrete(ty: &Ty) -> bool {
    match ty {
        Ty::Unknown | Ty::Param(_) | Ty::NoneLit | Ty::Never | Ty::IntLit | Ty::FloatLit => false,
        Ty::Named(_, items) | Ty::Tuple(items) | Ty::Dynamic(items) => items.iter().all(is_concrete),
        Ty::Failable(t) | Ty::Heap(t) | Ty::Ptr(t) | Ty::Slice(t) | Ty::Ref(t) | Ty::Borrow(t) | Ty::Range(t) | Ty::Array(t, _) => {
            is_concrete(t)
        }
        Ty::Errorable(value, error) => is_concrete(value) && is_concrete(error),
        _ => true,
    }
}

impl<'a> Gen<'a> {
    /// The type of an expression in the instance being generated.
    pub(super) fn ty_of(&self, expr: &Expr) -> Ty {
        match self.info.types.get(&expr.span) {
            Some(ty) => settle(&subst(ty, &self.subst), true),
            None => Ty::Unknown,
        }
    }

    /// Lowers a written type. `map` gives the types of the generic parameters in scope.
    pub(super) fn lower(&self, ty: &Type, self_ty: Option<&Ty>, map: &TypeMap) -> Ty {
        let go = |t: &Type| Box::new(self.lower(t, self_ty, map));
        match &ty.kind {
            TypeKind::Prim(PrimTy::Int) => Ty::Prim(PrimTy::Int64),
            TypeKind::Prim(PrimTy::Float) => Ty::Prim(PrimTy::Float64),
            TypeKind::Prim(prim) => Ty::Prim(*prim),
            TypeKind::Path(path) => {
                let first = &path.segments[0];
                let owner = match (first.as_str(), self_ty.and_then(key_of)) {
                    ("Self", Some(key)) => key,
                    _ => first.clone(),
                };
                if path.segments.len() == 2 {
                    return Ty::Variant(owner, path.segments[1].clone());
                }
                if first == "Self" {
                    return self_ty.cloned().unwrap_or(Ty::Unknown);
                }
                if let Some(bound) = map.get(first) {
                    return bound.clone();
                }
                let args = path
                    .generics
                    .iter()
                    .filter(|g| !matches!(g.kind, TypeKind::Lifetime(_)))
                    .map(|g| self.lower(g, self_ty, map))
                    .collect();
                Ty::Named(owner, args)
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
            TypeKind::Dynamic(options) => Ty::Dynamic(options.iter().map(|o| self.lower(o, self_ty, map)).collect()),
            TypeKind::Tuple(items) => Ty::Tuple(items.iter().map(|i| self.lower(i, self_ty, map)).collect()),
            TypeKind::Array(inner, len) => Ty::Array(go(inner), *len),
            TypeKind::ArrayNamed(inner, _) => Ty::Array(go(inner), 0),
            TypeKind::Slice(inner) => Ty::Slice(go(inner)),
            TypeKind::Ref { inner, .. } => Ty::Ref(go(inner)),
            TypeKind::Borrow { inner, .. } => Ty::Borrow(go(inner)),
            TypeKind::Function { params, ret_mode, ret } => {
                let params = params.iter().map(|(mode, ty)| with_mode(*mode, self.lower(ty, self_ty, map))).collect();
                Ty::Function(params, Box::new(with_mode(*ret_mode, self.lower(ret, self_ty, map))))
            }
            TypeKind::Lifetime(_) => Ty::Unknown,
        }
    }

    /// Lowers a type written inside the instance being generated.
    pub(super) fn lower_here(&self, ty: &Type) -> Ty {
        self.lower(ty, self.self_ty.as_ref(), &self.subst)
    }

    /// The enum type behind a variant type or a `dynamic`.
    pub(super) fn whole(ty: &Ty) -> Ty {
        match ty {
            Ty::Variant(name, _) => Ty::Named(name.clone(), Vec::new()),
            Ty::Dynamic(_) => Ty::Named(key_of(ty).unwrap_or_default(), Vec::new()),
            other => other.clone(),
        }
    }

    /// Maps the generic parameters of a declaration to the arguments it is used with.
    pub(super) fn type_map(generics: &[GenericParam], args: &[Ty]) -> TypeMap {
        let names = type_param_names(generics);
        if names.len() == args.len() {
            names.into_iter().zip(args.iter().cloned()).collect()
        } else {
            names.into_iter().map(|name| (name, Ty::Unknown)).collect()
        }
    }

    /// The fields of a `type` with these generic arguments, or `None` if `ty` is not one.
    pub(super) fn fields_of(&self, ty: &Ty) -> Option<Vec<(String, Ty)>> {
        let Ty::Named(name, args) = ty else { return None };
        let decl = self.structs.get(name.as_str())?;
        let map = Self::type_map(&decl.generics, args);
        Some(decl.fields.iter().map(|f| (f.name.clone(), self.lower(&f.ty, Some(ty), &map))).collect())
    }

    /// The variants of an `enum` with these generic arguments, each with what it carries.
    pub(super) fn variants_of(&self, ty: &Ty) -> Option<Vec<(String, Vec<Ty>)>> {
        let ty = Self::whole(ty);
        let Ty::Named(name, args) = &ty else { return None };
        let decl = self.enums.get(name.as_str())?;
        let map = Self::type_map(&decl.generics, args);
        Some(
            decl.variants
                .iter()
                .map(|v| (v.name.clone(), v.payload.iter().map(|t| self.lower(t, Some(&ty), &map)).collect()))
                .collect(),
        )
    }

    // ----- collecting declarations -----

    pub(super) fn collect(&mut self, module: &'a Module) {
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
                    self.fns.insert(&f.name, (f, false));
                }
                ItemKind::Extern(block) => {
                    for f in &block.fns {
                        self.fns.insert(&f.name, (f, true));
                    }
                }
                ItemKind::Global(v) => {
                    let ty = self.lower(&v.ty, None, &HashMap::new());
                    self.globals.insert(&v.name, ty);
                }
                _ => {}
            }
        }
        for item in &module.items {
            let ItemKind::Extend(ext) = &item.kind else { continue };
            let tparams = type_param_names(&ext.generics);
            // Inside the pattern the generic parameters stand for themselves.
            let own: TypeMap = tparams.iter().map(|t| (t.clone(), Ty::Param(t.clone()))).collect();
            let pattern = self.lower(&ext.target, None, &own);
            let Some(key) = key_of(&pattern) else { continue };
            if let Some(Type { kind: TypeKind::Path(path), .. }) = &ext.interface {
                self.impls.insert((key.clone(), path.segments[0].clone()));
            }
            if let ExtendBody::Methods(methods) = &ext.body {
                for f in methods {
                    let method = Method { decl: f, pattern: pattern.clone(), tparams: tparams.clone() };
                    self.methods.entry(key.clone()).or_default().push(method);
                }
            }
        }
    }

    // ----- instances -----

    /// The types that the generic parameters of a call stand for, in this instance.
    pub(super) fn call_map(&self, span: Span) -> TypeMap {
        match self.info.call_maps.get(&span) {
            Some(map) => map.iter().map(|(k, v)| (k.clone(), settle(&subst(v, &self.subst), false))).collect(),
            None => HashMap::new(),
        }
    }

    /// Queues an instance for generation, unless it already is.
    pub(super) fn request(&mut self, instance: Instance<'a>) {
        if self.emitted.insert(instance.c.clone()) {
            self.instances.insert(instance.c.clone(), instance.decl);
            self.pending.push(instance);
        }
    }

    /// The part of a C name that tells instances of the same function apart.
    pub(super) fn suffix(&mut self, names: &[String], map: &TypeMap, span: Span) -> String {
        let mut out = String::new();
        for name in names {
            match map.get(name) {
                Some(ty) if is_concrete(ty) => out.push_str(&format!("__{}", self.mangle(ty))),
                _ => {
                    self.unsupported(
                        &format!("a call where the generic argument `{name}` does not follow from the arguments: write it out, as in `name::<int>(...)`"),
                        span,
                    );
                    out.push_str("__unknown");
                }
            }
        }
        out
    }

    /// Finds the method `name` of a concrete type and queues its code. `given` holds
    /// generic arguments that are already known from the call.
    pub(super) fn find_method(&mut self, recv: &Ty, name: &str, given: &TypeMap, span: Span) -> Option<Instance<'a>> {
        // A `heap<T>` has the methods of the `T` it holds.
        let recv = match strip(recv) {
            Ty::Heap(inner) => Self::whole(strip(inner)),
            other => Self::whole(other),
        };
        let key = key_of(&recv)?;
        let candidates: Vec<Method<'a>> =
            self.methods.get(&key).map(|m| m.iter().filter(|m| m.decl.name == name).cloned().collect()).unwrap_or_default();

        if let Some(method) = candidates.into_iter().next() {
            // The block's generic parameters follow from the receiver: `List<T>` against `List<int>`.
            let mut map: TypeMap = method.tparams.iter().map(|t| (t.clone(), Ty::Unknown)).collect();
            bind(&method.pattern, &recv, &mut map);
            for (param, ty) in given {
                if !map.get(param).is_some_and(is_concrete) {
                    map.insert(param.clone(), ty.clone());
                }
            }
            let self_ty = settle(&subst(&method.pattern, &map), false);
            let own = type_param_names(&method.decl.generics);
            // The receiver's name already tells the block's arguments; the method's own follow.
            self.suffix(&method.tparams, &map, span);
            let c = format!("hkl_m_{}_{name}{}", self.mangle(&self_ty), self.suffix(&own, &map, span));
            let instance = Instance { decl: method.decl, c, self_ty: Some(self_ty), map, narrow: Vec::new() };
            self.request(instance.clone());
            return Some(instance);
        }

        // A method whose body is written in an interface the type implements.
        let mut implemented: Vec<String> = self.impls.iter().filter(|(k, _)| *k == key).map(|(_, i)| i.clone()).collect();
        implemented.sort();
        for interface in implemented {
            let Some(decl) = self.interfaces.get(interface.as_str()).copied() else { continue };
            let Some(f) = decl.methods.iter().find(|f| f.name == name && f.body.is_some()) else { continue };
            let own = type_param_names(&f.generics);
            let c = format!("hkl_m_{}_{name}{}", self.mangle(&recv), self.suffix(&own, given, span));
            let instance = Instance { decl: f, c, self_ty: Some(recv.clone()), map: given.clone(), narrow: Vec::new() };
            self.request(instance.clone());
            return Some(instance);
        }
        None
    }

    /// A name fragment that identifies a type inside generated C names.
    pub(super) fn mangle(&self, ty: &Ty) -> String {
        match ty {
            Ty::Prim(PrimTy::Int) => "int64".into(),
            Ty::Prim(PrimTy::Float) => "float64".into(),
            Ty::Prim(prim) => prim.as_str().to_string(),
            Ty::Named(name, args) => {
                let mut out = name.clone();
                for arg in args {
                    out.push_str(&format!("__{}", self.mangle(arg)));
                }
                out
            }
            Ty::Variant(name, _) => name.clone(),
            Ty::Dynamic(_) => key_of(ty).unwrap_or_default(),
            Ty::Ptr(inner) => format!("ptr_{}", self.mangle(inner)),
            Ty::Ref(inner) | Ty::Borrow(inner) => format!("ref_{}", self.mangle(inner)),
            Ty::Failable(inner) => format!("opt_{}", self.mangle(inner)),
            Ty::Errorable(value, error) => format!("res_{}_{}", self.mangle(value), self.mangle(error)),
            Ty::Array(inner, len) => format!("arr_{}_{len}", self.mangle(inner)),
            Ty::Heap(inner) => format!("heap_{}", self.mangle(inner)),
            Ty::Function(params, ret) => {
                let mut out = format!("fn_{}", self.mangle(ret));
                for param in params {
                    out.push_str(&format!("_{}", self.mangle(param)));
                }
                out
            }
            Ty::Tuple(parts) => {
                let mut out = String::from("tup");
                for part in parts {
                    out.push_str(&format!("_{}", self.mangle(part)));
                }
                out
            }
            Ty::Slice(inner) => format!("slice_{}", self.mangle(inner)),
            Ty::IntLit => "int64".into(),
            Ty::FloatLit => "float64".into(),
            _ => "unknown".into(),
        }
    }

    /// Whether a value of this type has something to release when it dies.
    pub(super) fn needs_drop(&self, ty: &Ty, seen: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Named(name, _) => {
                if self.impls.contains(&(name.clone(), "Drop".to_string())) {
                    return true;
                }
                if !seen.insert(self.mangle(ty)) {
                    return false;
                }
                if let Some(fields) = self.fields_of(ty) {
                    fields.iter().any(|(_, t)| self.needs_drop(t, seen))
                } else if let Some(variants) = self.variants_of(ty) {
                    variants.iter().flat_map(|(_, payload)| payload).any(|t| self.needs_drop(t, seen))
                } else {
                    false
                }
            }
            Ty::Variant(..) | Ty::Dynamic(_) => self.needs_drop(&Self::whole(ty), seen),
            Ty::Failable(inner) | Ty::Array(inner, _) => self.needs_drop(inner, seen),
            Ty::Errorable(value, error) => self.needs_drop(value, seen) || self.needs_drop(error, seen),
            Ty::Tuple(parts) => parts.iter().any(|part| self.needs_drop(part, seen)),
            // A `heap<T>` owns its allocation.
            Ty::Heap(_) => true,
            _ => false,
        }
    }

    pub(super) fn droppable(&self, ty: &Ty) -> bool {
        self.needs_drop(ty, &mut HashSet::new())
    }

    /// Whether a function has a `dynamic` parameter. Such a function is compiled once per
    /// combination of variants it is called with, never in a general form.
    pub(super) fn has_dynamic(f: &FnDecl) -> bool {
        f.params.iter().any(|p| match &p.kind {
            ParamKind::Named { ty, .. } => matches!(ty.kind, TypeKind::Dynamic(_)),
            ParamKind::SelfParam => false,
        })
    }

    /// The parameter types of a function (with `self` first, if it has one) and its result type.
    pub(super) fn signature(&self, f: &FnDecl, self_ty: Option<&Ty>, map: &TypeMap) -> (Vec<Ty>, Ty) {
        let params = f
            .params
            .iter()
            .map(|param| {
                let ty = match &param.kind {
                    ParamKind::SelfParam => self_ty.cloned().unwrap_or(Ty::Unknown),
                    ParamKind::Named { ty, .. } => self.lower(ty, self_ty, map),
                };
                with_mode(param.mode, ty)
            })
            .collect();
        (params, with_mode(f.ret_mode, self.lower(&f.ret, self_ty, map)))
    }

    pub(super) fn local(&self, name: &str) -> Option<Local> {
        self.scopes.iter().rev().flat_map(|scope| scope.iter().rev()).find(|l| l.name == name).cloned()
    }

    pub(super) fn declare(&mut self, local: Local) {
        self.scopes.last_mut().expect("a scope is open").push(local);
    }

    /// The variants a `dynamic<...>` parameter can hold, each with its tag.
    pub(super) fn allowed_variants(&self, ty: &Ty) -> Vec<(usize, String)> {
        let Ty::Dynamic(options) = strip(ty) else { return Vec::new() };
        let whole = options.iter().any(|o| matches!(o, Ty::Named(..)));
        self.variants_of(strip(ty))
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .filter(|(_, (name, _))| whole || options.iter().any(|o| matches!(o, Ty::Variant(_, v) if v == name)))
            .map(|(tag, (name, _))| (tag, name))
            .collect()
    }

    /// The variant an expression is known to hold while compiling, if any: a variable
    /// that was narrowed, or an enum value written out as `Shape::Circle(...)`.
    pub(super) fn known_variant(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Mode { expr, .. } => self.known_variant(expr),
            ExprKind::Path(segments) if segments.len() == 1 => self.local(&segments[0].name).and_then(|l| l.variant),
            ExprKind::Path(segments) => self.written_variant(segments),
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Path(segments) if segments.len() == 2 => self.written_variant(segments),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn written_variant(&self, segments: &[PathSegment]) -> Option<String> {
        let decl = self.enums.get(self.type_name(&segments[0].name).as_str())?;
        let name = &segments.get(1)?.name;
        decl.variants.iter().any(|v| v.name == *name).then(|| name.clone())
    }

    /// Whether a place is reached through a raw pointer. The compiler does not track what
    /// is behind one: nothing is released when it is overwritten or moved out.
    pub(super) fn through_ptr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Unary { op: UnOp::Deref, .. } => true,
            ExprKind::Index { recv, .. } => matches!(strip(&self.ty_of(recv)), Ty::Ptr(_)) || self.through_ptr(recv),
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => self.through_ptr(recv),
            _ => false,
        }
    }

    /// Resolves `Self` to the name of the type being extended.
    pub(super) fn type_name(&self, name: &str) -> String {
        match (name, self.self_ty.as_ref().and_then(key_of)) {
            ("Self", Some(key)) => key,
            _ => name.to_string(),
        }
    }

    /// The enum type of an expression that makes an enum value, with its generic arguments.
    pub(super) fn enum_instance(&mut self, expr: &Expr, name: &str) -> Option<(Ty, Vec<(String, Vec<Ty>)>)> {
        let name = self.type_name(name);
        self.enums.get(name.as_str())?;
        let ty = match self.ty_of(expr) {
            found @ Ty::Named(..) if key_of(&found).as_deref() == Some(name.as_str()) => found,
            _ => Ty::Named(name, Vec::new()),
        };
        let variants = self.variants_of(&ty)?;
        Some((ty, variants))
    }
}
