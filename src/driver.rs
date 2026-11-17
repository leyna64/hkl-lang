//! Runs the compiler stages in order.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::ast::{file_index, ItemKind, Mode, Module};
use crate::diag::Diag;
use crate::token::Span;
use crate::typeck::TypeInfo;
use crate::{borrowck, codegen, parser, resolve, typeck};

/// Declarations available to every program.
pub const PRELUDE: &str = include_str!("prelude.hkl");

/// C support code that every program is linked with.
pub const RUNTIME_C: &str = include_str!("runtime.c");

/// The program text for a single source: the user's source followed by the prelude.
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

/// One file of a program.
pub struct SourceFile {
    pub name: String,
    /// The position at which this file starts within the whole program.
    pub start: u32,
    pub text: String,
}

/// The files of a program. Positions run through all files in order.
#[derive(Default)]
pub struct SourceMap {
    pub files: Vec<SourceFile>,
}

impl SourceMap {
    /// Formats a message with the name and source line of the file it points into.
    pub fn render(&self, diag: &Diag) -> String {
        let starts: Vec<u32> = self.files.iter().map(|f| f.start).collect();
        let Some(file) = self.files.get(file_index(&starts, diag.span)) else {
            return format!("error: {}", diag.msg);
        };
        let mut local = diag.clone();
        local.span.start = local.span.start.saturating_sub(file.start);
        local.span.end = local.span.end.saturating_sub(file.start);
        local.render(&file.name, &file.text)
    }

    /// Where the next file starts. One position is left free between files.
    fn next_start(&self) -> u32 {
        self.files.last().map_or(0, |f| f.start + f.text.len() as u32 + 1)
    }
}

/// Checks a parsed program: names first, then types.
fn check_module(module: Module) -> Result<Checked, Vec<Diag>> {
    let (mut diags, block_modes) = resolve::resolve_modes(&module);
    let mut types = TypeInfo::default();
    // Types are only checked once every name is known.
    if diags.iter().all(|d| d.is_warning) {
        let (type_diags, table) = typeck::check_types(&module, &block_modes);
        // Borrows are only checked once every type is right.
        if type_diags.is_empty() {
            diags.extend(borrowck::check(&module, &table, &block_modes));
        }
        diags.extend(type_diags);
        diags.sort_by_key(|d| d.span.start);
        types = table;
    }
    if diags.iter().any(|d| !d.is_warning) {
        return Err(diags);
    }
    Ok(Checked { module, warnings: diags, types, block_modes })
}

/// Parses and checks a program given as one text. `source` must come from
/// `with_prelude`. Everything counts as one file, so nothing is private.
pub fn check(source: &str) -> Result<Checked, Vec<Diag>> {
    check_module(parser::parse(source).map_err(|d| vec![d])?)
}

/// Loads a program from disk: the main file, every file it imports, and the prelude.
///
/// `import a::b;` reads `a/b.hkl`, looked up from the directory of the main file. All
/// files share one set of names; a name is visible in other files only if it is `public`.
pub fn check_files(main: &Path) -> (SourceMap, Result<Checked, Vec<Diag>>) {
    let mut map = SourceMap::default();
    let root = main.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut module = Module { items: Vec::new(), file_starts: Vec::new() };
    let mut loaded: HashSet<String> = HashSet::new();
    // Files still to read, each with the `import` that asked for it.
    let mut queue: Vec<(std::path::PathBuf, String, Option<Span>)> =
        vec![(main.to_path_buf(), main.display().to_string(), None)];
    let mut errors = Vec::new();

    while !queue.is_empty() {
        let (path, name, asked_by) = queue.remove(0);
        let key = std::fs::canonicalize(&path).map_or(name.clone(), |p| p.display().to_string());
        if !loaded.insert(key) {
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                let msg = format!("cannot read `{}`: {e}", path.display());
                errors.push(Diag::new(msg, asked_by.unwrap_or_default()));
                continue;
            }
        };
        let start = map.next_start();
        let parsed = parser::parse_at(&text, start as usize);
        map.files.push(SourceFile { name, start, text });
        module.file_starts.push(start);
        let items = match parsed {
            Ok(file) => file.items,
            Err(diag) => {
                errors.push(diag);
                continue;
            }
        };
        for item in items {
            match &item.kind {
                ItemKind::Import(segments) => {
                    let mut target = root.clone();
                    for segment in segments {
                        target.push(segment);
                    }
                    target.set_extension("hkl");
                    let shown = target.strip_prefix(&root).unwrap_or(&target).display().to_string();
                    if !target.is_file() {
                        errors.push(Diag::new(
                            format!("cannot find module `{}`: there is no file `{shown}`", segments.join("::")),
                            item.span,
                        ));
                    } else {
                        queue.push((target, shown, Some(item.span)));
                    }
                }
                _ => module.items.push(item),
            }
        }
    }

    let start = map.next_start();
    match parser::parse_at(PRELUDE, start as usize) {
        Ok(prelude) => module.items.extend(prelude.items),
        Err(diag) => errors.push(diag),
    }
    map.files.push(SourceFile { name: "<prelude>".to_string(), start, text: PRELUDE.to_string() });
    module.file_starts.push(start);

    if !errors.is_empty() {
        return (map, Err(errors));
    }
    let result = check_module(module);
    (map, result)
}

/// Compiles a checked program to C.
pub fn emit_c(checked: &Checked) -> Result<String, Vec<Diag>> {
    codegen::generate(&checked.module, &checked.types, &checked.block_modes)
}
