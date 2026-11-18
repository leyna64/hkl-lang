//! Runs the hkl compiler's front end on a document.
//!
//! This is the only file that calls the parser, name resolution, the type checker,
//! the borrow checker and the code generator, so a change in the compiler's API is
//! fixed here. (`scan.rs` uses the lexer and nothing else.)
//!
//! It follows `driver::check_files`: the document is the main file, every file it
//! imports is loaded after it, and the prelude comes last. The difference is where the
//! text comes from: a file that is open in the editor is read from the editor, saved
//! or not, and only the others from disk.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use hklc::ast::{ExtendBody, FnDecl, ItemKind, Module, file_index};
use hklc::diag::Diag;
use hklc::token::Span;
use hklc::{borrowck, codegen, driver, parser, resolve, typeck};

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

/// A file the document imports, directly or through another import.
#[derive(Debug, Clone)]
pub struct Imported {
    pub path: PathBuf,
    pub text: String,
    /// The `import` statement of the document that led to this file.
    pub via: (usize, usize),
    /// Whether that statement names this very file.
    pub direct: bool,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub problems: Vec<Problem>,
    /// Empty when the program did not get as far as the type checker.
    pub types: Vec<TypeAt>,
    /// `None` when the document does not parse.
    pub symbols: Option<Vec<Symbol>>,
    /// Empty when the document does not parse.
    pub imports: Vec<Imported>,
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

/// How far above the document the directory of the main file is looked for.
const ROOT_SEARCH_DEPTH: usize = 8;

/// A path in the form used to compare paths: Windows ignores case and accepts `/`.
pub fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) { text.replace('/', "\\").to_lowercase() } else { text.into_owned() }
}

/// The text of the files open in the editor, by `path_key`.
pub type OpenFiles = HashMap<String, String>;

/// Checks a document without letting a compiler bug take the server down. Text that
/// is half typed reaches corners of the compiler that finished programs never do, so
/// a panic or an endless loop there becomes a message instead.
pub fn analyze_guarded(src: &str, path: Option<&Path>, open: OpenFiles) -> Analysis {
    let (tx, rx) = mpsc::channel();
    let text = src.to_string();
    let path = path.map(Path::to_path_buf);
    // Deeply nested code recurses deeply; a roomy stack keeps that from overflowing.
    let spawned = std::thread::Builder::new()
        .name("hkl-check".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(catch_unwind(AssertUnwindSafe(|| analyze(&text, path.as_deref(), &open))));
        });
    if spawned.is_err() {
        return internal_problem("could not start the hkl checker".into());
    }
    match rx.recv_timeout(TIME_LIMIT) {
        Ok(Ok(analysis)) => analysis,
        Ok(Err(panic)) => internal_problem(crash_message("checking this file", panic.as_ref())),
        // The thread cannot be stopped; it is left behind.
        Err(_) => internal_problem("the hkl compiler did not finish checking this file in time (a compiler bug, not your code)".into()),
    }
}

fn crash_message(doing: &str, panic: &(dyn std::any::Any + Send)) -> String {
    let why = panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown reason".into());
    format!("the hkl compiler crashed while {doing} (a compiler bug, not your code): {why}")
}

fn internal_problem(message: String) -> Analysis {
    Analysis { problems: vec![Problem { start: 0, end: 1, message, warning: true }], ..Analysis::default() }
}

/// One file of the program being checked. The document is the first, at position 0.
struct Loaded {
    /// How messages name the file: `geometry/shapes.hkl`.
    name: String,
    start: u32,
    text: String,
    path: Option<PathBuf>,
    /// The `import` statement of the document that led here.
    via: Span,
}

struct Program {
    files: Vec<Loaded>,
}

impl Program {
    fn next_start(&self) -> u32 {
        self.files.last().map_or(0, |f| f.start + f.text.len() as u32 + 1)
    }

    /// Turns a compiler message into a problem of the document. A message about
    /// another file is shown at the `import` that brought the file in.
    fn problem(&self, diag: &Diag) -> Problem {
        let starts: Vec<u32> = self.files.iter().map(|f| f.start).collect();
        let index = file_index(&starts, diag.span);
        let file = &self.files[index];
        let src = &self.files[0].text;
        if index > 0 {
            let local = (diag.span.start.saturating_sub(file.start) as usize).min(file.text.len());
            let line = file.text.as_bytes()[..local].iter().filter(|b| **b == b'\n').count() + 1;
            let is_prelude = index == self.files.len() - 1 && file.path.is_none();
            let (start, end, place) = if is_prelude {
                (0, 1.min(src.len()), format!("reported at line {line} of the built-in prelude"))
            } else {
                (file.via.start as usize, file.via.end as usize, format!("in `{}`, line {line}", file.name))
            };
            return Problem { start, end, message: format!("{} ({place})", diag.msg), warning: diag.is_warning };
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
}

fn import_path(root: &Path, segments: &[String]) -> PathBuf {
    let mut target = root.to_path_buf();
    for segment in segments {
        target.push(segment);
    }
    target.set_extension("hkl");
    target
}

fn exists(path: &Path, open: &OpenFiles) -> bool {
    open.contains_key(&path_key(path)) || path.is_file()
}

fn read(path: &Path, open: &OpenFiles) -> std::io::Result<String> {
    match open.get(&path_key(path)) {
        Some(text) => Ok(text.clone()),
        None => std::fs::read_to_string(path),
    }
}

/// The directory imports are looked up from. The compiler uses the directory of the
/// main file, but the document may be a module deeper in the tree: `geometry/shapes.hkl`
/// that imports `counter` means `counter.hkl` one level up. So the nearest directory,
/// starting at the document's own, in which all its imports exist is taken.
fn import_root(path: &Path, imports: &[&Vec<String>], open: &OpenFiles) -> PathBuf {
    let own = path.parent().unwrap_or(Path::new("")).to_path_buf();
    own.ancestors()
        .take(ROOT_SEARCH_DEPTH)
        .find(|dir| imports.iter().all(|segments| exists(&import_path(dir, segments), open)))
        .map_or(own.clone(), Path::to_path_buf)
}

/// The same stages as `hklc check`, followed by the code generator's own checks, but
/// keeping what was learned when there are errors.
pub fn analyze(src: &str, path: Option<&Path>, open: &OpenFiles) -> Analysis {
    let mut out = Analysis::default();
    let main = Loaded {
        name: path.map_or("this file".into(), |p| p.display().to_string()),
        start: 0,
        text: src.to_string(),
        path: path.map(Path::to_path_buf),
        via: Span::default(),
    };
    let mut program = Program { files: vec![main] };

    let parsed = match parser::parse_at(src, 0) {
        Ok(parsed) => parsed,
        Err(diag) => {
            out.problems.push(program.problem(&diag));
            return out;
        }
    };
    out.symbols = Some(symbols(&parsed, src));

    // The files the document imports, and the files those import.
    let mut module = Module { items: Vec::new(), file_starts: vec![0] };
    let mut errors: Vec<Diag> = Vec::new();
    // Files still to read: path, name, the `import` asking for it, the document's
    // `import` it descends from, and whether those two are the same.
    let mut queue: Vec<(PathBuf, String, Span, Span, bool)> = Vec::new();
    let mut loaded: HashSet<String> = path.iter().map(|p| path_key(p)).collect();

    let direct: Vec<&Vec<String>> = parsed
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Import(segments) => Some(segments),
            _ => None,
        })
        .collect();
    let root = path.map(|p| import_root(p, &direct, open));

    let mut items = parsed.items;
    let mut current = 0;
    loop {
        let via = program.files[current].via;
        for item in items {
            let ItemKind::Import(segments) = &item.kind else {
                module.items.push(item);
                continue;
            };
            let via = if current == 0 { item.span } else { via };
            let module_name = segments.join("::");
            let Some(root) = &root else {
                errors.push(Diag::new(format!("cannot find module `{module_name}`: save this file first, imports are looked up next to it"), item.span));
                continue;
            };
            let target = import_path(root, segments);
            let shown = target.strip_prefix(root).unwrap_or(&target).display().to_string();
            if exists(&target, open) {
                queue.push((target, shown, item.span, via, current == 0));
            } else {
                errors.push(Diag::new(format!("cannot find module `{module_name}`: there is no file `{shown}`"), item.span));
            }
        }

        // The next file that has not been read yet.
        items = loop {
            if queue.is_empty() {
                break Vec::new();
            }
            let (target, name, asked_by, via, direct) = queue.remove(0);
            if !loaded.insert(path_key(&target)) {
                continue;
            }
            let text = match read(&target, open) {
                Ok(text) => text,
                Err(e) => {
                    errors.push(Diag::new(format!("cannot read `{name}`: {e}"), asked_by));
                    continue;
                }
            };
            let start = program.next_start();
            let parsed = parser::parse_at(&text, start as usize);
            out.imports.push(Imported { path: target.clone(), text: text.clone(), via: (via.start as usize, via.end as usize), direct });
            program.files.push(Loaded { name, start, text, path: Some(target), via });
            module.file_starts.push(start);
            current = program.files.len() - 1;
            match parsed {
                Ok(file) => break file.items,
                Err(diag) => errors.push(diag),
            }
        };
        if items.is_empty() && queue.is_empty() {
            break;
        }
    }

    let start = program.next_start();
    match parser::parse_at(driver::PRELUDE, start as usize) {
        Ok(prelude) => module.items.extend(prelude.items),
        Err(diag) => errors.push(diag),
    }
    program.files.push(Loaded {
        name: "<prelude>".into(),
        start,
        text: driver::PRELUDE.to_string(),
        path: None,
        via: Span::default(),
    });
    module.file_starts.push(start);

    let mut diags = errors;
    let mut crashes: Vec<Problem> = Vec::new();
    if diags.is_empty() {
        let (found, block_modes) = resolve::resolve_modes(&module);
        diags = found;
        // Types are only checked once every name is known, as in the compiler's driver.
        if diags.iter().all(|d| d.is_warning) {
            let (type_diags, info) = typeck::check_types(&module, &block_modes);
            out.types = info
                .types
                .iter()
                .filter(|(span, _)| (span.end as usize) <= src.len() && span.start < span.end)
                .map(|(span, ty)| TypeAt { start: span.start as usize, end: span.end as usize, ty: ty.to_string() })
                .collect();
            // Borrows are only checked once every type is right. The stages below are
            // the newest parts of the compiler; a crash in them must not cost the
            // results above.
            if type_diags.is_empty() {
                match catch_unwind(AssertUnwindSafe(|| borrowck::check(&module, &info, &block_modes))) {
                    Ok(borrow_diags) => diags.extend(borrow_diags),
                    Err(panic) => crashes.push(Problem {
                        start: 0,
                        end: 1.min(src.len()),
                        message: crash_message("checking borrows", panic.as_ref()),
                        warning: true,
                    }),
                }
            }
            diags.extend(type_diags);
            // What the code generator cannot compile yet would fail `hklc build`, so it
            // is shown too: as a warning, because the program itself is correct and
            // `hklc check` accepts it.
            if crashes.is_empty() && diags.iter().all(|d| d.is_warning) {
                let generated = catch_unwind(AssertUnwindSafe(|| codegen::generate(&module, &info, &block_modes)));
                if let Ok(Err(codegen_diags)) = generated {
                    diags.extend(codegen_diags.into_iter().map(|d| Diag { is_warning: true, ..d }));
                }
            }
        }
    }

    let mut problems: Vec<Problem> = diags.iter().map(|diag| program.problem(diag)).collect();
    problems.extend(crashes);
    problems.sort_by_key(|p| p.start);
    let mut seen = HashSet::new();
    problems.retain(|p| seen.insert((p.start, p.end, p.message.clone())));
    out.problems = problems;
    out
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

/// The outline of the document, which `module` is the parse of.
fn symbols(module: &Module, src: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for item in &module.items {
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

    fn alone(src: &str) -> Analysis {
        analyze(src, None, &OpenFiles::new())
    }

    fn messages(analysis: &Analysis) -> Vec<&str> {
        analysis.problems.iter().map(|p| p.message.as_str()).collect()
    }

    /// A directory of source files that is removed again.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str, files: &[(&str, &str)]) -> Tree {
            let root = std::env::temp_dir().join(format!("hkl-lsp-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for (file, text) in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Tree(root)
        }

        fn path(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }

        fn check(&self, file: &str) -> Analysis {
            let text = std::fs::read_to_string(self.path(file)).unwrap();
            analyze(&text, Some(&self.path(file)), &OpenFiles::new())
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const MAIN: &str = "import geometry::shapes;\nimport counter;\n\nint main() {\n    Rect room = new Rect(4, 5);\n    return double_area(ref room) + start();\n}\n";
    const SHAPES: &str = "public type Rect {\n    public int width;\n    public int height;\n}\n\npublic int double_area(ref Rect rect) {\n    return twice(rect.width * rect.height);\n}\n\nint twice(copy int n) {\n    return n * 2;\n}\n";
    const COUNTER: &str = "public int start() {\n    return 0;\n}\n";

    #[test]
    fn a_correct_program_has_no_problems() {
        let analysis = alone("int main() {\n    int a = 1;\n    return a;\n}\n");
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
        let analysis = alone(src);
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        let p = &analysis.problems[0];
        assert!(!p.warning);
        assert!(p.start >= src.find("bool").unwrap() && p.end <= src.find("return").unwrap(), "{p:?}");
        // The rest of the file is still typed, so hover keeps working next to an error.
        assert!(!analysis.types.is_empty());
    }

    #[test]
    fn a_borrow_error_is_reported() {
        // The value is used after it was moved away.
        let src = "void take(move String s) {\n}\n\nint main() {\n    String name = new String(\"a\");\n    take(move name);\n    take(move name);\n    return 0;\n}\n";
        let analysis = alone(src);
        let errors: Vec<&Problem> = analysis.problems.iter().filter(|p| !p.warning).collect();
        assert_eq!(errors.len(), 1, "{:?}", analysis.problems);
        assert!(errors[0].start >= src.rfind("take").unwrap(), "{:?}", errors[0]);
    }

    #[test]
    fn an_unclosed_brace_is_reported_in_the_document() {
        let src = "int main() {\n    return 0;\n";
        let analysis = alone(src);
        assert_eq!(analysis.problems.len(), 1);
        let p = &analysis.problems[0];
        assert!(!p.message.contains("prelude"), "{p:?}");
        assert!(p.start < p.end && p.end <= src.len(), "{p:?}");
        assert!(analysis.symbols.is_none());
    }

    #[test]
    fn the_helpers_of_the_prelude_are_private() {
        let analysis = alone("int main() {\n    unsafe { hkl_print_int(1); }\n    return 0;\n}\n");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        assert!(analysis.problems[0].message.contains("private"), "{:?}", analysis.problems);
    }

    #[test]
    fn imports_are_followed() {
        let tree = Tree::new("imports", &[("main.hkl", MAIN), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        let analysis = tree.check("main.hkl");
        assert_eq!(messages(&analysis), Vec::<&str>::new());
        let names: Vec<String> = analysis.imports.iter().map(|i| i.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["shapes.hkl", "counter.hkl"]);
        assert!(analysis.imports.iter().all(|i| i.direct));
        assert_eq!(&MAIN[analysis.imports[1].via.0..analysis.imports[1].via.1], "import counter;");
        // The outline is the document's own.
        assert_eq!(analysis.symbols.unwrap().len(), 1);
    }

    #[test]
    fn what_another_file_keeps_private_cannot_be_used() {
        let main = MAIN.replace("double_area(ref room)", "twice(2)");
        let tree = Tree::new("private", &[("main.hkl", &main), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        let analysis = tree.check("main.hkl");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        let p = &analysis.problems[0];
        assert!(p.message.contains("`twice` is private to its file"), "{p:?}");
        assert_eq!(&main[p.start..p.end], "twice");
    }

    #[test]
    fn an_error_in_an_imported_file_is_shown_at_the_import() {
        let counter = COUNTER.replace("return 0;", "return true;");
        let tree = Tree::new("elsewhere", &[("main.hkl", MAIN), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", &counter)]);
        let analysis = tree.check("main.hkl");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        let p = &analysis.problems[0];
        assert_eq!(&MAIN[p.start..p.end], "import counter;");
        assert!(p.message.ends_with("(in `counter.hkl`, line 2)"), "{p:?}");
        // The file itself shows the error where it is.
        let own = tree.check("counter.hkl");
        assert_eq!(own.problems.len(), 1);
        assert_eq!(&counter[own.problems[0].start..own.problems[0].end], "true");
    }

    #[test]
    fn text_open_in_the_editor_wins_over_the_file_on_disk() {
        let tree = Tree::new("open", &[("main.hkl", MAIN), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        // `start` is renamed in the editor and not saved.
        let mut open = OpenFiles::new();
        open.insert(path_key(&tree.path("counter.hkl")), COUNTER.replace("start", "begin"));
        let analysis = analyze(MAIN, Some(&tree.path("main.hkl")), &open);
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        assert_eq!(&MAIN[analysis.problems[0].start..analysis.problems[0].end], "start");
        // A file that exists only in the editor can be imported too.
        open.insert(path_key(&tree.path("extra.hkl")), "public int extra() {\n    return 1;\n}\n".into());
        let main = "import extra;\n\nint main() {\n    return extra();\n}\n";
        assert_eq!(messages(&analyze(main, Some(&tree.path("main.hkl")), &open)), Vec::<&str>::new());
    }

    #[test]
    fn a_module_deeper_in_the_tree_finds_the_root() {
        // `geometry/solids.hkl` imports as the main file would: from the top.
        let solids = "import geometry::shapes;\nimport counter;\n\npublic int volume(ref Rect base, copy int height) {\n    return base.width * base.height * height + start();\n}\n";
        let tree = Tree::new("deeper", &[("geometry/solids.hkl", solids), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        assert_eq!(messages(&tree.check("geometry/solids.hkl")), Vec::<&str>::new());
    }

    #[test]
    fn a_missing_module_is_reported_at_its_import() {
        let tree = Tree::new("missing", &[("main.hkl", "import nowhere::at_all;\n\nint main() {\n    return 0;\n}\n")]);
        let analysis = tree.check("main.hkl");
        assert_eq!(messages(&analysis), vec!["cannot find module `nowhere::at_all`: there is no file `nowhere/at_all.hkl`".replace('/', std::path::MAIN_SEPARATOR_STR)]);
        assert_eq!(analysis.problems[0].start, 0);
        // A document without a file has nowhere to look.
        let unsaved = alone("import counter;\n");
        assert!(messages(&unsaved)[0].contains("save this file first"), "{:?}", unsaved.problems);
    }

    #[test]
    fn files_that_import_each_other_are_read_once() {
        let a = "import b;\n\npublic int one() {\n    return 1;\n}\n\nint main() {\n    return two();\n}\n";
        let b = "import a;\n\npublic int two() {\n    return one() + 1;\n}\n";
        let tree = Tree::new("cycle", &[("a.hkl", a), ("b.hkl", b)]);
        // `b` imports `a` back, which is the document and must not be read a second time.
        assert_eq!(messages(&tree.check("a.hkl")), Vec::<&str>::new());
    }

    fn examples() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
    }

    #[test]
    fn half_typed_text_never_takes_the_server_down() {
        for name in ["hello.hkl", "borrow.hkl"] {
            let program = std::fs::read_to_string(examples().join(name)).unwrap();
            // Every prefix of a real program, cut at a line or in the middle of one.
            let mut cuts: Vec<usize> = program.match_indices('\n').map(|(i, _)| i).collect();
            cuts.extend((0..program.len()).step_by(37));
            for cut in cuts {
                if program.is_char_boundary(cut) {
                    let analysis = analyze_guarded(&program[..cut], None, OpenFiles::new());
                    let crashed = analysis.problems.iter().find(|p| p.message.contains("compiler bug"));
                    assert!(crashed.is_none(), "{name} cut at {cut}: {crashed:?}");
                }
            }
        }
    }

    #[test]
    fn every_example_checks_like_the_compiler_says() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(examples()).unwrap().map(|entry| entry.unwrap().path()).collect();
        files.push(examples().join("modules/main.hkl"));
        files.retain(|path| path.extension().is_some_and(|e| e == "hkl"));
        assert!(files.len() >= 6, "{files:?}");
        for path in files {
            let src = std::fs::read_to_string(&path).unwrap();
            let problems = analyze(&src, Some(&path), &OpenFiles::new()).problems;
            // The same messages as `hklc build` prints; the server only drops exact
            // repeats at one place. Errors are exactly those of `hklc check`.
            let (check_errors, all): (Vec<Diag>, Vec<Diag>) = match driver::check_files(&path).1 {
                Err(diags) => (diags.iter().filter(|d| !d.is_warning).cloned().collect(), diags),
                Ok(checked) => {
                    let mut all = checked.warnings.clone();
                    all.extend(driver::emit_c(&checked).err().unwrap_or_default());
                    (Vec::new(), all)
                }
            };
            let set = |messages: &mut dyn Iterator<Item = String>| messages.collect::<HashSet<String>>();
            let name = path.display();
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
        let analysis = alone("int main() {\n    return missing;\n}\n");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
    }
}
