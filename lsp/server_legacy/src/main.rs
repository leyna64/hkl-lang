//! Language server for hkl. Speaks the Language Server Protocol over stdin/stdout.
//!
//! - `analysis.rs` runs the compiler's front end: errors, warnings, expression types, outline.
//! - `scan.rs` works from tokens alone: colours, go-to-definition, completion.
//! - `text.rs` converts positions.

mod analysis;
mod scan;
mod text;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use hklc::token::{Kw, PrimTy, Tok};
use serde_json::{Value, json};

use analysis::{Analysis, OpenFiles, Symbol};
use scan::{Decl, Kind, Scan};
use text::LineIndex;

/// A module the document imports itself, as far as the editor features need it. The
/// modules those import are not listed: a file only sees what it imports directly.
struct ImportedDoc {
    /// `None` for a module of the standard library: it is part of the compiler and
    /// has no file to open.
    uri: Option<String>,
    /// How messages name the module: `geometry/shapes.hkl`, `std/text.hkl`.
    name: String,
    text: String,
    index: LineIndex,
    scan: Scan,
    /// The `import` statement of the document that names this module.
    statement: (usize, usize),
}

struct Doc {
    text: String,
    version: Value,
    index: LineIndex,
    /// Where the document is on disk; `None` for one that was never saved.
    path: Option<PathBuf>,
    /// The check of exactly this `text`; `None` after an edit until it is checked again.
    analysis: Option<Analysis>,
    scan: Option<Scan>,
    /// The outline and the imports from the last time the document parsed.
    outline: Vec<Symbol>,
    imports: Vec<ImportedDoc>,
}

impl Doc {
    fn new(uri: &str, text: String, version: Value) -> Doc {
        let index = LineIndex::new(&text);
        Doc { text, version, index, path: uri_to_path(uri), analysis: None, scan: None, outline: Vec::new(), imports: Vec::new() }
    }

    fn range(&self, start: usize, end: usize) -> Value {
        range(&self.index, &self.text, start, end)
    }

    /// The byte offset of the `position` in a request's parameters.
    fn offset(&self, params: &Value) -> usize {
        let position = &params["position"];
        let line = position["line"].as_u64().unwrap_or(0) as u32;
        let character = position["character"].as_u64().unwrap_or(0) as u32;
        self.index.offset(&self.text, line, character)
    }

    /// The results of `Server::check`, which runs before every request handler.
    fn checked(&self) -> (&Analysis, &Scan) {
        (self.analysis.as_ref().expect("the document is checked"), self.scan.as_ref().expect("the document is scanned"))
    }

    /// Every declaration the document can see: its own first, then those of the files
    /// it imports, then the built-in ones.
    fn visible_decls(&self) -> impl Iterator<Item = &Decl> {
        let (_, scan) = self.checked();
        let imported = self.imports.iter().flat_map(|file| &file.scan.decls);
        scan.decls.iter().chain(imported).chain(&scan::builtin().decls)
    }
}

fn range(index: &LineIndex, text: &str, start: usize, end: usize) -> Value {
    let (start_line, start_col) = index.position(text, start);
    let (end_line, end_col) = index.position(text, end);
    json!({
        "start": { "line": start_line, "character": start_col },
        "end": { "line": end_line, "character": end_col },
    })
}

// ----- file URIs -----

/// The path of a `file:` URI: `file:///c%3A/code/main.hkl` is `c:\code\main.hkl`.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut raw = rest.bytes();
    while let Some(b) = raw.next() {
        if b != b'%' {
            bytes.push(b);
            continue;
        }
        let hex = [raw.next()?, raw.next()?];
        bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
    }
    let path = String::from_utf8(bytes).ok()?;
    if cfg!(windows) {
        // `/c:/code` names the drive after the first slash.
        let drive = path.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) && path.as_bytes().get(2) == Some(&b':');
        return Some(PathBuf::from(path[drive as usize..].replace('/', "\\")));
    }
    Some(PathBuf::from(path))
}

fn path_to_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

struct Server {
    out: io::Stdout,
    docs: HashMap<String, Doc>,
    /// Documents edited since their problems were last published.
    dirty: BTreeSet<String>,
    shutting_down: bool,
}

// ----- transport -----

/// Reads one `Content-Length` framed message. `None` at the end of the input.
fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    // A message that is not JSON is skipped rather than ending the session.
    Some(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

impl Server {
    fn send(&mut self, message: Value) {
        let body = message.to_string();
        let mut out = self.out.lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = out.flush();
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn reply_error(&mut self, id: Value, code: i64, message: &str) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }));
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    // ----- checking -----

    /// Checks a document, unless its text has been checked already.
    fn check(&mut self, uri: &str) {
        if self.docs.get(uri).is_none_or(|doc| doc.analysis.is_some()) {
            return;
        }
        // Imported files are read from the editor when they are open there.
        let mut open = OpenFiles::new();
        let mut open_uris: HashMap<String, &str> = HashMap::new();
        for (uri, doc) in &self.docs {
            if let Some(path) = &doc.path {
                open.insert(analysis::path_key(path), doc.text.clone());
                open_uris.insert(analysis::path_key(path), uri);
            }
        }
        let doc = &self.docs[uri];
        let analysis = analysis::analyze_guarded(&doc.text, doc.path.as_deref(), open);
        // While the syntax is broken, the last outline and imports stay.
        let parsed = analysis.symbols.as_ref().map(|symbols| {
            let imports: Vec<ImportedDoc> = analysis
                .imports
                .iter()
                .filter(|file| file.direct)
                .map(|file| ImportedDoc {
                    // An open file keeps the URI the editor knows it by.
                    uri: file.path.as_ref().map(|path| {
                        open_uris.get(&analysis::path_key(path)).map_or_else(|| path_to_uri(path), |uri| uri.to_string())
                    }),
                    name: file.name.clone(),
                    text: file.text.clone(),
                    index: LineIndex::new(&file.text),
                    scan: scan::scan(&file.text, &[]),
                    statement: file.via,
                })
                .collect();
            (symbols.clone(), imports)
        });

        let doc = self.docs.get_mut(uri).unwrap();
        if let Some((outline, imports)) = parsed {
            (doc.outline, doc.imports) = (outline, imports);
        }
        let imported: Vec<&Scan> = doc.imports.iter().map(|file| &file.scan).collect();
        doc.scan = Some(scan::scan(&doc.text, &imported));
        doc.analysis = Some(analysis);
    }

    /// An edit to one file can change what is right in the files that import it, so
    /// every open document is checked again.
    fn invalidate_all(&mut self) {
        for (uri, doc) in &mut self.docs {
            doc.analysis = None;
            doc.scan = None;
            self.dirty.insert(uri.clone());
        }
    }

    /// Checks every edited document and publishes its errors and warnings.
    fn publish_dirty(&mut self) {
        for uri in std::mem::take(&mut self.dirty) {
            self.check(&uri);
            let Some(doc) = self.docs.get(&uri) else { continue };
            let diagnostics: Vec<Value> = doc
                .analysis
                .iter()
                .flat_map(|a| &a.problems)
                .map(|p| {
                    json!({
                        "range": doc.range(p.start, p.end),
                        "severity": if p.warning { 2 } else { 1 },
                        "source": "hkl",
                        "message": p.message,
                    })
                })
                .collect();
            let params = json!({ "uri": uri, "version": doc.version, "diagnostics": diagnostics });
            self.notify("textDocument/publishDiagnostics", params);
        }
    }

    // ----- messages -----

    fn handle(&mut self, message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_string();
        let params = &message["params"];
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            self.notification(&method, params, uri);
            return;
        };
        if method.is_empty() {
            return; // A response to a request of ours; the server sends none that need one.
        }

        let result = match method.as_str() {
            "initialize" => capabilities(),
            "shutdown" => {
                self.shutting_down = true;
                Value::Null
            }
            "textDocument/semanticTokens/full" => self.with_doc(&uri, semantic_tokens),
            "textDocument/hover" => self.with_doc(&uri, |doc| hover(doc, params)),
            "textDocument/definition" => self.with_doc(&uri, |doc| definition(doc, params, &uri)),
            "textDocument/documentSymbol" => self.with_doc(&uri, document_symbols),
            "textDocument/completion" => self.with_doc(&uri, |doc| completion(doc, params)),
            _ => {
                self.reply_error(id, -32601, &format!("hkl-lsp does not handle `{method}`"));
                return;
            }
        };
        self.reply(id, result);
    }

    /// Answers a request about a document, which is checked first if it was edited.
    fn with_doc(&mut self, uri: &str, f: impl FnOnce(&Doc) -> Value) -> Value {
        self.check(uri);
        self.docs.get(uri).map_or(Value::Null, f)
    }

    fn notification(&mut self, method: &str, params: &Value, uri: String) {
        match method {
            "textDocument/didOpen" => {
                let document = &params["textDocument"];
                let text = document["text"].as_str().unwrap_or("").to_string();
                self.docs.insert(uri.clone(), Doc::new(&uri, text, document["version"].clone()));
                self.invalidate_all();
            }
            "textDocument/didChange" => {
                // The server asks for full-document sync, so the last change is the whole text.
                let text = params["contentChanges"].as_array().and_then(|changes| changes.last()).and_then(|c| c["text"].as_str());
                if let Some(text) = text {
                    let mut doc = Doc::new(&uri, text.to_string(), params["textDocument"]["version"].clone());
                    if let Some(old) = self.docs.remove(&uri) {
                        (doc.outline, doc.imports) = (old.outline, old.imports);
                    }
                    self.docs.insert(uri, doc);
                    self.invalidate_all();
                }
            }
            "textDocument/didClose" => {
                // The other documents see the file as it is on disk again.
                self.docs.remove(&uri);
                self.dirty.remove(&uri);
                self.invalidate_all();
                self.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "diagnostics": [] }));
            }
            _ => {}
        }
    }
}

fn capabilities() -> Value {
    json!({
        "capabilities": {
            "textDocumentSync": { "openClose": true, "change": 1 },
            "hoverProvider": true,
            "definitionProvider": true,
            "documentSymbolProvider": true,
            "completionProvider": { "triggerCharacters": [".", ":"] },
            "semanticTokensProvider": {
                "legend": { "tokenTypes": scan::TOKEN_TYPES, "tokenModifiers": scan::TOKEN_MODIFIERS },
                "full": true,
                "range": false,
            },
        },
        "serverInfo": { "name": "hkl-lsp", "version": env!("CARGO_PKG_VERSION") },
    })
}

// ----- requests -----

fn semantic_tokens(doc: &Doc) -> Value {
    let (_, scan) = doc.checked();
    let mut data: Vec<u32> = Vec::with_capacity(scan.highlights.len() * 5);
    let (mut last_line, mut last_col) = (0, 0);
    for h in &scan.highlights {
        let (line, col) = doc.index.position(&doc.text, h.start);
        // Highlighted tokens are names, keywords and numbers: ASCII, on one line.
        let length = (h.end - h.start) as u32;
        let delta_line = line - last_line;
        let delta_col = if delta_line == 0 { col - last_col } else { col };
        data.extend([delta_line, delta_col, length, h.kind as u32, h.mods]);
        (last_line, last_col) = (line, col);
    }
    json!({ "data": data })
}

fn hover(doc: &Doc, params: &Value) -> Value {
    let offset = doc.offset(params);
    let (analysis, scan) = doc.checked();
    let Some((_, token)) = scan.token_at(offset) else { return Value::Null };
    let (start, end) = (token.span.start as usize, token.span.end as usize);

    let mut lines: Vec<String> = Vec::new();
    // The innermost typed expression around the token: for `point` in `point.x` that is
    // `point`, not the whole member access.
    let typed = analysis.types.iter().filter(|t| t.start <= start && end <= t.end).min_by_key(|t| t.end - t.start);
    if let Some(typed) = typed {
        let source = &doc.text[typed.start..typed.end];
        let label = if source.len() <= 60 && !source.contains('\n') { format!("{source}: ") } else { String::new() };
        lines.push(format!("```hkl\n{label}{}\n```", typed.ty));
    }
    if let Some(note) = keyword_note(&token.tok) {
        lines.push(note.to_string());
    }
    // A declaration says more than a bare type: the document's own, else an imported
    // file's, else the built-in ones.
    if let Some(name) = scan.name_at(offset) {
        let own = scan.find(&name, Some(offset)).into_iter().map(|d| (d, doc.text.as_str(), None));
        let imported = doc
            .imports
            .iter()
            .flat_map(|file| file.scan.find(&name, None).into_iter().map(|d| (d, file.text.as_str(), Some(file.name.as_str()))));
        let library = scan::builtin().find(&name, None).into_iter().map(|d| (d, hklc::driver::BUILTIN, None));
        let mut seen = HashSet::new();
        for (decl, source, module) in own.chain(imported).chain(library) {
            if matches!(decl.kind, Kind::Parameter | Kind::TypeParameter) {
                continue;
            }
            let line = declaration_line(source, decl.start);
            if seen.insert(line.clone()) && seen.len() <= 4 {
                let from = module.map_or(String::new(), |module| format!("\n\nfrom `{module}`"));
                lines.push(format!("```hkl\n{line}\n```{from}"));
            }
        }
    }
    if lines.is_empty() {
        return Value::Null;
    }
    json!({
        "contents": { "kind": "markdown", "value": lines.join("\n\n") },
        "range": doc.range(start, end),
    })
}

/// The source line a declaration stands on, without the opening `{`.
fn declaration_line(source: &str, at: usize) -> String {
    let line_start = source[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[at..].find('\n').map_or(source.len(), |i| at + i);
    source[line_start..line_end].trim().trim_end_matches('{').trim_end().to_string()
}

fn keyword_note(tok: &Tok) -> Option<&'static str> {
    let Tok::Kw(kw) = tok else { return None };
    Some(match kw {
        Kw::Copy => "`copy`: a shallow copy; the caller keeps the original. Only for types that own no resource.",
        Kw::Deep => "`deep`: a deep copy. The type must implement `Deepcopy`.",
        Kw::Ref => "`ref`: a shared read-only reference.",
        Kw::Borrow => "`borrow`: an exclusive mutable reference. The variable must be `mut`.",
        Kw::Move => "`move`: ownership transfers; the caller cannot use the value afterwards.",
        Kw::Mode => "`mode M { }` or `mode M (a, b) { }`: gives variables written without a mode the mode `M` inside the block.",
        Kw::Mut => "`mut`: makes a variable changeable. Variables are immutable by default.",
        Kw::New => "`new T(args)`: calls the constructor of `T`. It has nothing to do with allocation.",
        Kw::Heap => "`heap`: guaranteed heap allocation; the value is an owning `heap<T>`.",
        Kw::Stack => "`stack`: guaranteed stack allocation; a compile error if impossible.",
        Kw::Dynamic => "`dynamic<...>`: the compiler generates one specialised copy of the code per enum variant.",
        Kw::Function => "`function<Result(mode Type, ...)>`: a function as a value. There are no closures.",
        Kw::Import => "`import a::b;` reads `a/b.hkl` from the root of the package, `import std::text;` a module of the standard library. A file sees the `public` names of the modules it imports itself.",
        Kw::Public => "`public`: visible in the files that import this one. Everything else is private to its file.",
        Kw::Failable => "`failable<T>`, written `T?`: a `T` or nothing.",
        Kw::Errorable => "`errorable<T, E>`, written `T!E` (`T!` for the built-in `Error`): a `T` or an error.",
        Kw::Extend => "`extend T { }` adds methods to `T`; `extend T with I { }` implements the interface `I` for it.",
        Kw::Auto => "`auto`: asks the compiler to generate the implementation of the interface.",
        Kw::Switch | Kw::By => "`switch by value { ... }`: must be exhaustive. `default => ...` is the catch-all arm.",
        Kw::Unsafe => "`unsafe { }`: allows raw pointer use and calls to `extern` functions.",
        Kw::NoneValue => "`none`: the empty value of a `T?`.",
        _ => return None,
    })
}

fn definition(doc: &Doc, params: &Value, uri: &str) -> Value {
    let offset = doc.offset(params);
    let (_, scan) = doc.checked();
    // On an `import`, the file it names.
    let named = doc.imports.iter().find(|file| file.statement.0 <= offset && offset <= file.statement.1);
    if let Some(file) = named {
        return match &file.uri {
            Some(uri) => json!([{ "uri": uri, "range": range(&file.index, &file.text, 0, 0) }]),
            None => Value::Null,
        };
    }
    let Some(name) = scan.name_at(offset) else { return Value::Null };
    let mut locations: Vec<Value> =
        scan.find(&name, Some(offset)).iter().map(|d| json!({ "uri": uri, "range": doc.range(d.start, d.end) })).collect();
    // What the document does not declare itself may come from a file it imports.
    if locations.is_empty() {
        for file in &doc.imports {
            let Some(uri) = &file.uri else { continue };
            let found = file.scan.find(&name, None);
            locations.extend(found.iter().map(|d| json!({ "uri": uri, "range": range(&file.index, &file.text, d.start, d.end) })));
        }
    }
    if locations.is_empty() { Value::Null } else { Value::Array(locations) }
}

fn document_symbols(doc: &Doc) -> Value {
    fn convert(doc: &Doc, symbol: &Symbol) -> Value {
        // After an edit that broke the syntax the outline is the last good one, and
        // its positions may lie past the end of the shorter text.
        let end = symbol.end.min(doc.text.len());
        let range = doc.range(symbol.start.min(end), end);
        json!({
            "name": if symbol.name.is_empty() { "?" } else { symbol.name.as_str() },
            "detail": symbol.detail,
            "kind": symbol.kind,
            "range": range,
            "selectionRange": range,
            "children": symbol.children.iter().map(|child| convert(doc, child)).collect::<Vec<_>>(),
        })
    }
    Value::Array(doc.outline.iter().map(|symbol| convert(doc, symbol)).collect())
}

const COMPLETE_METHOD: u32 = 2;
const COMPLETE_FUNCTION: u32 = 3;
const COMPLETE_FIELD: u32 = 5;
const COMPLETE_VARIABLE: u32 = 6;
const COMPLETE_INTERFACE: u32 = 8;
const COMPLETE_ENUM: u32 = 13;
const COMPLETE_KEYWORD: u32 = 14;
const COMPLETE_ENUM_MEMBER: u32 = 20;
const COMPLETE_STRUCT: u32 = 22;
const COMPLETE_TYPE_PARAMETER: u32 = 25;

fn completion_kind(kind: Kind) -> u32 {
    match kind {
        Kind::Function => COMPLETE_FUNCTION,
        Kind::Method => COMPLETE_METHOD,
        Kind::Property => COMPLETE_FIELD,
        Kind::Struct | Kind::Type => COMPLETE_STRUCT,
        Kind::Enum => COMPLETE_ENUM,
        Kind::Interface => COMPLETE_INTERFACE,
        Kind::EnumMember => COMPLETE_ENUM_MEMBER,
        Kind::TypeParameter => COMPLETE_TYPE_PARAMETER,
        Kind::Keyword => COMPLETE_KEYWORD,
        Kind::Variable | Kind::Parameter | Kind::Number | Kind::Namespace => COMPLETE_VARIABLE,
    }
}

const KEYWORDS: &[Kw] = &[
    Kw::Type, Kw::Enum, Kw::Interface, Kw::Extend, Kw::With, Kw::Auto, Kw::Mut, Kw::Mode, Kw::New, Kw::Return,
    Kw::Switch, Kw::By, Kw::Default, Kw::If, Kw::Else, Kw::While, Kw::For, Kw::In, Kw::Break, Kw::Continue,
    Kw::Copy, Kw::Deep, Kw::Ref, Kw::Borrow, Kw::Move, Kw::Dynamic, Kw::Function, Kw::Failable, Kw::Errorable, Kw::Heap,
    Kw::Stack, Kw::Ptr, Kw::Import, Kw::Public, Kw::Unsafe, Kw::Extern, Kw::As, Kw::True, Kw::False,
    Kw::NoneValue, Kw::SelfValue, Kw::Const, Kw::Format, Kw::Embed, Kw::Routine, Kw::Invoke, Kw::Group, Kw::Live,
    Kw::Wait, Kw::Cancel,
];

const PRIMITIVES: &[PrimTy] = &[
    PrimTy::Int, PrimTy::Int8, PrimTy::Int16, PrimTy::Int32, PrimTy::Int64, PrimTy::Uint8, PrimTy::Uint16,
    PrimTy::Uint32, PrimTy::Uint64, PrimTy::Float, PrimTy::Float16, PrimTy::Float32, PrimTy::Float64,
    PrimTy::Bool, PrimTy::Char, PrimTy::Void, PrimTy::Str,
];

fn completion(doc: &Doc, params: &Value) -> Value {
    let offset = doc.offset(params);
    let (_, scan) = doc.checked();

    // What stands before the word being typed decides what fits.
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    let bytes = doc.text.as_bytes();
    let word_start = offset - bytes[..offset].iter().rev().take_while(|b| is_word(b)).count();
    let before = &doc.text[..word_start];
    let all_decls = || doc.visible_decls();

    let mut items: Vec<(String, u32, String)> = Vec::new();
    if before.ends_with("::") {
        // `Shape::` offers the variants and methods of `Shape`.
        let owner_end = before.len() - 2;
        let owner_start = owner_end - bytes[..owner_end].iter().rev().take_while(|b| is_word(b)).count();
        let owner = &doc.text[owner_start..owner_end];
        for decl in all_decls().filter(|d| d.container.as_deref() == Some(owner) && d.kind != Kind::Property) {
            items.push((decl.name.clone(), completion_kind(decl.kind), owner.to_string()));
        }
    } else if before.ends_with('.') && !before.ends_with("..") {
        // The type of the receiver is not known here, so every field and method is offered.
        for decl in all_decls().filter(|d| matches!(d.kind, Kind::Method | Kind::Property)) {
            items.push((decl.name.clone(), completion_kind(decl.kind), decl.container.clone().unwrap_or_default()));
        }
    } else {
        for decl in all_decls() {
            if matches!(decl.kind, Kind::Function | Kind::Struct | Kind::Enum | Kind::Interface | Kind::TypeParameter) {
                items.push((decl.name.clone(), completion_kind(decl.kind), String::new()));
            }
        }
        // Parameters and local variables: every plain name the file mentions.
        for token in &scan.tokens {
            let here = token.span.start as usize <= offset && offset <= token.span.end as usize;
            if let (Tok::Ident(name), false) = (&token.tok, here) {
                items.push((name.clone(), COMPLETE_VARIABLE, String::new()));
            }
        }
        items.extend(KEYWORDS.iter().map(|kw| (kw.as_str().to_string(), COMPLETE_KEYWORD, String::new())));
        items.extend(PRIMITIVES.iter().map(|prim| (prim.as_str().to_string(), COMPLETE_KEYWORD, String::new())));
    }

    // The first entry for a name wins: a declaration before a plain mention.
    let mut seen = HashSet::new();
    let items: Vec<Value> = items
        .into_iter()
        .filter(|(name, _, _)| seen.insert(name.clone()))
        .map(|(name, kind, detail)| json!({ "label": name, "kind": kind, "detail": detail }))
        .collect();
    json!({ "isIncomplete": false, "items": items })
}

// ----- main loop -----

fn main() {
    if std::env::args().any(|arg| arg == "--version") {
        println!("hkl-lsp {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // Messages are read on their own thread so that the loop below can see whether
    // more are waiting.
    let (tx, incoming): (_, Receiver<Value>) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(io::stdin());
        while let Some(message) = read_message(&mut input) {
            if tx.send(message).is_err() {
                break;
            }
        }
    });

    let mut server = Server { out: io::stdout(), docs: HashMap::new(), dirty: BTreeSet::new(), shutting_down: false };
    loop {
        // While typing, edits arrive faster than they need checking. Edited documents
        // are checked once the queue is empty, so only the newest text is.
        let message = match incoming.try_recv() {
            Ok(message) => message,
            Err(TryRecvError::Empty) => {
                server.publish_dirty();
                match incoming.recv() {
                    Ok(message) => message,
                    Err(_) => break,
                }
            }
            Err(TryRecvError::Disconnected) => break,
        };
        if message["method"] == "exit" {
            std::process::exit(if server.shutting_down { 0 } else { 1 });
        }
        server.handle(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_framed_by_content_length() {
        let body = r#"{"jsonrpc":"2.0","method":"exit"}"#;
        let raw = format!("Content-Length: {}\r\nContent-Type: x\r\n\r\n{body}Content-Length: 2\r\n\r\n{{}}", body.len());
        let mut input = raw.as_bytes();
        assert_eq!(read_message(&mut input).unwrap()["method"], "exit");
        assert_eq!(read_message(&mut input).unwrap(), json!({}));
        assert!(read_message(&mut input).is_none());
    }

    #[test]
    fn file_uris_become_paths_and_back() {
        if cfg!(windows) {
            let path = uri_to_path("file:///c%3A/my%20code/main.hkl").unwrap();
            assert_eq!(path, PathBuf::from("c:\\my code\\main.hkl"));
            assert_eq!(uri_to_path("file:///C:/x.hkl").unwrap(), PathBuf::from("C:\\x.hkl"));
            assert_eq!(path_to_uri(&path), "file:///c:/my%20code/main.hkl");
        } else {
            let path = uri_to_path("file:///home/me/my%20code/main.hkl").unwrap();
            assert_eq!(path, PathBuf::from("/home/me/my code/main.hkl"));
            assert_eq!(path_to_uri(&path), "file:///home/me/my%20code/main.hkl");
        }
        assert_eq!(uri_to_path(&path_to_uri(Path::new("/a/b ü.hkl"))), uri_to_path("file:///a/b%20%C3%BC.hkl"));
        assert_eq!(uri_to_path("untitled:Untitled-1"), None);
        assert_eq!(uri_to_path("file:///bad%zz"), None);
    }

    #[test]
    fn the_legend_matches_the_kinds() {
        assert_eq!(scan::TOKEN_TYPES[Kind::Keyword as usize], "keyword");
        assert_eq!(scan::TOKEN_TYPES[Kind::EnumMember as usize], "enumMember");
        assert_eq!(scan::TOKEN_TYPES[Kind::Parameter as usize], "parameter");
        assert_eq!(scan::TOKEN_TYPES[Kind::Number as usize], "number");
        assert_eq!(scan::TOKEN_TYPES[Kind::Namespace as usize], "namespace");
        assert_eq!(scan::TOKEN_TYPES.len(), Kind::Namespace as usize + 1);
        assert_eq!(scan::TOKEN_MODIFIERS[scan::MOD_LITERAL.trailing_zeros() as usize], "literal");
    }
}
