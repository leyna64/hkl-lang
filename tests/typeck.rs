use hklc::parser::parse;
use hklc::resolve::resolve_modes;
use hklc::typeck::check;

/// The messages of all type errors in `src`. Name resolution must pass first.
fn errors(src: &str) -> Vec<String> {
    let module = parse(src).unwrap_or_else(|d| panic!("{}", d.render("test", src)));
    let (diags, block_modes) = resolve_modes(&module);
    let name_errors: Vec<&str> = diags.iter().filter(|d| !d.is_warning).map(|d| d.msg.as_str()).collect();
    assert!(name_errors.is_empty(), "name errors in test source: {name_errors:#?}");
    check(&module, &block_modes).into_iter().map(|d| d.msg).collect()
}

/// Asserts that `src` has exactly one type error, containing `text`.
fn one_error(src: &str, text: &str) {
    let found = errors(src);
    assert!(found.len() == 1 && found[0].contains(text), "expected one error containing {text:?}, got {found:#?}");
}

fn ok(src: &str) {
    let found = errors(src);
    assert!(found.is_empty(), "expected no errors, got {found:#?}");
}

/// Wraps statements in a function that returns nothing.
fn body(code: &str) -> String {
    format!("{DECLS} void f() {{ {code} }}")
}

const DECLS: &str = "
type Vec2 { float32 x; float32 y; }
enum Shape { float32 Circle, Vec2 Rect, Empty, (float32, float32) Ellipse }
type Account { int balance; }
extend Account {
    void deposit(borrow self, copy int amount) { self.balance += amount; }
    copy int get(ref self) { return self.balance; }
    Account open() { return Account { balance = 0; }; }
}
type Buffer { ptr<uint8> data; }
extend Buffer with Drop { void drop(borrow self) { } }
int add(copy int a, copy int b) { return a + b; }
";

#[test]
fn all_examples_type_check() {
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
        let (_, block_modes) = resolve_modes(&module);
        let rendered: Vec<String> =
            check(&module, &block_modes).iter().map(|d| d.render(&path.display().to_string(), &src)).collect();
        assert!(rendered.is_empty(), "{}", rendered.join("\n\n"));
    }
}

#[test]
fn declarations_must_match_their_value() {
    one_error(&body("int x = true;"), "expected `int`, found `bool`");
    one_error(&body("bool b = 1;"), "expected `bool`, found `whole number`");
    one_error(&body("int x = 1.5;"), "expected `int`, found `decimal number`");
    one_error(&body("Vec2 v = Shape::Empty;"), "expected `Vec2`, found `Shape`");
    one_error(&body("String s = \"text\";"), "new String(...)");
    ok(&body("int x = 1; float y = 2; float32 z = 1.5; str s = \"text\"; char c = 'c'; Shape e = Shape::Empty;"));
}

#[test]
fn numbers_widen_but_never_narrow() {
    ok(&body("int32 small = 1; int big = copy small; float32 f = 1.5; float g = copy f; uint8 u = 1; uint32 v = copy u;"));
    one_error(&body("int big = 1; int32 small = copy big;"), "convert it with `as`");
    one_error(&body("float g = 1.5; float32 f = copy g;"), "convert it with `as`");
    one_error(&body("uint8 u = 1; int i = copy u;"), "expected `int`, found `uint8`");
    ok(&body("int big = 1; int32 small = big as int32; float f = big as float; uint8 u = small as uint8;"));
}

#[test]
fn operators() {
    one_error(&body("int i = 1; float f = 2.0; float g = i + f;"), "convert one side with `as`");
    one_error(&body("bool b = true; int x = b + 1;"), "cannot combine a `bool`");
    one_error(&body("float f = 1.5; float g = f << 2;"), "needs whole numbers");
    one_error(&body("int i = 1; bool b = i && true;"), "needs `bool` on both sides");
    one_error(&body("int i = 1; bool b = i == true;"), "cannot be compared");
    one_error(&body("int i = 1; bool b = !i;"), "`!` needs a `bool`");
    one_error(&body("bool b = true; if 1 { }"), "expected `bool`");
    ok(&body("int i = 1; float32 r = 2.0; float32 a = 3.14159 * r * r; bool b = i < 2 && a >= 1.0 || !(i == 3); int m = -i % 3 << 2;"));
}

#[test]
fn calls_check_argument_types() {
    one_error(&body("int x = add(1, true);"), "expected `int`, found `bool`");
    one_error(&body("bool b = add(1, 2);"), "expected `bool`, found `int`");
    one_error(&body("Shape s = Shape::Circle(true);"), "expected `float32`, found `bool`");
    one_error(&body("Vec2 v = new Vec2(1.0, true);"), "expected `float32`, found `bool`");
    ok(&body("int x = add(1, add(2, 3)); Shape s = Shape::Ellipse(1.0, 2.0); Vec2 v = new Vec2(1.0, 2.0);"));
}

#[test]
fn fields_and_methods() {
    one_error(&body("Vec2 v = new Vec2(1.0, 2.0); float32 z = copy v.z;"), "`Vec2` has no field named `z`");
    one_error(&body("Shape s = Shape::Empty; float32 r = copy s.radius;"), "is an enum and has no fields");
    one_error(&body("Vec2 v = new Vec2(1.0, 2.0); (ref v).length();"), "`Vec2` has no method named `length`");
    one_error(&body("mut Account a = new Account(1); (ref a).open();"), "has no `self` parameter");
    one_error(&body("mut Account a = new Account(1); (borrow a).deposit(true);"), "expected `int`, found `bool`");
    one_error(&body("mut Account a = new Account(1); (ref a).deposit(1);"), "must be passed with `borrow`, not `ref`");
    ok(&body("mut Account a = new Account(1); (borrow a).deposit(5); int now = (ref a).get() + a.balance; Account b = Account::open();"));
}

#[test]
fn only_mut_variables_change() {
    one_error(&body("int x = 1; x = 2;"), "cannot change `x`: it is not declared `mut`");
    one_error(&body("Vec2 v = new Vec2(1.0, 2.0); v.x = 3.0;"), "cannot change `v`");
    one_error(&body("Account a = new Account(1); (borrow a).deposit(1);"), "cannot borrow `a`: it is not declared `mut`");
    one_error(&format!("{DECLS} void f(ref Account a) {{ a.balance = 1; }}"), "is a `ref`, so nothing can be changed");
    one_error(&format!("{DECLS} void f(ref Account a) {{ (borrow a).deposit(1); }}"), "cannot be borrowed for changing");
    ok(&format!("{DECLS} void f(borrow Account a) {{ a.balance = 1; (borrow a).deposit(1); }}"));
    ok(&body("mut int x = 1; x = 2; x += 3; int later; later = 4; mut Vec2 v = new Vec2(1.0, 2.0); v.x = 3.0;"));
}

#[test]
fn copy_needs_a_type_that_owns_nothing() {
    one_error(&body("String s = new String(\"a\"); String t = copy s;"), "owns a resource and cannot be copied");
    // `Buffer` implements `Drop`, so it owns something.
    one_error(&format!("{DECLS} void f(ref Buffer b) {{ Buffer c = copy b; }}"), "owns a resource and cannot be copied");
    one_error(&body("Vec2 v = new Vec2(1.0, 2.0); Vec2 w = deep v;"), "does not implement `Deepcopy`");
    ok(&body("Vec2 v = new Vec2(1.0, 2.0); Vec2 w = copy v; Shape s = Shape::Empty; Shape t = copy s; String a = new String(\"a\"); String b = deep a; String c = move a;"));
    ok(&format!("{DECLS} extend Vec2 with Deepcopy auto; void f() {{ Vec2 v = new Vec2(1.0, 2.0); Vec2 w = deep v; }}"));
}

#[test]
fn switch_must_cover_every_case() {
    let switch = |arms: &str| format!("{DECLS} float32 f(ref Shape s) {{ return switch by s {{ {arms} }}; }}");
    ok(&switch("Shape::Circle r => r, Shape::Rect size => size.x, Shape::Empty => 0.0, Shape::Ellipse (a, b) => a * b,"));
    ok(&switch("Shape::Circle r => r, default => 0.0,"));
    one_error(&switch("Shape::Circle r => r, Shape::Rect size => size.x,"), "missing `Shape::Empty`, `Shape::Ellipse`");
    one_error(&switch("Shape::Circle r => r, Shape::Circle q => q, default => 0.0,"), "already handled above");
    one_error(&switch("Shape::Circle r => true, default => 0.0,"), "expected `float32`");
    one_error(&switch("1 => 1.0, default => 0.0,"), "expected a variant of `Shape`");
    // The names take the types of the values the variant carries.
    one_error(&switch("Shape::Rect size => size, default => 0.0,"), "expected `float32`, found `void`");
    one_error(&format!("{DECLS} int f(copy int n) {{ return switch by n {{ 1 => 10, 2 => 20, }}; }}"), "add a `default` arm");
    ok(&format!("{DECLS} int f(copy bool b) {{ return switch by b {{ true => 1, false => 0, }}; }}"));
}

#[test]
fn dynamic_narrows_the_possible_variants() {
    let narrowed = |arms: &str| {
        format!("{DECLS} float32 f(ref dynamic<Shape::Circle, Shape::Empty> s) {{ return switch by s {{ {arms} }}; }}")
    };
    ok(&narrowed("Shape::Circle r => r, Shape::Empty => 0.0,"));
    one_error(&narrowed("Shape::Circle r => r,"), "missing `Shape::Empty`");
    one_error(&narrowed("Shape::Circle r => r, Shape::Empty => 0.0, Shape::Rect size => size.x,"), "can never be `Shape::Rect`");
    ok(&format!("{DECLS} void g(ref dynamic<Shape> s) {{ }} void f() {{ Shape s = Shape::Empty; g(ref s); }}"));
}

#[test]
fn return_types() {
    one_error("int f() { return true; }", "expected `int`, found `bool`");
    one_error("int f() { }", "must end with `return`");
    one_error("int f(copy bool b) { if b { return 1; } }", "must end with `return`");
    one_error("void f() { return 1; }", "expected `void`");
    ok("int f(copy bool b) { if b { return 1; } else { return 2; } }");
    ok("void f() { return; } void g() { }");
    ok("ref<a> str pick<a>(ref<a> str x, ref<a> str y) { return x; }");
}

#[test]
fn optional_values() {
    ok("int? f(copy bool b) { if b { return none; } return 1; }");
    one_error("int f() { return none; }", "expected `int`, found `none`");
    one_error("int? f() { return true; }", "expected `int?`, found `bool`");
    ok("int? inner() { return 1; } int? outer() { int x = inner()?; return x + 1; }");
    one_error("int? inner() { return 1; } int outer() { int x = inner()?; return x; }", "must return a `T?`");
    one_error("int inner() { return 1; } int? outer() { int x = inner()?; return x; }", "needs a value that can fail");
}

#[test]
fn errors_convert_only_through_from() {
    let decls = "enum MyError { Error Wrapped, Other } int! risky() { return 1; } ";
    ok(&format!("{decls} int! f() {{ int x = risky()?; return x; }}"));
    ok(&format!("{decls} int! f() {{ return Error::NotFound; }}"));
    ok(&format!("{decls} int!MyError f() {{ return MyError::Other; }}"));
    one_error(&format!("{decls} int!MyError f() {{ int x = risky()?; return x; }}"), "add `extend MyError with From<Error>`");
    ok(&format!(
        "{decls} extend MyError with From<Error> {{ MyError from(move Error e) {{ return MyError::Wrapped(move e); }} }} int!MyError f() {{ int x = risky()?; return x; }}"
    ));
    one_error(&format!("{decls} int f() {{ int x = risky()?; return x; }}"), "must return a `T!`");
}

#[test]
fn unsafe_is_needed_for_pointers_and_extern() {
    let decls = "extern \"C\" { ptr<uint8> malloc(copy uint64 size); } ";
    one_error(&format!("{decls} void f() {{ ptr<uint8> p = malloc(8); }}"), "calling it needs an `unsafe` block");
    one_error(
        &format!("{decls} void f() {{ ptr<uint8> p = unsafe {{ malloc(8); }}; uint8 b = *p; }}"),
        "through a `ptr` needs an `unsafe` block",
    );
    ok(&format!("{decls} void f() {{ unsafe {{ ptr<uint8> p = malloc(8); *p = 1; uint8 b = *p; }} }}"));
    one_error(&body("int x = 1; int y = *x;"), "`*` follows a pointer");
}

#[test]
fn generics_are_worked_out_from_the_arguments() {
    let decls = "type Pair<A, B> { A first; B second; } T same<T>(copy T value) { return value; } enum Maybe<T> { T Just, Nothing } ";
    ok(&format!("{decls} void f() {{ Pair<int, bool> p = new Pair<int, bool>(1, true); int a = copy p.first; bool b = copy p.second; }}"));
    one_error(&format!("{decls} void f() {{ Pair<int, bool> p = new Pair<int, bool>(1, 2); }}"), "expected `bool`");
    one_error(&format!("{decls} void f() {{ Pair<int, bool> p = new Pair<int, bool>(1, true); bool b = copy p.first; }}"), "expected `bool`, found `int`");
    ok(&format!("{decls} void f() {{ bool b = same(true); int i = same(1); int j = same::<int>(2); }}"));
    one_error(&format!("{decls} void f() {{ int i = same(true); }}"), "expected `int`, found `bool`");
    one_error(&format!("{decls} void f() {{ int i = same::<int>(true); }}"), "expected `int`, found `bool`");
    ok(&format!("{decls} void f() {{ Maybe<int> m = Maybe::Just(1); Maybe<int> n = Maybe::Nothing; }}"));
    one_error(&format!("{decls} void f() {{ Maybe<bool> m = Maybe::Just(1); }}"), "expected `Maybe<bool>`");
}

#[test]
fn interface_methods_on_generic_parameters() {
    let decls = "interface Ordered { bool less(ref self, ref Self other); } ";
    ok(&format!("{decls} T smaller<T: Ordered>(copy T a, copy T b) {{ return if (ref a).less(ref b) {{ a; }} else {{ b; }}; }}"));
    one_error(&format!("{decls} int f<T: Ordered>(ref T a, ref T b) {{ return (ref a).less(ref b); }}"), "expected `int`, found `bool`");
    one_error(&format!("{decls} bool f<T: Ordered>(ref T a) {{ return (ref a).bigger(ref a); }}"), "`T` has no method `bigger`");
    one_error(&format!("{decls} bool f<T>(ref T a) {{ return (ref a).less(ref a); }}"), "`T` has no method `less`");
}

#[test]
fn loops_and_indexing() {
    ok(&body("int[3] xs = [1, 2, 3]; mut int sum = 0; for (int x in ref xs) { sum += x; } for (int i in 0..3) { sum += xs[i]; }"));
    one_error(&body("int[3] xs = [1, 2, 3]; for (bool x in ref xs) { }"), "expected `bool`, found `int`");
    one_error(&body("int n = 3; for (int x in copy n) { }"), "needs a range, an array or a list");
    one_error(&body("int[3] xs = [1, 2, 3]; int x = copy xs[true];"), "index must be a whole number");
    one_error(&body("int n = 3; int x = copy n[0];"), "cannot be indexed");
    one_error(&body("int[3] xs = [1, true, 3];"), "every element must have the same type");
    one_error(&body("int[2] xs = [1, 2, 3];"), "expected `int[2]`");
    one_error(&body("while 1 { }"), "expected `bool`");
    one_error(&body("for (int i in 0..true) { }"), "a range needs whole numbers");
}

#[test]
fn a_type_cannot_contain_itself() {
    one_error("type Node { int value; Node next; }", "contains itself");
    // Two types that contain each other are both reported.
    assert_eq!(errors("type A { B b; } type B { A? a; }").len(), 2);
    ok("type Node { int value; heap<Node>? next; } enum Tree { Leaf, (heap<Tree>, heap<Tree>) Branch }");
}

#[test]
fn mode_blocks_give_arguments_their_type() {
    ok(&format!("{DECLS} int total(ref Account a, ref Account b) {{ return a.balance + b.balance; }} void f() {{ mut Account x = new Account(1); mode ref {{ int t = total(x, x); }} mode borrow (x) {{ x.deposit(2); }} }}"));
    one_error(&format!("{DECLS} void f() {{ Account x = new Account(1); mode borrow (x) {{ x.deposit(2); }} }}"), "cannot borrow `x`");
    one_error(&body("String s = new String(\"a\"); mode copy { String t = s; }"), "cannot be copied");
}

#[test]
fn casts() {
    ok(&body("int i = 65; char c = i as char; int back = c as int; float f = i as float; bool b = true; int n = b as int;"));
    one_error(&body("Vec2 v = new Vec2(1.0, 2.0); int i = v as int;"), "`as` cannot convert a `Vec2` to a `int`");
    one_error(&body("str s = \"1\"; int i = s as int;"), "`as` cannot convert");
}

const ORDER: &str = "
interface Equal { bool equal(ref self, ref Self other); }
interface Ordered: Equal { bool less(ref self, ref Self other); }
extend int with Equal { bool equal(ref self, ref int other) { return self == other; } }
extend int with Ordered { bool less(ref self, ref int other) { return self < other; } }
T max<T: Ordered>(copy T a, copy T b) { return if (ref a).less(ref b) { b; } else { a; }; }
type Vec2 { float32 x; float32 y; }
";

#[test]
fn calls_check_interface_bounds() {
    ok(&format!("{ORDER} void f() {{ int m = max(1, 2); int n = max::<int>(3, 4); }}"));
    one_error(&format!("{ORDER} void f() {{ bool m = max(true, false); }}"), "needs `T` to implement `Ordered`, but `bool` does not");
    one_error(
        &format!("{ORDER} void f() {{ Vec2 a = new Vec2(1.0, 2.0); Vec2 m = max(copy a, copy a); }}"),
        "but `Vec2` does not",
    );
    // A generic caller must promise the interface itself.
    one_error(&format!("{ORDER} U pick<U>(copy U a) {{ return max(copy a, copy a); }}"), "add the bound `U: Ordered`");
    ok(&format!("{ORDER} U pick<U: Ordered>(copy U a) {{ return max(copy a, copy a); }}"));
    // A bound on `Ordered` is enough where `Equal` is wanted, because `Ordered` requires it.
    ok(&format!("{ORDER} bool same<T: Equal>(ref T a, ref T b) {{ return (ref a).equal(ref b); }} bool g<U: Ordered>(ref U a) {{ return same(ref a, ref a); }}"));
}

#[test]
fn generic_types_check_their_bounds() {
    let decls = format!("{ORDER} type Sorted<T: Ordered> {{ T smallest; }}");
    ok(&format!("{decls} void f(ref Sorted<int> s) {{ }}"));
    one_error(&format!("{decls} void f(ref Sorted<bool> s) {{ }}"), "`Sorted` needs `T` to implement `Ordered`, but `bool` does not");
    one_error(&format!("{decls} void f() {{ Sorted<Vec2>? s = none; }}"), "but `Vec2` does not");
    ok(&format!("{decls} void f<U: Ordered>(ref Sorted<U> s) {{ }}"));
}

#[test]
fn an_implementation_must_match_the_interface() {
    one_error(
        &format!("{ORDER} extend Vec2 with Equal {{ bool equal(ref self, copy Vec2 other) {{ return true; }} }}"),
        "it must be declared `bool equal(ref self, ref Vec2)`",
    );
    one_error(
        &format!("{ORDER} extend Vec2 with Equal {{ int equal(ref self, ref Vec2 other) {{ return 1; }} }}"),
        "does not match the interface `Equal`",
    );
    one_error(
        &format!("{ORDER} extend Vec2 with Equal {{ bool equal(borrow self, ref Vec2 other) {{ return true; }} }}"),
        "does not match the interface `Equal`",
    );
    ok(&format!("{ORDER} extend Vec2 with Equal {{ bool equal(ref self, ref Self other) {{ return self.x == other.x; }} }}"));
    // `Ordered` requires `Equal`.
    one_error(
        &format!("{ORDER} extend Vec2 with Ordered {{ bool less(ref self, ref Vec2 other) {{ return self.x < other.x; }} }}"),
        "`Ordered` requires `Equal`",
    );
}

#[test]
fn built_in_interfaces_have_fixed_signatures() {
    one_error("type B { int n; } extend B with Drop { void drop(ref self) { } }", "it must be declared `void drop(borrow self)`");
    one_error(
        "type B { int n; } extend B with Deepcopy { B deepcopy(borrow self) { return B { n = 0; }; } }",
        "it must be declared `B deepcopy(ref self)`",
    );
    one_error(
        "enum E { Error Wrapped } extend E with From<Error> { E from(ref Error e) { return E::Wrapped(Error::NotFound); } }",
        "it must be declared `E from(move Error)`",
    );
    ok("type B { int n; } extend B with Drop { void drop(borrow self) { } } extend B with Deepcopy { B deepcopy(ref self) { return B { n = copy self.n; }; } }");
}

#[test]
fn auto_implementations() {
    ok("type P { String name; List<int> scores; int[4] slots; } extend P with Deepcopy auto;");
    one_error("type P { ptr<uint8> data; } extend P with Deepcopy auto;", "its field `data` is a `ptr<uint8>`");
    one_error("type Inner { int n; } type P { Inner inner; } extend P with Deepcopy auto;", "its field `inner` is a `Inner`");
    ok("type Inner { int n; } extend Inner with Deepcopy auto; type P { Inner inner; } extend P with Deepcopy auto;");
    ok("type Box<T> { T value; } extend<T: Deepcopy> Box<T> with Deepcopy auto;");
    one_error("type Box<T> { T value; } extend<T> Box<T> with Deepcopy auto;", "its field `value` is a `T`");

    // `From` wraps the error in the one variant that carries it.
    ok("enum E { Error Wrapped, Other } extend E with From<Error> auto; int! g() { return 1; } int!E f() { int x = g()?; return x; }");
    one_error("enum E { Other } extend E with From<Error> auto;", "exactly one variant that carries just a `Error`");
    one_error("enum E { Error A, Error B } extend E with From<Error> auto;", "exactly one variant");

    // A user interface can be `auto` when it needs nothing from the type.
    ok("interface Greeter { str greet(ref self) { return \"hello\"; } } type Cat { } extend Cat with Greeter auto; void f() { Cat c = new Cat(); str s = (ref c).greet(); }");
    one_error("interface Named { str name(ref self); } type Cat { } extend Cat with Named auto;", "needs every method of `Named` to have a body");
}

#[test]
fn copying_a_generic_value_is_checked_at_the_call() {
    let decls = "T dup<T>(ref T value) { return copy value; } T twice<T>(ref T value) { return dup(ref value); } ";
    ok(&format!("{decls} void f() {{ int a = 1; int b = dup(ref a); int c = twice(ref a); }}"));
    one_error(
        &format!("{decls} void f() {{ String s = new String(\"a\"); String t = dup(ref s); }}"),
        "`dup` copies its `T`, but a `String` owns a resource",
    );
    // The need travels through generic callers.
    one_error(
        &format!("{decls} void f() {{ String s = new String(\"a\"); String t = twice(ref s); }}"),
        "`twice` copies its `T`",
    );
    // A `copy` parameter copies as well.
    one_error("void keep<T>(copy T value) { } void f() { keep(new String(\"a\")); }", "`keep` copies its `T`");
    one_error("void keep(copy String value) { }", "cannot be passed by `copy`");
    one_error("void keep<T>(deep T value) { }", "add the bound `T: Deepcopy`");
    ok("void keep<T: Deepcopy>(deep T value) { } void f() { String s = new String(\"a\"); keep(deep s); }");
}

#[test]
fn switch_over_optional_values_and_errors() {
    let decls = "int? half(copy int n) { return none; } int! risky(copy int n) { return n; } void! quiet() { return; } ";
    ok(&format!("{decls} int f() {{ return switch by half(1) {{ some v => v, none => 0, }}; }}"));
    ok(&format!("{decls} int f() {{ return switch by risky(1) {{ ok v => v, error why => 0, }}; }}"));
    ok(&format!("{decls} int f() {{ return switch by half(1) {{ some v => v, default => 0, }}; }}"));
    ok(&format!("{decls} void f() {{ switch by quiet() {{ ok => {{ }} error => {{ }} }} }}"));
    one_error(&format!("{decls} int f() {{ return switch by half(1) {{ some v => v, }}; }}"), "missing `none`");
    one_error(&format!("{decls} int f() {{ return switch by risky(1) {{ ok v => v, }}; }}"), "missing `error`");
    one_error(&format!("{decls} int f() {{ return switch by half(1) {{ ok v => v, default => 0, }}; }}"), "is matched with `some` and `none`");
    one_error(&format!("{decls} int f() {{ return switch by risky(1) {{ some v => v, default => 0, }}; }}"), "is matched with `ok` and `error`");
    one_error(&format!("{decls} int f(copy int n) {{ return switch by n {{ some v => v, default => 0, }}; }}"), "matches a `T?` or `T!`");
    one_error(&format!("{decls} int f() {{ return switch by half(1) {{ some v => v, some w => w, none => 0, }}; }}"), "already handled above");
    // The names take the type of what the case carries.
    one_error(&format!("{decls} bool f() {{ return switch by half(1) {{ some v => v, none => false, }}; }}"), "expected `bool`");
    one_error(&format!("{decls} void f() {{ switch by quiet() {{ ok v => {{ }} error => {{ }} }} }}"), "carries no value here");
    // `some`, `ok` and `error` stay usable as ordinary names.
    ok("int f() { int some = 1; int ok = 2; int error = 3; return some + ok + error; }");
}

#[test]
fn indexing_uses_the_at_method() {
    let decls = "type Row { int[3] cells; } extend Row { ref int at(ref self, copy int index) { return self.cells[index]; } int len(ref self) { return 3; } } type Plain { int n; } ";
    ok(&format!("{decls} void f() {{ mut Row row = new Row([1, 2, 3]); int x = copy row[1]; row[0] = 5; for (int cell in ref row) {{ }} }}"));
    one_error(&format!("{decls} void f() {{ Row row = new Row([1, 2, 3]); bool b = copy row[1]; }}"), "expected `bool`, found `int`");
    one_error(&format!("{decls} void f() {{ Row row = new Row([1, 2, 3]); row[0] = 5; }}"), "cannot change `row`");
    one_error(&format!("{decls} void f() {{ Plain p = new Plain(1); int x = copy p[0]; }}"), "a `Plain` cannot be indexed");
    one_error(&format!("{decls} void f() {{ Plain p = new Plain(1); for (int x in ref p) {{ }} }}"), "needs a range, an array or a list");
}

#[test]
fn raw_pointers_can_be_indexed_in_unsafe() {
    let decls = "extern \"C\" { ptr<int> grab(); } ";
    ok(&format!("{decls} void f() {{ unsafe {{ ptr<int> p = grab(); p[0] = 1; int x = copy p[1]; }} }}"));
    one_error(&format!("{decls} void f() {{ ptr<int> p = unsafe {{ grab(); }}; int x = copy p[1]; }}"), "indexing a `ptr` needs an `unsafe` block");
    ok("void f(ref int[] xs, ref int[4] ys) { int a = (ref xs).len(); int b = (ref ys).len(); }");
    ok("void f() { int32[3] small = [1, 2, 3]; float[2] halves = [0.5, 1]; }");
}
