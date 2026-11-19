use hklc::ast::*;
use hklc::parser::parse;

/// Parses `src` as a single expression statement inside a function.
fn expr(src: &str) -> ExprKind {
    let full = format!("void f() {{ {src}; }}");
    let module = parse(&full).unwrap_or_else(|d| panic!("{}", d.render("test", &full)));
    let ItemKind::Fn(f) = module.items.into_iter().next().unwrap().kind else { panic!() };
    match f.body.unwrap().stmts.pop().unwrap() {
        Stmt::Expr(e) => e.kind,
        other => panic!("expected an expression, got {other:?}"),
    }
}

#[test]
fn field_initialiser() {
    let ExprKind::Return(Some(value)) = expr("return Memory { data = data; size = size * 2; }") else { panic!() };
    let ExprKind::Init { fields, .. } = value.kind else { panic!() };
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["data", "size"]);
    assert!(matches!(expr("Pair<int, int> { first = 1; second = 2; }"), ExprKind::Init { .. }));
}

#[test]
fn brace_after_a_condition_starts_the_body() {
    // `Shape::Empty { done = true; }` must not be read as a field initialiser here.
    let ExprKind::If { cond, then, .. } = expr("if s == Shape::Empty { done = true; }") else { panic!() };
    assert!(matches!(cond.kind, ExprKind::Binary { op: BinOp::Eq, .. }));
    assert_eq!(then.stmts.len(), 1);

    // Inside parentheses it is an initialiser again.
    let ExprKind::If { cond, .. } = expr("if same(a, Vec2 { x = 1.0; y = 2.0; }) { }") else { panic!() };
    let ExprKind::Call { args, .. } = cond.kind else { panic!() };
    assert!(matches!(args[1].kind, ExprKind::Init { .. }));
}
