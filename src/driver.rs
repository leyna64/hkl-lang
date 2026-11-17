//! Runs the compiler stages in order.

use std::collections::HashMap;

use crate::ast::{Mode, Module};
use crate::diag::Diag;
use crate::token::Span;
use crate::typeck::TypeInfo;
use crate::{codegen, parser, resolve, typeck};

/// Declarations available to every program.
pub const PRELUDE: &str = include_str!("prelude.hkl");

/// C support code that every program is linked with.
pub const RUNTIME_C: &str = include_str!("runtime.c");

/// The program text the compiler works on: the user's source followed by the prelude.
/// Positions inside the user's part are unchanged.
pub fn with_prelude(source: &str) -> String {
    format!("{source}\n{PRELUDE}")
}

pub struct Checked {
    pub module: Module,
    pub warnings: Vec<Diag>,
    pub types: TypeInfo,
    pub block_modes: HashMap<Span, Mode>,
}

/// Parses and checks a program. `source` must come from `with_prelude`.
pub fn check(source: &str) -> Result<Checked, Vec<Diag>> {
    let module = parser::parse(source).map_err(|d| vec![d])?;
    let (mut diags, block_modes) = resolve::resolve_modes(&module);
    let mut types = TypeInfo::default();
    // Types are only checked once every name is known.
    if diags.iter().all(|d| d.is_warning) {
        let (type_diags, table) = typeck::check_types(&module, &block_modes);
        diags.extend(type_diags);
        diags.sort_by_key(|d| d.span.start);
        types = table;
    }
    if diags.iter().any(|d| !d.is_warning) {
        return Err(diags);
    }
    Ok(Checked { module, warnings: diags, types, block_modes })
}

/// Compiles a checked program to C.
pub fn emit_c(checked: &Checked) -> Result<String, Vec<Diag>> {
    codegen::generate(&checked.module, &checked.types, &checked.block_modes)
}
