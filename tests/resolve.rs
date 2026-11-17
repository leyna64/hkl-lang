use hklc::parser::parse;
use hklc::resolve::resolve;

/// The messages of all name errors in `src`.
fn errors(src: &str) -> Vec<String> {
    let module = parse(src).unwrap_or_else(|d| panic!("{}", d.render("test", src)));
    resolve(&module).into_iter().map(|d| d.msg).collect()
}

/// Asserts that `src` has exactly one error, containing `text`.
fn one_error(src: &str, text: &str) {
    let found = errors(src);
    assert!(found.len() == 1 && found[0].contains(text), "expected one error containing {text:?}, got {found:#?}");
}

fn ok(src: &str) {
    let found = errors(src);
    assert!(found.is_empty(), "expected no errors, got {found:#?}");
}

const SHAPE: &str = "type Vec2 { float32 x; float32 y; } enum Shape { float32 Circle, Vec2 Rect, Empty, (float32, float32) Ellipse } ";

#[test]
fn all_examples_resolve() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        // Programs made of several files live in directories and are tested elsewhere.
        if !path.is_file() {
            continue;
        }
        // Programs are always compiled together with the prelude.
        let src = hklc::driver::with_prelude(&std::fs::read_to_string(&path).unwrap());
        let module = parse(&src).unwrap();
        let rendered: Vec<String> =
            resolve(&module).iter().map(|d| d.render(&path.display().to_string(), &src)).collect();
        assert!(rendered.is_empty(), "{}", rendered.join("\n\n"));
    }
}

#[test]
fn unknown_names() {
    one_error("void f() { g(); }", "cannot find `g`");
    one_error("void f() { int x = y; }", "cannot find `y`");
    one_error("void f(ref Missing m) { }", "cannot find the type `Missing`");
    one_error("import std::io;", "cannot find module `std::io`");
    one_error(&format!("{SHAPE} void f() {{ Shape s = Shape::Square; }}"), "no variant `Square`");
    one_error("void f() { int x = x; }", "cannot find `x`");
}

#[test]
fn duplicates() {
    one_error("void f() { } void f() { }", "`f` is already used");
    one_error("type A { } enum A { }", "`A` is already used");
    one_error("type A { int x; int x; }", "already has a field");
    one_error("void f(copy int a, copy int a) { }", "declared twice");
    one_error("void f() { int a = 1; int a = 2; }", "already declared in this block");
    // A nested block may reuse a name.
    ok("void f() { int a = 1; { int a = 2; } }");
}

#[test]
fn scopes_end_with_their_block() {
    one_error("void f() { { int a = 1; } a = 2; }", "cannot find `a`");
    one_error("void f() { for (int i in 0..3) { } i = 1; }", "cannot find `i`");
    one_error(
        &format!("{SHAPE} void f(ref Shape s) {{ switch by s {{ Shape::Circle r => {{ }} default => {{ r; }} }} }}"),
        "cannot find `r`",
    );
}

#[test]
fn variables_need_a_mode_when_passed() {
    let decls = "void take(ref int x) { } type Counter { int n; } extend Counter { void bump(borrow self) { } int get(ref self) { return self.n; } } ";
    one_error(&format!("{decls} void f() {{ int a = 1; take(a); }}"), "declared `ref`");
    one_error(&format!("{decls} void f() {{ int a = 1; take(copy a); }}"), "passed with `copy`");
    one_error(&format!("{decls} void f() {{ mut Counter c = new Counter(0); c.bump(); }}"), "(borrow x).method()");
    one_error(&format!("{decls} void f(ref Counter c) {{ take(c.n); }}"), "declared `ref`");
    ok(&format!("{decls} void f() {{ int a = 1; take(ref a); take(1 + 2); mut Counter c = new Counter(0); (borrow c).bump(); take((ref c).get()); }}"));
}

#[test]
fn a_move_parameter_also_takes_a_copy() {
    let decls = "void keep(move int x) { } ";
    ok(&format!("{decls} void f() {{ int a = 1; keep(copy a); keep(move a); }}"));
    one_error(&format!("{decls} void f() {{ int a = 1; keep(ref a); }}"), "passed with `ref`");
}

#[test]
fn argument_counts() {
    one_error("void g(copy int a) { } void f() { g(1, 2); }", "takes 1 argument, but 2 were given");
    one_error(&format!("{SHAPE} void f() {{ Shape s = Shape::Circle; }}"), "carries 1 value");
    one_error(&format!("{SHAPE} void f() {{ Shape s = Shape::Empty(1); }}"), "carries no value");
    one_error(&format!("{SHAPE} void f() {{ Vec2 v = new Vec2(1.0); }}"), "but 1 were given");
    one_error(
        &format!("{SHAPE} void f(ref Shape s) {{ switch by s {{ Shape::Ellipse (a, b, c) => {{ }} default => {{ }} }} }}"),
        "carries 2 values, but 3 were named",
    );
    ok(&format!("{SHAPE} void f() {{ Shape a = Shape::Ellipse(1.0, 2.0); Shape b = Shape::Empty; Vec2 v = new Vec2(1.0, 2.0); }}"));
}

#[test]
fn custom_constructor_replaces_the_automatic_one() {
    let decls = "type Memory { int size; int used; } extend Memory { Memory new(copy int size) { return Memory { size = copy size; used = 0; }; } } ";
    ok(&format!("{decls} void f() {{ Memory m = new Memory(8); }}"));
    one_error(&format!("{decls} void f() {{ Memory m = new Memory(8, 0); }}"), "constructor of `Memory` takes 1 argument");
    one_error(&format!("{decls} void f() {{ Memory m = Memory {{ size = 1; used = 0; }}; }}"), "inside `extend Memory`");
}

#[test]
fn field_initialiser_must_set_every_field_once() {
    let wrap = |body: &str| format!("type P {{ int x; int y; }} extend P {{ P make() {{ return {body}; }} }}");
    ok(&wrap("P { x = 1; y = 2; }"));
    one_error(&wrap("P { x = 1; }"), "missing `y`");
    one_error(&wrap("P { x = 1; y = 2; z = 3; }"), "no field named `z`");
    one_error(&wrap("P { x = 1; x = 2; y = 3; }"), "set twice");
}

#[test]
fn interfaces() {
    let decls = "interface Named { str name(ref self); str greeting(ref self) { return \"hello\"; } } type Cat { } ";
    ok(&format!("{decls} extend Cat with Named {{ str name(ref self) {{ return \"cat\"; }} }}"));
    one_error(&format!("{decls} extend Cat with Named {{ }}"), "missing `name`");
    one_error(
        &format!("{decls} extend Cat with Named {{ str name(ref self) {{ return \"cat\"; }} void purr(ref self) {{ }} }}"),
        "has no method `purr`",
    );
    one_error(&format!("{decls} void f(ref Named n) {{ }}"), "is an interface, not a type");
    one_error(&format!("{decls} extend Cat with Cat {{ }}"), "is not an interface");
    one_error(&format!("{decls} extend Cat with Drop {{ }}"), "missing `drop`");
    ok(&format!("{decls} void f<T: Named>(ref T n) {{ }}"));
}

#[test]
fn generics_and_lifetimes() {
    one_error("type Box<T> { T value; } void f(ref Box b) { }", "takes 1 generic argument, but 0 were given");
    one_error("void f(ref<a> str x) { }", "lifetime `a` is not declared");
    ok("ref<a> str f<a>(ref<a> str x) { return x; }");
    // The lifetime argument of a type may be left out.
    ok("type Parser<a> { ref<a> str source; } void f(ref Parser p) { } void g<a>(ref Parser<a> p) { }");
    one_error("void f<T, T>() { }", "already declared");
}

#[test]
fn self_and_loops() {
    one_error("void f(ref self) { }", "only available in functions inside");
    one_error("type A { } extend A { void f() { self; } }", "has no `self` parameter");
    one_error("void f() { Self x; }", "`Self` is only available");
    one_error("void f() { break; }", "only allowed inside a loop");
    ok("void f() { while true { if true { break; } continue; } }");
}

#[test]
fn dynamic_takes_enums_only() {
    one_error(&format!("{SHAPE} void f(ref dynamic<Vec2> v) {{ }}"), "only takes enums");
    ok(&format!("{SHAPE} void f(ref dynamic<Shape> s, ref dynamic<Shape::Circle, Shape::Rect> t) {{ }}"));
}

#[test]
fn storing_a_variable_needs_a_mode() {
    one_error("void f() { int a = 1; int b = a; }", "needs a mode here");
    one_error("void f() { int a = 1; mut int b = 2; b = a; }", "needs a mode here");
    one_error("type P { int x; } extend P { P make(copy int x) { return P { x = x; }; } }", "needs a mode here");
    ok("void f() { int a = 1; int b = copy a; mut int c = a + 1; c = move b; c += a; }");
    // Returning needs none: the signature says how the result is handed back.
    ok("type P { int x; } extend P { copy int get(ref self) { return self.x; } ref int view(ref self) { return self.x; } }");
    ok("int f() { int a = 1; return a; }");
}

#[test]
fn result_modes_and_none() {
    use hklc::ast::{ItemKind, Mode};
    let src = "ref<a> str pick<a>(ref<a> str x) { return x; } copy int one() { return 1; } int? nothing() { return none; }";
    let module = parse(src).unwrap();
    let modes: Vec<Mode> = module
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Fn(f) => f.ret_mode,
            _ => panic!(),
        })
        .collect();
    assert_eq!(modes, vec![Mode::Ref, Mode::Copy, Mode::Move]);
    assert!(resolve(&module).is_empty());
    assert!(parse("copy int limit = 3;").unwrap_err().msg.contains("cannot start with a passing mode"));
    one_error("ref<a> int f() { return 1; }", "lifetime `a` is not declared");
}

const ACCOUNT: &str = "type Account { int balance; } void deposit(borrow Account account, copy int amount) { } int total(ref Account a, ref Account b) { return 0; } ";

#[test]
fn mode_block_supplies_the_mode() {
    let body = |code: &str| format!("{ACCOUNT} void f() {{ mut Account x = new Account(1); mut Account y = new Account(2); int n = 3; {code} }}");
    ok(&body("mode ref { int sum = total(x, y); }"));
    ok(&body("mode borrow (x, y) { mode copy (n) { deposit(x, n); deposit(y, n); int m = n; } }"));
    // Stores, receivers and `for` collections are covered too.
    ok("void f(ref int[] xs) { mode ref { int[] ys = xs; for (int v in xs) { } int n = xs.len(); } }");
    // A variable the block does not list still needs its own mode.
    one_error(&body("mode borrow (x) { deposit(x, n); }"), "declared `copy`");
    // Outside the block nothing changes.
    one_error(&body("mode ref { } int sum = total(x, ref y);"), "declared `ref`");
}

#[test]
fn mode_block_mode_must_fit_the_parameter() {
    let body = |code: &str| format!("{ACCOUNT} void f() {{ mut Account x = new Account(1); int n = 3; {code} }}");
    one_error(&body("mode ref { deposit(x, 1); }"), "the enclosing `mode` block passes it with `ref`");
    // The innermost covering block decides.
    ok(&body("mode ref { mode borrow (x) { deposit(x, 1); } }"));
    one_error(&body("mode borrow (x) { mode ref { deposit(x, 1); } }"), "passes it with `ref`");
    // An explicit mode wins over the block.
    ok(&body("mode ref { deposit(borrow x, copy n); }"));
}

#[test]
fn mode_block_errors() {
    one_error("void f() { mode copy (missing) { } }", "cannot find the variable `missing`");
    assert!(parse("void f() { mode copy () { } }").unwrap_err().msg.contains("at least one variable"));
    assert!(parse("void f() { mode fast { } }").unwrap_err().msg.contains("expected a mode"));
    ok("type A { int n; } extend A { void f(borrow self) { mode borrow (self) { self.n = 1; } } }");
}

#[test]
fn for_collection_needs_a_mode() {
    one_error("void f(ref int[] xs) { for (int v in xs) { } }", "collection of a `for` loop needs a mode");
    ok("void f(ref int[] xs) { for (int v in ref xs) { } for (int i in 0..10) { } }");
}
