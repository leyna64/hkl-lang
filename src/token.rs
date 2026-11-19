//! Tokens produced by the lexer.

use std::fmt;

/// A byte range in the source text.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start: start as u32, end: end as u32 }
    }

    /// The span from the start of `self` to the end of `other`.
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start, end: other.end.max(self.end) }
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

macro_rules! word_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),* }

        impl $name {
            pub fn from_word(s: &str) -> Option<$name> {
                match s {
                    $($text => Some($name::$variant),)*
                    _ => None,
                }
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),*
                }
            }
        }
    };
}

word_enum! {
    /// Reserved words that are not type names.
    Kw {
        Type => "type",
        Enum => "enum",
        Interface => "interface",
        Extend => "extend",
        With => "with",
        Auto => "auto",
        Mut => "mut",
        Const => "const",
        Format => "format",
        Embed => "embed",
        Routine => "routine",
        Invoke => "invoke",
        Group => "group",
        Live => "live",
        Wait => "wait",
        Cancel => "cancel",
        Mode => "mode",
        New => "new",
        Return => "return",
        Switch => "switch",
        By => "by",
        Default => "default",
        If => "if",
        Else => "else",
        While => "while",
        For => "for",
        In => "in",
        Break => "break",
        Continue => "continue",
        Copy => "copy",
        Deep => "deep",
        Ref => "ref",
        Borrow => "borrow",
        Move => "move",
        Dynamic => "dynamic",
        Function => "function",
        Failable => "failable",
        Errorable => "errorable",
        Heap => "heap",
        Stack => "stack",
        Ptr => "ptr",
        Import => "import",
        Public => "public",
        Unsafe => "unsafe",
        Extern => "extern",
        As => "as",
        True => "true",
        False => "false",
        NoneValue => "none",
        SelfValue => "self",
    }
}

word_enum! {
    /// Built-in primitive types. They are keywords, so they may start lowercase.
    PrimTy {
        Int => "int",
        Int8 => "int8",
        Int16 => "int16",
        Int32 => "int32",
        Int64 => "int64",
        Uint8 => "uint8",
        Uint16 => "uint16",
        Uint32 => "uint32",
        Uint64 => "uint64",
        Float => "float",
        Float16 => "float16",
        Float32 => "float32",
        Float64 => "float64",
        Float128 => "float128",
        Float256 => "float256",
        Bool => "bool",
        Char => "char",
        Void => "void",
        Str => "str",
    }
}

/// A piece of a `format` text.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatPiece {
    Text(String),
    /// The tokens between `{` and `}`, ending with `Eof`.
    Code(Vec<Token>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Starts lowercase or with `_`: values, functions, modules, lifetimes.
    Ident(String),
    /// Starts uppercase: user-defined types and enum variants.
    TypeIdent(String),
    Kw(Kw),
    Prim(PrimTy),
    Int(u64),
    Float(f64),
    Str(String),
    /// The text after `format`: plain text, and the code between `{` and `}`.
    FormatStr(Vec<FormatPiece>),
    Char(char),

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Dot,
    DotDot,
    Colon,
    ColonColon,
    FatArrow,
    Eq,
    EqEq,
    Ne,
    Lt,
    /// `>` is always a single token so that `List<List<int>>` closes cleanly.
    /// The parser reads two adjacent `>` as a right shift.
    Gt,
    Le,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Question,
    AndAnd,
    OrOr,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    Eof,
}

impl Tok {
    /// How the token is named in error messages.
    pub fn describe(&self) -> String {
        let fixed = match self {
            Tok::Ident(s) | Tok::TypeIdent(s) => return format!("`{s}`"),
            Tok::Kw(k) => return format!("`{}`", k.as_str()),
            Tok::Prim(p) => return format!("`{}`", p.as_str()),
            Tok::Int(v) => return format!("`{v}`"),
            Tok::Float(_) => return "a number".to_string(),
            Tok::Str(_) => return "a string".to_string(),
            Tok::FormatStr(_) => return "a text to format".to_string(),
            Tok::Char(_) => return "a character".to_string(),
            Tok::Eof => return "end of file".to_string(),
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBrace => "{",
            Tok::RBrace => "}",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::Comma => ",",
            Tok::Semi => ";",
            Tok::Dot => ".",
            Tok::DotDot => "..",
            Tok::Colon => ":",
            Tok::ColonColon => "::",
            Tok::FatArrow => "=>",
            Tok::Eq => "=",
            Tok::EqEq => "==",
            Tok::Ne => "!=",
            Tok::Lt => "<",
            Tok::Gt => ">",
            Tok::Le => "<=",
            Tok::Ge => ">=",
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            Tok::Percent => "%",
            Tok::Bang => "!",
            Tok::Question => "?",
            Tok::AndAnd => "&&",
            Tok::OrOr => "||",
            Tok::Amp => "&",
            Tok::Pipe => "|",
            Tok::Caret => "^",
            Tok::Tilde => "~",
            Tok::Shl => "<<",
            Tok::PlusEq => "+=",
            Tok::MinusEq => "-=",
            Tok::StarEq => "*=",
            Tok::SlashEq => "/=",
            Tok::PercentEq => "%=",
        };
        format!("`{fixed}`")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}
