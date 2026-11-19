//! Highlighting and declarations, worked out from the compiler's tokens alone.
//!
//! The parser stops at the first syntax error, and a file being edited is broken most
//! of the time. So colours, go-to-definition and completion do not depend on the file
//! parsing: they follow the token stream and the nesting of `{ }`.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use hklc::token::{Kw, Tok, Token};
use hklc::{driver, lexer};

/// Semantic token types, in the order of `TOKEN_TYPES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Keyword,
    Type,
    Struct,
    Enum,
    Interface,
    EnumMember,
    TypeParameter,
    Function,
    Method,
    Property,
    Variable,
    Parameter,
    Number,
    /// A part of an `import` path.
    Namespace,
}

pub const TOKEN_TYPES: &[&str] = &[
    "keyword",
    "type",
    "struct",
    "enum",
    "interface",
    "enumMember",
    "typeParameter",
    "function",
    "method",
    "property",
    "variable",
    "parameter",
    "number",
    "namespace",
];

pub const TOKEN_MODIFIERS: &[&str] = &["declaration", "defaultLibrary", "control", "passing", "literal"];

pub const MOD_DECLARATION: u32 = 1 << 0;
pub const MOD_DEFAULT_LIBRARY: u32 = 1 << 1;
/// `if`, `while`, `return`, ...: keywords that steer control flow.
pub const MOD_CONTROL: u32 = 1 << 2;
/// `copy`, `deep`, `ref`, `borrow`, `move`: the passing modes.
pub const MOD_PASSING: u32 = 1 << 3;
/// `true`, `false`, `none`.
pub const MOD_LITERAL: u32 = 1 << 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Highlight {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
    pub mods: u32,
}

/// A name the file declares.
#[derive(Debug, Clone, PartialEq)]
pub struct Decl {
    pub name: String,
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    /// The type a field, variant or method belongs to.
    pub container: Option<String>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub tokens: Vec<Token>,
    pub highlights: Vec<Highlight>,
    pub decls: Vec<Decl>,
}

/// The declarations of the built-in declarations, which every program sees.
pub fn builtin() -> &'static Scan {
    static BUILTIN: OnceLock<Scan> = OnceLock::new();
    BUILTIN.get_or_init(|| scan_with(driver::BUILTIN, None, &[]))
}

/// Scans a document. `imported` are the scans of the files it imports: their
/// declarations are known in the document too.
pub fn scan(src: &str, imported: &[&Scan]) -> Scan {
    scan_with(src, Some(builtin()), imported)
}

/// Tokens of the whole text, skipping what the lexer rejects: after an error, lexing
/// starts again on the next line.
pub fn lex_resilient(src: &str) -> Vec<Token> {
    let lex_part = |from: usize, to: usize, out: &mut Vec<Token>| -> Result<(), usize> {
        match catch_unwind(AssertUnwindSafe(|| lexer::lex(&src[from..to]))) {
            Ok(Ok(tokens)) => {
                for mut token in tokens {
                    if token.tok != Tok::Eof {
                        token.span.start += from as u32;
                        token.span.end += from as u32;
                        out.push(token);
                    }
                }
                Ok(())
            }
            Ok(Err(diag)) => Err(from + diag.span.start as usize),
            Err(_) => Err(from),
        }
    };

    let mut out = Vec::new();
    let mut base = 0;
    while base < src.len() {
        let Err(error_at) = lex_part(base, src.len(), &mut out) else { break };
        let error_at = error_at.clamp(base, src.len());
        if src.is_char_boundary(error_at) {
            // What comes before the bad token is fine.
            let _ = lex_part(base, error_at, &mut out);
            // An unclosed block comment swallows the rest of the file.
            if src[error_at..].starts_with("/*") {
                break;
            }
        }
        let rest = src.get(error_at..).unwrap_or("");
        base = rest.find('\n').map_or(src.len(), |i| error_at + i + 1).max(base + 1);
        while base < src.len() && !src.is_char_boundary(base) {
            base += 1;
        }
    }
    out
}

/// What kind of `{ }` the scanner is inside.
#[derive(Debug, Clone, PartialEq)]
enum Ctx {
    /// Where declarations stand: the top level (no container), or the body of an
    /// `extend`, `interface` or `extern` block.
    Decls { container: Option<String>, methods: bool },
    TypeBody(String),
    EnumBody(String),
    /// A function body or any block inside one.
    Code,
}

/// The item header the scanner has read and whose `{` it is waiting for.
enum Pending {
    Type(String),
    Enum(String),
    Block { container: Option<String>, methods: bool },
}

fn ident(tok: &Tok) -> Option<&str> {
    match tok {
        Tok::Ident(name) => Some(name),
        _ => None,
    }
}

fn type_ident(tok: &Tok) -> Option<&str> {
    match tok {
        Tok::TypeIdent(name) => Some(name),
        _ => None,
    }
}

struct Scanner<'a> {
    tokens: &'a [Token],
    decls: Vec<Decl>,
    /// Names of generic parameters declared anywhere in the file.
    type_params: HashSet<String>,
    /// Token index of a function name to the names of its parameters.
    fn_params: HashMap<usize, HashSet<String>>,
    /// Token index of every declaring token to its place in `decls`.
    decl_at: HashMap<usize, usize>,
}

impl Scanner<'_> {
    fn tok(&self, i: usize) -> &Tok {
        self.tokens.get(i).map_or(&Tok::Eof, |t| &t.tok)
    }

    fn declare(&mut self, i: usize, name: &str, kind: Kind, container: Option<String>) {
        let span = self.tokens[i].span;
        self.decl_at.insert(i, self.decls.len());
        self.decls.push(Decl { name: name.to_string(), kind, start: span.start as usize, end: span.end as usize, container });
    }

    /// Reads `<T: Bound, U, a>` starting at the `<` at `i`. Returns the index after
    /// the closing `>`.
    fn generic_params(&mut self, i: usize) -> usize {
        let mut depth = 0usize;
        let mut expecting = false;
        let mut j = i;
        loop {
            match self.tok(j) {
                Tok::Lt => {
                    depth += 1;
                    expecting = depth == 1;
                }
                Tok::Gt => {
                    depth -= 1;
                    if depth == 0 {
                        return j + 1;
                    }
                }
                Tok::Comma if depth == 1 => expecting = true,
                Tok::TypeIdent(name) if expecting => {
                    let name = name.clone();
                    self.type_params.insert(name.clone());
                    self.declare(j, &name, Kind::TypeParameter, None);
                    expecting = false;
                }
                // Broken code: give up at anything a parameter list cannot contain.
                Tok::LBrace | Tok::RBrace | Tok::Semi | Tok::LParen | Tok::Eof => return j,
                _ => expecting = false,
            }
            j += 1;
        }
    }

    /// Records the parameters of the function whose name is at `name_at` and whose
    /// `(` is at `open`.
    fn params(&mut self, name_at: usize, open: usize) {
        let mut names = HashSet::new();
        let mut depth = 0usize;
        let mut j = open;
        loop {
            match self.tok(j) {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Tok::LBrace | Tok::RBrace | Tok::Semi | Tok::Eof => break,
                // In `copy int size` the name is the word before `,` or `)`. A
                // lifetime (`ref<a> T`) is followed by `>`.
                Tok::Ident(name) if depth == 1 && matches!(self.tok(j + 1), Tok::Comma | Tok::RParen) => {
                    let name = name.clone();
                    self.declare(j, &name, Kind::Parameter, None);
                    names.insert(name);
                }
                _ => {}
            }
            j += 1;
        }
        self.fn_params.insert(name_at, names);
    }

    fn collect(&mut self) {
        let mut stack: Vec<Ctx> = Vec::new();
        let mut pending: Option<Pending> = None;
        // Inside `int limit = ...;` at declaration level, where calls are not declarations.
        let mut in_initializer = false;
        // Nesting of `( )` and `< >` inside an enum body, to tell `(A, B) Variant,` apart.
        let mut enum_nesting = 0usize;

        let top = Ctx::Decls { container: None, methods: false };
        let mut i = 0;
        while i < self.tokens.len() {
            let ctx = stack.last().unwrap_or(&top).clone();
            let tok = self.tok(i).clone();
            match (&ctx, &tok) {
                (_, Tok::LBrace) => {
                    let next = match (&ctx, pending.take()) {
                        (Ctx::Decls { .. }, Some(Pending::Type(name))) => Ctx::TypeBody(name),
                        (Ctx::Decls { .. }, Some(Pending::Enum(name))) => Ctx::EnumBody(name),
                        (Ctx::Decls { .. }, Some(Pending::Block { container, methods })) => Ctx::Decls { container, methods },
                        _ => Ctx::Code,
                    };
                    enum_nesting = 0;
                    in_initializer = false;
                    stack.push(next);
                }
                (_, Tok::RBrace) => {
                    stack.pop();
                    in_initializer = false;
                }
                (Ctx::Decls { .. }, Tok::Semi) => {
                    pending = None;
                    in_initializer = false;
                }
                (Ctx::Decls { .. }, Tok::Eq) => in_initializer = true,

                (Ctx::Decls { .. }, Tok::Kw(kw @ (Kw::Type | Kw::Enum | Kw::Interface))) => {
                    if let Some(name) = type_ident(self.tok(i + 1)).map(str::to_string) {
                        let kind = match kw {
                            Kw::Type => Kind::Struct,
                            Kw::Enum => Kind::Enum,
                            _ => Kind::Interface,
                        };
                        self.declare(i + 1, &name, kind, None);
                        pending = Some(match kw {
                            Kw::Type => Pending::Type(name.clone()),
                            Kw::Enum => Pending::Enum(name.clone()),
                            _ => Pending::Block { container: Some(name.clone()), methods: true },
                        });
                        i += 2;
                        if *self.tok(i) == Tok::Lt {
                            i = self.generic_params(i);
                        }
                        continue;
                    }
                }
                (Ctx::Decls { .. }, Tok::Kw(Kw::Extend)) => {
                    i += 1;
                    if *self.tok(i) == Tok::Lt {
                        i = self.generic_params(i);
                    }
                    // `extend Shape`, `extend int`, `extend List<T>`.
                    let container = match self.tok(i) {
                        Tok::TypeIdent(name) => Some(name.clone()),
                        Tok::Prim(prim) => Some(prim.as_str().to_string()),
                        _ => None,
                    };
                    pending = Some(Pending::Block { container, methods: true });
                    continue;
                }
                (Ctx::Decls { .. }, Tok::Kw(Kw::Extern)) => {
                    pending = Some(Pending::Block { container: None, methods: false });
                }

                // `float32 area(ref self)`, `T max<T: Ordered>(copy T a, copy T b)`.
                (Ctx::Decls { container, methods }, Tok::Ident(name))
                    if !in_initializer
                        && pending.is_none()
                        && matches!(self.tok(i + 1), Tok::LParen | Tok::Lt)
                        && !matches!(self.tok(i.wrapping_sub(1)), Tok::ColonColon | Tok::Dot) =>
                {
                    let kind = if *methods { Kind::Method } else { Kind::Function };
                    self.declare(i, name, kind, container.clone());
                    let mut open = i + 1;
                    if *self.tok(open) == Tok::Lt {
                        open = self.generic_params(open);
                    }
                    if *self.tok(open) == Tok::LParen {
                        self.params(i, open);
                    }
                    i = open;
                    continue;
                }

                (Ctx::TypeBody(owner), Tok::Ident(name)) if *self.tok(i + 1) == Tok::Semi => {
                    self.declare(i, name, Kind::Property, Some(owner.clone()));
                }

                (Ctx::EnumBody(_), Tok::LParen | Tok::Lt) => enum_nesting += 1,
                (Ctx::EnumBody(_), Tok::RParen | Tok::Gt) => enum_nesting = enum_nesting.saturating_sub(1),
                (Ctx::EnumBody(owner), Tok::TypeIdent(name))
                    if enum_nesting == 0 && matches!(self.tok(i + 1), Tok::Comma | Tok::RBrace) =>
                {
                    self.declare(i, name, Kind::EnumMember, Some(owner.clone()));
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn classify(&self, builtin: Option<&Scan>, imported: &[&Scan]) -> Vec<Highlight> {
        // The kind of every type name, the built-in ones first so the file can shadow it.
        let mut type_kinds: HashMap<&str, (Kind, u32)> = HashMap::new();
        for name in ["Drop", "Deepcopy", "From"] {
            type_kinds.insert(name, (Kind::Interface, MOD_DEFAULT_LIBRARY));
        }
        for (name, kind) in [("String", Kind::Struct), ("List", Kind::Struct), ("Error", Kind::Enum)] {
            type_kinds.insert(name, (kind, MOD_DEFAULT_LIBRARY));
        }
        type_kinds.insert("Self", (Kind::Type, MOD_DEFAULT_LIBRARY));
        let mut library_fns: HashSet<&str> = HashSet::new();
        for decl in builtin.map_or(&[][..], |p| &p.decls) {
            match decl.kind {
                Kind::Struct | Kind::Enum | Kind::Interface => {
                    type_kinds.insert(&decl.name, (decl.kind, MOD_DEFAULT_LIBRARY));
                }
                Kind::Function => {
                    library_fns.insert(&decl.name);
                }
                _ => {}
            }
        }
        let mut own_fns: HashSet<&str> = HashSet::new();
        for decl in imported.iter().flat_map(|scan| &scan.decls).chain(&self.decls) {
            match decl.kind {
                Kind::Struct | Kind::Enum | Kind::Interface => {
                    type_kinds.insert(&decl.name, (decl.kind, 0));
                }
                Kind::Function => {
                    own_fns.insert(&decl.name);
                }
                _ => {}
            }
        }

        let mut out = Vec::new();
        let no_params = HashSet::new();
        let mut params = &no_params;
        let mut in_import = false;
        for (i, token) in self.tokens.iter().enumerate() {
            if let Some(names) = self.fn_params.get(&i) {
                params = names;
            }
            let prev = if i == 0 { &Tok::Eof } else { self.tok(i - 1) };
            let next = self.tok(i + 1);

            match &token.tok {
                Tok::Kw(Kw::Import) => in_import = true,
                Tok::Semi | Tok::LBrace | Tok::RBrace => in_import = false,
                _ => {}
            }

            let (kind, mods) = if in_import && ident(&token.tok).is_some() {
                // `import geometry::shapes;`
                (Kind::Namespace, 0)
            } else if let Some(&decl) = self.decl_at.get(&i) {
                (self.decls[decl].kind, MOD_DECLARATION)
            } else {
                match &token.tok {
                    Tok::Kw(kw) => match kw {
                        Kw::SelfValue => (Kind::Variable, MOD_DEFAULT_LIBRARY),
                        Kw::True | Kw::False | Kw::NoneValue => (Kind::Keyword, MOD_LITERAL),
                        Kw::Copy | Kw::Deep | Kw::Ref | Kw::Borrow | Kw::Move => (Kind::Keyword, MOD_PASSING),
                        Kw::Return
                        | Kw::Invoke
                        | Kw::Wait
                        | Kw::Cancel
                        | Kw::Switch
                        | Kw::By
                        | Kw::Default
                        | Kw::If
                        | Kw::Else
                        | Kw::While
                        | Kw::For
                        | Kw::In
                        | Kw::Break
                        | Kw::Continue => (Kind::Keyword, MOD_CONTROL),
                        _ => (Kind::Keyword, 0),
                    },
                    Tok::Prim(_) => (Kind::Type, MOD_DEFAULT_LIBRARY),
                    Tok::Int(_) | Tok::Float(_) => (Kind::Number, 0),
                    Tok::TypeIdent(name) => {
                        // `Shape::Circle`: an uppercase name after `Type::` is a variant.
                        let after_type = *prev == Tok::ColonColon
                            && i >= 2
                            && matches!(self.tok(i - 2), Tok::TypeIdent(_) | Tok::Gt);
                        if after_type {
                            let library = matches!(self.tok(i - 2), Tok::TypeIdent(owner)
                                if type_kinds.get(owner.as_str()).is_some_and(|(_, mods)| *mods != 0));
                            (Kind::EnumMember, if library { MOD_DEFAULT_LIBRARY } else { 0 })
                        } else if self.type_params.contains(name) && !type_kinds.get(name.as_str()).is_some_and(|(_, m)| *m == 0) {
                            (Kind::TypeParameter, 0)
                        } else {
                            type_kinds.get(name.as_str()).copied().unwrap_or((Kind::Type, 0))
                        }
                    }
                    Tok::Ident(name) => {
                        let called = *next == Tok::LParen || (*next == Tok::ColonColon && *self.tok(i + 2) == Tok::Lt);
                        let starts_arm = matches!(prev, Tok::LBrace | Tok::RBrace | Tok::Comma);
                        // `shapes::area(...)`, `geometry::shapes::Rect`: the module in front
                        // of a name. (`max::<int>` is a call with generic arguments.)
                        let qualifies = *next == Tok::ColonColon && *self.tok(i + 2) != Tok::Lt;
                        let after_module = *prev == Tok::ColonColon && i >= 2 && matches!(self.tok(i - 2), Tok::Ident(_));
                        if *prev == Tok::Dot {
                            (if called { Kind::Method } else { Kind::Property }, 0)
                        } else if qualifies {
                            (Kind::Namespace, 0)
                        } else if *prev == Tok::ColonColon && !after_module {
                            // `Type::method(...)`.
                            (if called { Kind::Method } else { Kind::Variable }, 0)
                        } else if called {
                            let library = library_fns.contains(name.as_str()) && !own_fns.contains(name.as_str());
                            (Kind::Function, if library { MOD_DEFAULT_LIBRARY } else { 0 })
                        } else if *prev == Tok::Lt && i >= 2 && matches!(self.tok(i - 2), Tok::Kw(Kw::Ref | Kw::Borrow)) {
                            // The lifetime in `ref<a> T`.
                            (Kind::TypeParameter, 0)
                        } else if starts_arm
                            && matches!(name.as_str(), "some" | "ok" | "error")
                            && matches!(next, Tok::Ident(_) | Tok::FatArrow)
                        {
                            // The cases of a `T?` or `T!` at the start of a `switch by` arm.
                            (Kind::Keyword, MOD_CONTROL)
                        } else if params.contains(name) {
                            (Kind::Parameter, 0)
                        } else {
                            // `int count = 0;`, `Vec2 a;`, `for (int i in ...)`, `Circle r =>`.
                            let after_type = matches!(prev, Tok::TypeIdent(_) | Tok::Prim(_) | Tok::RBracket)
                                || (*prev == Tok::Gt && *next == Tok::Eq);
                            let declares = after_type && matches!(next, Tok::Eq | Tok::Semi | Tok::Kw(Kw::In) | Tok::FatArrow);
                            (Kind::Variable, if declares { MOD_DECLARATION } else { 0 })
                        }
                    }
                    // Strings and characters are left to the editor's grammar, which
                    // also colours the escapes inside them.
                    _ => continue,
                }
            };
            out.push(Highlight { start: token.span.start as usize, end: token.span.end as usize, kind, mods });
        }
        out
    }
}

fn scan_with(src: &str, builtin: Option<&Scan>, imported: &[&Scan]) -> Scan {
    let tokens = lex_resilient(src);
    let mut scanner = Scanner {
        tokens: &tokens,
        decls: Vec::new(),
        type_params: HashSet::new(),
        fn_params: HashMap::new(),
        decl_at: HashMap::new(),
    };
    scanner.collect();
    let highlights = scanner.classify(builtin, imported);
    let decls = scanner.decls;
    Scan { tokens, highlights, decls }
}

impl Scan {
    /// The token that contains `offset` or ends right at it.
    pub fn token_at(&self, offset: usize) -> Option<(usize, &Token)> {
        let touching = |t: &&Token| (t.span.start as usize) <= offset && offset <= t.span.end as usize;
        let index = self.tokens.partition_point(|t| (t.span.end as usize) < offset);
        // Between two touching tokens (`a.b` at the dot), prefer a name.
        let mut found = self.tokens[index..].iter().take(2).enumerate().filter(|(_, t)| touching(t));
        let first = found.next()?;
        let pick = match found.next() {
            Some(second) if ident(&first.1.tok).or(type_ident(&first.1.tok)).is_none() => second,
            _ => first,
        };
        Some((index + pick.0, pick.1))
    }

    /// The name at `offset` and what stands before it.
    pub fn name_at(&self, offset: usize) -> Option<Name> {
        let (i, token) = self.token_at(offset)?;
        let name = ident(&token.tok).or(type_ident(&token.tok))?;
        let prev = |n: usize| i.checked_sub(n).map(|j| &self.tokens[j].tok);
        // `Shape::Circle`: the variant of that enum, not one with the same name elsewhere.
        let owner = match (prev(1), prev(2)) {
            (Some(Tok::ColonColon), Some(Tok::TypeIdent(owner))) => Some(owner.clone()),
            _ => None,
        };
        Some(Name {
            name: name.to_string(),
            owner,
            after_dot: prev(1) == Some(&Tok::Dot),
            is_type: type_ident(&token.tok).is_some(),
        })
    }

    /// The declarations of this file that `name` may refer to. `used_at` is where the
    /// name stands when it is used in this same file: only there can it be a parameter.
    pub fn find(&self, name: &Name, used_at: Option<usize>) -> Vec<&Decl> {
        let named: Vec<&Decl> = self.decls.iter().filter(|d| d.name == name.name).collect();
        let pick = |keep: &dyn Fn(&Decl) -> bool| named.iter().copied().filter(|d| keep(d)).collect::<Vec<_>>();
        let local = |d: &Decl| matches!(d.kind, Kind::Parameter | Kind::TypeParameter);
        let narrowed = if let Some(owner) = &name.owner {
            pick(&|d| d.container.as_deref() == Some(owner.as_str()))
        } else if name.after_dot {
            pick(&|d| matches!(d.kind, Kind::Method | Kind::Property))
        } else if name.is_type {
            pick(&|d| match d.kind {
                Kind::Struct | Kind::Enum | Kind::Interface | Kind::EnumMember => true,
                Kind::TypeParameter => used_at.is_some(),
                _ => false,
            })
        } else {
            // A parameter belongs to the nearest function above.
            let param = used_at.and_then(|at| named.iter().copied().filter(|d| d.kind == Kind::Parameter && d.start <= at).last());
            match param {
                Some(param) => vec![param],
                None => pick(&|d| d.kind == Kind::Function),
            }
        };
        if narrowed.is_empty() { pick(&|d| !local(d)) } else { narrowed }
    }

    /// The declarations of this file that the name at `offset` may refer to.
    #[cfg(test)]
    pub fn definitions(&self, offset: usize) -> Vec<&Decl> {
        self.name_at(offset).map_or(Vec::new(), |name| self.find(&name, Some(offset)))
    }
}

/// A name in the source, with what is needed to tell which declaration it means.
#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub name: String,
    /// `Shape` in `Shape::Circle`.
    pub owner: Option<String>,
    /// Whether it follows a `.`: a field or a method.
    pub after_dot: bool,
    /// Whether it starts uppercase.
    pub is_type: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(scan: &Scan, src: &str, needle: &str) -> (Kind, u32) {
        let at = src.find(needle).unwrap_or_else(|| panic!("`{needle}` is not in the source"));
        let h = scan.highlights.iter().find(|h| h.start == at).unwrap_or_else(|| panic!("no highlight at `{needle}`"));
        (h.kind, h.mods)
    }

    const SRC: &str = r#"type Vec2 {
    float32 x;
    float32 y;
}

enum Shape {
    float32 Circle,
    (float32, float32) Ellipse,
    Empty,
}

interface HasArea {
    float32 area(ref self);
}

extend Shape with HasArea {
    float32 area(ref self) {
        return switch by self {
            Shape::Circle r => { 3.0 * r * r; }
            default => 0.0,
        };
    }
}

T largest<T: Ordered>(copy T first, copy T second) {
    return first;
}

int limit = compute(3);

int main() {
    Vec2 point = new Vec2(1.0, 2.0);
    mut int count = 0;
    println("hi");
    count += helper(copy count) + point.x;
    return 0;
}
"#;

    #[test]
    fn declarations_are_found() {
        let scan = scan(SRC, &[]);
        let found: Vec<(&str, Kind, Option<&str>)> =
            scan.decls.iter().map(|d| (d.name.as_str(), d.kind, d.container.as_deref())).collect();
        assert_eq!(
            found,
            vec![
                ("Vec2", Kind::Struct, None),
                ("x", Kind::Property, Some("Vec2")),
                ("y", Kind::Property, Some("Vec2")),
                ("Shape", Kind::Enum, None),
                ("Circle", Kind::EnumMember, Some("Shape")),
                ("Ellipse", Kind::EnumMember, Some("Shape")),
                ("Empty", Kind::EnumMember, Some("Shape")),
                ("HasArea", Kind::Interface, None),
                ("area", Kind::Method, Some("HasArea")),
                ("area", Kind::Method, Some("Shape")),
                ("largest", Kind::Function, None),
                ("T", Kind::TypeParameter, None),
                ("first", Kind::Parameter, None),
                ("second", Kind::Parameter, None),
                ("main", Kind::Function, None),
            ]
        );
    }

    #[test]
    fn tokens_are_classified() {
        let scan = scan(SRC, &[]);
        let kind = |needle: &str| kind_of(&scan, SRC, needle);
        assert_eq!(kind("type Vec2"), (Kind::Keyword, 0));
        assert_eq!(kind("Vec2 {"), (Kind::Struct, MOD_DECLARATION));
        assert_eq!(kind("float32 x"), (Kind::Type, MOD_DEFAULT_LIBRARY));
        assert_eq!(kind("x;"), (Kind::Property, MOD_DECLARATION));
        assert_eq!(kind("Circle,"), (Kind::EnumMember, MOD_DECLARATION));
        assert_eq!(kind("Shape with"), (Kind::Enum, 0));
        assert_eq!(kind("HasArea {\n    float32 area(ref self) {"), (Kind::Interface, 0));
        assert_eq!(kind("ref self"), (Kind::Keyword, MOD_PASSING));
        assert_eq!(kind("self)"), (Kind::Variable, MOD_DEFAULT_LIBRARY));
        assert_eq!(kind("return switch"), (Kind::Keyword, MOD_CONTROL));
        assert_eq!(kind("Circle r"), (Kind::EnumMember, 0));
        assert_eq!(kind("r =>"), (Kind::Variable, MOD_DECLARATION));
        assert_eq!(kind("3.0"), (Kind::Number, 0));
        assert_eq!(kind("T largest"), (Kind::TypeParameter, 0));
        assert_eq!(kind("largest<"), (Kind::Function, MOD_DECLARATION));
        assert_eq!(kind("Ordered"), (Kind::Interface, MOD_DEFAULT_LIBRARY));
        assert_eq!(kind("first,"), (Kind::Parameter, MOD_DECLARATION));
        assert_eq!(kind("first;"), (Kind::Parameter, 0));
        assert_eq!(kind("compute(3)"), (Kind::Function, 0));
        assert_eq!(kind("point ="), (Kind::Variable, MOD_DECLARATION));
        assert_eq!(kind("Vec2(1.0"), (Kind::Struct, 0));
        assert_eq!(kind("println"), (Kind::Function, 0));
        assert_eq!(kind("helper"), (Kind::Function, 0));
        assert_eq!(kind("x;\n    return 0"), (Kind::Property, 0));
    }

    #[test]
    #[should_panic(expected = "is not in the source")]
    fn the_test_helper_rejects_missing_text() {
        let scan = scan(SRC, &[]);
        kind_of(&scan, SRC, "not there at all");
    }

    #[test]
    fn broken_lines_do_not_stop_the_colours() {
        let src = "int a = 1;\nstr s = \"never closed;\nint b = 0x;\nint c = 2;\n/* open\nint d;";
        let tokens = lex_resilient(src);
        let names: Vec<&str> = tokens.iter().filter_map(|t| ident(&t.tok)).collect();
        // `s` stands before the bad string; the lines after it are still read; the
        // unclosed comment hides `d`.
        assert_eq!(names, vec!["a", "s", "b", "c"]);
        for token in &tokens {
            assert!(token.span.start < token.span.end && token.span.end as usize <= src.len());
        }
    }

    #[test]
    fn definitions_follow_names() {
        let scan = scan(SRC, &[]);
        let at = |needle: &str| SRC.find(needle).unwrap() + 1;
        let names = |offset: usize| scan.definitions(offset).iter().map(|d| (d.kind, d.start)).collect::<Vec<_>>();

        assert_eq!(names(at("Vec2 point")), vec![(Kind::Struct, SRC.find("Vec2").unwrap())]);
        assert_eq!(names(at("Circle r")), vec![(Kind::EnumMember, SRC.find("Circle").unwrap())]);
        assert_eq!(names(at("first;")), vec![(Kind::Parameter, SRC.find("first").unwrap())]);
        assert_eq!(names(at("x;\n    return 0")), vec![(Kind::Property, SRC.find("x;").unwrap())]);
        assert_eq!(names(at("return")), Vec::new());
    }

    #[test]
    fn imported_declarations_are_known() {
        let library = scan("public type Rect {
    public int width;
}

public int double_area(ref Rect rect) {
    return 0;
}
", &[]);
        let src = "import geometry::shapes;

int main() {
    Rect room = new Rect(4);
    return double_area(ref room);
}
";
        let scan = scan(src, &[&library]);
        assert_eq!(kind_of(&scan, src, "geometry"), (Kind::Namespace, 0));
        assert_eq!(kind_of(&scan, src, "shapes"), (Kind::Namespace, 0));
        assert_eq!(kind_of(&scan, src, "Rect room"), (Kind::Struct, 0));
        assert_eq!(kind_of(&scan, src, "room ="), (Kind::Variable, MOD_DECLARATION));
        // A name can carry its module in front.
        let qualified = "import geometry::shapes;\n\nint main() {\n    shapes::Rect room = new geometry::shapes::Rect(4);\n    return shapes::double_area(ref room) + max::<int>(1, 2);\n}\n";
        let scanned = super::scan(qualified, &[&library]);
        assert_eq!(kind_of(&scanned, qualified, "shapes::Rect room"), (Kind::Namespace, 0));
        assert_eq!(kind_of(&scanned, qualified, "Rect room"), (Kind::Struct, 0));
        assert_eq!(kind_of(&scanned, qualified, "geometry::shapes::Rect(4)"), (Kind::Namespace, 0));
        assert_eq!(kind_of(&scanned, qualified, "Rect(4)"), (Kind::Struct, 0));
        assert_eq!(kind_of(&scanned, qualified, "double_area"), (Kind::Function, 0));
        assert_eq!(kind_of(&scanned, qualified, "max"), (Kind::Function, 0));
        let name = scanned.name_at(qualified.find("double_area").unwrap()).unwrap();
        assert_eq!(library.find(&name, None).len(), 1);
        // A function type is not a declaration.
        let values = "function<int(copy int)> chosen = double;\n\nint apply(copy function<int(copy int)> f, copy int value) {\n    return f(copy value);\n}\n";
        let scanned = super::scan(values, &[]);
        let declared: Vec<(&str, Kind)> = scanned.decls.iter().map(|d| (d.name.as_str(), d.kind)).collect();
        assert_eq!(declared, vec![("apply", Kind::Function), ("f", Kind::Parameter), ("value", Kind::Parameter)]);
        assert_eq!(kind_of(&scanned, values, "function"), (Kind::Keyword, 0));

        // The document does not declare them, the imported file does.
        assert_eq!(scan.definitions(src.find("double_area").unwrap()), Vec::<&Decl>::new());
        let name = scan.name_at(src.find("double_area").unwrap()).unwrap();
        let found = library.find(&name, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, Kind::Function);
        let name = scan.name_at(src.find("Rect room").unwrap()).unwrap();
        assert_eq!(library.find(&name, None)[0].kind, Kind::Struct);
    }

    #[test]
    fn the_built_in_declarations_are_scanned() {
        let builtin = builtin();
        let has = |name: &str, kind: Kind| builtin.decls.iter().any(|d| d.name == name && d.kind == kind);
        assert!(has("panic", Kind::Function));
        assert!(has("Ordered", Kind::Interface));
        assert!(has("Error", Kind::Enum));
        assert!(has("NotFound", Kind::EnumMember));
        assert!(has("len", Kind::Method));
    }
}
