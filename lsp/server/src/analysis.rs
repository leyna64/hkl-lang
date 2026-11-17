//! Runs the hkl compiler's front end on a document.
//!
//! This is the only file that calls the parser, name resolution, the type checker and
//! the code generator, so a change in the compiler's API is fixed here. (`scan.rs`
//! uses the lexer and nothing else.)

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::Duration;

use hklc::ast::{ExtendBody, FnDecl, ItemKind, Module};
use hklc::diag::Diag;
use hklc::token::Span;
use hklc::{codegen, driver, parser, resolve, typeck};

/// An error or warning, as byte offsets into the document.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub start: usize,
    pub end: usize,
    pub message: String,
    pub warning: bool,
}

/// The type of the expression at `start..end`.
#[derive(Debug, Clone)]
pub struct TypeAt {
    pub start: usize,
    pub end: usize,
    pub ty: String,
}

/// An entry of the outline. `kind` is an LSP `SymbolKind` number.
#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub detail: String,
    pub kind: u32,
    pub start: usize,
    pub end: usize,
    pub children: Vec<Symbol>,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub problems: Vec<Problem>,
    /// Empty when the program did not get as far as the type checker.
    pub types: Vec<TypeAt>,
    /// `None` when the document does not parse.
    pub symbols: Option<Vec<Symbol>>,
}

const SYM_METHOD: u32 = 6;
const SYM_FIELD: u32 = 8;
const SYM_ENUM: u32 = 10;
const SYM_INTERFACE: u32 = 11;
const SYM_FUNCTION: u32 = 12;
const SYM_VARIABLE: u32 = 13;
const SYM_CONSTANT: u32 = 14;
const SYM_OBJECT: u32 = 19;
const SYM_ENUM_MEMBER: u32 = 22;
const SYM_STRUCT: u32 = 23;

/// How long one check may take before the server gives up on it.
const TIME_LIMIT: Duration = Duration::from_secs(5);

/// Checks a document without letting a compiler bug take the server down. Text that
/// is half typed reaches corners of the compiler that finished programs never do, so
/// a panic or an endless loop there becomes a message instead.
pub fn analyze_guarded(src: &str) -> Analysis {
    let (tx, rx) = mpsc::channel();
    let text = src.to_string();
    // Deeply nested code recurses deeply; a roomy stack keeps that from overflowing.
    let spawned = std::thread::Builder::new()
        .name("hkl-check".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(catch_unwind(AssertUnwindSafe(|| analyze(&text))));
        });
    if spawned.is_err() {
        return internal_problem("could not start the hkl checker".into());
    }
    match rx.recv_timeout(TIME_LIMIT) {
        Ok(Ok(analysis)) => analysis,
        Ok(Err(panic)) => {
            let why = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown reason".into());
            internal_problem(format!("the hkl compiler crashed while checking this file (a compiler bug, not your code): {why}"))
        }
        // The thread cannot be stopped; it is left behind.
        Err(_) => internal_problem("the hkl compiler did not finish checking this file in time (a compiler bug, not your code)".into()),
    }
}

fn internal_problem(message: String) -> Analysis {
    Analysis { problems: vec![Problem { start: 0, end: 1, message, warning: true }], ..Analysis::default() }
}

/// The same stages as `hklc check`, followed by the code generator's own checks, but
/// keeping what was learned when there are errors.
pub fn analyze(src: &str) -> Analysis {
    let full = driver::with_prelude(src);
    let mut out = Analysis::default();

    let module = match parser::parse(&full) {
        Ok(module) => module,
        Err(diag) => {
            // An unclosed `{` makes the parser read on into the prelude and complain
            // there. The document alone gives the message at the right place.
            let diag = if is_in_prelude(&diag, src) { parser::parse(src).err().unwrap_or(diag) } else { diag };
            out.problems.push(problem(&diag, src, &full));
            return out;
        }
    };
    out.symbols = Some(symbols(&module, src));

    let (mut diags, block_modes) = resolve::resolve_modes(&module);
    // Types are only checked once every name is known, as in the compiler's driver.
    if diags.iter().all(|d| d.is_warning) {
        let (type_diags, info) = typeck::check_types(&module, &block_modes);
        diags.extend(type_diags);
        out.types = info
            .types
            .iter()
            .filter(|(span, _)| (span.end as usize) <= src.len() && span.start < span.end)
            .map(|(span, ty)| TypeAt { start: span.start as usize, end: span.end as usize, ty: ty.to_string() })
            .collect();
        // What the code generator cannot compile yet would fail `hklc build`, so it is
        // shown too: as a warning, because the program itself is correct and
        // `hklc check` accepts it. A crash in there must not cost the results above.
        if diags.iter().all(|d| d.is_warning) {
            let generated = catch_unwind(AssertUnwindSafe(|| codegen::generate(&module, &info, &block_modes)));
            if let Ok(Err(codegen_diags)) = generated {
                diags.extend(codegen_diags.into_iter().map(|d| Diag { is_warning: true, ..d }));
            }
        }
    }

    diags.sort_by_key(|d| d.span.start);
    let mut seen = HashSet::new();
    for diag in &diags {
        let problem = problem(diag, src, &full);
        if seen.insert((problem.start, problem.end, problem.message.clone())) {
            out.problems.push(problem);
        }
    }
    out
}

/// The prelude follows the document and one line break.
fn is_in_prelude(diag: &Diag, src: &str) -> bool {
    diag.span.start as usize > src.len()
}

fn problem(diag: &Diag, src: &str, full: &str) -> Problem {
    if is_in_prelude(diag, src) {
        let (line, _) = diag.line_col(full);
        let prelude_line = line - src.matches('\n').count() - 1;
        return Problem {
            start: 0,
            end: 1,
            message: format!("{} (reported at line {prelude_line} of the built-in prelude)", diag.msg),
            warning: diag.is_warning,
        };
    }
    let mut start = (diag.span.start as usize).min(src.len());
    let mut end = (diag.span.end as usize).clamp(start, src.len());
    // An empty range is invisible in an editor.
    if start == end {
        if end < src.len() {
            end += 1;
        } else {
            start = start.saturating_sub(1);
        }
    }
    Problem { start, end, message: diag.msg.clone(), warning: diag.is_warning }
}

fn text(src: &str, span: Span) -> String {
    let slice = src.get(span.start as usize..span.end as usize).unwrap_or("");
    slice.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn symbol(name: impl Into<String>, detail: String, kind: u32, span: Span, children: Vec<Symbol>) -> Symbol {
    Symbol { name: name.into(), detail, kind, start: span.start as usize, end: span.end as usize, children }
}

fn fn_symbol(f: &FnDecl, kind: u32, src: &str) -> Symbol {
    // Everything before the body: `float32 area(ref self)`.
    let header_end = f.body.as_ref().map_or(f.span.end, |body| body.span.start);
    let header = text(src, Span { start: f.span.start, end: header_end.max(f.span.start) });
    symbol(&f.name, header.trim_end_matches(';').trim().to_string(), kind, f.span, Vec::new())
}

/// The outline: the document's own declarations, without the prelude's.
fn symbols(module: &Module, src: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for item in &module.items {
        if item.span.end as usize > src.len() {
            continue;
        }
        let methods = |fns: &[FnDecl], kind: u32| fns.iter().map(|f| fn_symbol(f, kind, src)).collect::<Vec<_>>();
        out.push(match &item.kind {
            ItemKind::Import(_) => continue,
            ItemKind::Type(decl) => {
                let fields = decl.fields.iter().map(|f| symbol(&f.name, text(src, f.ty.span), SYM_FIELD, f.span, Vec::new()));
                symbol(&decl.name, "type".into(), SYM_STRUCT, item.span, fields.collect())
            }
            ItemKind::Enum(decl) => {
                let variants = decl.variants.iter().map(|v| {
                    let payload = v.payload.iter().map(|ty| text(src, ty.span)).collect::<Vec<_>>().join(", ");
                    symbol(&v.name, payload, SYM_ENUM_MEMBER, v.span, Vec::new())
                });
                symbol(&decl.name, "enum".into(), SYM_ENUM, item.span, variants.collect())
            }
            ItemKind::Interface(decl) => {
                symbol(&decl.name, "interface".into(), SYM_INTERFACE, item.span, methods(&decl.methods, SYM_METHOD))
            }
            ItemKind::Extend(decl) => {
                let mut name = format!("extend {}", text(src, decl.target.span));
                if let Some(interface) = &decl.interface {
                    name.push_str(&format!(" with {}", text(src, interface.span)));
                }
                let children = match &decl.body {
                    ExtendBody::Auto => Vec::new(),
                    ExtendBody::Methods(fns) => methods(fns, SYM_METHOD),
                };
                symbol(name, String::new(), SYM_OBJECT, item.span, children)
            }
            ItemKind::Fn(f) => {
                let mut sym = fn_symbol(f, SYM_FUNCTION, src);
                (sym.start, sym.end) = (item.span.start as usize, item.span.end as usize);
                sym
            }
            ItemKind::Global(var) => {
                let kind = if var.mutable { SYM_VARIABLE } else { SYM_CONSTANT };
                symbol(&var.name, text(src, var.ty.span), kind, item.span, Vec::new())
            }
            ItemKind::Extern(block) => {
                symbol(format!("extern \"{}\"", block.abi), String::new(), SYM_OBJECT, item.span, methods(&block.fns, SYM_FUNCTION))
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(src: &str) -> Vec<String> {
        analyze(src).problems.into_iter().map(|p| p.message).collect()
    }

    #[test]
    fn a_correct_program_has_no_problems() {
        let analysis = analyze("int main() {\n    int a = 1;\n    return a;\n}\n");
        assert_eq!(analysis.problems, Vec::new());
        assert!(analysis.types.iter().any(|t| t.ty == "int"));
        let symbols = analysis.symbols.unwrap();
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "main");
        assert_eq!(symbols[0].detail, "int main()");
    }

    #[test]
    fn a_type_error_is_reported_inside_the_document() {
        let src = "int main() {\n    bool b = 1;\n    return 0;\n}\n";
        let analysis = analyze(src);
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        let p = &analysis.problems[0];
        assert!(!p.warning);
        assert!(p.start >= src.find("bool").unwrap() && p.end <= src.find("return").unwrap(), "{p:?}");
        // The rest of the file is still typed, so hover keeps working next to an error.
        assert!(!analysis.types.is_empty());
    }

    #[test]
    fn an_unclosed_brace_is_reported_in_the_document_not_the_prelude() {
        let src = "int main() {\n    return 0;\n";
        let analysis = analyze(src);
        assert_eq!(analysis.problems.len(), 1);
        let p = &analysis.problems[0];
        assert!(!p.message.contains("prelude"), "{p:?}");
        assert!(p.start < p.end && p.end <= src.len(), "{p:?}");
        assert!(analysis.symbols.is_none());
    }

    #[test]
    fn half_typed_text_never_takes_the_server_down() {
        let program = include_str!("../../../examples/hello.hkl");
        // Every prefix of a real program, cut at a line or in the middle of one.
        let mut cuts: Vec<usize> = program.match_indices('\n').map(|(i, _)| i).collect();
        cuts.extend((0..program.len()).step_by(37));
        for cut in cuts {
            if program.is_char_boundary(cut) {
                let _ = analyze_guarded(&program[..cut]);
            }
        }
    }

    #[test]
    fn every_example_checks_like_the_compiler_says() {
        for (name, src) in [
            ("hello", include_str!("../../../examples/hello.hkl")),
            ("shapes", include_str!("../../../examples/shapes.hkl")),
            ("generics", include_str!("../../../examples/generics.hkl")),
            ("modes", include_str!("../../../examples/modes.hkl")),
            ("errors", include_str!("../../../examples/errors.hkl")),
        ] {
            // The same messages as `hklc build` prints; the server only drops exact
            // repeats at one place. Errors are exactly those of `hklc check`.
            let problems = analyze(src).problems;
            let full = driver::with_prelude(src);
            let (check_errors, all): (Vec<Diag>, Vec<Diag>) = match driver::check(&full) {
                Err(diags) => (diags.iter().filter(|d| !d.is_warning).cloned().collect(), diags),
                Ok(checked) => {
                    let mut all = checked.warnings.clone();
                    all.extend(driver::emit_c(&checked).err().unwrap_or_default());
                    (Vec::new(), all)
                }
            };
            let set = |messages: &mut dyn Iterator<Item = String>| messages.collect::<HashSet<String>>();
            assert_eq!(set(&mut problems.iter().map(|p| p.message.clone())), set(&mut all.into_iter().map(|d| d.msg)), "{name}");
            assert_eq!(
                set(&mut problems.iter().filter(|p| !p.warning).map(|p| p.message.clone())),
                set(&mut check_errors.into_iter().map(|d| d.msg)),
                "{name}"
            );
        }
    }

    #[test]
    fn an_unknown_name_is_reported() {
        let found = messages("int main() {\n    return missing;\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
    }
}
