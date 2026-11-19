//! What a debugger is told about variables: their names, where they are, and how their
//! types are laid out.

use crate::token::{PrimTy, Span};
use crate::typeck::Ty;

use super::shared::is_void;
use super::{num, Gen, Num};

impl<'a> Gen<'a> {
    /// Tells the debugger about a variable that lives in `slot`.
    pub(super) fn dbg_variable(&mut self, name: &str, slot: &str, ty: &Ty, span: Span) {
        let Some(scope) = self.dbg_scope.clone() else { return };
        if name.is_empty() || name == "_" {
            return;
        }
        let Some((file, line)) = self.position(span) else { return };
        let file = self.dbg_file(file);
        let described = self.dbg_type(ty);
        let variable = self.node(format!("!DILocalVariable(name: \"{name}\", scope: {scope}, file: {file}, line: {line}, type: {described})"));
        let p = self.p();
        self.ins(format!("call void @llvm.dbg.declare(metadata {p} {slot}, metadata {variable}, metadata !DIExpression())"));
    }

    /// The node that describes a type to the debugger.
    fn dbg_type(&mut self, ty: &Ty) -> String {
        let key = ty.to_string();
        if let Some(node) = self.dbg_types.get(&key) {
            return node.clone();
        }
        // The node is reserved first: a type may contain a pointer to itself.
        let node = self.node(String::new());
        self.dbg_types.insert(key.clone(), node.clone());
        let bits = self.layout(ty).0 * 8;
        let text = if let Some(n) = num(ty) {
            let encoding = match (n, ty) {
                (_, Ty::Prim(PrimTy::Bool)) => "DW_ATE_boolean",
                (_, Ty::Prim(PrimTy::Char)) => "DW_ATE_UTF",
                (Num::Float { .. }, _) => "DW_ATE_float",
                (Num::Int { signed: true, .. }, _) => "DW_ATE_signed",
                (Num::Int { signed: false, .. }, _) => "DW_ATE_unsigned",
            };
            format!("!DIBasicType(name: \"{key}\", size: {bits}, encoding: {encoding})")
        } else {
            match ty {
                Ty::Ptr(inner) | Ty::Ref(inner) | Ty::Borrow(inner) | Ty::Heap(inner) => {
                    let base = if is_void(inner) { "null".to_string() } else { self.dbg_type(inner) };
                    format!("!DIDerivedType(tag: DW_TAG_pointer_type, name: \"{key}\", baseType: {base}, size: 64)")
                }
                Ty::Array(inner, len) => {
                    let base = self.dbg_type(inner);
                    let range = self.node(format!("!DISubrange(count: {len})"));
                    let elements = self.node(format!("!{{{range}}}"));
                    format!("!DICompositeType(tag: DW_TAG_array_type, baseType: {base}, size: {bits}, elements: {elements})")
                }
                Ty::Variant(..) | Ty::Dynamic(_) => {
                    let whole = self.dbg_type(&Self::whole(ty));
                    format!("!DIDerivedType(tag: DW_TAG_typedef, name: \"{key}\", baseType: {whole})")
                }
                _ => {
                    let members = self.dbg_members(ty);
                    let mut nodes = Vec::new();
                    let mut offset = 0u64;
                    for (name, member) in members {
                        let (size, align) = self.layout(&member);
                        offset = offset.div_ceil(align) * align;
                        let described = self.dbg_type(&member);
                        nodes.push(self.node(format!(
                            "!DIDerivedType(tag: DW_TAG_member, name: \"{name}\", baseType: {described}, size: {}, offset: {})",
                            size * 8,
                            offset * 8
                        )));
                        offset += size;
                    }
                    let elements = self.node(format!("!{{{}}}", nodes.join(", ")));
                    format!("!DICompositeType(tag: DW_TAG_structure_type, name: \"{key}\", size: {bits}, elements: {elements})")
                }
            }
        };
        let index: usize = node[1..].parse().unwrap_or(0);
        self.meta[index] = text;
        node
    }

    /// The parts of a value the debugger shows, each with its name.
    fn dbg_members(&self, ty: &Ty) -> Vec<(String, Ty)> {
        let int = Ty::Prim(PrimTy::Int64);
        let pointer = |to: &Ty| Ty::Ptr(Box::new(to.clone()));
        let named = |names: &[&str], parts: Vec<Ty>| names.iter().map(|n| n.to_string()).zip(parts).collect();
        match ty {
            Ty::Named(..) => {
                if let Some(fields) = self.fields_of(ty) {
                    fields
                } else {
                    // An enum shows which variant it holds; what the variant carries is
                    // not described.
                    vec![("tag".to_string(), Ty::Prim(PrimTy::Int32))]
                }
            }
            Ty::Tuple(parts) => parts.iter().enumerate().map(|(i, t)| (format!("_{i}"), t.clone())).collect(),
            Ty::Failable(inner) => named(&["has", "value"], vec![Ty::Prim(PrimTy::Bool), (**inner).clone()]),
            Ty::Errorable(value, error) => {
                if is_void(value) {
                    named(&["ok", "error"], vec![Ty::Prim(PrimTy::Bool), (**error).clone()])
                } else {
                    named(&["ok", "value", "error"], vec![Ty::Prim(PrimTy::Bool), (**value).clone(), (**error).clone()])
                }
            }
            Ty::Prim(PrimTy::Str) => named(&["ptr", "len"], vec![pointer(&Ty::Prim(PrimTy::Uint8)), int]),
            Ty::Slice(inner) => named(&["ptr", "len"], vec![pointer(inner), int]),
            Ty::Function(..) => named(&["captured", "code"], vec![pointer(&Ty::Prim(PrimTy::Void)), pointer(&Ty::Prim(PrimTy::Void))]),
            _ => Vec::new(),
        }
    }
}
