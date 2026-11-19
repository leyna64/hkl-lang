//! Turns tokens into a syntax tree.
//!
//! The grammar relies on one lexical rule: type names start uppercase and
//! everything else starts lowercase. That is what lets `Foo<Bar> x = ...` be
//! read as a declaration and `a < b` as a comparison without a symbol table.

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{FormatPiece, Kw, Span, Tok, Token};

type PResult<T> = Result<T, Diag>;

pub fn parse(src: &str) -> PResult<Module> {
    parse_at(src, 0)
}

/// Parses one file of a program. `base` is the position at which this file starts.
pub fn parse_at(src: &str, base: usize) -> PResult<Module> {
    parse_in(src, base, None)
}

/// Like `parse_at`, for a file in the directory `dir`, which is where `embed "name"`
/// looks for its file.
pub fn parse_in(src: &str, base: usize, dir: Option<&std::path::Path>) -> PResult<Module> {
    let (module, mut diags) = parse_all_in(src, base, dir);
    if diags.is_empty() { Ok(module) } else { Err(diags.remove(0)) }
}

/// Parses one file and reports every syntax error in it, not only the first. After an
/// error the parser skips to the end of the statement or declaration and goes on. The
/// module holds what could be read; it is only complete if there are no errors.
pub fn parse_all_at(src: &str, base: usize) -> (Module, Vec<Diag>) {
    parse_all_in(src, base, None)
}

/// Like `parse_all_at`, for a file in the directory `dir`, which is where
/// `embed "name"` looks for its file.
pub fn parse_all_in(src: &str, base: usize, dir: Option<&std::path::Path>) -> (Module, Vec<Diag>) {
    let module = |items| Module { items, file_starts: vec![base as u32], file_imports: Vec::new(), file_names: Vec::new(), builtin_file: None, written: Vec::new() };
    let toks = match crate::lexer::lex_in(src, base, dir) {
        Ok(toks) => toks,
        Err(diag) => return (module(Vec::new()), vec![diag]),
    };
    let mut parser = Parser { toks, pos: 0, no_init: false, diags: Vec::new(), in_parts: false };
    let mut items = Vec::new();
    while *parser.peek() != Tok::Eof {
        let before = parser.pos;
        match parser.item() {
            Ok(item) => items.push(item),
            Err(diag) => {
                parser.diags.push(diag);
                parser.skip_declaration(before);
            }
        }
    }
    (module(items), parser.diags)
}

struct RetSpec {
    mode: Mode,
    lifetime: Option<String>,
    ty: Type,
    /// Whether the mode was written out.
    explicit: bool,
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// True while parsing the condition of `if`, `while` or `switch by`. There a `{`
    /// starts the body, so `Type { field = value; }` is only allowed inside parentheses.
    no_init: bool,
    /// Errors found so far in statements; parsing went on after each.
    diags: Vec<Diag>,
    /// True inside what a variant or a case carries. There `some`, `ok` and `error`
    /// are plain names unless a pattern follows them.
    in_parts: bool,
}

impl Parser {
    // ----- token helpers -----

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }

    fn span(&self) -> Span {
        self.toks[self.pos].span
    }

    /// Span of the token consumed last.
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    fn bump(&mut self) -> Token {
        let token = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        token
    }

    fn at(&self, tok: Tok) -> bool {
        *self.peek() == tok
    }

    fn at_kw(&self, kw: Kw) -> bool {
        *self.peek() == Tok::Kw(kw)
    }

    fn eat(&mut self, tok: Tok) -> bool {
        let hit = self.at(tok);
        if hit {
            self.bump();
        }
        hit
    }

    fn eat_kw(&mut self, kw: Kw) -> bool {
        self.eat(Tok::Kw(kw))
    }

    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(Diag::new(msg, self.span()))
    }

    fn expected<T>(&self, what: &str) -> PResult<T> {
        self.err(format!("expected {what}, found {}", self.peek().describe()))
    }

    fn expect(&mut self, tok: Tok) -> PResult<Span> {
        if self.at(tok.clone()) {
            Ok(self.bump().span)
        } else if tok == Tok::Semi {
            // Point at the end of the previous token: that is where the `;` belongs.
            let end = self.prev_span().end;
            Err(Diag::new(
                format!("expected `;`, found {}", self.peek().describe()),
                Span { start: end, end: end + 1 },
            ))
        } else {
            self.expected(&tok.describe())
        }
    }

    fn expect_kw(&mut self, kw: Kw) -> PResult<Span> {
        self.expect(Tok::Kw(kw))
    }

    /// A lowercase name.
    fn ident(&mut self, what: &str) -> PResult<String> {
        match self.peek() {
            Tok::Ident(_) => match self.bump().tok {
                Tok::Ident(name) => Ok(name),
                _ => unreachable!(),
            },
            Tok::TypeIdent(name) => self.err(format!(
                "expected {what}, found `{name}`: names of values and functions must start with a lowercase letter"
            )),
            Tok::Kw(kw) => self.err(format!(
                "expected {what}, found `{}`, which is a reserved word",
                kw.as_str()
            )),
            _ => self.expected(what),
        }
    }

    /// An uppercase name.
    fn type_ident(&mut self, what: &str) -> PResult<String> {
        match self.peek() {
            Tok::TypeIdent(_) => match self.bump().tok {
                Tok::TypeIdent(name) => Ok(name),
                _ => unreachable!(),
            },
            Tok::Ident(name) => self.err(format!(
                "expected {what}, found `{name}`: type names must start with an uppercase letter"
            )),
            _ => self.expected(what),
        }
    }

    /// Parses `item` repeatedly, separated by commas, until `close`. A trailing comma is allowed.
    fn comma_list<T>(&mut self, close: Tok, mut item: impl FnMut(&mut Self) -> PResult<T>) -> PResult<Vec<T>> {
        let outer = std::mem::replace(&mut self.no_init, false);
        let mut out = Vec::new();
        while !self.at(close.clone()) {
            out.push(item(self)?);
            if !self.eat(Tok::Comma) {
                break;
            }
        }
        self.expect(close)?;
        self.no_init = outer;
        Ok(out)
    }

    // ----- going on after an error -----

    /// Skips the rest of a broken statement: up to and including the next `;`, or a
    /// `{ ... }` that ends it, but not past the `}` that closes the block around it.
    fn skip_statement(&mut self, before: usize) {
        if self.pos == before && !self.at(Tok::RBrace) {
            self.bump();
        }
        let mut depth = 0;
        loop {
            match self.peek() {
                Tok::Eof => return,
                Tok::Semi if depth == 0 => {
                    self.bump();
                    return;
                }
                Tok::LBrace => depth += 1,
                Tok::RBrace if depth == 0 => return,
                Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        self.bump();
                        return;
                    }
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// Skips the rest of a broken declaration: up to and including the next `;` outside
    /// braces, or the `}` that ends its body.
    fn skip_declaration(&mut self, before: usize) {
        if self.pos == before {
            self.bump();
        }
        let mut depth = 0;
        loop {
            match self.peek() {
                Tok::Eof => break,
                Tok::Semi if depth == 0 => {
                    self.bump();
                    break;
                }
                Tok::LBrace => depth += 1,
                Tok::RBrace => {
                    if depth <= 1 {
                        self.bump();
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
            self.bump();
        }
        // Closing braces left over from the broken declaration.
        while self.at(Tok::RBrace) {
            self.bump();
        }
    }

    // ----- items -----

    fn item(&mut self) -> PResult<Item> {
        let start = self.span();
        let public = self.eat_kw(Kw::Public);
        let kind = match self.peek() {
            Tok::Kw(Kw::Import) => self.import()?,
            Tok::Kw(Kw::Type) => self.type_decl()?,
            Tok::Kw(Kw::Enum) => self.enum_decl()?,
            Tok::Kw(Kw::Interface) => self.interface_decl()?,
            Tok::Kw(Kw::Extend) => self.extend_decl()?,
            Tok::Kw(Kw::Extern) => self.extern_block()?,
            Tok::Kw(Kw::Mut) => ItemKind::Global(self.var_decl()?),
            // `routine function<...> worker = work;` is a variable, not a function.
            Tok::Kw(Kw::Routine) if !(*self.peek_at(1) == Tok::Kw(Kw::Function) && *self.peek_at(2) == Tok::Lt) => {
                let routine = self.routine_spec()?;
                let ret = self.ret_spec()?;
                let name = self.ident("a name")?;
                let mut decl = self.fn_rest(start, public, ret, name, false)?;
                decl.routine = Some(routine);
                ItemKind::Fn(decl)
            }
            Tok::Kw(Kw::Const) => {
                self.bump();
                let ty = self.ty()?;
                let name = self.ident("a name for the constant")?;
                if !self.at(Tok::Eq) {
                    return self.expected("`=` and the value of the constant");
                }
                let mut decl = self.var_decl_rest(start, false, Storage::Auto, ty, name)?;
                decl.constant = true;
                ItemKind::Global(decl)
            }
            _ if self.mode().is_some() || self.can_start_type() => {
                let mode_span = self.span();
                let ret = self.ret_spec()?;
                let name = self.ident("a name")?;
                if self.at(Tok::Eq) || self.at(Tok::Semi) {
                    if ret.explicit {
                        return Err(Diag::new("a variable declaration cannot start with a passing mode", mode_span));
                    }
                    ItemKind::Global(self.var_decl_rest(start, false, Storage::Auto, ret.ty, name)?)
                } else {
                    ItemKind::Fn(self.fn_rest(start, public, ret, name, false)?)
                }
            }
            _ => return self.expected("a declaration"),
        };
        Ok(Item { public, kind, span: start.to(self.prev_span()) })
    }

    fn import(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Import)?;
        let mut path = Vec::new();
        let mut names = None;
        loop {
            // `import a::b::{x, Y};` takes only the listed names.
            if !path.is_empty() && self.eat(Tok::LBrace) {
                let listed = self.comma_list(Tok::RBrace, |p| match p.peek().clone() {
                    Tok::Ident(name) | Tok::TypeIdent(name) => {
                        p.bump();
                        Ok(name)
                    }
                    _ => p.expected("a name to import"),
                })?;
                if listed.is_empty() {
                    return self.err("list at least one name, or leave out `::{}` to import everything");
                }
                names = Some(listed);
                break;
            }
            match self.peek().clone() {
                Tok::Ident(name) | Tok::TypeIdent(name) => {
                    self.bump();
                    path.push(name);
                }
                _ => return self.expected("a module name"),
            }
            if !self.eat(Tok::ColonColon) {
                break;
            }
        }
        // `import a::b as c;` gives the module another name.
        let alias = if self.eat_kw(Kw::As) { Some(self.ident("a name for the module")?) } else { None };
        self.expect(Tok::Semi)?;
        Ok(ItemKind::Import(ImportDecl { path, alias, names }))
    }

    fn generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        if !self.eat(Tok::Lt) {
            return Ok(Vec::new());
        }
        self.comma_list(Tok::Gt, |p| {
            let span = p.span();
            match p.peek().clone() {
                Tok::Ident(name) => {
                    p.bump();
                    Ok(GenericParam { name, kind: GenericParamKind::Lifetime, span })
                }
                Tok::TypeIdent(name) => {
                    p.bump();
                    let mut bounds = Vec::new();
                    if p.eat(Tok::Colon) {
                        loop {
                            bounds.push(p.path_type()?);
                            if !p.eat(Tok::Plus) {
                                break;
                            }
                        }
                    }
                    Ok(GenericParam { name, kind: GenericParamKind::Type { bounds }, span: span.to(p.prev_span()) })
                }
                _ => p.expected("a type parameter (uppercase) or a lifetime (lowercase)"),
            }
        })
    }

    fn type_decl(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Type)?;
        let name = self.type_ident("a type name")?;
        let generics = self.generic_params()?;
        // `type Name = Type;` gives a type another name.
        if self.eat(Tok::Eq) {
            let target = self.ty()?;
            self.expect(Tok::Semi)?;
            return Ok(ItemKind::Alias(AliasDecl { name, generics, target }));
        }
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        while !self.at(Tok::RBrace) {
            let start = self.span();
            let public = self.eat_kw(Kw::Public);
            let ty = self.ty()?;
            let name = self.ident("a field name")?;
            self.expect(Tok::Semi)?;
            fields.push(Field { public, ty, name, span: start.to(self.prev_span()) });
        }
        self.expect(Tok::RBrace)?;
        Ok(ItemKind::Type(TypeDecl { name, generics, fields }))
    }

    fn enum_decl(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Enum)?;
        let name = self.type_ident("an enum name")?;
        let generics = self.generic_params()?;
        self.expect(Tok::LBrace)?;
        let variants = self.comma_list(Tok::RBrace, |p| p.variant())?;
        Ok(ItemKind::Enum(EnumDecl { name, generics, variants }))
    }

    /// `Empty`, `float32 Circle` or `(float32, float32) Ellipse`.
    fn variant(&mut self) -> PResult<Variant> {
        let start = self.span();
        // A lone uppercase name is a variant without payload, not a payload type.
        if let (Tok::TypeIdent(_), Tok::Comma | Tok::RBrace) = (self.peek(), self.peek_at(1)) {
            let name = self.type_ident("a variant name")?;
            return Ok(Variant { name, payload: Vec::new(), span: start });
        }
        let ty = self.ty()?;
        let name = self.type_ident("a variant name")?;
        let payload = match ty.kind {
            TypeKind::Tuple(types) => types,
            _ => vec![ty],
        };
        Ok(Variant { name, payload, span: start.to(self.prev_span()) })
    }

    fn interface_decl(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Interface)?;
        let name = self.type_ident("an interface name")?;
        let generics = self.generic_params()?;
        let mut supers = Vec::new();
        if self.eat(Tok::Colon) {
            loop {
                supers.push(self.path_type()?);
                if !self.eat(Tok::Plus) {
                    break;
                }
            }
        }
        self.expect(Tok::LBrace)?;
        let mut methods = Vec::new();
        let mut autos = Vec::new();
        while !self.at(Tok::RBrace) {
            // `auto` in front: how the method is written for a type by `extend ... auto;`.
            if self.eat_kw(Kw::Auto) {
                autos.push(self.method(false)?);
            } else {
                methods.push(self.method(true)?);
            }
        }
        self.expect(Tok::RBrace)?;
        Ok(ItemKind::Interface(InterfaceDecl { name, generics, supers, methods, autos }))
    }

    fn extend_decl(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Extend)?;
        let generics = self.generic_params()?;
        let target = self.ty()?;
        let interface = if self.eat_kw(Kw::With) { Some(self.path_type()?) } else { None };
        let body = if self.at_kw(Kw::Auto) {
            if interface.is_none() {
                return self.err("`auto` needs an interface: `extend Type with Interface auto;`");
            }
            self.bump();
            self.expect(Tok::Semi)?;
            ExtendBody::Auto
        } else {
            ExtendBody::Methods(self.method_list(false)?)
        };
        Ok(ItemKind::Extend(ExtendDecl { generics, target, interface, body }))
    }

    fn extern_block(&mut self) -> PResult<ItemKind> {
        self.expect_kw(Kw::Extern)?;
        let abi = match self.peek() {
            Tok::Str(_) => match self.bump().tok {
                Tok::Str(abi) => abi,
                _ => unreachable!(),
            },
            _ => return self.expected("the calling convention, like `\"C\"`"),
        };
        let fns = if self.at(Tok::LBrace) {
            self.method_list(true)?
        } else {
            vec![self.method(true)?]
        };
        if let Some(f) = fns.iter().find(|f| f.body.is_some()) {
            return Err(Diag::new("an extern function is defined elsewhere and cannot have a body", f.span));
        }
        Ok(ItemKind::Extern(ExternBlock { abi, fns }))
    }

    fn method_list(&mut self, allow_no_body: bool) -> PResult<Vec<FnDecl>> {
        self.expect(Tok::LBrace)?;
        let mut methods = Vec::new();
        while !self.at(Tok::RBrace) {
            methods.push(self.method(allow_no_body)?);
        }
        self.expect(Tok::RBrace)?;
        Ok(methods)
    }

    fn method(&mut self, allow_no_body: bool) -> PResult<FnDecl> {
        let start = self.span();
        let public = self.eat_kw(Kw::Public);
        let routine = if self.at_kw(Kw::Routine) { Some(self.routine_spec()?) } else { None };
        let ret = self.ret_spec()?;
        // A method named `new` is the constructor called by `new T(...)`.
        let name = if self.eat_kw(Kw::New) { "new".to_string() } else { self.ident("a function name")? };
        let mut decl = self.fn_rest(start, public, ret, name, allow_no_body)?;
        decl.routine = routine;
        Ok(decl)
    }

    /// `routine`, with what may follow it in `<` `>`: the live values, or `none`, and
    /// then the size of the stack in kilobytes.
    fn routine_spec(&mut self) -> PResult<Routine> {
        self.expect_kw(Kw::Routine)?;
        let mut stack = None;
        let mut lives = Vec::new();
        if self.eat(Tok::Lt) {
            if !self.eat_kw(Kw::NoneValue) {
                // `routine<float progress = 0.0, int stage = 0>`
                loop {
                    let start = self.span();
                    let ty = self.ty()?;
                    let name = self.ident("a name for the live value")?;
                    if !self.eat(Tok::Eq) {
                        return self.expected("`=` and the value the live value starts with");
                    }
                    // `>` ends the list, so a value that is more than a number, a
                    // call or a name stands in parentheses.
                    let init = self.unary()?;
                    lives.push(LiveDecl { ty, name, init, span: start.to(self.prev_span()) });
                    if !self.eat(Tok::Comma) {
                        break;
                    }
                }
            }
            self.expect(Tok::Gt)?;
            if self.eat(Tok::Lt) {
                let size = self.primary()?;
                if !matches!(&size.kind, ExprKind::Int(_)) && !matches!(&size.kind, ExprKind::Path(segments) if segments.len() == 1) {
                    return Err(Diag::new("the size of the stack is a whole number or a constant, in kilobytes", size.span));
                }
                stack = Some(Box::new(size));
                self.expect(Tok::Gt)?;
            }
        }
        Ok(Routine { lives, stack })
    }

    /// The result of a function: an optional passing mode, then the type.
    /// `ref<a> str` hands back a reference; without a mode the result is moved out.
    fn ret_spec(&mut self) -> PResult<RetSpec> {
        let Some(mode) = self.mode() else {
            return Ok(RetSpec { mode: Mode::Move, lifetime: None, ty: self.ty()?, explicit: false });
        };
        self.bump();
        let lifetime = match mode {
            Mode::Ref | Mode::Borrow => self.lifetime_arg()?,
            _ => None,
        };
        Ok(RetSpec { mode, lifetime, ty: self.ty()?, explicit: true })
    }

    /// Everything after the return type and name of a function.
    fn fn_rest(&mut self, start: Span, public: bool, ret: RetSpec, name: String, allow_no_body: bool) -> PResult<FnDecl> {
        let generics = self.generic_params()?;
        if !self.at(Tok::LParen) {
            return self.expected("`(` to start the parameter list");
        }
        self.bump();
        // `...` after the parameters of a C function: it takes more arguments, like `printf`.
        let mut variadic = false;
        let mut params = Vec::new();
        while !self.at(Tok::RParen) {
            if self.at(Tok::DotDot) && *self.peek_at(1) == Tok::Dot {
                self.bump();
                self.bump();
                variadic = true;
                break;
            }
            params.push(self.param()?);
            if !self.eat(Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen)?;
        // `as "name"`: what the function is called in C, if not the same. A name may be
        // given for one system only: `as "write" windows "_write"`.
        let mut c_name = None;
        if allow_no_body && self.eat_kw(Kw::As) {
            let Tok::Str(general) = self.peek().clone() else {
                return self.expected("the name the function has in C, as a text");
            };
            self.bump();
            c_name = Some(general);
            while let Tok::Ident(system) = self.peek().clone() {
                self.bump();
                let Tok::Str(special) = self.peek().clone() else {
                    return self.expected("the name the function has on that system, as a text");
                };
                self.bump();
                match system.as_str() {
                    "windows" | "linux" | "macos" => {
                        if system == std::env::consts::OS {
                            c_name = Some(special);
                        }
                    }
                    _ => return self.err(format!("`{system}` is not a system this knows: `windows`, `linux` or `macos`")),
                }
            }
        }
        let body = if self.at(Tok::Semi) {
            if !allow_no_body {
                return self.err("a function needs a body here");
            }
            self.bump();
            None
        } else {
            Some(self.block()?)
        };
        if variadic && body.is_some() {
            return Err(Diag::new("only a C function, declared in `extern`, takes more arguments with `...`", start.to(self.prev_span())));
        }
        Ok(FnDecl {
            public,
            ret_mode: ret.mode,
            ret_lifetime: ret.lifetime,
            ret: ret.ty,
            name,
            generics,
            params,
            body,
            c_name,
            variadic,
            routine: None,
            span: start.to(self.prev_span()),
        })
    }

    fn mode(&self) -> Option<Mode> {
        match self.peek() {
            Tok::Kw(Kw::Copy) => Some(Mode::Copy),
            Tok::Kw(Kw::Deep) => Some(Mode::Deep),
            Tok::Kw(Kw::Ref) => Some(Mode::Ref),
            Tok::Kw(Kw::Borrow) => Some(Mode::Borrow),
            Tok::Kw(Kw::Move) => Some(Mode::Move),
            _ => None,
        }
    }

    fn param(&mut self) -> PResult<Param> {
        let start = self.span();
        let Some(mode) = self.mode() else {
            return self.err("every parameter needs a passing mode: `copy`, `deep`, `ref`, `borrow` or `move`");
        };
        self.bump();
        let lifetime = match mode {
            Mode::Ref | Mode::Borrow => self.lifetime_arg()?,
            _ => None,
        };
        let kind = if self.eat_kw(Kw::SelfValue) {
            ParamKind::SelfParam
        } else {
            let ty = self.ty()?;
            let name = self.ident("a parameter name")?;
            ParamKind::Named { ty, name }
        };
        Ok(Param { mode, lifetime, kind, span: start.to(self.prev_span()) })
    }

    // ----- types -----

    /// The `<a>` in `ref<a> T`.
    fn lifetime_arg(&mut self) -> PResult<Option<String>> {
        if !self.eat(Tok::Lt) {
            return Ok(None);
        }
        let name = self.ident("a lifetime name")?;
        self.expect(Tok::Gt)?;
        Ok(Some(name))
    }

    fn can_start_type(&self) -> bool {
        match self.peek() {
            Tok::Prim(_) | Tok::TypeIdent(_) | Tok::LParen => true,
            Tok::Kw(Kw::Ref | Kw::Borrow | Kw::Failable | Kw::Errorable | Kw::Heap | Kw::Ptr | Kw::Dynamic | Kw::Group | Kw::Live) => true,
            // `function<...>` is a type; `function int(...) { ... }` is a closure.
            Tok::Kw(Kw::Function) => *self.peek_at(1) == Tok::Lt,
            // `routine function<...>` is the type of a routine as a value.
            Tok::Kw(Kw::Routine) => *self.peek_at(1) == Tok::Kw(Kw::Function) && *self.peek_at(2) == Tok::Lt,
            Tok::Ident(_) => *self.peek_at(1) == Tok::ColonColon,
            _ => false,
        }
    }

    /// A full type, including the `?`, `!` and `[]` suffixes.
    fn ty(&mut self) -> PResult<Type> {
        let start = self.span();
        if let Tok::Kw(kw @ (Kw::Ref | Kw::Borrow)) = *self.peek() {
            self.bump();
            let lifetime = self.lifetime_arg()?;
            let inner = Box::new(self.ty()?);
            let kind = if kw == Kw::Ref {
                TypeKind::Ref { lifetime, inner }
            } else {
                TypeKind::Borrow { lifetime, inner }
            };
            return Ok(Type { kind, span: start.to(self.prev_span()) });
        }

        let mut ty = self.base_type()?;
        loop {
            let kind = match self.peek() {
                Tok::Question => {
                    self.bump();
                    TypeKind::Failable(Box::new(ty))
                }
                Tok::Bang => {
                    self.bump();
                    // `int!ParseError`: an uppercase name right after `!` is the error type.
                    let error = match self.peek() {
                        Tok::TypeIdent(_) => Some(Box::new(self.path_type()?)),
                        _ => None,
                    };
                    TypeKind::Errorable(Box::new(ty), error)
                }
                Tok::LBracket => {
                    self.bump();
                    let kind = match *self.peek() {
                        Tok::RBracket => TypeKind::Slice(Box::new(ty)),
                        Tok::Int(len) => {
                            self.bump();
                            TypeKind::Array(Box::new(ty), len)
                        }
                        // The name of a constant.
                        Tok::Ident(_) => TypeKind::ArrayNamed(Box::new(ty), self.ident("an array length")?),
                        _ => return self.expected("an array length or `]`"),
                    };
                    self.expect(Tok::RBracket)?;
                    kind
                }
                _ => return Ok(ty),
            };
            ty = Type { kind, span: start.to(self.prev_span()) };
        }
    }

    /// A type without suffixes. Used after `new` and `as`, where `?` means "propagate".
    fn base_type(&mut self) -> PResult<Type> {
        let start = self.span();
        let kind = match *self.peek() {
            Tok::Prim(prim) => {
                self.bump();
                TypeKind::Prim(prim)
            }
            // `group` is the type of a group of tasks.
            Tok::Kw(Kw::Group) => {
                self.bump();
                TypeKind::Path(TypePath { segments: vec!["Group".to_string()], generics: Vec::new() })
            }
            // `routine function<int(copy char)>`: a routine as a value.
            Tok::Kw(Kw::Routine) => {
                self.bump();
                if self.at(Tok::Lt) {
                    return self.err("a routine as a value has no live values: write `routine function<...>`");
                }
                let function = self.base_type()?;
                if !matches!(function.kind, TypeKind::Function { .. }) {
                    return Err(Diag::new("`routine` in a type is followed by a function type: `routine function<int(copy char)>`", function.span));
                }
                TypeKind::Path(TypePath { segments: vec!["RoutineFn".to_string()], generics: vec![function] })
            }
            // `live<float>` keeps a live value of a task; `live<float, int>` keeps a pair.
            Tok::Kw(Kw::Live) => {
                self.bump();
                self.expect(Tok::Lt)?;
                let mut shown = self.comma_list(Tok::Gt, |p| p.ty())?;
                let inner = if shown.len() == 1 {
                    shown.remove(0)
                } else {
                    Type { kind: TypeKind::Tuple(shown), span: start.to(self.prev_span()) }
                };
                TypeKind::Path(TypePath { segments: vec!["Live".to_string()], generics: vec![inner] })
            }
            Tok::Kw(kw @ (Kw::Failable | Kw::Heap | Kw::Ptr)) => {
                self.bump();
                self.expect(Tok::Lt)?;
                let inner = Box::new(self.ty()?);
                self.expect(Tok::Gt)?;
                match kw {
                    Kw::Failable => TypeKind::Failable(inner),
                    Kw::Heap => TypeKind::Heap(inner),
                    _ => TypeKind::Ptr(inner),
                }
            }
            Tok::Kw(Kw::Errorable) => {
                self.bump();
                self.expect(Tok::Lt)?;
                let value = Box::new(self.ty()?);
                let error = if self.eat(Tok::Comma) { Some(Box::new(self.ty()?)) } else { None };
                self.expect(Tok::Gt)?;
                TypeKind::Errorable(value, error)
            }
            Tok::Kw(Kw::Dynamic) => {
                self.bump();
                self.expect(Tok::Lt)?;
                let types = self.comma_list(Tok::Gt, |p| p.ty())?;
                if types.is_empty() {
                    return Err(Diag::new("`dynamic` needs at least one enum or variant", start.to(self.prev_span())));
                }
                TypeKind::Dynamic(types)
            }
            Tok::Kw(Kw::Function) => {
                self.bump();
                self.expect(Tok::Lt)?;
                let ret = self.ret_spec()?;
                if !self.at(Tok::LParen) {
                    return self.expected("`(` with the parameters, as in `function<bool(ref int, ref int)>`");
                }
                self.bump();
                let params = self.comma_list(Tok::RParen, |p| {
                    let Some(mode) = p.mode() else {
                        return p.err("every parameter needs a passing mode: `copy`, `deep`, `ref`, `borrow` or `move`");
                    };
                    p.bump();
                    Ok((mode, p.ty()?))
                })?;
                self.expect(Tok::Gt)?;
                TypeKind::Function { params, ret_mode: ret.mode, ret: Box::new(ret.ty) }
            }
            Tok::LParen => {
                self.bump();
                let mut types = self.comma_list(Tok::RParen, |p| p.ty())?;
                if types.len() == 1 {
                    return Ok(types.remove(0));
                }
                TypeKind::Tuple(types)
            }
            Tok::TypeIdent(_) | Tok::Ident(_) => return self.path_type(),
            _ => return self.expected("a type"),
        };
        Ok(Type { kind, span: start.to(self.prev_span()) })
    }

    /// A named type: `Shape`, `Shape::Circle`, `std::io::File`, `List<int>`.
    fn path_type(&mut self) -> PResult<Type> {
        let start = self.span();
        let path = self.type_path()?;
        Ok(Type { kind: TypeKind::Path(path), span: start.to(self.prev_span()) })
    }

    fn type_path(&mut self) -> PResult<TypePath> {
        let mut segments = Vec::new();
        // Leading module names: `std::io::`.
        while let (Tok::Ident(name), Tok::ColonColon) = (self.peek(), self.peek_at(1)) {
            segments.push(name.clone());
            self.bump();
            self.bump();
        }
        segments.push(self.type_ident("a type name")?);
        while let (Tok::ColonColon, Tok::TypeIdent(name)) = (self.peek(), self.peek_at(1)) {
            segments.push(name.clone());
            self.bump();
            self.bump();
        }
        let generics = if self.at(Tok::Lt) { self.generic_args()? } else { Vec::new() };
        Ok(TypePath { segments, generics })
    }

    fn generic_args(&mut self) -> PResult<Vec<Type>> {
        self.expect(Tok::Lt)?;
        self.comma_list(Tok::Gt, |p| {
            // A lone lowercase name is a lifetime: `Parser<a>`.
            if let (Tok::Ident(name), false) = (p.peek(), *p.peek_at(1) == Tok::ColonColon) {
                let ty = Type { kind: TypeKind::Lifetime(name.clone()), span: p.span() };
                p.bump();
                return Ok(ty);
            }
            p.ty()
        })
    }

    // ----- statements -----

    fn block(&mut self) -> PResult<Block> {
        let start = self.span();
        if !self.at(Tok::LBrace) {
            return self.expected("`{`");
        }
        self.bump();
        let outer = std::mem::replace(&mut self.no_init, false);
        let mut stmts = Vec::new();
        while !self.at(Tok::RBrace) {
            if self.at(Tok::Eof) {
                return Err(Diag::new("this block is never closed", start));
            }
            // An error in one statement does not stop the rest from being read.
            let before = self.pos;
            match self.stmt() {
                Ok(stmt) => stmts.push(stmt),
                Err(diag) => {
                    self.diags.push(diag);
                    self.skip_statement(before);
                }
            }
        }
        self.bump();
        self.no_init = outer;
        Ok(Block { stmts, span: start.to(self.prev_span()) })
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        // `mut`, `stack` and `heap` (unless it is the type `heap<T>`) always start a declaration.
        let definite = match self.peek() {
            Tok::Kw(Kw::Mut | Kw::Stack) => true,
            Tok::Kw(Kw::Heap) => *self.peek_at(1) != Tok::Lt,
            _ => false,
        };
        if definite {
            return Ok(Stmt::Let(self.var_decl()?));
        }

        // `Type name = ...` and an expression can start with the same tokens
        // (`Shape s = ...` versus `Shape::Circle(1.0);`), so try the declaration
        // first and fall back to an expression.
        if self.can_start_type() {
            let start = self.span();
            let saved = self.pos;
            let attempt = self.ty();
            match attempt {
                Ok(ty)
                    if matches!(self.peek(), Tok::Ident(_))
                        && matches!(self.peek_at(1), Tok::Eq | Tok::Semi) =>
                {
                    let name = self.ident("a variable name")?;
                    return Ok(Stmt::Let(self.var_decl_rest(start, false, Storage::Auto, ty, name)?));
                }
                result => {
                    // These tokens can only start a type, so report the declaration error.
                    let only_type = matches!(
                        self.toks[saved].tok,
                        Tok::Prim(_) | Tok::Kw(Kw::Failable | Kw::Errorable | Kw::Heap | Kw::Ptr | Kw::Dynamic | Kw::Function | Kw::Group | Kw::Live)
                    );
                    if only_type {
                        result?;
                        self.ident("a variable name")?;
                        return self.expected("`=` or `;`");
                    }
                    self.pos = saved;
                }
            }
        }

        let block_like = matches!(
            self.peek(),
            Tok::LBrace | Tok::Kw(Kw::If | Kw::While | Kw::For | Kw::Switch | Kw::Unsafe | Kw::Mode)
        );
        if block_like {
            // Like in C, these need no `;` when used as a statement.
            let expr = self.primary()?;
            self.eat(Tok::Semi);
            return Ok(Stmt::Expr(expr));
        }

        let expr = self.expr()?;
        self.expect(Tok::Semi)?;
        Ok(Stmt::Expr(expr))
    }

    /// `[mut] [stack|heap] Type name [= value];`
    fn var_decl(&mut self) -> PResult<VarDecl> {
        let start = self.span();
        let mutable = self.eat_kw(Kw::Mut);
        let storage = if self.at_kw(Kw::Heap) && *self.peek_at(1) != Tok::Lt {
            self.bump();
            Storage::Heap
        } else if self.eat_kw(Kw::Stack) {
            Storage::Stack
        } else {
            Storage::Auto
        };
        let ty = self.ty()?;
        let name = self.ident("a variable name")?;
        self.var_decl_rest(start, mutable, storage, ty, name)
    }

    fn var_decl_rest(&mut self, start: Span, mutable: bool, storage: Storage, ty: Type, name: String) -> PResult<VarDecl> {
        let mut init = if self.eat(Tok::Eq) { Some(self.expr()?) } else { None };
        // `group tasks;` is a group with no tasks in it yet.
        let is_group = matches!(&ty.kind, TypeKind::Path(path) if path.segments.len() == 1 && path.segments[0] == "Group" && path.generics.is_empty());
        if init.is_none() && is_group {
            init = Some(Expr { kind: ExprKind::New { ty: ty.clone(), args: Vec::new() }, span: ty.span });
        }
        // `live<float> progress;` and `live<float>[25] all;` are empty until an `invoke`
        // names them.
        if init.is_none() && holds_lives(&ty) {
            let empty = PathSegment { name: "hkl_empty".to_string(), generics: vec![ty.clone()] };
            let callee = Expr { kind: ExprKind::Path(vec![empty]), span: ty.span };
            init = Some(Expr { kind: ExprKind::Call { callee: Box::new(callee), args: Vec::new() }, span: ty.span });
        }
        self.expect(Tok::Semi)?;
        Ok(VarDecl { constant: false, mutable, storage, ty, name, init, span: start.to(self.prev_span()) })
    }

    // ----- expressions -----

    fn expr(&mut self) -> PResult<Expr> {
        let start = self.span();
        let lhs = self.range()?;
        let op = match self.peek() {
            Tok::Eq => None,
            Tok::PlusEq => Some(BinOp::Add),
            Tok::MinusEq => Some(BinOp::Sub),
            Tok::StarEq => Some(BinOp::Mul),
            Tok::SlashEq => Some(BinOp::Div),
            Tok::PercentEq => Some(BinOp::Rem),
            _ => return Ok(lhs),
        };
        self.bump();
        let value = self.expr()?;
        Ok(Expr {
            kind: ExprKind::Assign { op, target: Box::new(lhs), value: Box::new(value) },
            span: start.to(self.prev_span()),
        })
    }

    fn range(&mut self) -> PResult<Expr> {
        let start = self.span();
        let lo = self.binary(1)?;
        if !self.eat(Tok::DotDot) {
            return Ok(lo);
        }
        let hi = self.binary(1)?;
        Ok(Expr {
            kind: ExprKind::Range { lo: Box::new(lo), hi: Box::new(hi) },
            span: start.to(self.prev_span()),
        })
    }

    /// The binary operator at the cursor: operator, precedence, token count.
    fn binop(&self) -> Option<(BinOp, u8, usize)> {
        Some(match self.peek() {
            Tok::OrOr => (BinOp::Or, 1, 1),
            Tok::AndAnd => (BinOp::And, 2, 1),
            Tok::EqEq => (BinOp::Eq, 3, 1),
            Tok::Ne => (BinOp::Ne, 3, 1),
            Tok::Lt => (BinOp::Lt, 3, 1),
            Tok::Le => (BinOp::Le, 3, 1),
            Tok::Ge => (BinOp::Ge, 3, 1),
            Tok::Gt => {
                // Two `>` with nothing between them are a right shift.
                let next = &self.toks[(self.pos + 1).min(self.toks.len() - 1)];
                if next.tok == Tok::Gt && next.span.start == self.span().end {
                    (BinOp::Shr, 7, 2)
                } else {
                    (BinOp::Gt, 3, 1)
                }
            }
            Tok::Pipe => (BinOp::BitOr, 4, 1),
            Tok::Caret => (BinOp::BitXor, 5, 1),
            Tok::Amp => (BinOp::BitAnd, 6, 1),
            Tok::Shl => (BinOp::Shl, 7, 1),
            Tok::Plus => (BinOp::Add, 8, 1),
            Tok::Minus => (BinOp::Sub, 8, 1),
            Tok::Star => (BinOp::Mul, 9, 1),
            Tok::Slash => (BinOp::Div, 9, 1),
            Tok::Percent => (BinOp::Rem, 9, 1),
            _ => return None,
        })
    }

    fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
        let start = self.span();
        let mut lhs = self.cast()?;
        while let Some((op, prec, len)) = self.binop() {
            if prec < min_prec {
                break;
            }
            for _ in 0..len {
                self.bump();
            }
            let rhs = self.binary(prec + 1)?;
            lhs = Expr {
                kind: ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) },
                span: start.to(self.prev_span()),
            };
        }
        Ok(lhs)
    }

    fn cast(&mut self) -> PResult<Expr> {
        let start = self.span();
        let mut expr = self.unary()?;
        while self.eat_kw(Kw::As) {
            let ty = self.base_type()?;
            expr = Expr {
                kind: ExprKind::Cast { expr: Box::new(expr), ty },
                span: start.to(self.prev_span()),
            };
        }
        Ok(expr)
    }

    fn unary(&mut self) -> PResult<Expr> {
        let start = self.span();
        let op = match self.peek() {
            Tok::Minus => Some(UnOp::Neg),
            Tok::Bang => Some(UnOp::Not),
            Tok::Tilde => Some(UnOp::BitNot),
            Tok::Star => Some(UnOp::Deref),
            _ => None,
        };
        let kind = if let Some(op) = op {
            self.bump();
            ExprKind::Unary { op, expr: Box::new(self.unary()?) }
        } else if self.at_kw(Kw::Heap) {
            self.bump();
            let mut held = self.unary()?;
            // `heap function ...`: the closure keeps what it captures in the allocation.
            if let ExprKind::Closure(closure) = &mut held.kind {
                closure.owning = true;
            }
            ExprKind::Heap(Box::new(held))
        } else if let Some(mode) = self.mode() {
            self.bump();
            ExprKind::Mode { mode, expr: Box::new(self.unary()?) }
        } else if self.eat_kw(Kw::Invoke) {
            // `invoke<progress, stage> work()`: where the live values of the task are kept.
            let lives = if self.eat(Tok::Lt) { self.comma_list(Tok::Gt, |p| p.unary())? } else { Vec::new() };
            let call = self.postfix()?;
            if !matches!(call.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
                return Err(Diag::new("`invoke` starts the call of a routine as a task: `invoke work(1)`", call.span));
            }
            let group = if self.eat_kw(Kw::In) { Some(Box::new(self.unary()?)) } else { None };
            ExprKind::Invoke { call: Box::new(call), group, lives }
        } else if self.eat_kw(Kw::Wait) {
            ExprKind::Wait(Box::new(self.unary()?))
        } else if self.eat_kw(Kw::Cancel) {
            // `cancel tasks` asks the tasks of a group to stop: `(ref tasks).stop()`.
            let tasks = self.unary()?;
            let recv = match tasks.kind {
                ExprKind::Mode { .. } => tasks,
                _ => Expr { span: tasks.span, kind: ExprKind::Mode { mode: Mode::Ref, expr: Box::new(tasks) } },
            };
            ExprKind::MethodCall { recv: Box::new(recv), name: "stop".to_string(), args: Vec::new() }
        } else {
            return self.postfix();
        };
        Ok(Expr { kind, span: start.to(self.prev_span()) })
    }

    fn args(&mut self) -> PResult<Vec<Expr>> {
        self.expect(Tok::LParen)?;
        self.comma_list(Tok::RParen, |p| p.expr())
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let start = self.span();
        let mut expr = self.primary()?;
        loop {
            let kind = match self.peek() {
                Tok::LParen => ExprKind::Call { callee: Box::new(expr), args: self.args()? },
                Tok::Dot => {
                    self.bump();
                    if let Tok::Int(index) = *self.peek() {
                        self.bump();
                        ExprKind::TupleField { recv: Box::new(expr), index }
                    } else {
                        let name = self.ident("a field or method name")?;
                        if self.at(Tok::LParen) {
                            ExprKind::MethodCall { recv: Box::new(expr), name, args: self.args()? }
                        } else {
                            ExprKind::Field { recv: Box::new(expr), name }
                        }
                    }
                }
                Tok::LBracket => {
                    self.bump();
                    let outer = std::mem::replace(&mut self.no_init, false);
                    let index = self.expr()?;
                    self.no_init = outer;
                    self.expect(Tok::RBracket)?;
                    ExprKind::Index { recv: Box::new(expr), index: Box::new(index) }
                }
                Tok::Question => {
                    self.bump();
                    ExprKind::Try(Box::new(expr))
                }
                _ => return Ok(expr),
            };
            expr = Expr { kind, span: start.to(self.prev_span()) };
        }
    }

    fn primary(&mut self) -> PResult<Expr> {
        let start = self.span();
        let kind = match self.peek().clone() {
            Tok::Kw(Kw::Format) => {
                self.bump();
                let Tok::FormatStr(pieces) = self.peek().clone() else {
                    return self.expected("a text after `format`, as in `format \"total: {total}\"`");
                };
                self.bump();
                let mut parts = Vec::new();
                for piece in pieces {
                    match piece {
                        FormatPiece::Text(text) => parts.push(FormatPart::Text(text)),
                        // What is between the braces is an expression.
                        FormatPiece::Code(toks) => {
                            let mut inner = Parser { toks, pos: 0, no_init: false, diags: Vec::new(), in_parts: false };
                            let value = inner.expr()?;
                            if !inner.at(Tok::Eof) {
                                return inner.expected("`}`");
                            }
                            self.diags.append(&mut inner.diags);
                            parts.push(FormatPart::Value(value));
                        }
                    }
                }
                ExprKind::Format(parts)
            }
            Tok::Kw(Kw::Function) if *self.peek_at(1) != Tok::Lt => {
                self.bump();
                let ret = self.ret_spec()?;
                if !self.at(Tok::LParen) {
                    return self.expected("`(` to start the parameter list of the closure");
                }
                self.bump();
                let params = self.comma_list(Tok::RParen, |p| {
                    let param = p.param()?;
                    if matches!(param.kind, ParamKind::SelfParam) {
                        return Err(Diag::new("a closure has no `self` parameter: capture it, as in `with (ref self)`", param.span));
                    }
                    Ok(param)
                })?;
                let captures = if self.eat_kw(Kw::With) {
                    self.expect(Tok::LParen)?;
                    self.comma_list(Tok::RParen, |p| {
                        let start = p.span();
                        let mode = match p.mode() {
                            Some(mode @ (Mode::Copy | Mode::Ref | Mode::Borrow | Mode::Move)) => mode,
                            Some(_) => return p.err("a closure captures with `copy`, `ref`, `borrow` or `move`"),
                            None => return p.err("say how the closure captures this variable: `copy`, `ref` or `borrow`"),
                        };
                        p.bump();
                        let at = p.span();
                        let kind = if p.eat_kw(Kw::SelfValue) {
                            ExprKind::SelfValue
                        } else {
                            ExprKind::Path(vec![PathSegment { name: p.ident("the name of a variable to capture")?, generics: Vec::new() }])
                        };
                        let inner = Expr { kind, span: at.to(p.prev_span()) };
                        Ok(Expr { kind: ExprKind::Mode { mode, expr: Box::new(inner) }, span: start.to(p.prev_span()) })
                    })?
                } else {
                    Vec::new()
                };
                let body = self.block()?;
                ExprKind::Closure(Box::new(Closure { ret_mode: ret.mode, ret: ret.ty, params, captures, owning: false, body }))
            }
            Tok::Int(v) => {
                self.bump();
                ExprKind::Int(v)
            }
            Tok::Float(v) => {
                self.bump();
                ExprKind::Float(v)
            }
            Tok::Str(s) => {
                self.bump();
                ExprKind::Str(s)
            }
            Tok::Char(c) => {
                self.bump();
                ExprKind::Char(c)
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Kw(Kw::SelfValue) => {
                self.bump();
                ExprKind::SelfValue
            }
            Tok::Kw(Kw::NoneValue) => {
                self.bump();
                ExprKind::None
            }
            Tok::Ident(_) | Tok::TypeIdent(_) => {
                let saved = self.pos;
                let path = self.expr_path()?;
                let names_type = path.last().is_some_and(|s| s.name.starts_with(|c: char| c.is_ascii_uppercase()));
                let opens_init = self.at(Tok::LBrace)
                    && (*self.peek_at(1) == Tok::RBrace
                        || (matches!(self.peek_at(1), Tok::Ident(_)) && *self.peek_at(2) == Tok::Eq));
                if names_type && opens_init && !self.no_init {
                    self.pos = saved;
                    let ty = self.path_type()?;
                    ExprKind::Init { ty, fields: self.field_inits()? }
                } else {
                    ExprKind::Path(path)
                }
            }
            Tok::Kw(Kw::New) => {
                self.bump();
                let ty = self.base_type()?;
                if !self.at(Tok::LParen) {
                    return self.expected("`(` with the constructor arguments");
                }
                ExprKind::New { ty, args: self.args()? }
            }
            Tok::LParen => {
                self.bump();
                if self.eat(Tok::RParen) {
                    ExprKind::Tuple(Vec::new())
                } else {
                    let outer = std::mem::replace(&mut self.no_init, false);
                    let first = self.expr()?;
                    self.no_init = outer;
                    if self.eat(Tok::RParen) {
                        // Parentheses only group; they leave no node behind.
                        return Ok(first);
                    }
                    self.expect(Tok::Comma)?;
                    let mut items = vec![first];
                    items.extend(self.comma_list(Tok::RParen, |p| p.expr())?);
                    ExprKind::Tuple(items)
                }
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                let mut repeat = None;
                while !self.at(Tok::RBracket) {
                    items.push(self.expr()?);
                    // `[value; count]`
                    if items.len() == 1 && self.eat(Tok::Semi) {
                        repeat = Some(self.expr()?);
                        break;
                    }
                    if !self.eat(Tok::Comma) {
                        break;
                    }
                }
                self.expect(Tok::RBracket)?;
                match repeat {
                    Some(count) => ExprKind::Repeat { value: Box::new(items.remove(0)), count: Box::new(count) },
                    None => ExprKind::Array(items),
                }
            }
            Tok::LBrace => ExprKind::Block(self.block()?),
            Tok::Kw(Kw::Unsafe) => {
                self.bump();
                ExprKind::Unsafe(self.block()?)
            }
            Tok::Kw(Kw::Mode) => {
                self.bump();
                let Some(mode) = self.mode() else {
                    return self.expected("a mode: `copy`, `deep`, `ref`, `borrow` or `move`");
                };
                self.bump();
                let vars = if self.at(Tok::LParen) {
                    let list_start = self.bump().span;
                    let vars = self.comma_list(Tok::RParen, |p| {
                        if p.eat_kw(Kw::SelfValue) { Ok("self".to_string()) } else { p.ident("a variable name") }
                    })?;
                    if vars.is_empty() {
                        return Err(Diag::new(
                            "list at least one variable, or leave out the parentheses to cover all variables",
                            list_start.to(self.prev_span()),
                        ));
                    }
                    Some(vars)
                } else {
                    None
                };
                ExprKind::ModeBlock { mode, vars, body: self.block()? }
            }
            Tok::Kw(Kw::If) => return self.if_expr(),
            Tok::Kw(Kw::While) => {
                self.bump();
                let cond = Box::new(self.header_expr()?);
                ExprKind::While { cond, body: self.block()? }
            }
            Tok::Kw(Kw::For) if matches!(self.peek_at(1), Tok::Ident(_)) => {
                // `for field in self { ... }`: the fields of a value, in an `auto` method.
                self.bump();
                let var = self.ident("a name for the field")?;
                self.expect_kw(Kw::In)?;
                if !self.eat_kw(Kw::SelfValue) {
                    return self.err("the fields of a value are walked with `for field in self { ... }`; any other loop is written `for (Type name in values) { ... }`");
                }
                ExprKind::FieldLoop { var, body: self.block()? }
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                if !self.eat(Tok::LParen) {
                    return self.err("a `for` loop is written `for (Type name in values) { ... }`");
                }
                let mutable = self.eat_kw(Kw::Mut);
                let ty = self.ty()?;
                let var = self.ident("a loop variable name")?;
                self.expect_kw(Kw::In)?;
                let iter = Box::new(self.expr()?);
                self.expect(Tok::RParen)?;
                ExprKind::For { mutable, ty, var, iter, body: self.block()? }
            }
            Tok::Kw(Kw::Switch) => {
                self.bump();
                self.expect_kw(Kw::By)?;
                let subject = Box::new(self.header_expr()?);
                self.expect(Tok::LBrace)?;
                let mut arms = Vec::new();
                while !self.at(Tok::RBrace) {
                    arms.push(self.arm()?);
                }
                self.bump();
                ExprKind::Switch { subject, arms }
            }
            Tok::Kw(Kw::Return) => {
                self.bump();
                let value = match self.peek() {
                    Tok::Semi | Tok::RBrace | Tok::RParen | Tok::Comma => None,
                    _ => Some(Box::new(self.expr()?)),
                };
                ExprKind::Return(value)
            }
            Tok::Kw(Kw::Break) => {
                self.bump();
                ExprKind::Break
            }
            Tok::Kw(Kw::Continue) => {
                self.bump();
                ExprKind::Continue
            }
            _ => return self.expected("an expression"),
        };
        Ok(Expr { kind, span: start.to(self.prev_span()) })
    }

    /// An expression directly followed by the `{` of a body.
    fn header_expr(&mut self) -> PResult<Expr> {
        let outer = std::mem::replace(&mut self.no_init, true);
        let expr = self.expr();
        self.no_init = outer;
        expr
    }

    /// The `{ data = data; size = size; }` of a field initialiser.
    fn field_inits(&mut self) -> PResult<Vec<FieldInit>> {
        self.expect(Tok::LBrace)?;
        let outer = std::mem::replace(&mut self.no_init, false);
        let mut fields = Vec::new();
        while !self.at(Tok::RBrace) {
            let start = self.span();
            let name = self.ident("a field name")?;
            self.expect(Tok::Eq)?;
            let value = self.expr()?;
            self.expect(Tok::Semi)?;
            fields.push(FieldInit { name, value, span: start.to(self.prev_span()) });
        }
        self.bump();
        self.no_init = outer;
        Ok(fields)
    }

    /// `x`, `std::io::read`, `Shape::Circle`, `List<int>::filled`, `max::<int>`.
    fn expr_path(&mut self) -> PResult<Vec<PathSegment>> {
        let mut segments = Vec::new();
        loop {
            let (name, is_type) = match self.peek().clone() {
                Tok::Ident(name) => (name, false),
                Tok::TypeIdent(name) => (name, true),
                _ => return self.expected("a name"),
            };
            self.bump();
            // After an uppercase name, `<` always opens generic arguments.
            let mut generics = if is_type && self.at(Tok::Lt) { self.generic_args()? } else { Vec::new() };
            // After a lowercase name they need `::<`, because `a < b` is a comparison.
            if self.at(Tok::ColonColon) && *self.peek_at(1) == Tok::Lt {
                self.bump();
                generics = self.generic_args()?;
            }
            segments.push(PathSegment { name, generics });
            if !self.eat(Tok::ColonColon) {
                return Ok(segments);
            }
        }
    }

    fn if_expr(&mut self) -> PResult<Expr> {
        let start = self.span();
        self.expect_kw(Kw::If)?;
        let cond = Box::new(self.header_expr()?);
        let then = self.block()?;
        let els = if self.eat_kw(Kw::Else) {
            if self.at_kw(Kw::If) {
                Some(Box::new(self.if_expr()?))
            } else {
                let block_start = self.span();
                let block = self.block()?;
                Some(Box::new(Expr { kind: ExprKind::Block(block), span: block_start.to(self.prev_span()) }))
            }
        } else {
            None
        };
        Ok(Expr { kind: ExprKind::If { cond, then, els }, span: start.to(self.prev_span()) })
    }

    fn arm(&mut self) -> PResult<Arm> {
        let start = self.span();
        let pattern = self.pattern()?;
        self.expect(Tok::FatArrow)?;
        let body = if self.at(Tok::LBrace) {
            // A block body ends the arm; a comma after it is optional.
            let block_start = self.span();
            let block = self.block()?;
            self.eat(Tok::Comma);
            Expr { kind: ExprKind::Block(block), span: block_start.to(self.prev_span()) }
        } else {
            let body = self.expr()?;
            if !self.at(Tok::RBrace) {
                self.expect(Tok::Comma)?;
            }
            body
        };
        Ok(Arm { pattern, body, span: start.to(self.prev_span()) })
    }

    /// Whether a pattern starts at the cursor. Decides whether `Shape::Circle` or `some`
    /// is followed by a pattern for what it carries.
    fn at_pattern(&self) -> bool {
        matches!(
            self.peek(),
            Tok::Ident(_)
                | Tok::TypeIdent(_)
                | Tok::Int(_)
                | Tok::Float(_)
                | Tok::Str(_)
                | Tok::Char(_)
                | Tok::Minus
                | Tok::Kw(Kw::True | Kw::False | Kw::NoneValue)
        )
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        let start = self.span();
        let kind = match self.peek() {
            Tok::Kw(Kw::Default) => {
                self.bump();
                PatternKind::Default
            }
            Tok::Kw(Kw::Else) => return self.err("the catch-all arm is written `default => ...`"),
            Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::Char(_) | Tok::Minus | Tok::Kw(Kw::True | Kw::False) => {
                PatternKind::Literal(self.unary()?)
            }
            Tok::Kw(Kw::NoneValue) => {
                self.bump();
                PatternKind::Outcome { case: Outcome::None, inner: None }
            }
            // `some`, `ok` and `error` are ordinary names everywhere else, and here too
            // when nothing follows them that they could carry.
            Tok::Ident(word)
                if matches!(word.as_str(), "some" | "ok" | "error")
                    && *self.peek_at(1) != Tok::ColonColon
                    && (self.pos == 0 || !self.in_parts || self.next_is_pattern()) =>
            {
                let case = match word.as_str() {
                    "some" => Outcome::Some,
                    "ok" => Outcome::Ok,
                    _ => Outcome::Error,
                };
                self.bump();
                let inner = if self.at_pattern() { Some(Box::new(self.sub_pattern()?)) } else { None };
                PatternKind::Outcome { case, inner }
            }
            Tok::Ident(_) if *self.peek_at(1) != Tok::ColonColon => PatternKind::Binding(self.ident("a name for the value")?),
            Tok::TypeIdent(_) | Tok::Ident(_) => {
                let path = self.type_path()?;
                // What the variant carries: several patterns in parentheses, or one without.
                let parts = if self.eat(Tok::LParen) {
                    self.comma_list(Tok::RParen, |p| p.sub_pattern())?
                } else if self.at_pattern() {
                    vec![self.sub_pattern()?]
                } else {
                    Vec::new()
                };
                PatternKind::Variant { path, parts }
            }
            _ => return self.expected("a pattern: an enum variant, a literal, a name or `default`"),
        };
        Ok(Pattern { kind, span: start.to(self.prev_span()) })
    }

    /// A pattern for something a variant or a case carries.
    fn sub_pattern(&mut self) -> PResult<Pattern> {
        let outer = std::mem::replace(&mut self.in_parts, true);
        let pattern = self.pattern();
        self.in_parts = outer;
        pattern
    }

    /// Whether the token after the cursor starts a pattern.
    fn next_is_pattern(&self) -> bool {
        matches!(
            self.peek_at(1),
            Tok::Ident(_)
                | Tok::TypeIdent(_)
                | Tok::Int(_)
                | Tok::Float(_)
                | Tok::Str(_)
                | Tok::Char(_)
                | Tok::Minus
                | Tok::Kw(Kw::True | Kw::False | Kw::NoneValue)
        )
    }
}

/// Whether a type is `live<T>` or an array of those.
fn holds_lives(ty: &Type) -> bool {
    match &ty.kind {
        TypeKind::Path(path) => path.segments.len() == 1 && path.segments[0] == "Live" && path.generics.len() == 1,
        TypeKind::Array(inner, _) | TypeKind::ArrayNamed(inner, _) => holds_lives(inner),
        _ => false,
    }
}
