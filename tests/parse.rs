use hklc::ast::*;
use hklc::lexer::lex;
use hklc::parser::parse;
use hklc::token::{Kw, PrimTy, Tok};

fn tokens(src: &str) -> Vec<Tok> {
    lex(src).unwrap().into_iter().map(|t| t.tok).collect()
}

/// Parses `body` as the body of a function and returns its statements.
fn stmts(body: &str) -> Vec<Stmt> {
    let src = format!("void f() {{ {body} }}");
    let module = parse(&src).unwrap_or_else(|d| panic!("{}", d.render("test", &src)));
    match module.items.into_iter().next().unwrap().kind {
        ItemKind::Fn(f) => f.body.unwrap().stmts,
        other => panic!("expected a function, got {other:?}"),
    }
}

/// Parses `src` as a single expression statement.
fn expr(src: &str) -> ExprKind {
    match stmts(&format!("{src};")).pop().unwrap() {
        Stmt::Expr(e) => e.kind,
        other => panic!("expected an expression, got {other:?}"),
    }
}

fn error(src: &str) -> String {
    parse(src).expect_err("expected a syntax error").msg
}

// ----- lexer -----

#[test]
fn lexes_names_by_case() {
    assert_eq!(
        tokens("Vec2 value int32 ref _x"),
        vec![
            Tok::TypeIdent("Vec2".into()),
            Tok::Ident("value".into()),
            Tok::Prim(PrimTy::Int32),
            Tok::Kw(Kw::Ref),
            Tok::Ident("_x".into()),
            Tok::Eof,
        ]
    );
}

#[test]
fn lexes_numbers() {
    assert_eq!(
        tokens("42 1_000 0xFF 0b101 3.14159 2.5e-1 1e3"),
        vec![
            Tok::Int(42),
            Tok::Int(1000),
            Tok::Int(255),
            Tok::Int(5),
            Tok::Float(3.14159),
            Tok::Float(0.25),
            Tok::Float(1000.0),
            Tok::Eof,
        ]
    );
}

#[test]
fn range_is_not_a_float() {
    assert_eq!(tokens("1..5"), vec![Tok::Int(1), Tok::DotDot, Tok::Int(5), Tok::Eof]);
}

#[test]
fn lexes_strings_and_chars() {
    assert_eq!(
        tokens(r#""a\n\"b\" \u{e9}" 'x' '\''"#),
        vec![Tok::Str("a\n\"b\" é".into()), Tok::Char('x'), Tok::Char('\''), Tok::Eof]
    );
}

#[test]
fn skips_comments() {
    assert_eq!(tokens("a // line\n /* block\n */ b"), vec![Tok::Ident("a".into()), Tok::Ident("b".into()), Tok::Eof]);
}

#[test]
fn closing_angles_stay_separate() {
    assert_eq!(tokens(">>"), vec![Tok::Gt, Tok::Gt, Tok::Eof]);
}

#[test]
fn lexer_errors() {
    assert!(lex("\"open").unwrap_err().msg.contains("never closed"));
    assert!(lex("/* open").unwrap_err().msg.contains("never closed"));
    assert!(lex("12abc").unwrap_err().msg.contains("letters"));
    assert!(lex("99999999999999999999").unwrap_err().msg.contains("64 bits"));
    assert!(lex("a # b").unwrap_err().msg.contains("unexpected character"));
}

// ----- example programs -----

#[test]
fn parses_all_examples() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "hkl") {
            let src = std::fs::read_to_string(&path).unwrap();
            if let Err(d) = parse(&src) {
                panic!("{}", d.render(&path.display().to_string(), &src));
            }
            count += 1;
        }
    }
    assert!(count >= 3, "expected the example programs in {dir}");
}

// ----- declarations -----

#[test]
fn enum_variant_payloads() {
    let module = parse("enum Shape { float32 Circle, Vec2 Rect, Empty, (float32, float32) Ellipse, }").unwrap();
    let ItemKind::Enum(e) = &module.items[0].kind else { panic!() };
    let shape: Vec<(&str, usize)> = e.variants.iter().map(|v| (v.name.as_str(), v.payload.len())).collect();
    assert_eq!(shape, vec![("Circle", 1), ("Rect", 1), ("Empty", 0), ("Ellipse", 2)]);
}

#[test]
fn function_signature() {
    let module = parse("float32 total(ref dynamic<Shape> s, copy int32 count, borrow<a> self) { }").unwrap();
    let ItemKind::Fn(f) = &module.items[0].kind else { panic!() };
    assert_eq!(f.name, "total");
    assert_eq!(f.ret.kind, TypeKind::Prim(PrimTy::Float32));
    let modes: Vec<Mode> = f.params.iter().map(|p| p.mode).collect();
    assert_eq!(modes, vec![Mode::Ref, Mode::Copy, Mode::Borrow]);
    assert!(matches!(&f.params[0].kind, ParamKind::Named { ty, .. } if matches!(ty.kind, TypeKind::Dynamic(_))));
    assert_eq!(f.params[2].lifetime.as_deref(), Some("a"));
    assert_eq!(f.params[2].kind, ParamKind::SelfParam);
}

#[test]
fn short_and_long_forms_are_the_same_type() {
    let kinds = |src: &str| -> Vec<String> {
        parse(src)
            .unwrap()
            .items
            .iter()
            .map(|item| match &item.kind {
                ItemKind::Fn(f) => strip_spans(&format!("{:?}", f.ret.kind)),
                _ => panic!(),
            })
            .collect()
    };
    let short = kinds("int? a() {} int! b() {} int!MyError c() {}");
    let long = kinds("failable<int> a() {} errorable<int> b() {} errorable<int, MyError> c() {}");
    assert_eq!(short, long);
}

/// Removes `span: 1..2` fields so trees from different source text can be compared.
fn strip_spans(debug: &str) -> String {
    let mut out = String::new();
    let mut rest = debug;
    while let Some(i) = rest.find("span: ") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(|c: char| c == ',' || c == '}' || c == ')').unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn extend_auto() {
    let module = parse("extend Player with Deepcopy auto;").unwrap();
    let ItemKind::Extend(e) = &module.items[0].kind else { panic!() };
    assert_eq!(e.body, ExtendBody::Auto);
    assert!(e.interface.is_some());
}

#[test]
fn public_items_and_globals() {
    let module = parse("public int limit = 10; mut int counter = 0; public void run() { }").unwrap();
    assert!(module.items[0].public);
    assert!(matches!(&module.items[0].kind, ItemKind::Global(v) if !v.mutable));
    assert!(matches!(&module.items[1].kind, ItemKind::Global(v) if v.mutable));
    assert!(matches!(&module.items[2].kind, ItemKind::Fn(f) if f.public));
}

// ----- statements -----

#[test]
fn declaration_or_expression() {
    let body = stmts("Shape s = make(); Shape::Circle(1.0); List<int> xs = List<int>::filled(3); List<int>::filled(3); heap<Node> n = next(); heap Node m = new Node(); (int, int) pair = (1, 2); (borrow buf).fill();");
    let is_decl: Vec<bool> = body.iter().map(|s| matches!(s, Stmt::Let(_))).collect();
    assert_eq!(is_decl, vec![true, false, true, false, true, true, true, false]);
    assert!(matches!(&body[4], Stmt::Let(v) if v.storage == Storage::Auto && matches!(v.ty.kind, TypeKind::Heap(_))));
    assert!(matches!(&body[5], Stmt::Let(v) if v.storage == Storage::Heap));
}

#[test]
fn block_like_statements_need_no_semicolon() {
    let body = stmts("if a { b(); } while c { d(); } for (int i in 0..10) { e(i); } { f(); } g();");
    assert_eq!(body.len(), 5);
}

// ----- expressions -----

#[test]
fn precedence() {
    // `as` binds tighter than `*`, which binds tighter than `+`.
    let ExprKind::Binary { op: BinOp::Add, rhs, .. } = expr("a + b * c as float32") else { panic!() };
    let ExprKind::Binary { op: BinOp::Mul, rhs, .. } = rhs.kind else { panic!() };
    assert!(matches!(rhs.kind, ExprKind::Cast { .. }));

    let ExprKind::Binary { op: BinOp::Or, rhs, .. } = expr("a || b && c == d") else { panic!() };
    assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::And, .. }));

    // Subtraction groups to the left.
    let ExprKind::Binary { op: BinOp::Sub, lhs, .. } = expr("a - b - c") else { panic!() };
    assert!(matches!(lhs.kind, ExprKind::Binary { op: BinOp::Sub, .. }));
}

#[test]
fn shift_versus_comparison() {
    assert!(matches!(expr("a >> 2"), ExprKind::Binary { op: BinOp::Shr, .. }));
    assert!(matches!(expr("a > b"), ExprKind::Binary { op: BinOp::Gt, .. }));
    assert!(matches!(expr("a << 2"), ExprKind::Binary { op: BinOp::Shl, .. }));
}

#[test]
fn modes_bind_looser_than_member_access() {
    // `deep self.name` copies the field, not `self`.
    let ExprKind::Mode { mode: Mode::Deep, expr: inner } = expr("deep self.name") else { panic!() };
    assert!(matches!(inner.kind, ExprKind::Field { .. }));

    // So a method call on a borrow needs parentheses.
    let ExprKind::MethodCall { recv, name, .. } = expr("(borrow buf).fill()") else { panic!() };
    assert_eq!(name, "fill");
    assert!(matches!(recv.kind, ExprKind::Mode { mode: Mode::Borrow, .. }));
}

#[test]
fn try_and_new() {
    let ExprKind::Try(inner) = expr("new Memory(1024)?") else { panic!() };
    assert!(matches!(inner.kind, ExprKind::New { ref args, .. } if args.len() == 1));
}

#[test]
fn switch_arms() {
    let ExprKind::Switch { arms, .. } = expr(
        "switch by s { Shape::Circle r => { r; } Shape::Ellipse (rx, ry) => rx * ry, Shape::Empty => 0.0, 1 => 2, default => { 0; } }",
    ) else {
        panic!()
    };
    let bindings: Vec<Option<usize>> = arms
        .iter()
        .map(|arm| match &arm.pattern.kind {
            PatternKind::Variant { bindings, .. } => Some(bindings.len()),
            _ => None,
        })
        .collect();
    assert_eq!(bindings, vec![Some(1), Some(2), Some(0), None, None]);
    assert_eq!(arms[4].pattern.kind, PatternKind::Default);
}

#[test]
fn assignment() {
    assert!(matches!(expr("x = y = 1"), ExprKind::Assign { op: None, .. }));
    assert!(matches!(expr("x += 1"), ExprKind::Assign { op: Some(BinOp::Add), .. }));
}

// ----- error messages -----

#[test]
fn parameter_without_mode_is_an_error() {
    assert!(error("void f(int x) { }").contains("passing mode"));
}

#[test]
fn case_rule_errors() {
    assert!(error("type vec2 { }").contains("uppercase"));
    assert!(error("void f() { int Count = 1; }").contains("lowercase"));
}

#[test]
fn missing_semicolon_points_after_the_statement() {
    let src = "void f() {\n    int x = 1\n    int y = 2;\n}";
    let diag = parse(src).unwrap_err();
    assert!(diag.msg.contains("expected `;`"));
    assert_eq!(diag.line_col(src), (2, 14));
}

#[test]
fn other_errors() {
    assert!(error("void f();").contains("needs a body"));
    assert!(error("extend Player auto;").contains("needs an interface"));
    assert!(error("void f() { int = 3; }").contains("variable name"));
    assert!(error("void f() { x = ; }").contains("expected an expression"));
    assert!(error("void f() {").contains("never closed"));
    assert!(error("extern \"C\" { void f() { } }").contains("cannot have a body"));
}

#[test]
fn for_loop_declares_a_typed_variable() {
    let ExprKind::For { mutable, ty, var, iter, .. } = expr("for (int index in 0..n) { use_it(index); }") else { panic!() };
    assert!(!mutable);
    assert_eq!(ty.kind, TypeKind::Prim(PrimTy::Int));
    assert_eq!(var, "index");
    assert!(matches!(iter.kind, ExprKind::Range { .. }));
    assert!(matches!(expr("for (mut Shape s in shapes) { }"), ExprKind::For { mutable: true, .. }));
    assert!(error("void f() { for i in 0..3 { } }").contains("for (Type name in values)"));
}

#[test]
fn default_arm_and_constructor() {
    assert!(error("void f() { switch by x { else => 1 } }").contains("default"));
    let module = parse("extend Memory { Memory! new(copy int size) { } }").unwrap();
    let ItemKind::Extend(e) = &module.items[0].kind else { panic!() };
    assert!(matches!(&e.body, ExtendBody::Methods(m) if m[0].name == "new"));
}
