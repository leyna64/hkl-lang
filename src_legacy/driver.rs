//! Runs the compiler stages in order, and finds the files a program is made of.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ast::{file_index, FileImport, ImportDecl, ItemKind, Mode, Module};
use crate::diag::Diag;
use crate::link::{self, LinkFile, LinkImport};
use crate::token::Span;
use crate::typeck::TypeInfo;
use crate::{borrowck, codegen, expand, parser, resolve, typeck};

/// The standard library: the name of each module after `std::`, and its source.
/// It is part of the compiler, so a program needs nothing installed beside it.
const STD: &[(&str, &str)] = &[
    ("io", include_str!("../std/io.hkl")),
    ("list", include_str!("../std/list.hkl")),
    ("string", include_str!("../std/string.hkl")),
    ("text", include_str!("../std/text.hkl")),
    ("fs", include_str!("../std/fs.hkl")),
    ("env", include_str!("../std/env.hkl")),
    ("process", include_str!("../std/process.hkl")),
    ("map", include_str!("../std/map.hkl")),
    ("math", include_str!("../std/math.hkl")),
    ("time", include_str!("../std/time.hkl")),
    ("sync", include_str!("../std/sync.hkl")),
];

/// What belongs to the language itself: the interfaces behind `==` and `<`, the error
/// type behind `T!`, the methods of `str`. Every file sees it; it is not a module.
pub const BUILTIN: &str = include_str!("../std/builtin.hkl");

/// How the built-in declarations are told apart from the modules of a program.
pub const BUILTIN_KEY: &str = "builtin";

/// The name of the file that describes a package.
pub const MANIFEST: &str = "hkl.toml";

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
    /// What the packages of the program ask to be linked with it.
    pub link: Link,
}

/// What `[link]` in `hkl.toml` asks for: C code that becomes part of the program.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Link {
    /// Libraries to link with: `libraries = ["sqlite3"]`.
    pub libraries: Vec<String>,
    /// C files that are compiled together with the program: `sources = ["native/glue.c"]`.
    pub sources: Vec<PathBuf>,
    /// Directories in which libraries are looked for: `search = ["libs"]`.
    pub search: Vec<PathBuf>,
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

/// Checks a parsed program: names first, then types, then borrows.
fn check_module(mut module: Module) -> Result<Checked, Vec<Diag>> {
    let (mut diags, block_modes) = resolve::resolve_modes(&module);
    // With every name known, constants and type aliases are put in where they are used.
    if diags.iter().all(|d| d.is_warning) {
        diags.extend(expand::expand(&mut module));
    }
    let mut types = TypeInfo::default();
    // Types are only checked once every name is known.
    if diags.iter().all(|d| d.is_warning) {
        let (type_diags, table) = typeck::check_types(&module, &block_modes);
        // Borrows are only checked once every type is right.
        if type_diags.is_empty() {
            diags.extend(borrowck::check(&module, &table, &block_modes));
        }
        diags.extend(type_diags);
        // A message about code that `extend ... auto;` wrote is shown at the `extend`.
        expand::relocate(&module, &mut diags);
        diags.sort_by_key(|d| d.span.start);
        types = table;
    }
    if diags.iter().any(|d| !d.is_warning) {
        return Err(diags);
    }
    Ok(Checked { module, warnings: diags, types, block_modes })
}

/// Checks a program given as one text. It can import the standard library.
pub fn check(source: &str) -> Result<Checked, Vec<Diag>> {
    check_text("main.hkl", source).1
}

/// Loads a program from disk: the main file, every module it imports, and the built-in declarations.
pub fn check_files(main: &Path) -> (SourceMap, Result<Checked, Vec<Diag>>) {
    let name = main.display().to_string();
    let dir = main.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    match std::fs::read_to_string(main) {
        Ok(text) => load(name, text, package_root(dir), dir.to_path_buf()),
        Err(e) => {
            let diag = Diag::new(format!("cannot read `{name}`: {e}"), Span::default());
            (SourceMap::default(), Err(vec![diag]))
        }
    }
}

/// Checks a program whose main file is given as text. It can import the standard
/// library, and modules from the current directory.
pub fn check_text(name: &str, text: &str) -> (SourceMap, Result<Checked, Vec<Diag>>) {
    // `HKL_SAVE_PROGRAMS=dir` keeps a copy of every program that is checked this way.
    // The tests of the compiler written in hkl get their programs from there.
    if let Ok(dir) = std::env::var("HKL_SAVE_PROGRAMS") {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(Path::new(&dir).join(format!("{:016x}.hkl", hasher.finish())), text);
    }
    load(name.to_string(), text.to_string(), PathBuf::from("."), PathBuf::from("."))
}

/// The directory of the package a file belongs to: the nearest one, going up from the
/// file, that holds an `hkl.toml`. Without one, the file's own directory.
fn package_root(dir: &Path) -> PathBuf {
    let mut current = Some(dir);
    while let Some(candidate) = current {
        if candidate.join(MANIFEST).is_file() {
            return candidate.to_path_buf();
        }
        current = candidate.parent();
    }
    dir.to_path_buf()
}

/// A package: a directory of modules, and the other packages it may import from.
struct Package {
    root: PathBuf,
    /// The packages named under `[dependencies]` in `hkl.toml`, by name.
    dependencies: HashMap<String, PathBuf>,
    link: Link,
}

impl Package {
    fn open(root: PathBuf) -> Package {
        let mut dependencies = HashMap::new();
        let mut link = Link::default();
        if let Ok(text) = std::fs::read_to_string(root.join(MANIFEST)) {
            let mut section = String::new();
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or("").trim();
                if line.starts_with('[') && !line.contains('=') {
                    section = line.to_string();
                    continue;
                }
                let Some((name, value)) = line.split_once('=') else { continue };
                if section == "[link]" {
                    // `key = ["a", "b"]`: every text between quotes is one entry.
                    let entries: Vec<&str> = value.split('"').skip(1).step_by(2).collect();
                    match name.trim() {
                        "libraries" => link.libraries.extend(entries.iter().map(|e| e.to_string())),
                        "sources" => link.sources.extend(entries.iter().map(|e| root.join(e))),
                        "search" => link.search.extend(entries.iter().map(|e| root.join(e))),
                        _ => {}
                    }
                    continue;
                }
                if section != "[dependencies]" {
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
        Package { root, dependencies, link }
    }
}

/// Where the text of a module comes from.
enum Source {
    Text(String),
    Disk(PathBuf),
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

fn load(main_name: String, main_text: String, root: PathBuf, main_dir: PathBuf) -> (SourceMap, Result<Checked, Vec<Diag>>) {
    let (map, module) = load_module(main_name, main_text, root, main_dir);
    (map, module.and_then(check_module))
}

/// Reads a program from disk and puts its files together into one module, without
/// checking it.
pub fn link_files(main: &Path) -> (SourceMap, Result<Module, Vec<Diag>>) {
    let name = main.display().to_string();
    let dir = main.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    match std::fs::read_to_string(main) {
        Ok(text) => load_module(name, text, package_root(dir), dir.to_path_buf()),
        Err(e) => {
            let diag = Diag::new(format!("cannot read `{name}`: {e}"), Span::default());
            (SourceMap::default(), Err(vec![diag]))
        }
    }
}

/// Reads the main file's modules, parses them all and links them into one module.
/// `main_dir` is the directory of the main file: `embed` in it looks for its files there.
fn load_module(main_name: String, main_text: String, root: PathBuf, main_dir: PathBuf) -> (SourceMap, Result<Module, Vec<Diag>>) {
    let mut map = SourceMap::default();
    let mut errors = Vec::new();
    let mut packages = vec![Package::open(root.clone())];
    let mut indices: HashMap<String, usize> = HashMap::new();
    let mut files: Vec<LinkFile> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    // For every file, its imports, each with the key of the module it names.
    let mut wanted: Vec<Vec<(ImportDecl, String, Span)>> = Vec::new();

    let builtin = Pending {
        key: BUILTIN_KEY.to_string(),
        name: "std/builtin.hkl".to_string(),
        source: Source::Text(BUILTIN.to_string()),
        package: None,
    };
    let main = Pending { key: "main".to_string(), name: main_name, source: Source::Text(main_text), package: Some(0) };
    let mut queue = vec![main, builtin];

    while !queue.is_empty() {
        let pending = queue.remove(0);
        if indices.contains_key(&pending.key) {
            continue;
        }
        // Where `embed` in this file looks for its files. The standard library is not
        // read from disk, so it has no such place.
        let dir: Option<PathBuf> = match &pending.source {
            Source::Disk(path) => path.parent().map(Path::to_path_buf),
            Source::Text(_) if pending.package.is_some() => Some(main_dir.clone()),
            Source::Text(_) => None,
        };
        let text = match pending.source {
            Source::Text(text) => text,
            Source::Disk(path) => match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    errors.push(Diag::new(format!("cannot read `{}`: {e}", path.display()), Span::default()));
                    continue;
                }
            },
        };
        let start = map.next_start();
        let (parsed, syntax_errors) = parser::parse_all_in(&text, start as usize, dir.as_deref());
        errors.extend(syntax_errors);
        map.files.push(SourceFile { name: pending.name.clone(), start, text });
        indices.insert(pending.key, files.len());
        names.push(pending.name);

        let mut file = LinkFile { items: Vec::new(), imports: Vec::new() };
        let mut imports = Vec::new();
        for item in parsed.items {
            let ItemKind::Import(import) = &item.kind else {
                file.items.push(item);
                continue;
            };
            match find_module(&import.path, pending.package, &mut packages, &root) {
                Ok(found) => {
                    imports.push((import.clone(), found.key.clone(), item.span));
                    queue.push(found);
                }
                Err(msg) => errors.push(Diag::new(msg, item.span)),
            }
        }
        files.push(file);
        wanted.push(imports);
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
    if !errors.is_empty() {
        return (map, Err(errors));
    }

    // Everything the packages of the program want linked, the main package first.
    for package in &packages {
        for library in &package.link.libraries {
            if !map.link.libraries.contains(library) {
                map.link.libraries.push(library.clone());
            }
        }
        map.link.sources.extend(package.link.sources.iter().cloned());
        map.link.search.extend(package.link.search.iter().cloned());
    }
    let builtin_file = indices.get(BUILTIN_KEY).copied();
    let link_errors = link::link(&mut files, builtin_file);
    if !link_errors.is_empty() {
        return (map, Err(link_errors));
    }

    let mut module = Module {
        items: Vec::new(),
        file_starts: map.files.iter().map(|f| f.start).collect(),
        file_imports: Vec::new(),
        file_names: names,
        builtin_file,
        written: Vec::new(),
    };
    for file in files {
        module.file_imports.push(file.imports.iter().map(|i| FileImport { file: i.target, names: i.names.clone() }).collect());
        module.items.extend(file.items);
    }
    (map, Ok(module))
}

/// Finds the module that `import a::b::c;` names, for a file of `package`.
///
/// - `std::...` is the standard library.
/// - If `a` is a dependency of the package, the rest is looked up in that package.
///   `import a;` alone is the dependency's `lib.hkl`.
/// - Otherwise the path is looked up from the root of the package itself.
fn find_module(segments: &[String], package: Option<usize>, packages: &mut Vec<Package>, main_root: &Path) -> Result<Pending, String> {
    let written = segments.join("::");
    if segments[0] == "std" {
        let wanted = segments[1..].join("/");
        return match STD.iter().find(|(name, _)| *name == wanted) {
            Some((name, text)) if !name.is_empty() => Ok(Pending {
                key: format!("std:{name}"),
                name: format!("std/{name}.hkl"),
                source: Source::Text(text.to_string()),
                package: None,
            }),
            _ => {
                let known: Vec<String> = STD.iter().map(|(n, _)| format!("`std::{n}`")).collect();
                Err(format!("cannot find module `{written}`: the standard library has {}", known.join(", ")))
            }
        };
    }
    let Some(package) = package else {
        return Err(format!("cannot find module `{written}`: the standard library can only import from `std`"));
    };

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
    let mut path = packages[owner].root.clone();
    if rest.is_empty() {
        path.push("lib");
    }
    for segment in rest {
        path.push(segment);
    }
    path.set_extension("hkl");

    let shown = path.strip_prefix(main_root).unwrap_or(&path).display().to_string().replace('\\', "/");
    if !path.is_file() {
        return Err(format!("cannot find module `{written}`: there is no file `{shown}`"));
    }
    let key = std::fs::canonicalize(&path).map_or(shown.clone(), |p| p.display().to_string());
    Ok(Pending { key, name: shown, source: Source::Disk(path), package: Some(owner) })
}

/// Compiles a checked program to C.
/// The files of a program as a debugger needs them: the full path of each, and where
/// its lines start.
pub fn debug_files(map: &SourceMap) -> Vec<codegen::DebugFile> {
    map
        .files
        .iter()
        .map(|file| {
            // The full path, so the debugger finds the file wherever it is started.
            let path = std::fs::canonicalize(&file.name).map_or(file.name.clone(), |p| p.display().to_string());
            let path = path.trim_start_matches(r"\\?\").replace('\\', "/");
            let mut line_starts = vec![file.start];
            line_starts.extend(file.text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| file.start + i as u32 + 1));
            codegen::DebugFile { start: file.start, path, line_starts }
        })
        .collect()
}

/// Generates LLVM IR for a checked program.
pub fn emit_llvm(checked: &Checked, options: codegen::Options) -> Result<String, Vec<Diag>> {
    codegen::generate_with(&checked.module, &checked.types, &checked.block_modes, options)
}

/// The program that turns the generated code into an executable: `clang`, or what
/// `HKL_CC` names, for example `zig cc`.
pub fn compiler() -> std::process::Command {
    let named = std::env::var("HKL_CC").unwrap_or_default();
    let mut words = named.split_whitespace();
    let mut command = std::process::Command::new(words.next().unwrap_or("clang"));
    command.args(words);
    command
}

/// Generates LLVM IR the way a plain build does: checks in, no debugger, only what
/// `main` reaches, pointers written the way the clang on this machine reads them.
pub fn emit(checked: &Checked) -> Result<String, Vec<Diag>> {
    emit_llvm(checked, codegen::Options { opaque_pointers: opaque_pointers(), everything: false, ..codegen::Options::default() })
}

/// Whether the clang on this machine wants pointers written as `ptr` (LLVM 15 and
/// later) or as `i8*`. Without a clang to ask, the newer form is assumed.
pub fn opaque_pointers() -> bool {
    // `HKL_LLVM_POINTERS=opaque` or `=typed` decides without asking.
    match std::env::var("HKL_LLVM_POINTERS").as_deref() {
        Ok("opaque") => return true,
        Ok("typed") => return false,
        _ => {}
    }
    let Ok(output) = compiler().arg("--version").output() else { return true };
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let version = text.split("version ").nth(1).and_then(|rest| rest.split('.').next()).and_then(|major| major.trim().parse::<u32>().ok());
    version.is_none_or(|major| major >= 15)
}
