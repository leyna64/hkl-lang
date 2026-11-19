//! Runs the hkl compiler's front end on a document.
//!
//! This is the only file that calls the parser, name resolution, the type checker,
//! the borrow checker and the code generator, so a change in the compiler's API is
//! fixed here. (`scan.rs` uses the lexer and nothing else.)
//!
//! It follows `driver::check_files`: the document is the main file, every file it
//! imports is loaded after it, and the built-in declarations comes last. The difference is where the
//! text comes from: a file that is open in the editor is read from the editor, saved
//! or not, and only the others from disk.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use hklc::ast::{ExtendBody, FileImport, FnDecl, ImportDecl, ItemKind, Module, file_index};
use hklc::diag::Diag;
use hklc::token::Span;
use hklc::link::{self, LinkFile, LinkImport};
use hklc::{borrowck, codegen, driver, parser, resolve, typeck};

// `STD`: the modules of the standard library, collected by `build.rs`.
include!(concat!(env!("OUT_DIR"), "/std_modules.rs"));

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

/// A file of the program other than the document and the built-in declarations: a module the
/// document imports, directly or through another import.
#[derive(Debug, Clone)]
pub struct Imported {
    /// `None` for a module of the standard library, which is part of the compiler.
    pub path: Option<PathBuf>,
    /// How messages name the file: `geometry/shapes.hkl`, `std/text.hkl`.
    pub name: String,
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

/// How far above the document the root of its package is looked for.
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
    /// The `import` statement of the document that led here; `None` for the built-in declarations.
    via: Option<Span>,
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
            let (start, end) = file.via.map_or((0, 1.min(src.len())), |via| (via.start as usize, via.end as usize));
            let message = format!("{} (in `{}`, line {line})", diag.msg, file.name);
            return Problem { start, end, message, warning: diag.is_warning };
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

fn exists(path: &Path, open: &OpenFiles) -> bool {
    open.contains_key(&path_key(path)) || path.is_file()
}

fn read(path: &Path, open: &OpenFiles) -> std::io::Result<String> {
    match open.get(&path_key(path)) {
        Some(text) => Ok(text.clone()),
        None => std::fs::read_to_string(path),
    }
}

/// A package: a directory of modules, and the other packages it may import from.
struct Package {
    root: PathBuf,
    /// The packages named under `[dependencies]` in `hkl.toml`, by name.
    dependencies: HashMap<String, PathBuf>,
}

impl Package {
    /// Reads `hkl.toml` the way the compiler's driver does.
    fn open(root: PathBuf) -> Package {
        let mut dependencies = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(root.join(driver::MANIFEST)) {
            let mut in_dependencies = false;
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or("").trim();
                if line.starts_with('[') {
                    in_dependencies = line == "[dependencies]";
                    continue;
                }
                let Some((name, value)) = line.split_once('=') else { continue };
                if !in_dependencies {
                    continue;
                }
                // `name = "path"` or `name = { path = "path" }`: the path is the text
                // between the last pair of quotes.
                let mut quoted = value.rsplit('"');
                if let (Some(_), Some(path)) = (quoted.next(), quoted.next()) {
                    dependencies.insert(name.trim().to_string(), root.join(path));
                }
            }
        }
        Package { root, dependencies }
    }
}

/// The path `import a::b;` names below `root`. `import dependency;` alone is its `lib.hkl`.
fn module_path(root: &Path, segments: &[String]) -> PathBuf {
    let mut path = root.to_path_buf();
    if segments.is_empty() {
        path.push("lib");
    }
    for segment in segments {
        path.push(segment);
    }
    path.set_extension("hkl");
    path
}

/// The root of the package the document belongs to.
///
/// The compiler takes the nearest directory above the main file with an `hkl.toml`,
/// and without one the directory of the main file. The document need not be the main
/// file, though: in a program without `hkl.toml`, `geometry/solids.hkl` that imports
/// `counter` means `counter.hkl` one level up. So without a manifest, the nearest
/// directory in which all the document's imports exist is taken.
fn package_root(path: &Path, imports: &[&Vec<String>], open: &OpenFiles) -> PathBuf {
    let own = path.parent().unwrap_or(Path::new("")).to_path_buf();
    if let Some(dir) = own.ancestors().find(|dir| dir.join(driver::MANIFEST).is_file()) {
        return dir.to_path_buf();
    }
    let local: Vec<&&Vec<String>> = imports.iter().filter(|segments| segments[0] != "std").collect();
    own.ancestors()
        .take(ROOT_SEARCH_DEPTH)
        .find(|dir| local.iter().all(|segments| exists(&module_path(dir, segments), open)))
        .map_or(own.clone(), Path::to_path_buf)
}

/// Where the text of a module comes from.
enum Source {
    Text(&'static str),
    File(PathBuf),
}

/// A module that still has to be read.
struct Pending {
    /// Identifies the module, so that it is read only once.
    key: String,
    /// The name shown in messages.
    name: String,
    source: Source,
    /// The package the module belongs to, as an index into the list of packages.
    /// `None` for the standard library.
    package: Option<usize>,
}

/// Finds the module that `import a::b::c;` names, for a file of `package`. The rules
/// are those of `find_module` in the compiler's driver.
fn find_module(segments: &[String], package: Option<usize>, packages: &mut Vec<Package>, open: &OpenFiles) -> Result<Pending, String> {
    let written = segments.join("::");
    if segments[0] == "std" {
        let wanted = segments[1..].join("/");
        return match STD.iter().find(|(name, _)| *name == wanted && *name != "builtin") {
            Some((name, text)) => {
                Ok(Pending { key: format!("std:{name}"), name: format!("std/{name}.hkl"), source: Source::Text(text), package: None })
            }
            None => {
                let known: Vec<String> = STD.iter().filter(|(n, _)| *n != "builtin").map(|(n, _)| format!("`std::{n}`")).collect();
                Err(format!("cannot find module `{written}`: the standard library has {}", known.join(", ")))
            }
        };
    }
    let Some(package) = package else {
        return Err(format!("cannot find module `{written}`: the standard library can only import from `std`"));
    };
    if packages.is_empty() {
        return Err(format!("cannot find module `{written}`: save this file first, modules are looked up next to it"));
    }

    let (owner, rest) = match packages[package].dependencies.get(&segments[0]).cloned() {
        Some(root) => {
            let existing = packages.iter().position(|p| p.root == root);
            let index = existing.unwrap_or_else(|| {
                packages.push(Package::open(root));
                packages.len() - 1
            });
            (index, &segments[1..])
        }
        None => (package, segments),
    };
    let path = module_path(&packages[owner].root, rest);
    let shown = path.strip_prefix(&packages[0].root).unwrap_or(&path).display().to_string().replace('\\', "/");
    if !exists(&path, open) {
        return Err(format!("cannot find module `{written}`: there is no file `{shown}`"));
    }
    Ok(Pending { key: path_key(&path), name: shown, source: Source::File(path), package: Some(owner) })
}

/// The same stages as `hklc check`, followed by the code generator's own checks, but
/// keeping what was learned when there are errors. The program is put together as in
/// `load` of the compiler's driver.
pub fn analyze(src: &str, path: Option<&Path>, open: &OpenFiles) -> Analysis {
    let mut out = Analysis::default();
    let main_name = path.map_or("this file".into(), |p| p.display().to_string());
    let mut program = Program { files: vec![Loaded { name: main_name.clone(), start: 0, text: src.to_string(), via: None }] };

    // `embed` looks for its files beside the file it is in.
    let parsed = match parser::parse_in(src, 0, path.and_then(Path::parent)) {
        Ok(parsed) => parsed,
        Err(diag) => {
            out.problems.push(program.problem(&diag));
            return out;
        }
    };
    out.symbols = Some(symbols(&parsed, src));

    let written: Vec<&Vec<String>> = parsed
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Import(import) => Some(&import.path),
            _ => None,
        })
        .collect();
    // A document that was never saved has no package: it can import `std` only.
    let mut packages: Vec<Package> = path.map(|p| Package::open(package_root(p, &written, open))).into_iter().collect();

    let mut errors: Vec<Diag> = Vec::new();
    let mut files: Vec<LinkFile> = Vec::new();
    let mut names: Vec<String> = vec![main_name];
    // The key of every file that was read, with its index.
    let mut indices: HashMap<String, usize> = HashMap::new();
    indices.insert(path.map_or("main".to_string(), path_key), 0);
    // For every file, the modules it imports: the path as written and the module's key.
    let mut wanted: Vec<Vec<(ImportDecl, String, Span)>> = Vec::new();
    // Modules still to read, each with the `import` asking for it, the document's
    // `import` it descends from, and whether those two are the same.
    let builtin = Pending { key: driver::BUILTIN_KEY.into(), name: "std/builtin.hkl".into(), source: Source::Text(driver::BUILTIN), package: None };
    let mut queue: Vec<(Pending, Span, Option<Span>, bool)> = vec![(builtin, Span::default(), None, false)];

    let mut items = parsed.items;
    let mut package = Some(0);
    let mut via: Option<Span> = None;
    loop {
        // The declarations of the file just read, and the modules it asks for.
        let mut file = LinkFile { items: Vec::new(), imports: Vec::new() };
        let mut imports = Vec::new();
        let is_document = files.is_empty();
        for item in items {
            let ItemKind::Import(import) = &item.kind else {
                file.items.push(item);
                continue;
            };
            match find_module(&import.path, package, &mut packages, open) {
                Ok(found) => {
                    imports.push((import.clone(), found.key.clone(), item.span));
                    queue.push((found, item.span, if is_document { Some(item.span) } else { via }, is_document));
                }
                Err(msg) => errors.push(Diag::new(msg, item.span)),
            }
        }
        files.push(file);
        wanted.push(imports);

        // The next module that has not been read yet.
        items = loop {
            if queue.is_empty() {
                break None;
            }
            let (pending, asked_by, pending_via, direct) = queue.remove(0);
            if indices.contains_key(&pending.key) {
                continue;
            }
            let (text, file_path) = match pending.source {
                Source::Text(text) => (text.to_string(), None),
                Source::File(file_path) => match read(&file_path, open) {
                    Ok(text) => (text, Some(file_path)),
                    Err(e) => {
                        errors.push(Diag::new(format!("cannot read `{}`: {e}", pending.name), asked_by));
                        continue;
                    }
                },
            };
            let start = program.next_start();
            let parsed = parser::parse_in(&text, start as usize, file_path.as_deref().and_then(Path::parent));
            if pending.key != driver::BUILTIN_KEY {
                let via = pending_via.map_or((0, 0), |span| (span.start as usize, span.end as usize));
                out.imports.push(Imported { path: file_path, name: pending.name.clone(), text: text.clone(), via, direct });
            }
            indices.insert(pending.key, program.files.len());
            names.push(pending.name.clone());
            program.files.push(Loaded { name: pending.name, start, text, via: pending_via });
            (package, via) = (pending.package, pending_via);
            match parsed {
                Ok(module) => break Some(module.items),
                Err(diag) => {
                    // The file takes part without declarations, as in the driver.
                    errors.push(diag);
                    break Some(Vec::new());
                }
            }
        }
        .unwrap_or_default();
        if files.len() == program.files.len() {
            break;
        }
    }

    for (file, imports) in files.iter_mut().zip(wanted) {
        for (import, key, span) in imports {
            if let Some(index) = indices.get(&key) {
                let qualifier = match import.alias {
                    Some(alias) => vec![alias],
                    None => import.path,
                };
                file.imports.push(LinkImport { qualifier, target: *index, names: import.names, span });
            }
        }
    }

    let builtin_file = indices.get(driver::BUILTIN_KEY).copied();
    let mut diags = errors;
    if diags.is_empty() {
        // Gives every file its own view of the names: what it declares, what the
        // modules it imports make public, and the built-in declarations.
        diags = link::link(&mut files, builtin_file);
    }
    let mut crashes: Vec<Problem> = Vec::new();
    if diags.is_empty() {
        let mut module = Module {
            items: Vec::new(),
            file_starts: program.files.iter().map(|f| f.start).collect(),
            file_imports: Vec::new(),
            file_names: names,
            builtin_file,
            written: Vec::new(),
        };
        for file in files {
            module.file_imports.push(file.imports.iter().map(|i| FileImport { file: i.target, names: i.names.clone() }).collect());
            module.items.extend(file.items);
        }

        let (found, block_modes) = resolve::resolve_modes(&module);
        diags = found;
        // As in the compiler's driver: constants and type aliases are put in next.
        if diags.iter().all(|d| d.is_warning) {
            diags.extend(hklc::expand::expand(&mut module));
        }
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
            hklc::expand::relocate(&module, &mut diags);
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
            ItemKind::Alias(decl) => symbol(&decl.name, text(src, decl.target.span), SYM_STRUCT, item.span, Vec::new()),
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
        let src = "import std::string;\n\nvoid take(move String s) {\n}\n\nint main() {\n    String name = new String(\"a\");\n    take(move name);\n    take(move name);\n    return 0;\n}\n";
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
        assert!(!p.message.contains("builtin"), "{p:?}");
        assert!(p.start < p.end && p.end <= src.len(), "{p:?}");
        assert!(analysis.symbols.is_none());
    }

    #[test]
    fn the_helpers_of_the_library_are_private() {
        let analysis = alone("import std::io;\n\nint main() {\n    unsafe { getchar(); }\n    return 0;\n}\n");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        assert!(analysis.problems[0].message.contains("private"), "{:?}", analysis.problems);
    }

    #[test]
    fn imports_are_followed() {
        let tree = Tree::new("imports", &[("main.hkl", MAIN), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        let analysis = tree.check("main.hkl");
        assert_eq!(messages(&analysis), Vec::<&str>::new());
        let names: Vec<&str> = analysis.imports.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["geometry/shapes.hkl", "counter.hkl"]);
        assert!(analysis.imports.iter().all(|i| i.path.as_ref().is_some_and(|path| path.is_file())));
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
        assert_eq!(messages(&analysis), vec!["cannot find module `nowhere::at_all`: there is no file `nowhere/at_all.hkl`"]);
        assert_eq!(analysis.problems[0].start, 0);
        // A document without a file has nowhere to look.
        let unsaved = alone("import counter;\n");
        assert!(messages(&unsaved)[0].contains("save this file first"), "{:?}", unsaved.problems);
    }

    #[test]
    fn importing_is_not_passed_on() {
        // `main` imports `outer`, which imports `inner`: `main` does not see `inner`.
        let main = "import outer;\n\nint main() {\n    return outer_value() + inner_value();\n}\n";
        let outer = "import inner;\n\npublic int outer_value() {\n    return inner_value() + helper();\n}\n\nint helper() {\n    return 1;\n}\n";
        let inner = "public int inner_value() {\n    return 2;\n}\n\nint helper() {\n    return 3;\n}\n";
        let tree = Tree::new("passing", &[("main.hkl", main), ("outer.hkl", outer), ("inner.hkl", inner)]);
        let analysis = tree.check("main.hkl");
        assert_eq!(analysis.problems.len(), 1, "{:?}", analysis.problems);
        let p = &analysis.problems[0];
        assert_eq!(&main[p.start..p.end], "inner_value");
        assert!(p.message.contains("import inner;"), "the message names the import to add: {p:?}");
        // Both files are part of the program; only one is imported by the document.
        let direct: Vec<(&str, bool)> = analysis.imports.iter().map(|i| (i.name.as_str(), i.direct)).collect();
        assert_eq!(direct, vec![("outer.hkl", true), ("inner.hkl", false)]);
        // With the import, and each file's private `helper`, everything is right.
        let fixed = format!("import inner;\n{main}");
        assert_eq!(messages(&analyze(&fixed, Some(&tree.path("main.hkl")), &OpenFiles::new())), Vec::<&str>::new());
    }

    #[test]
    fn a_name_can_carry_its_module() {
        let main = "import geometry::shapes;\nimport counter;\n\nint main() {\n    shapes::Rect room = new geometry::shapes::Rect(4, 5);\n    return shapes::double_area(ref room) + counter::start();\n}\n";
        let tree = Tree::new("qualified", &[("main.hkl", main), ("geometry/shapes.hkl", SHAPES), ("counter.hkl", COUNTER)]);
        assert_eq!(messages(&tree.check("main.hkl")), Vec::<&str>::new());
    }

    #[test]
    fn the_standard_library_is_imported_from_the_compiler() {
        let src = "import std::text;\nimport std::math;\nimport std::string;\nimport std::io;\n\nint main() {\n    String shown = int_to_text(max(3, 4));\n    println((ref shown).as_str());\n    return 0;\n}\n";
        let analysis = alone(src);
        assert_eq!(messages(&analysis), Vec::<&str>::new());
        let found: Vec<(&str, bool)> = analysis.imports.iter().map(|i| (i.name.as_str(), i.path.is_none())).collect();
        assert_eq!(found, vec![("std/text.hkl", true), ("std/math.hkl", true), ("std/string.hkl", true), ("std/io.hkl", true), ("std/list.hkl", true)]);
        // Without the import the name is unknown, and a module that does not exist is named.
        assert_eq!(alone(&src.replace("import std::text;\n", "")).problems.len(), 1);
        let missing = alone("import std::nothing;\n");
        assert!(messages(&missing)[0].contains("the standard library has"), "{:?}", missing.problems);
    }

    #[test]
    fn the_standard_library_is_the_compilers() {
        // Every module `build.rs` found in `std/` is one the compiler knows too.
        assert!(STD.iter().any(|(name, text)| *name == "builtin" && *text == driver::BUILTIN));
        for (name, _) in STD.iter().filter(|(name, _)| *name != "builtin") {
            let (_, result) = driver::check_text("test.hkl", &format!("import std::{name};\n"));
            let errors = result.err().unwrap_or_default();
            assert!(errors.iter().all(|d| !d.msg.contains("cannot find module")), "the compiler has no `std::{name}`");
        }
    }

    #[test]
    fn packages_and_their_dependencies() {
        let app = "import report;\nimport mathlib;\nimport mathlib::stats;\n\nint main() {\n    return total() + double(mean(4, 6));\n}\n";
        let report = "import mathlib;\n\npublic int total() {\n    return double(21);\n}\n";
        let files = [
            ("app/hkl.toml", "name = \"app\"\n\n[dependencies]\nmathlib = \"../mathlib\"  # a path\n"),
            ("app/src/main.hkl", app),
            ("app/report.hkl", report),
            ("mathlib/hkl.toml", "name = \"mathlib\"\n"),
            ("mathlib/lib.hkl", "public int double(copy int n) {\n    return n * 2;\n}\n"),
            ("mathlib/stats.hkl", "public int mean(copy int a, copy int b) {\n    return (a + b) / 2;\n}\n"),
        ];
        let tree = Tree::new("packages", &files);
        // The document is below the root of its package: `report` is found from the root.
        let analysis = tree.check("app/src/main.hkl");
        assert_eq!(messages(&analysis), Vec::<&str>::new());
        let names: Vec<&str> = analysis.imports.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.hkl", "../mathlib/lib.hkl", "../mathlib/stats.hkl"]);
        // A package sees its own dependencies only: `mathlib` cannot import from `app`.
        let stats = "import report;\n\npublic int mean(copy int a, copy int b) {\n    return (a + b) / 2;\n}\n";
        let analysis = analyze(stats, Some(&tree.path("mathlib/stats.hkl")), &OpenFiles::new());
        assert_eq!(messages(&analysis), vec!["cannot find module `report`: there is no file `report.hkl`"]);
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
        // Every file below `examples/`, each taken as the main file of a program.
        fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|e| e == "hkl") {
                    files.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&examples(), &mut files);
        assert!(files.len() >= 12, "{files:?}");
        for path in files {
            let src = std::fs::read_to_string(&path).unwrap();
            let problems = analyze(&src, Some(&path), &OpenFiles::new()).problems;
            // The same messages as `hklc build` prints; the server only drops exact
            // repeats at one place. Errors are exactly those of `hklc check`.
            let (check_errors, all): (Vec<Diag>, Vec<Diag>) = match driver::check_files(&path).1 {
                Err(diags) => (diags.iter().filter(|d| !d.is_warning).cloned().collect(), diags),
                Ok(checked) => {
                    let mut all = checked.warnings.clone();
                    all.extend(driver::emit(&checked).err().unwrap_or_default());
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
