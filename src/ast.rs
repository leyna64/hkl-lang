//! The syntax tree produced by the parser.

use crate::token::{PrimTy, Span};

#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub items: Vec<Item>,
    /// The position at which each file of the program starts, in ascending order.
    /// A program read from a single text has one entry.
    pub file_starts: Vec<u32>,
    /// For each file, what it imports. Empty for a program read from a single text.
    pub file_imports: Vec<Vec<FileImport>>,
    /// For each file, the name shown in messages.
    pub file_names: Vec<String>,
    /// The file that holds the built-in declarations, which every file sees.
    pub builtin_file: Option<usize>,
    /// The pieces of code that `extend ... auto;` wrote, in the order they were made.
    pub written: Vec<Written>,
}

/// A piece of code written by `extend Type with Interface auto;`.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// Where the `extend` is: messages about the piece are shown there.
    pub span: Span,
    /// What the piece is for, as a message says it: "the field `hp` of `Player`".
    pub what: String,
}

/// One import of a file: the file it reads, and the names it takes from it.
#[derive(Debug, Clone, PartialEq)]
pub struct FileImport {
    pub file: usize,
    /// `None` takes every public name; `Some` only the listed ones.
    pub names: Option<Vec<String>>,
}

/// `import geometry::shapes;`, `import geometry::shapes as geo;` or
/// `import geometry::shapes::{area, Rect};`
#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub path: Vec<String>,
    /// The name the module is written with in front of its names: `geo::area`.
    pub alias: Option<String>,
    /// The names taken from the module, if only some are.
    pub names: Option<Vec<String>>,
}

/// The index of the file that a position belongs to.
pub fn file_index(file_starts: &[u32], span: Span) -> usize {
    file_starts.iter().rposition(|start| *start <= span.start).unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub public: bool,
    pub kind: ItemKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    Import(ImportDecl),
    Alias(AliasDecl),
    Type(TypeDecl),
    Enum(EnumDecl),
    Interface(InterfaceDecl),
    Extend(ExtendDecl),
    Fn(FnDecl),
    /// A module-level variable.
    Global(VarDecl),
    Extern(ExternBlock),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenericParam {
    pub name: String,
    pub kind: GenericParamKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GenericParamKind {
    /// Uppercase name, with optional interface bounds: `T: Ordered + Deepcopy`.
    Type { bounds: Vec<Type> },
    /// Lowercase name: `a` in `ref<a> str longest<a>(...)`.
    Lifetime,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub public: bool,
    pub ty: Type,
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub name: String,
    /// Empty for `Empty,`; one type for `float32 Circle,`; several for `(A, B) Ellipse,`.
    pub payload: Vec<Type>,
    pub span: Span,
}

/// `type Compare = function<bool(ref int, ref int)>;`: another name for a type.
#[derive(Debug, Clone, PartialEq)]
pub struct AliasDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub target: Type,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InterfaceDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    /// Interfaces this one requires: `interface Ordered: Equal { ... }`.
    pub supers: Vec<Type>,
    pub methods: Vec<FnDecl>,
    /// `auto` versions of methods: how `extend T with I auto;` writes them for a type.
    /// Their bodies may walk the fields of the type with `for field in self`.
    pub autos: Vec<FnDecl>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtendDecl {
    pub generics: Vec<GenericParam>,
    pub target: Type,
    pub interface: Option<Type>,
    pub body: ExtendBody,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExtendBody {
    /// `extend Player with Deepcopy auto;`
    Auto,
    Methods(Vec<FnDecl>),
}

/// A value a routine shows to the rest of the program while it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveDecl {
    pub ty: Type,
    pub name: String,
    /// The value it has when the task starts.
    pub init: Expr,
    pub span: Span,
}

/// What `routine` in front of a function says: it may be started as a task.
#[derive(Debug, Clone, PartialEq)]
pub struct Routine {
    /// The values the routine shows while it runs: `routine<float progress = 0.0>`.
    pub lives: Vec<LiveDecl>,
    /// The size of the stack of the task in kilobytes, if it is written: a whole
    /// number or a constant. After constants are put in, a whole number.
    pub stack: Option<Box<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub public: bool,
    /// How the result is handed back: `ref float32 f()`. `Move` when not written.
    pub ret_mode: Mode,
    /// Only for `ref<a>` and `borrow<a>` results.
    pub ret_lifetime: Option<String>,
    pub ret: Type,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    /// `None` for interface method signatures and extern declarations.
    pub body: Option<Block>,
    /// For an `extern` function whose declaration got another name inside the
    /// compiler: the name of the C function.
    pub c_name: Option<String>,
    pub span: Span,
    /// For a `routine`: what it is started with as a task.
    pub routine: Option<Routine>,
    /// For a C function: it takes more arguments after the declared ones, like `printf`.
    pub variadic: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub mode: Mode,
    /// Only for `ref<a>` and `borrow<a>`.
    pub lifetime: Option<String>,
    pub kind: ParamKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParamKind {
    SelfParam,
    Named { ty: Type, name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Copy,
    Deep,
    Ref,
    Borrow,
    Move,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternBlock {
    pub abi: String,
    pub fns: Vec<FnDecl>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Type {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeKind {
    Prim(PrimTy),
    Path(TypePath),
    /// `T?` or `failable<T>`.
    Failable(Box<Type>),
    /// `T!`, `T!E` or `errorable<T, E>`. No error type means the built-in `Error`.
    Errorable(Box<Type>, Option<Box<Type>>),
    Heap(Box<Type>),
    Ptr(Box<Type>),
    Dynamic(Vec<Type>),
    Tuple(Vec<Type>),
    /// `T[N]`
    Array(Box<Type>, u64),
    /// `int[size]`: an array whose length is a constant. The length is put in before
    /// the type checker runs.
    ArrayNamed(Box<Type>, String),
    /// `T[]`
    Slice(Box<Type>),
    Ref { lifetime: Option<String>, inner: Box<Type> },
    Borrow { lifetime: Option<String>, inner: Box<Type> },
    /// A function value: `function<bool(ref int, ref int)>`. The result comes first,
    /// then the passing mode and type of each parameter.
    Function { params: Vec<(Mode, Type)>, ret_mode: Mode, ret: Box<Type> },
    /// A lifetime used as a generic argument: `a` in `Parser<a>`.
    Lifetime(String),
}

/// `std::io::File`, `Shape::Circle`, `List<int>`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypePath {
    pub segments: Vec<String>,
    pub generics: Vec<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let(VarDecl),
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDecl {
    /// `const`: the value is worked out when the program is compiled.
    pub constant: bool,
    pub mutable: bool,
    pub storage: Storage,
    pub ty: Type,
    pub name: String,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// Unannotated: inline or on the stack.
    Auto,
    Stack,
    Heap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(u64),
    Float(f64),
    Str(String),
    Char(char),
    Bool(bool),
    /// `none`: the empty value of a `T?`.
    None,
    Path(Vec<PathSegment>),
    SelfValue,
    New { ty: Type, args: Vec<Expr> },
    /// `Memory { data = data; size = size; }`: builds a value field by field.
    Init { ty: Type, fields: Vec<FieldInit> },
    Call { callee: Box<Expr>, args: Vec<Expr> },
    MethodCall { recv: Box<Expr>, name: String, args: Vec<Expr> },
    Field { recv: Box<Expr>, name: String },
    TupleField { recv: Box<Expr>, index: u64 },
    Index { recv: Box<Expr>, index: Box<Expr> },
    /// Postfix `?`.
    Try(Box<Expr>),
    Cast { expr: Box<Expr>, ty: Type },
    /// `ref x`, `borrow x`, `move x`, `copy x`, `deep x`.
    Mode { mode: Mode, expr: Box<Expr> },
    /// `heap value`: moves the value into its own heap allocation, giving a `heap<T>`.
    Heap(Box<Expr>),
    Unary { op: UnOp, expr: Box<Expr> },
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr> },
    /// `op` is `None` for plain `=`, and the operator for `+=` and friends.
    Assign { op: Option<BinOp>, target: Box<Expr>, value: Box<Expr> },
    Range { lo: Box<Expr>, hi: Box<Expr> },
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    /// `[value; count]`: an array with `count` places that all hold `value`. The count
    /// is known when the program is compiled.
    Repeat { value: Box<Expr>, count: Box<Expr> },
    Block(Block),
    Unsafe(Block),
    /// `mode borrow (a, b) { ... }`: gives the listed variables (all variables when
    /// `vars` is `None`) this mode wherever they appear in the block without one.
    ModeBlock { mode: Mode, vars: Option<Vec<String>>, body: Block },
    /// `els` is a `Block` or another `If`.
    If { cond: Box<Expr>, then: Block, els: Option<Box<Expr>> },
    While { cond: Box<Expr>, body: Block },
    /// `for (int index in 0..n) { ... }`. Always a for-each over `iter`.
    For { mutable: bool, ty: Type, var: String, iter: Box<Expr>, body: Block },
    Switch { subject: Box<Expr>, arms: Vec<Arm> },
    Return(Option<Box<Expr>>),
    Break,
    Continue,
    /// `function int(copy int x) with (copy n, borrow total) { ... }`
    Closure(Box<Closure>),
    /// `invoke work(1) in tasks`: starts the call of a routine as a task. Without a
    /// group the task belongs to the function.
    /// `invoke<progress> work(1)` names where the live values of the routine are kept.
    Invoke { call: Box<Expr>, group: Option<Box<Expr>>, lives: Vec<Expr> },
    /// `wait tasks`, `wait handle`, `wait invoke work(1)`.
    Wait(Box<Expr>),
    /// `for field in self { ... }` in an `auto` method: the body, once for every
    /// field of the type the method is written for. It is replaced by those copies
    /// before the type checker runs.
    FieldLoop { var: String, body: Block },
    /// `format "sum: {a + b}"`: a new `String` made of the text and the values. It is
    /// turned into the calls that build it before the type checker runs.
    Format(Vec<FormatPart>),
}

/// A part of a `format` text: text as it is, or a value to be written out.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatPart {
    Text(String),
    Value(Expr),
}

/// A function written where it is used. It sees the variables around it only through
/// the list after `with`, which says how each one is captured.
#[derive(Debug, Clone, PartialEq)]
pub struct Closure {
    pub ret_mode: Mode,
    pub ret: Type,
    pub params: Vec<Param>,
    /// Each one is `copy name`, `ref name`, `borrow name` or, in a closure made with
    /// `heap`, `move name`; the name may be `self`.
    pub captures: Vec<Expr>,
    /// Made with `heap`: what it captures lives in an allocation the closure owns.
    pub owning: bool,
    pub body: Block,
}

/// The mode and the name of one capture of a closure.
pub fn capture_of(capture: &Expr) -> Option<(Mode, &str)> {
    let ExprKind::Mode { mode, expr } = &capture.kind else { return None };
    match &expr.kind {
        ExprKind::SelfValue => Some((*mode, "self")),
        ExprKind::Path(segments) if segments.len() == 1 => Some((*mode, segments[0].name.as_str())),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

/// One part of a path in an expression: `List<int>` in `List<int>::new`.
#[derive(Debug, Clone, PartialEq)]
pub struct PathSegment {
    pub name: String,
    pub generics: Vec<Type>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
    Deref,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    BitOr,
    BitXor,
    BitAnd,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arm {
    pub pattern: Pattern,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    /// `default => ...` matches everything not listed.
    Default,
    Literal(Expr),
    /// A name for whatever is there: `r` in `Shape::Circle r`. `_` names nothing.
    Binding(String),
    /// `Shape::Circle r`, `Shape::Ellipse (rx, ry)`, `Shape::Empty`. Each part is a
    /// pattern itself, so `Maybe::Just Shape::Circle r` and `Token::Number 0` work.
    /// No parts at all ignores what the variant carries.
    Variant { path: TypePath, parts: Vec<Pattern> },
    /// `some value`, `none`, `ok value`, `error why`: the cases of a `T?` or `T!`.
    Outcome { case: Outcome, inner: Option<Box<Pattern>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Some,
    None,
    Ok,
    Error,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Some => "some",
            Outcome::None => "none",
            Outcome::Ok => "ok",
            Outcome::Error => "error",
        }
    }
}
