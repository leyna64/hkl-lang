//! Turns source text into tokens.

use std::path::Path;

use crate::diag::Diag;
use crate::token::{FormatPiece, Kw, PrimTy, Span, Tok, Token};

pub fn lex(src: &str) -> Result<Vec<Token>, Diag> {
    lex_at(src, 0)
}

/// Like `lex`, with every position shifted by `base`. A program made of several files
/// numbers its positions through all of them, so each file starts where the last ended.
pub fn lex_at(src: &str, base: usize) -> Result<Vec<Token>, Diag> {
    lex_in(src, base, None)
}

/// Like `lex_at`, for a file in the directory `dir`: `embed "name"` reads the file
/// with that name from there.
pub fn lex_in(src: &str, base: usize, dir: Option<&Path>) -> Result<Vec<Token>, Diag> {
    let mut lexer = Lexer { src, bytes: src.as_bytes(), pos: 0, base, after_dot: false, after_format: false, dir };
    let mut tokens = Vec::new();
    loop {
        let token = lexer.next_token()?;
        let done = token.tok == Tok::Eof;
        tokens.push(token);
        if done {
            return Ok(tokens);
        }
    }
}

struct Lexer<'a> {
    /// Added to every position this lexer reports.
    base: usize,
    /// Whether the previous token was a `.`: then digits are a tuple part, as in `pair.0.1`.
    after_dot: bool,
    /// Whether the previous token was `format`: then a text is read with its `{...}` parts.
    after_format: bool,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    /// The directory of the file being read, if it is one on disk.
    dir: Option<&'a Path>,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

impl Lexer<'_> {
    fn peek(&self) -> u8 {
        self.peek_at(0)
    }

    /// The byte `n` positions ahead, or 0 at the end of the input.
    fn peek_at(&self, n: usize) -> u8 {
        self.bytes.get(self.pos + n).copied().unwrap_or(0)
    }

    fn err<T>(&self, msg: impl Into<String>, start: usize) -> Result<T, Diag> {
        Err(Diag::new(msg, Span::new(self.base + start, self.base + self.pos.max(start + 1))))
    }

    fn skip_trivia(&mut self) -> Result<(), Diag> {
        loop {
            match self.peek() {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'/' if self.peek_at(1) == b'/' => {
                    while self.pos < self.bytes.len() && self.peek() != b'\n' {
                        self.pos += 1;
                    }
                }
                b'/' if self.peek_at(1) == b'*' => {
                    let start = self.pos;
                    self.pos += 2;
                    loop {
                        if self.pos >= self.bytes.len() {
                            self.pos = start + 2;
                            return self.err("this block comment is never closed", start);
                        }
                        if self.peek() == b'*' && self.peek_at(1) == b'/' {
                            self.pos += 2;
                            break;
                        }
                        self.pos += 1;
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn next_token(&mut self) -> Result<Token, Diag> {
        self.skip_trivia()?;
        let start = self.pos;
        if start >= self.bytes.len() {
            return Ok(Token { tok: Tok::Eof, span: Span::new(self.base + start, self.base + start) });
        }

        let b = self.peek();
        let tok = if is_ident_start(b) {
            self.word()
        } else if b.is_ascii_digit() {
            self.number()?
        } else if b == b'"' && self.after_format {
            self.format_string()?
        } else if b == b'"' {
            self.string()?
        } else if b == b'\'' {
            self.char_literal()?
        } else {
            self.punct()?
        };
        // `embed "name"` is the content of that file, as a text.
        let tok = if tok == Tok::Kw(Kw::Embed) { self.embed(start)? } else { tok };
        self.after_dot = tok == Tok::Dot;
        self.after_format = tok == Tok::Kw(Kw::Format);
        Ok(Token { tok, span: Span::new(self.base + start, self.base + self.pos) })
    }

    /// What follows `embed`: the name of a file, whose content the whole becomes.
    fn embed(&mut self, start: usize) -> Result<Tok, Diag> {
        self.skip_trivia()?;
        if self.peek() != b'"' {
            return self.err("`embed` is followed by the name of a file, as a text: `embed \"notes.txt\"`", start);
        }
        let Tok::Str(name) = self.string()? else { unreachable!() };
        let Some(dir) = self.dir else {
            return self.err("`embed` only works in a file that is read from disk", start);
        };
        match std::fs::read_to_string(dir.join(&name)) {
            Ok(text) => Ok(Tok::Str(text)),
            Err(_) => self.err(format!("cannot read the file `{name}` to put its content here"), start),
        }
    }

    fn word(&mut self) -> Tok {
        let start = self.pos;
        while is_ident_continue(self.peek()) {
            self.pos += 1;
        }
        let text = &self.src[start..self.pos];
        if text.as_bytes()[0].is_ascii_uppercase() {
            Tok::TypeIdent(text.to_string())
        } else if let Some(kw) = Kw::from_word(text) {
            Tok::Kw(kw)
        } else if let Some(prim) = PrimTy::from_word(text) {
            Tok::Prim(prim)
        } else {
            Tok::Ident(text.to_string())
        }
    }

    fn digits(&mut self, valid: fn(u8) -> bool) -> String {
        let mut out = String::new();
        while valid(self.peek()) || self.peek() == b'_' {
            if self.peek() != b'_' {
                out.push(self.peek() as char);
            }
            self.pos += 1;
        }
        out
    }

    fn number(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        let radix = match (self.peek(), self.peek_at(1)) {
            (b'0', b'x' | b'X') => 16,
            (b'0', b'b' | b'B') => 2,
            _ => 10,
        };

        let tok = if radix != 10 {
            self.pos += 2;
            let text = self.digits(|b| b.is_ascii_alphanumeric());
            match u64::from_str_radix(&text, radix) {
                Ok(v) => Tok::Int(v),
                Err(_) if text.is_empty() => return self.err("this number has no digits", start),
                Err(_) => return self.err("this is not a valid number for its base, or it does not fit in 64 bits", start),
            }
        } else {
            let mut text = self.digits(|b| b.is_ascii_digit());
            let mut is_float = false;
            // `1.5` is a float, but `1..5` is a range and `1.foo` is a member access.
            if !self.after_dot && self.peek() == b'.' && self.peek_at(1).is_ascii_digit() {
                is_float = true;
                self.pos += 1;
                text.push('.');
                text.push_str(&self.digits(|b| b.is_ascii_digit()));
            }
            if matches!(self.peek(), b'e' | b'E') {
                let sign = matches!(self.peek_at(1), b'+' | b'-') as usize;
                if self.peek_at(1 + sign).is_ascii_digit() {
                    is_float = true;
                    text.push('e');
                    if sign == 1 {
                        text.push(self.peek_at(1) as char);
                    }
                    self.pos += 1 + sign;
                    text.push_str(&self.digits(|b| b.is_ascii_digit()));
                }
            }
            if is_float {
                match text.parse::<f64>() {
                    Ok(v) => Tok::Float(v),
                    Err(_) => return self.err("this is not a valid number", start),
                }
            } else {
                match text.parse::<u64>() {
                    Ok(v) => Tok::Int(v),
                    Err(_) => return self.err("this number does not fit in 64 bits", start),
                }
            }
        };

        if is_ident_continue(self.peek()) {
            while is_ident_continue(self.peek()) {
                self.pos += 1;
            }
            return self.err("a number cannot be followed directly by letters", start);
        }
        Ok(tok)
    }

    /// Reads one character of a string or character literal, resolving escapes.
    fn literal_char(&mut self, literal_start: usize) -> Result<char, Diag> {
        let Some(c) = self.src[self.pos..].chars().next() else {
            return self.err("this literal is never closed", literal_start);
        };
        self.pos += c.len_utf8();
        if c != '\\' {
            return Ok(c);
        }

        let escape_start = self.pos - 1;
        let e = self.peek();
        self.pos += 1;
        Ok(match e {
            b'n' => '\n',
            b't' => '\t',
            b'r' => '\r',
            b'0' => '\0',
            b'\\' => '\\',
            b'"' => '"',
            b'\'' => '\'',
            b'x' => {
                let hex = self.src.get(self.pos..self.pos + 2).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) if v < 0x80 => {
                        self.pos += 2;
                        v as char
                    }
                    _ => return self.err("`\\x` needs two hex digits with a value below 80", escape_start),
                }
            }
            b'u' => {
                let rest = &self.src[self.pos..];
                let code = rest
                    .strip_prefix('{')
                    .and_then(|r| r.find('}').map(|end| &r[..end]))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok().map(|v| (v, hex.len())));
                match code.and_then(|(v, len)| char::from_u32(v).map(|c| (c, len))) {
                    Some((c, len)) => {
                        self.pos += len + 2;
                        c
                    }
                    None => return self.err("`\\u` needs a Unicode code point like `\\u{1F600}`", escape_start),
                }
            }
            _ => return self.err("unknown escape sequence", escape_start),
        })
    }

    /// The text after `format`. What is between `{` and `}` is code, read as tokens
    /// right here so that they keep their places in the file. `{{` and `}}` are braces.
    fn format_string(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        let mut pieces = Vec::new();
        let mut text = String::new();
        loop {
            match self.peek() {
                b'"' => {
                    self.pos += 1;
                    if !text.is_empty() {
                        pieces.push(FormatPiece::Text(text));
                    }
                    return Ok(Tok::FormatStr(pieces));
                }
                0 | b'\n' if self.pos >= self.bytes.len() || self.peek() == b'\n' => {
                    self.pos = start + 1;
                    return self.err("this string is never closed", start);
                }
                b'{' if self.peek_at(1) == b'{' => {
                    text.push('{');
                    self.pos += 2;
                }
                b'}' if self.peek_at(1) == b'}' => {
                    text.push('}');
                    self.pos += 2;
                }
                b'}' => {
                    let at = self.pos;
                    self.pos += 1;
                    return self.err("a `}` in a `format` text is written `}}`", at);
                }
                b'{' => {
                    let open = self.pos;
                    self.pos += 1;
                    let code_start = self.pos;
                    let mut depth = 0;
                    loop {
                        match self.peek() {
                            0 | b'\n' => {
                                self.pos = open + 1;
                                return self.err("this `{` is never closed: a `{` in a `format` text is written `{{`", open);
                            }
                            // A text inside the code may hold braces of its own.
                            b'"' => {
                                self.pos += 1;
                                while !matches!(self.peek(), b'"' | 0 | b'\n') {
                                    self.pos += if self.peek() == b'\\' { 2 } else { 1 };
                                }
                                self.pos += 1;
                            }
                            b'{' => {
                                depth += 1;
                                self.pos += 1;
                            }
                            b'}' if depth == 0 => break,
                            b'}' => {
                                depth -= 1;
                                self.pos += 1;
                            }
                            _ => self.pos += 1,
                        }
                    }
                    let code = &self.src[code_start..self.pos];
                    self.pos += 1;
                    if code.trim().is_empty() {
                        return self.err("there is nothing between `{` and `}`", open);
                    }
                    if !text.is_empty() {
                        pieces.push(FormatPiece::Text(std::mem::take(&mut text)));
                    }
                    pieces.push(FormatPiece::Code(lex_in(code, self.base + code_start, self.dir)?));
                }
                _ => text.push(self.literal_char(start)?),
            }
        }
    }

    fn string(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                b'"' => {
                    self.pos += 1;
                    return Ok(Tok::Str(out));
                }
                0 | b'\n' if self.pos >= self.bytes.len() || self.peek() == b'\n' => {
                    self.pos = start + 1;
                    return self.err("this string is never closed", start);
                }
                _ => out.push(self.literal_char(start)?),
            }
        }
    }

    fn char_literal(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        self.pos += 1;
        if matches!(self.peek(), b'\'' | b'\n' | 0) {
            return self.err("a character literal needs exactly one character", start);
        }
        let c = self.literal_char(start)?;
        if self.peek() != b'\'' {
            return self.err("a character literal needs exactly one character and a closing `'`", start);
        }
        self.pos += 1;
        Ok(Tok::Char(c))
    }

    fn punct(&mut self) -> Result<Tok, Diag> {
        let start = self.pos;
        let two = (self.peek(), self.peek_at(1));
        let (tok, len) = match two {
            (b':', b':') => (Tok::ColonColon, 2),
            (b'=', b'>') => (Tok::FatArrow, 2),
            (b'=', b'=') => (Tok::EqEq, 2),
            (b'!', b'=') => (Tok::Ne, 2),
            (b'<', b'=') => (Tok::Le, 2),
            (b'>', b'=') => (Tok::Ge, 2),
            (b'<', b'<') => (Tok::Shl, 2),
            (b'&', b'&') => (Tok::AndAnd, 2),
            (b'|', b'|') => (Tok::OrOr, 2),
            (b'+', b'=') => (Tok::PlusEq, 2),
            (b'-', b'=') => (Tok::MinusEq, 2),
            (b'*', b'=') => (Tok::StarEq, 2),
            (b'/', b'=') => (Tok::SlashEq, 2),
            (b'%', b'=') => (Tok::PercentEq, 2),
            (b'.', b'.') => (Tok::DotDot, 2),
            (b'(', _) => (Tok::LParen, 1),
            (b')', _) => (Tok::RParen, 1),
            (b'{', _) => (Tok::LBrace, 1),
            (b'}', _) => (Tok::RBrace, 1),
            (b'[', _) => (Tok::LBracket, 1),
            (b']', _) => (Tok::RBracket, 1),
            (b',', _) => (Tok::Comma, 1),
            (b';', _) => (Tok::Semi, 1),
            (b'.', _) => (Tok::Dot, 1),
            (b':', _) => (Tok::Colon, 1),
            (b'=', _) => (Tok::Eq, 1),
            (b'<', _) => (Tok::Lt, 1),
            (b'>', _) => (Tok::Gt, 1),
            (b'+', _) => (Tok::Plus, 1),
            (b'-', _) => (Tok::Minus, 1),
            (b'*', _) => (Tok::Star, 1),
            (b'/', _) => (Tok::Slash, 1),
            (b'%', _) => (Tok::Percent, 1),
            (b'!', _) => (Tok::Bang, 1),
            (b'?', _) => (Tok::Question, 1),
            (b'&', _) => (Tok::Amp, 1),
            (b'|', _) => (Tok::Pipe, 1),
            (b'^', _) => (Tok::Caret, 1),
            (b'~', _) => (Tok::Tilde, 1),
            _ => {
                let c = self.src[self.pos..].chars().next().unwrap_or('\0');
                self.pos += c.len_utf8();
                return self.err(format!("unexpected character `{c}`"), start);
            }
        };
        self.pos += len;
        Ok(tok)
    }
}
