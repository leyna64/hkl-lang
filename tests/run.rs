//! End-to-end tests: compile hkl programs to C, build them with clang and run them.
//! They are skipped when clang is not installed.

use std::path::PathBuf;
use std::process::Command;

use hklc::driver;

/// The program with the imports nearly every test needs, added after it so that
/// positions in the program stay the same.
fn with_std(source: &str) -> String {
    format!("{source}
import std::io; import std::list; import std::string;")
}

fn clang_available() -> bool {
    driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success())
}

/// Compiles and runs a program. Returns its output and exit code.
fn run(name: &str, source: &str) -> Option<(String, i32)> {
    if !clang_available() {
        eprintln!("clang not found: skipping {name}");
        return None;
    }
    let full = with_std(source);
    let checked = driver::check(&full).unwrap_or_else(|diags| {
        let rendered: Vec<String> = diags.iter().map(|d| d.render(name, &full)).collect();
        panic!("{}", rendered.join("\n\n"));
    });
    let c = driver::emit(&checked).unwrap_or_else(|diags| {
        let rendered: Vec<String> = diags.iter().map(|d| d.render(name, &full)).collect();
        panic!("{}", rendered.join("\n\n"));
    });

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let c_path = dir.join("program.ll");
    let exe = dir.join(format!("program{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&c_path, c).unwrap();

    let compiled = driver::compiler()
        .args(["-O1", "-w"])
        .arg(&c_path)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "clang failed:\n{}", String::from_utf8_lossy(&compiled.stderr));

    // Every test program must also free everything it allocated: see `hkl_report_leaks`.
    let output = Command::new(&exe).env("HKL_LEAK_CHECK", "1").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    Some((text, output.status.code().unwrap_or(-1)))
}

/// Runs a program made of `decls` and a `main` with the given body, and returns what it prints.
fn output(name: &str, decls: &str, body: &str) -> Option<String> {
    let source = format!("{decls}\nint main() {{\n{body}\nreturn 0;\n}}\n");
    let (text, code) = run(name, &source)?;
    assert_eq!(code, 0, "program exited with {code}; output:\n{text}");
    Some(text)
}

const SHOW: &str = "void show(copy int value) { print_int(copy value); println(\"\"); }";

#[test]
fn hello_example() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/hello.hkl")).unwrap();
    let Some((text, code)) = run("hello", &source) else { return };
    assert_eq!(code, 0);
    let expected = "\
hello from hkl
factorial(10): 3628800
sum of even numbers to 100: 2550
circle area: 12
rect area: 12
other area: 6
first even number: 8
combined(4, 8): 5
1 / 0 failed
no even number in 7..8
mode block result: 6
inner scope has resource: 3
dropped resource: 3
consumed resource: 1
dropped resource: 1
boxed resource: 4
leaving main
dropped resource: 4
dropped resource: 2
";
    assert_eq!(text, expected);
}

#[test]
fn shapes_example_runs() {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/shapes.hkl")).unwrap();
    let Some((_, code)) = run("shapes", &source) else { return };
    assert_eq!(code, 0);
}

#[test]
fn arithmetic_and_control_flow() {
    let body = "
        show(7 / 2); show(7 % 3); show(1 << 10); show(-5 + 2 * 3);
        show((0xFF & 0x0F) | 0x30); show(6 ^ 3);
        int32 small = 40000; int big = copy small; show(big * big);
        float half = 0.5; show((half * 10.0) as int);
        char letter = 'a'; show(letter as int);
        mut int total = 0;
        for (int i in 0..5) { if i == 2 { continue; } if i == 4 { break; } total += i; }
        show(copy total);
        int picked = if total > 3 { 100; } else { 200; };
        show(copy picked);
        bool both = total > 0 && picked == 100; bool either = total > 100 || picked == 100;
        show(both as int); show(either as int);";
    let Some(text) = output("arithmetic", SHOW, body) else { return };
    assert_eq!(text, "3\n1\n1024\n1\n63\n5\n1600000000\n5\n97\n4\n100\n1\n1\n");
}

#[test]
fn short_circuit_skips_the_right_side() {
    let decls = format!("{SHOW} bool loud(copy int id, copy bool result) {{ show(copy id); return result; }}");
    let body = "
        bool a = loud(1, false) && loud(2, true);
        bool b = loud(3, true) || loud(4, true);
        bool c = loud(5, true) && loud(6, false);
        show(a as int); show(b as int); show(c as int);";
    let Some(text) = output("short_circuit", &decls, body) else { return };
    assert_eq!(text, "1\n3\n5\n6\n0\n1\n0\n");
}

#[test]
fn calls_happen_in_source_order() {
    let decls = format!("{SHOW} int loud(copy int id) {{ show(copy id); return id; }} int add3(copy int a, copy int b, copy int c) {{ return a + b + c; }}");
    let body = "show(add3(loud(1), loud(2) * loud(3), { loud(4); loud(5); }));";
    let Some(text) = output("order", &decls, body) else { return };
    assert_eq!(text, "1\n2\n3\n4\n5\n12\n");
}

#[test]
fn structs_methods_and_borrows() {
    let decls = format!(
        "{SHOW}
        type Account {{ int balance; int deposits; }}
        extend Account {{
            Account new(copy int start) {{ return Account {{ balance = copy start; deposits = 0; }}; }}
            void deposit(borrow self, copy int amount) {{ self.balance += amount; self.deposits += 1; }}
            copy int get(ref self) {{ return self.balance; }}
        }}
        void double(borrow Account account) {{ account.balance = account.balance * 2; }}
        int peek(ref Account account) {{ return account.balance; }}"
    );
    let body = "
        mut Account a = new Account(10);
        (borrow a).deposit(5); (borrow a).deposit(7);
        double(borrow a);
        show((ref a).get()); show(peek(ref a)); show(copy a.deposits);
        Account b = copy a;
        a.balance = 1;
        show(copy b.balance); show(copy a.balance);
        mode borrow (a) { a.deposit(100); double(a); }
        mode ref { show(peek(a)); }";
    let Some(text) = output("structs", &decls, body) else { return };
    assert_eq!(text, "44\n44\n2\n44\n1\n202\n");
}

#[test]
fn enums_and_switch() {
    let decls = format!(
        "{SHOW}
        type Point {{ int x; int y; }}
        enum Event {{ Quit, int Key, Point Click, (int, int) Resize }}
        int score(ref Event e) {{
            return switch by e {{
                Event::Quit => 0,
                Event::Key code => code,
                Event::Click at => at.x * 10 + at.y,
                Event::Resize (w, h) => w * h,
            }};
        }}
        int kind(ref dynamic<Event::Quit, Event::Key> e) {{
            return switch by e {{ Event::Quit => {{ 1; }} Event::Key => {{ 2; }} }};
        }}
        str word(copy int n) {{ return switch by n {{ 1 => \"one\", 2 => \"two\", default => \"many\", }}; }}"
    );
    let body = "
        Event quit = Event::Quit; Event key = Event::Key(65);
        show(score(ref quit)); show(score(ref key));
        show(score(Event::Click(new Point(3, 4)))); show(score(Event::Resize(6, 7)));
        show(kind(ref quit)); show(kind(ref key));
        println(word(1)); println(word(2)); println(word(9));
        str s = \"two\";
        show(switch by s { \"one\" => 1, \"two\" => 2, default => 0, });";
    let Some(text) = output("enums", &decls, body) else { return };
    assert_eq!(text, "0\n65\n34\n42\n1\n2\none\ntwo\nmany\n2\n");
}

#[test]
fn destructors_run_once_and_in_order() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(copy self.id); }} }}
        type Pair {{ Res first; Res second; }}
        enum Holder {{ Empty, Res Full }}
        void take(move Res r) {{ show(r.id + 1000); }}
        Res make(copy int id) {{ Res r = new Res(copy id); return r; }}
        void early(copy bool leave) {{ Res a = new Res(50); if leave {{ return; }} Res b = new Res(51); }}"
    );
    let body = "
        Res a = new Res(1);
        mut Res b = new Res(2);
        { Res c = new Res(3); }
        take(move a);
        b = new Res(4);
        Res made = make(5);
        Pair pair = new Pair(new Res(6), new Res(7));
        Holder holder = Holder::Full(new Res(8));
        Holder empty = Holder::Empty;
        for (int i in 0..2) { Res each = new Res(20 + i); if i == 0 { continue; } }
        early(true); early(false);
        heap Res boxed = new Res(9);
        Res moved = new Res(10);
        Res target = move moved;
        show(0);";
    let Some(text) = output("destructors", &decls, body) else { return };
    // After `show(0)`: locals die in reverse order of declaration.
    assert_eq!(text, "3\n1001\n1\n2\n20\n21\n50\n51\n50\n0\n10\n9\n8\n6\n7\n5\n4\n");
}

#[test]
fn optional_values_and_errors() {
    let decls = format!(
        "{SHOW}
        enum MyError {{ Small, Error Wrapped }}
        extend MyError with From<Error> auto;
        int? half(copy int n) {{ if n % 2 == 1 {{ return none; }} return n / 2; }}
        int? quarter(copy int n) {{ int h = half(copy n)?; int q = half(copy h)?; return q; }}
        int! checked(copy int n) {{ if n < 0 {{ return Error::InvalidArgument; }} return n; }}
        int!MyError big(copy int n) {{ int c = checked(copy n)?; if c < 10 {{ return MyError::Small; }} return c * 2; }}
        int!MyError chain(copy int n) {{ int b = big(copy n)?; show(copy b); return b; }}
        int? report(copy int n) {{ int q = quarter(copy n)?; show(copy q); return q; }}"
    );
    let body = "report(20); report(6); report(7); chain(50); chain(5); chain(-1); show(99);";
    let Some(text) = output("optional", &decls, body) else { return };
    assert_eq!(text, "5\n100\n99\n");
}

#[test]
fn an_error_from_main_becomes_the_exit_code() {
    let source = "int! main() { println(\"before\"); int x = fail()?; println(\"after\"); return 0; } int! fail() { return Error::NotFound; }";
    let Some((text, code)) = run("main_error", source) else { return };
    assert_eq!(text, "before\n");
    assert_eq!(code, 1);
    let Some((_, code)) = run("main_code", "int main() { return 7; }") else { return };
    assert_eq!(code, 7);
}

#[test]
fn deep_copy_and_pointers() {
    let decls = format!(
        "{SHOW}
        extern \"C\" {{ ptr<int> malloc(copy uint64 size); void free(move ptr<int> p); }}
        type Cell {{ ptr<int> slot; }}
        extend Cell {{
            Cell new(copy int value) {{ ptr<int> slot = unsafe {{ malloc(8); }}; unsafe {{ *slot = copy value; }} return Cell {{ slot = move slot; }}; }}
            copy int get(ref self) {{ return unsafe {{ *self.slot; }}; }}
            void set(borrow self, copy int value) {{ unsafe {{ *self.slot = copy value; }} }}
        }}
        extend Cell with Drop {{ void drop(borrow self) {{ unsafe {{ free(copy self.slot); }} }} }}
        extend Cell with Deepcopy {{ Cell deepcopy(ref self) {{ return new Cell((ref self).get()); }} }}
        type Wrapper {{ Cell inner; int tag; }}
        extend Wrapper with Deepcopy auto;"
    );
    let body = "
        mut Cell a = new Cell(1);
        Cell b = deep a;
        (borrow a).set(2);
        show((ref a).get()); show((ref b).get());
        mut Wrapper w = new Wrapper(new Cell(10), 7);
        Wrapper copied = deep w;
        (borrow w.inner).set(11);
        show((ref w.inner).get()); show((ref copied.inner).get()); show(copy copied.tag);";
    let Some(text) = output("deep", &decls, body) else { return };
    assert_eq!(text, "2\n1\n11\n10\n7\n");
}

#[test]
fn unsupported_features_are_reported() {
    let rejects = |source: &str, text: &str| {
        let full = with_std(source);
        let checked = driver::check(&full).unwrap_or_else(|d| panic!("{:?}", d));
        let diags = driver::emit(&checked).expect_err("expected the code generator to refuse this");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    rejects("void main() { float16 small = 1.5; }", "not supported");
}

#[test]
fn switch_looks_inside_optional_values_and_errors() {
    let decls = format!(
        "{SHOW}
        enum MyError {{ Small, int TooBig }}
        int? half(copy int n) {{ if n % 2 == 1 {{ return none; }} return n / 2; }}
        int!MyError check(copy int n) {{ if n < 0 {{ return MyError::Small; }} if n > 9 {{ return MyError::TooBig(copy n); }} return n; }}
        int describe(copy int n) {{
            return switch by check(copy n) {{
                ok value => value,
                error why => switch by why {{ MyError::Small => -1, MyError::TooBig amount => -amount, }},
            }};
        }}
        int or_zero(move int? value) {{ return switch by value {{ some v => v, none => 0, }}; }}"
    );
    let body = "
        show(describe(5)); show(describe(-3)); show(describe(40));
        show(or_zero(half(8))); show(or_zero(half(7)));
        int? kept = half(10);
        switch by kept { some v => { show(v + 100); } default => { show(-100); } }
        switch by half(3) { some v => { show(copy v); } none => { show(-2); } }";
    let Some(text) = output("outcomes", &decls, body) else { return };
    assert_eq!(text, "5\n-1\n-40\n4\n0\n105\n-2\n");
}

const ORDER: &str = "
type Money { int cents; }
extend Money with Equal { bool equal(ref self, ref Money other) { return self.cents == other.cents; } }
extend Money with Ordered { bool less(ref self, ref Money other) { return self.cents < other.cents; } }
T max<T: Ordered>(copy T a, copy T b) { return if (ref a).less(ref b) { b; } else { a; }; }
T max3<T: Ordered>(copy T a, copy T b, copy T c) { return max(max(copy a, copy b), copy c); }
bool same<T: Equal>(ref T a, ref T b) { return (ref a).equal(ref b); }
";

#[test]
fn generic_functions_and_interface_bounds() {
    let decls = format!("{SHOW} {ORDER}");
    let body = "
        show(max(3, 9)); show(max3(4, 8, 6)); show(max::<int>(-1, -2));
        Money rich = max(new Money(500), new Money(200));
        show(copy rich.cents);
        Money richest = max3(new Money(1), new Money(3), new Money(2));
        show(copy richest.cents);
        show(same(ref rich, ref richest) as int); show(same(ref rich, ref rich) as int);
        int32 small = max3(1, 2, 3) as int32; show(small as int);";
    let Some(text) = output("generic_fns", &decls, body) else { return };
    assert_eq!(text, "9\n8\n-1\n500\n3\n0\n1\n3\n");
}

#[test]
fn generic_types_and_their_methods() {
    let decls = format!(
        "{SHOW}
        type Pair<A, B> {{ A first; B second; }}
        extend<A, B> Pair<A, B> {{
            copy B get_second(ref self) {{ return self.second; }}
            Pair<B, A> swap(ref self) {{ return new Pair<B, A>(copy self.second, copy self.first); }}
            Pair<A, C> with_second<C>(ref self, copy C other) {{ return new Pair<A, C>(copy self.first, copy other); }}
        }}
        enum Maybe<T> {{ T Just, Nothing }}
        extend<T> Maybe<T> {{
            T or_else(ref self, copy T fallback) {{
                return switch by self {{ Maybe::Just value => copy value, Maybe::Nothing => fallback, }};
            }}
            bool is_just(ref self) {{ return switch by self {{ Maybe::Just => true, Maybe::Nothing => false, }}; }}
        }}
        T first_of<T, U>(ref Pair<T, U> pair) {{ return copy pair.first; }}
        Maybe<T> wrap<T>(copy T value, copy bool keep) {{ if keep {{ return Maybe::Just(copy value); }} return Maybe::Nothing; }}"
    );
    let body = "
        Pair<int, bool> p = new Pair<int, bool>(7, true);
        Pair<bool, int> q = (ref p).swap();
        show(first_of(ref p)); show(copy q.second); show((ref p).get_second() as int);
        Pair<int, char> r = (ref p).with_second('x');
        show(r.second as int);
        Maybe<int> five = Maybe::Just(5);
        Maybe<int> nothing = Maybe::Nothing;
        show((ref five).or_else(1)); show((ref nothing).or_else(1));
        show((ref five).is_just() as int); show((ref nothing).is_just() as int);
        Maybe<float> half = wrap(0.5, true);
        show(((ref half).or_else(0.0) * 10.0) as int);
        Maybe<Pair<int, int>> nested = Maybe::Just(new Pair<int, int>(3, 4));
        Pair<int, int> inner = (ref nested).or_else(new Pair<int, int>(0, 0));
        show(inner.first * inner.second);";
    let Some(text) = output("generic_types", &decls, body) else { return };
    assert_eq!(text, "7\n7\n1\n120\n5\n1\n1\n0\n5\n12\n");
}

#[test]
fn generic_types_with_destructors_and_interface_bodies() {
    let decls = format!(
        "{SHOW}
        type Box<T> {{ T value; int id; }}
        extend<T> Box<T> with Drop {{ void drop(borrow self) {{ show(copy self.id); }} }}
        Box<T> make<T>(move T value, copy int id) {{ return new Box<T>(move value, copy id); }}
        void boxes() {{ Box<int> a = new Box<int>(1, 10); Box<bool> b = make(true, 20); Box<Box<int>> c = make(make(5, 30), 40); }}
        interface Named {{
            str name(ref self);
            void greet(ref self) {{ print(\"hello \"); println((ref self).name()); }}
        }}
        type Cat {{ }}
        type Dog {{ }}
        extend Cat with Named {{ str name(ref self) {{ return \"cat\"; }} }}
        extend Dog with Named {{
            str name(ref self) {{ return \"dog\"; }}
            void greet(ref self) {{ println(\"woof\"); }}
        }}
        void welcome<T: Named>(ref T guest) {{ (ref guest).greet(); }}"
    );
    let body = "
        boxes();
        Cat cat = new Cat(); Dog dog = new Dog();
        (ref cat).greet(); (ref dog).greet();
        welcome(ref cat); welcome(ref dog);";
    let Some(text) = output("generic_drop", &decls, body) else { return };
    // `c` dies first: its own destructor (40), then the box inside it (30).
    assert_eq!(text, "40\n30\n20\n10\nhello cat\nwoof\nhello cat\nwoof\n");
}

#[test]
fn a_generic_argument_that_cannot_be_worked_out_is_reported() {
    let source = "enum Maybe<T> { T Just, Nothing } void take<T>(ref Maybe<T> m) { } void main() { take(Maybe::Nothing); }";
    let full = with_std(source);
    let checked = driver::check(&full).unwrap_or_else(|d| panic!("{:?}", d));
    let diags = driver::emit(&checked).expect_err("expected the code generator to refuse this");
    assert!(diags.iter().any(|d| d.msg.contains("write")), "{diags:#?}");
}

#[test]
fn arrays_and_slices() {
    let decls = format!(
        "{SHOW}
        int sum(ref int[] values) {{ mut int total = 0; for (int v in ref values) {{ total += v; }} return total; }}
        int last(ref int[] values) {{ return values[(ref values).len() - 1]; }}
        int[3] triple(copy int n) {{ return [n, n * 2, n * 3]; }}
        type Grid {{ int[4] cells; }}"
    );
    let body = "
        mut int[5] xs = [1, 2, 3, 4, 5];
        show(xs[0] + xs[4]); show((ref xs).len());
        xs[2] = 30;
        show(sum(ref xs)); show(last(ref xs));
        int[5] copied = copy xs;
        xs[0] = 100;
        show(copy copied[0]); show(copy xs[0]);
        int32[3] small = [7, 8, 9];
        mut int total = 0;
        for (int32 v in ref small) { total += v as int; }
        show(copy total);
        int[3] made = triple(4);
        show(copy made[2]);
        mut Grid grid = new Grid([0, 0, 0, 0]);
        grid.cells[3] = 9;
        show(grid.cells[3] + grid.cells[0]);
        for (int i in 0..(ref made).len()) { show(copy made[i]); }";
    let Some(text) = output("arrays", &decls, body) else { return };
    assert_eq!(text, "6\n5\n42\n5\n1\n100\n24\n12\n9\n4\n8\n12\n");
}

#[test]
fn an_index_out_of_range_stops_the_program() {
    let Some((text, code)) = run("out_of_range", "int main() { int[3] xs = [1, 2, 3]; int i = 5; println(\"before\"); int x = copy xs[i]; println(\"after\"); return 0; }")
    else {
        return;
    };
    assert_eq!(text, "before\n");
    assert_eq!(code, 101);
    let Some((_, code)) = run("list_out_of_range", "int main() { mut List<int> xs = new List<int>(); (borrow xs).push(1); int x = copy xs[3]; return 0; }")
    else {
        return;
    };
    assert_eq!(code, 101);
}

#[test]
fn lists() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        int total(ref List<int> values) {{ mut int sum = 0; for (int v in ref values) {{ sum += v; }} return sum; }}
        List<int> squares(copy int n) {{ mut List<int> out = new List<int>(); for (int i in 0..n) {{ (borrow out).push(i * i); }} return out; }}
        void fill() {{
            mut List<Res> held = new List<Res>();
            (borrow held).push(new Res(1)); (borrow held).push(new Res(2)); (borrow held).push(new Res(3));
            show((ref held).len());
            switch by (borrow held).pop() {{ some last => {{ show(copy last.id); }} none => {{ show(0); }} }}
            show(copy held[0].id);
        }}"
    );
    let body = "
        mut List<int> xs = new List<int>();
        show((ref xs).is_empty() as int);
        for (int i in 0..10) { (borrow xs).push(i + 1); }
        show((ref xs).len()); show(xs[0] + xs[9]); show(total(ref xs));
        xs[4] = 500;
        show(copy xs[4]);
        switch by (borrow xs).pop() { some v => { show(copy v); } none => { show(-1); } }
        show((ref xs).len());
        List<int> sq = squares(5);
        show(total(ref sq));
        List<int> cloned = deep xs;
        xs[0] = -7;
        show(copy cloned[0]); show(copy xs[0]);
        mut List<List<int>> nested = new List<List<int>>();
        (borrow nested).push(squares(3)); (borrow nested).push(squares(4));
        show(copy nested[1][3]);
        fill();
        show(1000);";
    let Some(text) = output("lists", &decls, body) else { return };
    // `fill`: the popped `Res` (3) is a view of the value handed out by `pop`; the two
    // that stay in the list are released with it, last first.
    // The popped `Res` (3) is released at the end of the `switch by` that took it.
    assert_eq!(text, "1\n10\n11\n55\n500\n10\n9\n30\n1\n-7\n9\n3\n3\n-3\n1\n-2\n-1\n1000\n");
}

#[test]
fn strings() {
    let decls = format!(
        "{SHOW}
        String greeting(ref str name) {{ mut String out = new String(\"hello, \"); (borrow out).push_str(ref name); (borrow out).push_str(\"!\"); return out; }}
        type Person {{ String name; int age; }}"
    );
    let body = "
        show(\"abc\".len()); show(\"\".is_empty() as int); show(\"abc\".byte(1) as int);
        String hello = greeting(\"hkl\");
        println((ref hello).as_str());
        show((ref hello).len());
        show((ref hello).equals(\"hello, hkl!\") as int); show((ref hello).equals(\"other\") as int);
        mut String copied = deep hello;
        (borrow copied).push_str(\" again\");
        println((ref copied).as_str()); println((ref hello).as_str());
        Person person = new Person(new String(\"Ada\"), 36);
        print((ref person.name).as_str()); show(copy person.age);
        mut List<String> words = new List<String>();
        (borrow words).push(new String(\"one\")); (borrow words).push(new String(\"two\"));
        for (String word in ref words) { println((ref word).as_str()); }
        show((ref words).len());";
    let Some(text) = output("strings", &decls, body) else { return };
    assert_eq!(text, "3\n1\n98\nhello, hkl!\n11\n1\n0\nhello, hkl! again\nhello, hkl!\nAda36\none\ntwo\n2\n");
}

#[test]
fn tuples() {
    let decls = format!(
        "{SHOW}
        (int, int) divide(copy int a, copy int b) {{ return (a / b, a % b); }}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        void held() {{ (Res, int) pair = (new Res(7), 1); show(copy pair.1); }}"
    );
    let body = "
        (int, bool) pair = (5, true);
        show(copy pair.0); show(pair.1 as int);
        (int, int) result = divide(17, 5);
        show(result.0 * 10 + result.1);
        mut (int32, str) named = (3, \"three\");
        named.0 = 4;
        show(named.0 as int); println(ref named.1);
        ((int, int), int) nested = ((1, 2), 3);
        show(nested.0.1 + nested.1);
        held();
        show((pair == (5, true)) as int); show((result == (3, 3)) as int);";
    let Some(text) = output("tuples", &decls, body) else { return };
    assert_eq!(text, "5\n1\n32\n4\nthree\n5\n1\n-7\n1\n0\n");
}

#[test]
fn equality_of_types() {
    let decls = format!(
        "{SHOW}
        type Vec2 {{ int x; int y; }}
        enum Shape {{ int Circle, Vec2 Rect, Empty }}
        type Tagged {{ int id; str label; }}
        extend Tagged with Equal {{ bool equal(ref self, ref Tagged other) {{ return self.id == other.id; }} }}"
    );
    let body = "
        Vec2 a = new Vec2(1, 2); Vec2 b = new Vec2(1, 2); Vec2 c = new Vec2(1, 3);
        show((a == b) as int); show((a == c) as int); show((a != c) as int);
        Shape s = Shape::Rect(new Vec2(1, 2));
        show((s == Shape::Rect(copy a)) as int); show((s == Shape::Circle(1)) as int); show((Shape::Empty == Shape::Empty) as int);
        // `Tagged` decides for itself: only the id counts.
        show((new Tagged(1, \"one\") == new Tagged(1, \"uno\")) as int);
        int[3] xs = [1, 2, 3]; int[3] ys = [1, 2, 3]; int[3] zs = [1, 2, 4];
        show((xs == ys) as int); show((xs == zs) as int);
        String hello = new String(\"hello\"); String same = new String(\"hello\"); String other = new String(\"world\");
        show((hello == same) as int); show((hello == other) as int);
        mut List<int> first = new List<int>(); mut List<int> second = new List<int>();
        (borrow first).push(1); (borrow second).push(1);
        show((first == second) as int);
        (borrow second).push(2);
        show((first == second) as int);
        int? some = 3; int? nothing = none;
        show((some == nothing) as int); show((some == 3) as int);";
    let Some(text) = output("equality", &decls, body) else { return };
    assert_eq!(text, "1\n0\n1\n1\n0\n1\n1\n1\n0\n1\n0\n1\n0\n0\n1\n");
}

#[test]
fn ranges_take_parts_of_arrays_and_text() {
    let decls = format!(
        "{SHOW}
        int sum(ref int[] values) {{ mut int total = 0; for (int v in ref values) {{ total += v; }} return total; }}"
    );
    let body = "
        int[6] xs = [1, 2, 3, 4, 5, 6];
        show(sum(xs[1..4])); show(sum(xs[0..0])); show(sum(xs[0..6]));
        int[] middle = xs[2..5];
        show((ref middle).len()); show(copy middle[0]); show(sum(middle[1..3]));
        str text = \"hello world\";
        println(text[0..5]); println(text[6..11]);
        show(text[4] as int); show(text[6..11].len());
        str word = text[6..11];
        show((word == \"world\") as int);";
    let Some(text) = output("ranges", &decls, body) else { return };
    assert_eq!(text, "9\n0\n21\n3\n3\n9\nhello\nworld\n111\n5\n1\n");
}

#[test]
fn arithmetic_that_leaves_its_type_stops_the_program() {
    let fails = |name: &str, body: &str| {
        let source = format!("int main() {{ println(\"start\"); {body} println(\"end\"); return 0; }}");
        let Some((text, code)) = run(name, &source) else { return };
        assert_eq!(text, "start\n", "{name}");
        assert_eq!(code, 101, "{name}");
    };
    fails("overflow_add", "int8 a = 100; int8 b = 100; int8 c = a + b;");
    fails("overflow_mul", "int big = 4611686018427387904; int twice = big * 4;");
    fails("overflow_sub", "uint8 a = 1; uint8 b = 2; uint8 c = a - b;");
    fails("overflow_assign", "mut int32 a = 2147483647; a += 1;");
    fails("div_zero", "int a = 1; int zero = 0; int c = a / zero;");
    fails("rem_zero", "int a = 1; int zero = 0; int c = a % zero;");
    fails("range_out", "int[3] xs = [1, 2, 3]; int n = 5; int[] part = xs[1..n];");
    let Some(text) = output("in_range", "", "int8 a = 100; int8 b = 27; int8 c = a + b; print_int(c as int); int m = -7 / 2; print_int(copy m);") else { return };
    assert_eq!(text, "127-3");
}

#[test]
fn heap_values() {
    let decls = format!(
        "{SHOW}
        type Node {{ int value; heap<Node>? next; }}
        extend Node {{
            int sum(ref self) {{
                return switch by self.next {{ some rest => self.value + (ref rest).sum(), none => self.value, }};
            }}
        }}
        enum Tree {{ int Leaf, (heap<Tree>, heap<Tree>) Branch }}
        int total(ref Tree tree) {{
            return switch by tree {{ Tree::Leaf n => n, Tree::Branch (left, right) => total(ref left) + total(ref right), }};
        }}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        void boxed() {{ heap<Res> one = heap new Res(1); heap<Res> two = heap new Res(2); show(copy one.id); heap<Res> moved = move one; }}"
    );
    let body = "
        Node list = new Node(1, heap new Node(2, heap new Node(3, none)));
        show((ref list).sum());
        Tree tree = Tree::Branch(heap Tree::Leaf(4), heap Tree::Branch(heap Tree::Leaf(5), heap Tree::Leaf(6)));
        show(total(ref tree));
        mut heap<int> counter = heap 41;
        *counter += 1;
        show(*counter);
        boxed();";
    let Some(text) = output("heap_values", &decls, body) else { return };
    assert_eq!(text, "6\n15\n42\n1\n-1\n-2\n");
}

#[test]
fn dynamic_parameters_get_one_copy_per_variant() {
    let source = format!(
        "{SHOW}
        type Vec2 {{ int x; int y; }}
        enum Shape {{ int Circle, Vec2 Rect, Empty }}
        int area(ref dynamic<Shape> s) {{
            return switch by s {{ Shape::Circle r => 3 * r * r, Shape::Rect size => size.x * size.y, Shape::Empty => 0, }};
        }}
        int doubled(ref dynamic<Shape> s) {{ return area(ref s) + area(ref s); }}
        int kind(ref dynamic<Shape::Circle, Shape::Empty> s) {{ return switch by s {{ Shape::Circle => 1, default => 2, }}; }}
        int both(ref dynamic<Shape> a, ref dynamic<Shape> b) {{ return area(ref a) * 100 + area(ref b); }}
        int main() {{
            Shape circle = Shape::Circle(2);
            Shape rect = Shape::Rect(new Vec2(3, 4));
            Shape empty = Shape::Empty;
            show(area(ref circle)); show(area(ref rect)); show(area(ref empty));
            show(area(Shape::Circle(1)));
            show(doubled(ref rect));
            show(kind(ref circle)); show(kind(ref empty));
            show(both(ref circle, ref rect)); show(both(Shape::Empty, ref circle));
            return 0;
        }}"
    );
    let Some((text, code)) = run("dynamic", &source) else { return };
    assert_eq!(code, 0);
    assert_eq!(text, "12\n12\n0\n3\n24\n1\n2\n1212\n12\n");

    // One copy per variant, and no general copy.
    let full = with_std(&source);
    let c = driver::emit(&driver::check(&full).unwrap()).unwrap();
    for name in ["hkl_f_area__v_Circle(", "hkl_f_area__v_Rect(", "hkl_f_area__v_Empty(", "hkl_f_both__v_Empty__v_Circle("] {
        assert!(c.contains(name), "missing {name}");
    }
    assert!(!c.contains("@hkl_f_area("));
    // Inside a copy the choice is already made: `doubled` for a rectangle calls the
    // rectangle copy of `area` directly.
    let doubled_rect = c.split("define internal i64 @hkl_f_doubled__v_Rect(").nth(1).unwrap().split("
}
").next().unwrap();
    assert!(doubled_rect.contains("@hkl_f_area__v_Rect(") && !doubled_rect.contains("icmp eq i32"), "{doubled_rect}");
}

#[test]
fn a_result_nobody_takes_is_released() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        Res make(copy int id) {{ return new Res(copy id); }}
        Res? maybe(copy int id) {{ return new Res(copy id); }}"
    );
    let body = "make(1); show(10); maybe(2); show(20); Res kept = make(3); show(30);";
    let Some(text) = output("discarded", &decls, body) else { return };
    assert_eq!(text, "-1\n10\n-2\n20\n30\n-3\n");
}

#[test]
fn temporaries_are_released_with_their_statement() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        extend Res {{ int number(ref self) {{ return self.id; }} }}
        Res make(copy int id) {{ return new Res(copy id); }}
        Res? maybe(copy int id) {{ return new Res(copy id); }}
        Res! risky(copy int id) {{ if id < 0 {{ return Error::NotFound; }} return new Res(copy id); }}
        int look(ref Res r) {{ return r.id; }}
        int two(move Res a, move Res b) {{ return a.id + b.id; }}
        void keep(move Res r) {{ show(r.id + 500); }}
        int! early() {{ int sum = two(make(40), risky(-1)?); return sum; }}
        int! late() {{ Res r = risky(50)?; return r.id; }}
        int count(copy int n) {{ mut int rounds = 0; while look(ref make(n + rounds)) < n + 2 {{ rounds += 1; }} return rounds; }}"
    );
    let body = "
        show(look(ref make(1))); show(100);
        show(make(2).number()); show(200);
        show(copy make(3).id); show(300);
        switch by maybe(4) { some r => { show(copy r.id); } none => { } } show(400);
        show((make(5) == make(5)) as int); show(500);
        keep(make(6)); show(600);
        Res stored = make(7); show(700);
        ref Res held = ref make(8); show(look(ref held)); show(800);
        switch by early() { ok v => { show(copy v); } error e => { show(900); } }
        switch by late() { ok v => { show(copy v); } error e => { show(-900); } }
        show(count(60)); show(1000);";
    let Some(text) = output("temporaries", &decls, body) else { return };
    let expected = "\
1\n-1\n100\n\
2\n-2\n200\n\
3\n-3\n300\n\
4\n-4\n400\n\
1\n-5\n-5\n500\n\
506\n-6\n600\n\
700\n\
8\n800\n\
-40\n900\n\
-50\n50\n\
-60\n-61\n-62\n2\n1000\n\
-8\n-7\n";
    assert_eq!(text, expected);
}

#[test]
fn the_leak_check_catches_a_leak() {
    // Raw memory that is never given back. Safe hkl code cannot do this.
    let leaky = "int main() { unsafe { ptr<uint8> lost = hkl_mem_alloc(8); } println(\"done\"); return 0; }";
    let Some((text, code)) = run("leak", leaky) else { return };
    assert_eq!(text, "done\n");
    assert_eq!(code, 102);
    let tidy = "int main() { unsafe { ptr<uint8> kept = hkl_mem_alloc(8); hkl_mem_free(copy kept); } println(\"done\"); return 0; }";
    let Some((_, code)) = run("no_leak", tidy) else { return };
    assert_eq!(code, 0);
}

#[test]
fn a_part_can_be_taken_out_of_a_temporary() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        type Person {{ String name; Res badge; int age; }}
        type Team {{ Person lead; Res room; }}
        Person person(copy int id) {{ return new Person(new String(\"Ada\"), new Res(copy id), 36); }}
        Person? maybe(copy int id) {{ return person(copy id); }}
        Team team() {{ return new Team(person(30), new Res(31)); }}
        (Res, Res) pair() {{ return (new Res(40), new Res(41)); }}
        int badge_of(move Res badge) {{ return badge.id; }}
        Res? through_check() {{ Res badge = maybe(50)?.badge; return move badge; }}"
    );
    let body = "
        String name = person(1).name; show(100);
        println((ref name).as_str());
        Res badge = person(2).badge; show(200);
        show(copy person(3).age); show(300);
        show(badge_of(person(4).badge)); show(400);
        String lead = team().lead.name; show(500);
        Res second = pair().1; show(600);
        switch by through_check() { some found => { show(copy found.id); } none => { } } show(700);";
    let Some(text) = output("parts", &decls, body) else { return };
    // Taking the name releases the badge at once; taking the badge keeps it.
    let expected = "\
-1\n100\nAda\n\
200\n\
36\n-3\n300\n\
-4\n4\n400\n\
-31\n-30\n500\n\
-40\n600\n\
50\n-50\n700\n\
-41\n-2\n";
    assert_eq!(text, expected);
}

#[test]
fn a_part_of_a_temporary_with_its_own_destructor_stays() {
    let source = "type Guard { String label; } extend Guard with Drop { void drop(borrow self) { } }
        Guard guard() { return new Guard(new String(\"g\")); }
        int main() { String label = guard().label; return 0; }";
    let full = with_std(source);
    let checked = driver::check(&full).unwrap_or_else(|d| panic!("{:?}", d));
    let diags = driver::emit(&checked).expect_err("expected the code generator to refuse this");
    assert!(diags.iter().any(|d| d.msg.contains("has its own `drop`")), "{diags:#?}");
}

#[test]
fn module_level_variables() {
    let source = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        int limit = 10 * 2 + 1;
        str greeting = \"hello\";
        mut int counter = 0;
        int doubled = limit * 2;
        String name = new String(\"global\");
        Res first = new Res(1);
        Res second = make(2);
        Res make(copy int id) {{ return new Res(copy id); }}
        void bump() {{ counter += 1; }}
        int main() {{
            show(copy limit); show(copy doubled); println(ref greeting); println((ref name).as_str());
            bump(); bump(); show(copy counter);
            show(first.id + second.id);
            return 0;
        }}"
    );
    let Some((text, code)) = run("globals", &source) else { return };
    assert_eq!(code, 0);
    // Released when the program ends, the one declared last first.
    assert_eq!(text, "21\n42\nhello\nglobal\n2\n3\n-2\n-1\n");

    let full = with_std(&format!("{SHOW} type Res {{ int id; }} extend Res with Drop {{ void drop(borrow self) {{ }} }} Res kept = new Res(1); void take(move Res r) {{ }} int main() {{ take(move kept); return 0; }}"));
    let diags = driver::check(&full).err().expect("expected an error");
    assert!(diags.iter().any(|d| d.msg.contains("the module-level variable `kept` cannot be moved")), "{diags:#?}");
}

#[test]
fn main_names_the_error_it_failed_with() {
    let Some((_, code)) = run("main_named_error", "int! main() { return Error::PermissionDenied; }") else { return };
    assert_eq!(code, 1);
}

#[test]
fn negating_the_smallest_number_stops_the_program() {
    let Some((text, code)) = run("neg_overflow", "int main() { int8 low = -128; println(\"start\"); int8 high = -low; println(\"end\"); return 0; }") else { return };
    assert_eq!(text, "start\n");
    assert_eq!(code, 101);
    let Some(text) = output("neg_ok", "", "int a = 5; print_int(-a); int8 b = -127; print_int((-b) as int);") else { return };
    assert_eq!(text, "-5127");
}

#[test]
fn function_values() {
    let decls = format!(
        "{SHOW}
        int double(copy int n) {{ return n * 2; }}
        int square(copy int n) {{ return n * n; }}
        int apply(copy function<int(copy int)> f, copy int value) {{ return f(copy value); }}
        int twice(copy function<int(copy int)> f, copy int value) {{ return f(f(copy value)); }}
        function<int(copy int)> pick(copy bool first) {{ if first {{ return double; }} return square; }}
        bool descending(ref int a, ref int b) {{ return b < a; }}
        bool shorter(ref String a, ref String b) {{ return (ref a).len() < (ref b).len(); }}
        void each(ref List<int> values, copy function<void(copy int)> action) {{ for (int v in ref values) {{ action(copy v); }} }}
        List<U> transform<T, U>(ref List<T> values, copy function<U(ref T)> change) {{
            mut List<U> out = new List<U>();
            for (int i in 0..(ref values).len()) {{ (borrow out).push(change(ref values[i])); }}
            return out;
        }}
        int length_of(ref String text) {{ return (ref text).len(); }}
        type Button {{ str label; function<int(copy int)> on_press; }}
        mut int total = 0;
        void add(copy int n) {{ total += n; }}"
    );
    let body = "
        show(apply(double, 21)); show(apply(square, 7)); show(twice(double, 5));
        function<int(copy int)> chosen = pick(true);
        show(chosen(4)); show(pick(false)(4));
        mut function<int(copy int)> current = double;
        current = square; show(current(9));
        Button button = new Button(\"ok\", double);
        show((button.on_press)(50));
        show((chosen == double) as int); show((chosen == square) as int);

        mut List<int> numbers = new List<int>();
        for (int i in 0..6) { (borrow numbers).push((i * 5 + 2) % 7); }
        (borrow numbers).sort_by(descending);
        each(ref numbers, show);
        each(ref numbers, add); show(copy total);

        mut List<String> words = new List<String>();
        (borrow words).push(new String(\"pear\")); (borrow words).push(new String(\"fig\")); (borrow words).push(new String(\"banana\"));
        (borrow words).sort_by(shorter);
        for (String word in ref words) { println((ref word).as_str()); }
        List<int> lengths = transform(ref words, length_of);
        each(ref lengths, show);";
    let Some(text) = output("function_values", &decls, body) else { return };
    assert_eq!(text, "42\n49\n20\n8\n16\n81\n100\n1\n0\n6\n5\n3\n2\n1\n0\n17\nfig\npear\nbanana\n3\n4\n6\n");
}

#[test]
fn function_values_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "int double(copy int n) { return n * 2; } bool flag(copy int n) { return true; } int apply(copy function<int(copy int)> f) { return f(1); } T same<T>(copy T v) { return v; } extern \"C\" { int raw(copy int n); }";
    fails(&format!("{decls} int main() {{ return apply(flag); }}"), "expected `function<int(int)>`, found `function<bool(int)>`");
    fails(&format!("{decls} int main() {{ function<int(copy int)> f = double; return f(1, 2); }}"), "this function takes 1 argument, but 2 were given");
    fails(&format!("{decls} int main() {{ function<int(copy int)> f = double; return f(true); }}"), "expected `int`, found `bool`");
    fails(&format!("{decls} int main() {{ int n = 3; return n(1); }}"), "a `int` is not a function");
    fails(&format!("{decls} int main() {{ function<int(copy int)> f = same; return 0; }}"), "`same` is generic, so it cannot be used as a value");
    fails(&format!("{decls} int main() {{ function<int(copy int)> f = raw; return 0; }}"), "`raw` is `extern`");
    fails(&format!("{decls} int main() {{ function<int(int)> f = double; return 0; }}"), "every parameter needs a passing mode");
}

#[test]
fn nested_patterns() {
    let decls = format!(
        "{SHOW}
        type Vec2 {{ int x; int y; }}
        enum Shape {{ int Circle, Vec2 Rect, Empty }}
        enum Maybe<T> {{ T Just, Nothing }}
        enum Tree {{ int Leaf, (heap<Tree>, heap<Tree>) Branch }}
        enum Token {{ int Number, char Symbol, str Word }}
        int describe(ref Maybe<Shape> value) {{
            return switch by value {{
                Maybe::Just Shape::Circle 0 => 1,
                Maybe::Just Shape::Circle r => r * 10,
                Maybe::Just Shape::Rect size => size.x * size.y,
                Maybe::Just Shape::Empty => 2,
                Maybe::Nothing => 3,
            }};
        }}
        int depth(ref Tree tree) {{
            return switch by tree {{
                Tree::Leaf _ => 0,
                Tree::Branch (Tree::Leaf a, Tree::Leaf b) => 1,
                Tree::Branch (left, right) => {{
                    int l = depth(ref left);
                    int r = depth(ref right);
                    if l > r {{ l + 1; }} else {{ r + 1; }};
                }}
            }};
        }}
        int kind(ref Token token) {{
            return switch by token {{
                Token::Number 0 => 10,
                Token::Number n => n,
                Token::Symbol '+' => 20,
                Token::Symbol other => 21,
                Token::Word \"if\" => 30,
                Token::Word word => (ref word).len(),
            }};
        }}
        int? half(copy int n) {{ if n % 2 == 1 {{ return none; }} return n / 2; }}
        Shape! build(copy int n) {{ if n < 0 {{ return Error::InvalidArgument; }} if n == 0 {{ return Shape::Empty; }} return Shape::Circle(copy n); }}
        int outcome(copy int n) {{
            return switch by build(copy n) {{
                ok Shape::Circle r => r,
                ok Shape::Empty => 0,
                ok other => -5,
                error Error::InvalidArgument => -1,
                error why => -2,
            }};
        }}"
    );
    let body = "
        show(describe(Maybe::Just(Shape::Circle(0)))); show(describe(Maybe::Just(Shape::Circle(4))));
        show(describe(Maybe::Just(Shape::Rect(new Vec2(3, 5))))); show(describe(Maybe::Just(Shape::Empty))); show(describe(Maybe::Nothing));
        Tree small = Tree::Branch(heap Tree::Leaf(1), heap Tree::Leaf(2));
        Tree big = Tree::Branch(heap Tree::Branch(heap Tree::Leaf(1), heap Tree::Leaf(2)), heap Tree::Leaf(3));
        show(depth(Tree::Leaf(9))); show(depth(ref small)); show(depth(ref big));
        show(kind(Token::Number(0))); show(kind(Token::Number(7))); show(kind(Token::Symbol('+'))); show(kind(Token::Symbol('-')));
        show(kind(Token::Word(\"if\"))); show(kind(Token::Word(\"while\")));
        show(switch by half(8) { some 4 => 100, some other => other, none => -1, });
        show(switch by half(6) { some 4 => 100, some other => other, none => -1, });
        show(switch by half(7) { some 4 => 100, some other => other, none => -1, });
        show(outcome(5)); show(outcome(0)); show(outcome(-3));
        int n = 42;
        show(switch by n { 0 => 0, 1 => 1, rest => rest * 2, });";
    let Some(text) = output("nested_patterns", &decls, body) else { return };
    assert_eq!(text, "1\n40\n15\n2\n3\n0\n1\n2\n10\n7\n20\n21\n30\n5\n100\n3\n-1\n5\n0\n-1\n84\n");
}

#[test]
fn nested_patterns_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "enum Shape { int Circle, bool Flag, Empty } enum Maybe<T> { T Just, Nothing } enum Other { Thing }";
    // An arm that looks inside what its case carries takes only part of the case.
    fails(
        &format!("{decls} int f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just Shape::Circle r => r, Maybe::Nothing => 0, }}; }}"),
        "missing `Maybe::Just`; add it or a `default` arm; some arms only take part of a case",
    );
    // All the parts together can still take the whole case.
    let passes = |source: &str| {
        let full = with_std(source);
        if let Err(diags) = driver::check(&full) {
            panic!("{diags:#?}");
        }
    };
    passes(&format!("{decls} int f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just Shape::Circle r => r, Maybe::Just Shape::Flag b => 1, Maybe::Just Shape::Empty => 2, Maybe::Nothing => 0, }}; }}"));
    passes(&format!("{decls} int f(ref Maybe<bool> m) {{ return switch by m {{ Maybe::Just true => 1, Maybe::Just false => 2, Maybe::Nothing => 0, }}; }}"));
    passes(&format!("{decls} int f(ref Maybe<Maybe<bool>> m) {{ return switch by m {{ Maybe::Just Maybe::Just flag => 1, Maybe::Just Maybe::Nothing => 2, Maybe::Nothing => 0, }}; }}"));
    passes(&format!("{decls} int f(copy (bool?) m) {{ return switch by m {{ some true => 1, some false => 2, none => 0, }}; }}"));
    fails(
        &format!("{decls} int f(ref Maybe<Maybe<bool>> m) {{ return switch by m {{ Maybe::Just Maybe::Just true => 1, Maybe::Just Maybe::Nothing => 2, Maybe::Nothing => 0, }}; }}"),
        "missing `Maybe::Just`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<int> m) {{ return switch by m {{ Maybe::Just 0 => 1, Maybe::Nothing => 0, }}; }}"),
        "missing `Maybe::Just`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just Other::Thing => 1, default => 0, }}; }}"),
        "this is a variant of `Other`, but the value is a `Shape`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just 5 => 1, default => 0, }}; }}"),
        "expected a variant of `Shape`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<int> m) {{ return switch by m {{ Maybe::Just true => 1, default => 0, }}; }}"),
        "expected `int`, found `bool`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<int> m) {{ return switch by m {{ Maybe::Just Shape::Empty => 1, default => 0, }}; }}"),
        "a `int` is not an enum",
    );
    fails(
        &format!("{decls} bool f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just Shape::Circle r => r, default => false, }}; }}"),
        "expected `bool`",
    );
    fails(
        &format!("{decls} int f(ref Maybe<Shape> m) {{ return switch by m {{ Maybe::Just x => 1, Maybe::Just Shape::Empty => 2, Maybe::Nothing => 0, }}; }}"),
        "`Maybe::Just` is already handled above",
    );
    fails(&format!("{decls} int f(copy int n) {{ return switch by n {{ a => 1, b => 2, }}; }}"), "there is already an arm that takes everything else");
}

#[test]
fn closures() {
    let decls = format!(
        "{SHOW}
        int apply(copy function<int(copy int)> f, copy int x) {{ return f(copy x); }}
        int twice(copy int x) {{ return x * 2; }}
        void each(ref List<int> items, copy function<void(copy int)> action) {{ for (int item in ref items) {{ action(copy item); }} }}
        List<int> keep(ref List<int> items, copy function<bool(copy int)> wanted) {{
            mut List<int> out = new List<int>();
            for (int item in ref items) {{ if wanted(copy item) {{ (borrow out).push(copy item); }} }}
            return out;
        }}
        type Counter {{ int count; }}
        extend Counter {{
            public void add_all(borrow self, ref List<int> items) {{
                each(ref items, function void(copy int x) with (borrow self) {{ self.count += x; }});
            }}
        }}
        T pick<T>(ref List<T> items, copy function<bool(ref T, ref T)> better) {{
            mut int best = 0;
            for (int i in 0..(ref items).len()) {{ if better(ref items[i], ref items[best]) {{ best = copy i; }} }}
            return copy items[best];
        }}
        int largest_below<T>(ref List<int> items, copy int limit, copy T unused) {{
            return pick(ref items, function bool(ref int a, ref int b) with (copy limit) {{ return a < limit && (a > b || b >= limit); }});
        }}"
    );
    let body = "
        int n = 10;
        function<int(copy int)> add_n = function int(copy int x) with (copy n) { return x + n; };
        show(add_n(5)); show(apply(copy add_n, 1)); show(apply(twice, 4));
        show(apply(function int(copy int x) { return x * x; }, 9));

        mut int total = 0;
        function<void(copy int)> add = function void(copy int x) with (borrow total) { total += x; };
        add(3); add(4);
        show(copy total);

        mut List<int> numbers = new List<int>();
        for (int i in 0..8) { (borrow numbers).push(copy i); }
        mut int sum = 0;
        each(ref numbers, function void(copy int x) with (borrow sum) { sum += x; });
        show(copy sum);
        int limit = 5;
        List<int> small = keep(ref numbers, function bool(copy int x) with (copy limit) { return x < limit; });
        show((ref small).len());
        (borrow numbers).sort_by(function bool(ref int a, ref int b) { return a > b; });
        show(copy numbers[0]);

        mut Counter counter = new Counter(100);
        (borrow counter).add_all(ref numbers);
        show(copy counter.count);

        // A closure that reads through a reference, and one that makes another.
        String name = new String(\"hkl\");
        function<int()> length = function int() with (ref name) { return (ref name).len(); };
        show(length());
        function<int(copy int)> shifted = function int(copy int x) with (copy add_n) { return add_n(copy x) + 1; };
        show(shifted(1));
        show(largest_below(ref numbers, 6, true));

        // One made in a loop sees the values of that round.
        mut int acc = 0;
        for (int i in 0..4) {
            function<int()> scaled = function int() with (copy i, copy n) { return i * n; };
            acc += scaled();
        }
        show(copy acc);
        show((add_n == add_n) as int);";
    let Some(text) = output("closures", &decls, body) else { return };
    assert_eq!(text, "15\n11\n8\n81\n7\n28\n5\n7\n128\n3\n12\n5\n60\n1\n");
}

#[test]
fn closures_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let passes = |source: &str| {
        let full = with_std(source);
        if let Err(diags) = driver::check(&full) {
            let errors: Vec<_> = diags.into_iter().filter(|d| !d.is_warning).collect();
            assert!(errors.is_empty(), "{errors:#?}");
        }
    };
    // What is not captured is out of reach.
    fails(
        "int f(copy int n) { function<int()> g = function int() { return n; }; return g(); }",
        "`n` belongs to the function around this closure: capture it",
    );
    fails("int f() { function<int()> g = function int() with (copy missing) { return 1; }; return g(); }", "cannot find `missing`");
    fails("int f(copy int n) { function<int()> g = function int() with (n) { return n; }; return g(); }", "say how the closure captures");
    fails("int f(move String s) { function<int()> g = function int() with (move s) { return 1; }; return g(); }", "it cannot take `s` over");
    fails("int f(move String s) { function<int()> g = function int() with (copy s) { return 1; }; return g(); }", "owns a resource");
    fails("int f(copy int n) { function<int()> g = function int() with (copy n, ref n) { return n; }; return g(); }", "`n` is captured twice");
    // The body is checked like a function.
    fails("int f() { function<int()> g = function int() { return true; }; return g(); }", "expected `int`, found `bool`");
    fails("int f() { function<int()> g = function int() { }; return g(); }", "this closure must end with `return`");
    fails("int f() { function<int()> g = function bool() { return true; }; return g(); }", "expected `function<int()>`");
    fails("int f(copy int n) { function<void()> g = function void() with (ref n) { n = 2; }; g(); return n; }", "`n`");
    // A captured variable stays borrowed for as long as the closure is used.
    fails(
        "int f() { mut int total = 0; function<void()> g = function void() with (borrow total) { total += 1; }; total = 5; g(); return total; }",
        "`total` cannot be changed here: `g` still refers to it",
    );
    fails(
        "int f() { mut int total = 0; function<void()> g = function void() with (borrow total) { total += 1; }; int seen = copy total; g(); return seen; }",
        "`g` has borrowed it for changing",
    );
    fails(
        "void change(borrow int x) { x += 1; } int f() { mut int total = 0; function<void(borrow int)> g = function void(borrow int x) with (borrow total) { total += 1; x += 1; }; g(borrow total); return total; }",
        "`total`",
    );
    fails(
        "int f() { mut String s = new String(\"a\"); function<int()> g = function int() with (ref s) { return (ref s).len(); }; String t = move s; return g(); }",
        "`s` cannot be moved: `g` still refers to it",
    );
    // A closure cannot outlive what it captures.
    fails(
        "function<int()> f(copy int n) { return function int() with (copy n) { return n; }; }",
        "this returns a reference to what a closure captures",
    );
    fails(
        "function<int()> f(copy int n) { function<int()> g = function int() with (copy n) { return n; }; return g; }",
        "this returns a reference to what a closure captures",
    );
    fails(
        "int f() { mut function<int()> last = function int() { return 0; }; for (int i in 0..3) { last = function int() with (copy i) { return i; }; } return last(); }",
        "`last` would keep a closure made inside this loop",
    );
    // One that captures nothing is a plain function and can go anywhere.
    passes("function<int(copy int)> f() { return function int(copy int x) { return x + 1; }; } int main() { return f()(1); }");
    passes("int f() { mut int total = 0; function<void()> g = function void() with (borrow total) { total += 1; }; g(); g(); return total; }");
    passes("int f(copy bool flag) { int a = 1; mut function<int()> g = function int() { return 0; }; if flag { g = function int() with (copy a) { return a; }; } return g(); }");
}

#[test]
fn constants_and_type_aliases() {
    let decls = format!(
        "{SHOW}
        const int width = 2;
        const int height = width * 2 - 1;
        const int cells = width * height;
        const int8 small = -5;
        const float half = 1 / 2.0;
        const bool wide = width > 3;
        const char mark = 'x';
        const str greeting = \"hi\";
        const int mask = 0xF0 | 0b1010;

        type Grid = int[cells];
        type Compare = function<bool(ref int, ref int)>;
        type Pair<T> = (T, T);
        type Maybe<T> = T?;
        type Numbers = List<int>;
        enum Shape {{ int Circle, Empty }}
        type Figure = Shape;

        bool descending(ref int a, ref int b) {{ return a > b; }}
        int total(ref Grid grid) {{
            mut int sum = 0;
            for (int cell in ref grid) {{ sum += cell; }}
            return sum;
        }}
        Pair<int> swap(copy Pair<int> pair) {{ return (pair.1, pair.0); }}
        Maybe<int> first_over(ref Numbers numbers, copy int limit) {{
            for (int n in ref numbers) {{ if n > limit {{ return n; }} }}
            return none;
        }}
        int size(ref Figure figure) {{
            return switch by figure {{ Figure::Circle r => r, Figure::Empty => 0, }};
        }}"
    );
    let body = "
        show(copy width); show(height); show(cells); show(small as int); show((half * 10.0) as int);
        show(wide as int); show(mark as int); show((ref greeting).len()); show(mask);
        mut Grid grid = [0, 0, 0, 0, 0, 0];
        show((ref grid).len());
        for (int i in 0..cells) { grid[i] = copy i; }
        show(total(ref grid));
        int[width] row = [1, 2];
        show(copy row[width - 1]);

        mut Numbers numbers = new Numbers();
        for (int i in 0..5) { (borrow numbers).push(i * 3); }
        Compare order = descending;
        (borrow numbers).sort_by(copy order);
        show(copy numbers[0]);
        Pair<int> swapped = swap((1, 2));
        show(copy swapped.0);
        show(switch by first_over(ref numbers, 7) { some n => n, none => -1, });
        show(size(Figure::Circle(9))); show(size(Shape::Empty));";
    let Some(text) = output("constants", &decls, body) else { return };
    assert_eq!(text, "2\n3\n6\n-5\n5\n0\n120\n2\n250\n6\n15\n2\n12\n2\n12\n9\n0\n");
}

#[test]
fn constants_and_aliases_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    fails("const int a = b + 1; const int b = a; int main() { return a; }", "needs its own value to be worked out");
    fails("int f() { return 1; } const int a = f(); int main() { return a; }", "a constant must be known when the program is compiled");
    fails("const int8 a = 200; int main() { return 0; }", "200 does not fit in a `int8`");
    fails("const int a = 1 / 0; int main() { return 0; }", "this divides by zero");
    fails("const int a = true; int main() { return 0; }", "this value is not a `int`");
    fails("const String a = 1; int main() { return 0; }", "a constant is a number, a `bool`, a `char` or a `str`");
    fails("const int a = 1; int main() { a = 2; return a; }", "`a` is a constant: it cannot be given another value");
    fails("const int a = 1; int main() { int a = 2; return a; }", "`a` is a constant: a variable cannot have its name");
    fails("const int a = 1; int f(copy int a) { return a; } int main() { return f(2); }", "`a` is a constant: a parameter cannot have its name");
    fails(
        "const int a = 1; int main() { function<int(copy int)> f = function int(copy int a) { return a; }; return f(2); }",
        "`a` is a constant: a parameter cannot have its name",
    );
    fails("const int a; int main() { return 0; }", "expected `=` and the value of the constant");
    fails("const int8 a = 3; int main() { int8 b = a; bool c = a; return 0; }", "expected `bool`, found `int8`");
    fails("const int negative = -2; int main() { int[negative] xs; return 0; }", "the length of an array is a whole number that is not negative");
    fails("int main() { int n = 3; int[n] xs; return 0; }", "`n` is not a constant");
    fails("type Loop = Loop?; int main() { Loop x = none; return 0; }", "the type alias `Loop` stands for itself");
    fails("type Pair<T> = (T, T); int main() { Pair x = (1, 2); return 0; }", "`Pair` takes 1 generic argument, but 0 were given");
    fails("type Count = int; int main() { Count c = true; return 0; }", "expected `int`, found `bool`");
}

#[test]
fn operators_on_types() {
    let decls = format!(
        "{SHOW}
        type Vec2 {{ int x; int y; }}
        extend Vec2 with Add {{ Vec2 add(ref self, ref Vec2 other) {{ return new Vec2(self.x + other.x, self.y + other.y); }} }}
        extend Vec2 with Sub {{ Vec2 sub(ref self, ref Vec2 other) {{ return new Vec2(self.x - other.x, self.y - other.y); }} }}
        extend Vec2 with Mul {{ Vec2 mul(ref self, ref Vec2 other) {{ return new Vec2(self.x * other.x, self.y * other.y); }} }}
        extend Vec2 with Neg {{ Vec2 negate(ref self) {{ return new Vec2(-self.x, -self.y); }} }}
        type Text {{ String value; }}
        extend Text with Add {{
            Text add(ref self, ref Text other) {{
                mut String joined = new String((ref self.value).as_str());
                (borrow joined).push_str((ref other.value).as_str());
                return new Text(move joined);
            }}
        }}
        T sum3<T: Add>(ref T a, ref T b, ref T c) {{ return a + b + c; }}
        T scaled<T: Mul + Sub>(ref T a, ref T b) {{ return a * b - b; }}"
    );
    let body = "
        Vec2 a = new Vec2(1, 2);
        Vec2 b = new Vec2(10, 20);
        mut Vec2 c = a + b;
        show(copy c.x); show(copy c.y);
        Vec2 d = a - b; show(copy d.x);
        Vec2 e = -a; show(copy e.y);
        Vec2 f = a + b * b; show(copy f.x);
        c += a; c -= b; show(copy c.x); show(copy c.y);
        Vec2 g = sum3(ref a, ref b, ref c); show(copy g.x);
        show(sum3(1, 2, 3));
        Vec2 h = scaled(ref a, ref b); show(copy h.y);
        show(scaled(4, 5));
        mut Text t = new Text(new String(\"ab\")) + new Text(new String(\"cd\"));
        t += new Text(new String(\"!\"));
        show((ref t.value).len());";
    let Some(text) = output("operators", &decls, body) else { return };
    assert_eq!(text, "11\n22\n-9\n-2\n101\n2\n4\n13\n6\n20\n15\n5\n");
}

#[test]
fn operators_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "type Vec2 { int x; int y; } extend Vec2 with Add { Vec2 add(ref self, ref Vec2 other) { return new Vec2(self.x + other.x, self.y + other.y); } }";
    fails(&format!("{decls} Vec2 f(ref Vec2 a, ref Vec2 b) {{ return a - b; }}"), "a `Vec2` has no `-`: implement `Sub` for it");
    fails(&format!("{decls} Vec2 f(ref Vec2 a) {{ return a + 1; }}"), "`+` needs the same type on both sides, found `Vec2` and `whole number`");
    fails(&format!("{decls} Vec2 f(ref Vec2 a) {{ return -a; }}"), "`-` needs a number, found `Vec2`");
    fails("T f<T>(ref T a, ref T b) { return a + b; }", "`T` has no `+` here: add the bound `T: Add`");
    fails(&format!("{decls} bool f(ref Vec2 a, ref Vec2 b) {{ return a + b; }}"), "expected `bool`, found `Vec2`");
}

#[test]
fn arrays_with_one_value_in_every_place() {
    let decls = format!(
        "{SHOW}
        const int size = 6;
        type Grid = int[size];
        int sum(ref int[] values) {{ mut int total = 0; for (int v in ref values) {{ total += v; }} return total; }}"
    );
    let body = "
        mut int[4] zeros = [0; 4];
        zeros[2] = 9;
        show(sum(ref zeros));
        Grid grid = [7; size];
        show(sum(ref grid)); show((ref grid).len());
        uint8[3] bytes = [255; 3];
        show(bytes[1] as int);
        int start = 5;
        int[12] many = [start + 1; size * 2];
        show(sum(ref many));
        bool[2] flags = [true; 2];
        show(flags[1] as int);
        (int, bool)[2] pairs = [(4, true); 2];
        show(copy pairs[1].0);
        int[0] nothing = [1; 0];
        show((ref nothing).len());";
    let Some(text) = output("array_repeat", &decls, body) else { return };
    assert_eq!(text, "9\n42\n6\n255\n72\n1\n4\n0\n");

    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    fails("int main() { String[2] names = [new String(\"a\"); 2]; return 0; }", "a `String` owns a resource, so it cannot be copied into every place of the array");
    fails("int main() { int n = 3; int[3] xs = [0; n]; return 0; }", "a constant must be known when the program is compiled");
    fails("int main() { int[3] xs = [0; 4]; return 0; }", "expected `int[3]`, found `whole number[4]`");
    fails("int main() { int[2] xs = [0; -2]; return 0; }", "the number of places of an array is a whole number that is not negative");
}

#[test]
fn a_value_of_a_generic_type_is_moved_unless_copied() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let passes = |source: &str| {
        let full = with_std(source);
        if let Err(diags) = driver::check(&full) {
            let errors: Vec<_> = diags.into_iter().filter(|d| !d.is_warning).collect();
            assert!(errors.is_empty(), "{errors:#?}");
        }
    };
    // Used as a value, a `T` is handed on: it may own something.
    fails("T twice<T>(move T a, ref List<T> seen) { T first = { a; }; return a; }", "`a` was moved away");
    fails("type Box<T> { T value; } extend<T> Box<T> { T get(ref self) { return self.value; } }", "only a whole variable can be moved, not a part of `self`");
    // Saying `copy` asks for a `T` that can be copied, which every use is checked for.
    passes("type Box<T> { T value; } extend<T> Box<T> { T get(ref self) { return copy self.value; } copy T again(ref self) { return self.value; } } int main() { Box<int> b = new Box<int>(1); return (ref b).get() + (ref b).again(); }");
    fails(
        "type Box<T> { T value; } extend<T> Box<T> { copy T get(ref self) { return self.value; } } int main() { Box<String> b = new Box<String>(new String(\"x\")); String s = (ref b).get(); return 0; }",
        "`String`",
    );
    passes("T pick<T>(move T a, move T b, copy bool first) { if first { return a; } return b; } int main() { String s = pick(new String(\"a\"), new String(\"b\"), true); return pick(1, 2, false); }");
}

#[test]
fn closures_that_own_what_they_capture() {
    let decls = format!(
        "{SHOW}
        type Res {{ int id; }}
        extend Res with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        type Step = heap<function<int(copy int)>>;
        Step adder(copy int n) {{ return heap function int(copy int x) with (copy n) {{ return x + n; }}; }}
        Step holder(move Res res) {{ return heap function int(copy int x) with (move res) {{ return x * res.id; }}; }}
        heap<function<int()>> counter(move String text) {{
            return heap function int() with (move text) {{ return (ref text).len(); }};
        }}
        int apply(copy function<int(copy int)> f, copy int x) {{ return f(copy x); }}
        int twice(copy int x) {{ return x * 2; }}
        type Machine {{ Step step; int start; }}"
    );
    let body = "
        Step add = adder(5);
        show(add(1)); show(add(2));
        heap<function<int()>> size = counter(new String(\"four\"));
        show(size()); show(size());
        mut List<Step> steps = new List<Step>();
        (borrow steps).push(adder(1)); (borrow steps).push(adder(10)); (borrow steps).push(heap twice);
        mut int value = 0;
        for (int i in 0..(ref steps).len()) { value = apply(*steps[i], copy value); }
        show(copy value);
        // What a closure took over is released with the closure, once.
        {
            Step times = holder(new Res(7));
            show(times(3));
            show(100);
        }
        show(200);
        Machine machine = new Machine(holder(new Res(9)), 2);
        show((machine.step)(copy machine.start));
        Step moved = move add;
        show(moved(0));";
    let Some(text) = output("owning_closures", &decls, body) else { return };
    assert_eq!(text, "6\n7\n4\n4\n22\n21\n100\n-7\n200\n18\n5\n-9\n");
}

#[test]
fn owning_closures_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let passes = |source: &str| {
        let full = with_std(source);
        if let Err(diags) = driver::check(&full) {
            let errors: Vec<_> = diags.into_iter().filter(|d| !d.is_warning).collect();
            assert!(errors.is_empty(), "{errors:#?}");
        }
    };
    // Only a closure made with `heap` can take a value over.
    fails(
        "int f(move String s) { function<int()> g = function int() with (move s) { return 1; }; return g(); }",
        "it cannot take `s` over: make the closure with `heap function ...`",
    );
    // What was taken over is gone outside, and stays inside.
    fails(
        "int f(move String s) { heap<function<int()>> g = heap function int() with (move s) { return (ref s).len(); }; return (ref s).len(); }",
        "`s` was moved away",
    );
    fails(
        "void take(move String s) { } void f(move String s) { heap<function<void()>> g = heap function void() with (move s) { take(move s); }; g(); }",
        "`s` is only a view of a value that something else owns",
    );
    // References are still followed: a `heap` closure that refers to a local cannot leave.
    fails(
        "heap<function<int()>> f() { int n = 3; return heap function int() with (ref n) { return n; }; }",
        "this returns a reference to `n`",
    );
    // The function value read out of the allocation is only good while the allocation is.
    fails(
        "function<int()> f() { heap<function<int()>> g = heap function int() { return 1; }; return *g; }",
        "this returns a reference to `g`",
    );
    passes("heap<function<int()>> f(copy int n) { return heap function int() with (copy n) { return n; }; } int main() { heap<function<int()>> g = f(4); return g(); }");
}

#[test]
fn values_of_interfaces() {
    let decls = format!(
        "{SHOW}
        interface Shape {{
            int area(ref self);
            void grow(borrow self, copy int amount);
            int sides(ref self) {{ return 0; }}
        }}
        type Square {{ int side; }}
        extend Square with Shape {{
            int area(ref self) {{ return self.side * self.side; }}
            void grow(borrow self, copy int amount) {{ self.side += amount; }}
            int sides(ref self) {{ return 4; }}
        }}
        type Label {{ String text; int width; }}
        extend Label with Shape {{
            int area(ref self) {{ return (ref self.text).len() * self.width; }}
            void grow(borrow self, copy int amount) {{ self.width += amount; }}
        }}
        type Loud {{ int id; }}
        extend Loud with Drop {{ void drop(borrow self) {{ show(-self.id); }} }}
        extend Loud with Shape {{
            int area(ref self) {{ return self.id; }}
            void grow(borrow self, copy int amount) {{ self.id += amount; }}
        }}
        int total(ref List<heap<Shape>> shapes) {{
            mut int sum = 0;
            for (int i in 0..(ref shapes).len()) {{ sum += (ref shapes[i]).area(); }}
            return sum;
        }}
        int measure(ref Shape shape) {{ return (ref shape).area() * 10 + (ref shape).sides(); }}
        void enlarge(borrow Shape shape) {{ (borrow shape).grow(1); }}
        heap<Shape> make(copy int kind) {{
            if kind == 0 {{ return heap new Square(3); }}
            if kind == 1 {{ return heap new Label(new String(\"abcd\"), 2); }}
            return heap new Loud(7);
        }}
        type Scene {{ heap<Shape> main; List<heap<Shape>> rest; }}"
    );
    let body = "
        mut List<heap<Shape>> shapes = new List<heap<Shape>>();
        (borrow shapes).push(make(0)); (borrow shapes).push(make(1)); (borrow shapes).push(heap new Square(1));
        show(total(ref shapes));
        for (int i in 0..(ref shapes).len()) { show(measure(ref shapes[i])); }

        // A value that is not on the heap goes by reference.
        mut Square own = new Square(5);
        show(measure(ref own));
        enlarge(borrow own);
        show(copy own.side);
        ref Shape seen = ref own;
        show((ref seen).area());

        mut heap<Shape> one = make(1);
        enlarge(borrow one);
        (borrow one).grow(10);
        show((ref one).area());

        // What is behind the interface is released like any other value.
        {
            heap<Shape> loud = make(2);
            show((ref loud).area());
        }
        show(100);
        Scene scene = new Scene(make(2), move shapes);
        show((ref scene.main).area() + total(ref scene.rest));";
    let Some(text) = output("interface_values", &decls, body) else { return };
    assert_eq!(text, "18\n94\n80\n14\n254\n6\n36\n52\n7\n-7\n100\n25\n-7\n");
}

#[test]
fn values_of_interfaces_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "interface Shape { int area(ref self); void grow(borrow self, copy int amount); bool same(ref self, ref Self other); T pick<T>(ref self, copy T value); }
        type Square { int side; }
        extend Square with Shape {
            int area(ref self) { return self.side; }
            void grow(borrow self, copy int amount) { self.side += amount; }
            bool same(ref self, ref Square other) { return self.side == other.side; }
            T pick<T>(ref self, copy T value) { return value; }
        }
        type Other { int x; }";
    // An interface has no size of its own: it stands behind `heap`, `ref` or `borrow`.
    fails(&format!("{decls} int f(copy Shape s) {{ return 0; }}"), "`Shape` is an interface: a value of it is written `heap<Shape>`, `ref Shape` or `borrow Shape`");
    fails(&format!("{decls} int f() {{ Shape s = new Square(1); return 0; }}"), "`Shape` is an interface");
    // Only a type that implements the interface fits.
    fails(&format!("{decls} int f() {{ heap<Shape> s = heap new Other(1); return 0; }}"), "a `Other` does not implement `Shape`");
    fails(&format!("{decls} int g(ref Shape s) {{ return 0; }} int f() {{ Other o = new Other(1); return g(ref o); }}"), "a `Other` does not implement `Shape`");
    // The value behind a `ref` cannot be changed.
    fails(&format!("{decls} void g(borrow Shape s) {{ }} void f() {{ Square q = new Square(1); g(ref q); }}"), "this parameter is declared `borrow`, but the argument is passed with `ref`");
    // What depends on the type behind the value cannot be called.
    fails(&format!("{decls} bool f(ref Shape a, ref Shape b) {{ return (ref a).same(ref b); }}"), "`same` cannot be called on a value of the interface `Shape`");
    fails(&format!("{decls} int f(ref Shape a) {{ return (ref a).pick(1); }}"), "`pick` cannot be called on a value of the interface `Shape`");
    fails(&format!("{decls} int f(ref Shape a) {{ return (ref a).missing(); }}"), "the interface `Shape` has no method `missing`");
    // A reference to a local value cannot leave with the function.
    fails(&format!("{decls} ref Shape f() {{ Square q = new Square(1); ref Shape s = ref q; return s; }}"), "returns a reference to `q`");
}

#[test]
fn a_character_written_out_can_be_a_number() {
    let decls = format!(
        "{SHOW}
        const uint8 quote = '\"';
        const int big = '😀';
        bool is_digit(copy uint8 b) {{ return b >= '0' && b <= '9'; }}
        int kind(copy uint8 b) {{
            return switch by b {{ 'a' => 1, '\\n' => 2, '\\'' => 3, default => 0, }};
        }}"
    );
    let body = "
        str text = \"a1\\\"7\\n\";
        mut int digits = 0;
        mut int quotes = 0;
        mut int kinds = 0;
        for (int i in 0..(ref text).len()) {
            uint8 b = (ref text).byte(copy i);
            if is_digit(copy b) { digits += (b - '0') as int; }
            if b == quote { quotes += 1; }
            kinds += kind(copy b);
        }
        show(copy digits); show(copy quotes); show(copy kinds);
        uint8 letter = 'x';
        show(letter as int); show((letter + 1) as int);
        int code = 'A'; show(copy code); show(copy big);
        uint32 wide = 'é'; show(wide as int);
        mut String out = new String(\"\");
        (borrow out).push_byte('!'); (borrow out).push_byte('a' + 2);
        str made = (ref out).as_str(); show((ref made).len()); show((ref made).byte(1) as int);
        // A character is still a character where one is wanted.
        char real = 'é'; show(real as int);
        show(('a' == 'a') as int);";
    let Some(text) = output("char_numbers", &decls, body) else { return };
    assert_eq!(text, "8\n1\n3\n120\n121\n65\n128512\n233\n2\n99\n233\n1\n");

    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    fails("int main() { uint8 b = 'é'; return 0; }", "`é` is not a single byte: in a text it takes 2 bytes, so it does not fit a `uint8`");
    fails("int main() { uint16 b = '😀'; return 0; }", "`😀` does not fit a `uint16`");
    fails("const uint8 b = 'é'; int main() { return 0; }", "`é` does not fit in a `uint8`");
    fails("bool f(copy uint8 b) { return b == 'é'; }", "`é` is not a single byte");
    // Only a character written out does this; a `char` value is not a number.
    fails("int main() { char c = 'a'; uint8 b = copy c; return 0; }", "expected `uint8`, found `char`");
    fails("int main() { char c = 'a'; float f = 'a'; return 0; }", "expected `float`, found `char`");
}

#[test]
fn deep_copies_reach_through_heap_and_optional_values() {
    let decls = format!(
        "{SHOW}
        enum Tree {{ int Leaf, (heap<Tree>, heap<Tree>) Branch, heap<Tree>? Maybe, (String, int)[2] Named }}
        extend Tree with Deepcopy auto;
        type Holder {{ String? name; heap<String> text; (String, heap<int>) pair; int!String outcome; }}
        extend Holder with Deepcopy auto;
        int total(ref Tree tree) {{
            return switch by tree {{
                Tree::Leaf n => n,
                Tree::Branch (left, right) => total(ref left) + total(ref right),
                Tree::Maybe inner => switch by inner {{ some held => total(ref held) + 100, none => 1000, }},
                Tree::Named pairs => pairs[0].1 + pairs[1].1 + (ref pairs[1].0).len(),
            }};
        }}"
    );
    let body = "
        Tree tree = Tree::Branch(
            heap Tree::Branch(heap Tree::Leaf(1), heap Tree::Maybe(heap Tree::Leaf(2))),
            heap Tree::Branch(heap Tree::Maybe(none), heap Tree::Named([(new String(\"ab\"), 10), (new String(\"cde\"), 20)])));
        Tree again = deep tree;
        show(total(ref tree)); show(total(ref again));
        mut String? name = none;
        name = new String(\"ann\");
        Holder first = new Holder(move name, heap new String(\"text\"), (new String(\"p\"), heap 7), new String(\"bad\"));
        Holder second = deep first;
        show((ref second.text).len()); show((ref second.pair.0).len());
        switch by second.name { some found => { show((ref found).len()); } none => { show(0); } }
        switch by second.outcome { ok value => { show(copy value); } error why => { show((ref why).len() + 40); } }
        // Both are released on their own: nothing is shared.
        show((ref first.text).len());";
    let Some(text) = output("deep_heap", &decls, body) else { return };
    assert_eq!(text, "1136\n1136\n4\n1\n3\n43\n4\n");
}

#[test]
fn switch_arm_names_can_change_and_own_what_they_name() {
    let source = r#"enum Kind { String Name, (heap<Node>, List<String>) Call, heap<Node>? Maybe, int Num, Nothing }
type Node { Kind kind; int at; }
type Clo { bool owning; String label; }
enum Holder { heap<Clo> Closure, (Clo, int) Pair, Clo? Opt, Empty }

String!String make(copy bool good) {
    if good { return new String("fine"); }
    return new String("bad");
}

void mark(borrow Holder h) {
    switch by borrow h {
        Holder::Closure c => { c.owning = true; (borrow c.label).push_str("!"); }
        Holder::Pair (c, n) => { c.owning = true; n = n + 1; c.label = new String("replaced"); }
        Holder::Opt some c => { c.owning = true; }
        default => {}
    }
}

String show(ref Holder h) {
    return switch by h {
        Holder::Closure c => format "closure {c.owning} {c.label}",
        Holder::Pair (c, n) => format "pair {c.owning} {c.label} {n}",
        Holder::Opt some c => format "opt {c.owning} {c.label}",
        Holder::Opt none => new String("opt none"),
        Holder::Empty => new String("empty"),
    };
}

String name_of(move Node node) {
    mut Node taken = move node;
    switch by replace(borrow taken.kind, Kind::Nothing) {
        Kind::Name text => { return text; }
        default => {}
    }
    return new String("?");
}

List<String> take_apart(move Kind kind) {
    switch by move kind {
        Kind::Name text => {
            mut List<String> out = new List<String>();
            (borrow out).push(move text);
            return out;
        }
        Kind::Call (callee, args) => {
            mut List<String> out = move args;
            mut heap<Node> held = move callee;
            switch by replace(borrow held.kind, Kind::Nothing) {
                Kind::Name text => { (borrow out).push(move text); }
                default => {}
            }
            return out;
        }
        Kind::Maybe some inner => { return take_apart(Kind::Num(copy inner.at)); }
        Kind::Maybe none => {}
        Kind::Num n => {
            mut List<String> out = new List<String>();
            (borrow out).push(format "{n}");
            return out;
        }
        Kind::Nothing => {}
    }
    return new List<String>();
}

int main() {
    mut Holder a = Holder::Closure(heap new Clo(false, new String("a")));
    mut Holder b = Holder::Pair(new Clo(false, new String("b")), 1);
    mut Holder c = Holder::Opt(new Clo(false, new String("c")));
    mark(borrow a); mark(borrow b); mark(borrow c);
    println(ref show(ref a)); println(ref show(ref b)); println(ref show(ref c));

    // A value nothing keeps: its parts can be taken.
    mut List<String> kept = new List<String>();
    switch by make(true) {
        ok text => { (borrow kept).push(move text); }
        error why => { (borrow kept).push(move why); }
    }
    switch by make(false) {
        ok text => { (borrow kept).push(move text); }
        error why => { (borrow kept).push(move why); }
    }
    String direct = switch by make(true) { ok text => text, error why => why, };
    println(ref format "{kept[0]} {kept[1]} {direct}");

    mut List<String> args = new List<String>();
    (borrow args).push(new String("x"));
    (borrow args).push(new String("y"));
    Kind call = Kind::Call(heap new Node(Kind::Name(new String("f")), 1), move args);
    List<String> parts = take_apart(move call);
    println(ref format "{parts[0]} {parts[1]} {parts[2]} {(ref parts).len()}");
    List<String> one = take_apart(Kind::Maybe(heap new Node(Kind::Nothing, 7)));
    println(ref one[0]);
    take_apart(Kind::Call(heap new Node(Kind::Call(heap new Node(Kind::Nothing, 1), new List<String>()), 2), new List<String>()));
    take_apart(Kind::Maybe(none));
    println(ref name_of(new Node(Kind::Name(new String("named")), 3)));
    println(ref name_of(new Node(Kind::Call(heap new Node(Kind::Nothing, 1), new List<String>()), 3)));
    return 0;
}
"#;
    let Some((text, code)) = run("switch_names", source) else { return };
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "closure true a!
pair true replaced 2
opt true c
fine bad fine
x y f 3
7
named
?
");

    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "enum E { String Name, None } String make() { return new String(\"x\"); } void take(move String s) { }";
    // Without `borrow`, a name cannot be changed; without `move`, it cannot be taken.
    fails(&format!("{decls} void f(borrow E e) {{ switch by e {{ E::Name n => {{ n = make(); }} E::None => {{}} }} }}"), "`n` is a `ref`, so nothing can be changed through it");
    fails(&format!("{decls} void f(move E e) {{ switch by e {{ E::Name n => {{ take(move n); }} E::None => {{}} }} }}"), "cannot be taken out of a reference");
    fails(&format!("{decls} void f(ref E e) {{ switch by borrow e {{ E::Name n => {{ n = make(); }} E::None => {{}} }} }}"), "borrow");
    // What was handed over is gone afterwards.
    fails(&format!("{decls} void f(move E e) {{ switch by move e {{ E::Name n => {{ take(move n); }} E::None => {{}} }} switch by e {{ default => {{}} }} }}"), "moved");
    // While names can change the value, nothing else can use it.
    fails(
        &format!("{decls} void look(ref E e) {{ }} void f(move E e) {{ mut E m = move e; switch by borrow m {{ E::Name n => {{ look(ref m); n = make(); }} E::None => {{}} }} }}"),
        "`m`",
    );
    // A type with its own `drop` stays whole.
    fails(
        &format!("{decls} extend E with Drop {{ void drop(borrow self) {{ }} }} void f(move E e) {{ switch by move e {{ E::Name n => {{ take(move n); }} E::None => {{}} }} }}"),
        "has its own `drop`",
    );
}

#[test]
fn references_to_switch_arm_names_reach_into_the_value() {
    let source = r#"enum Kind { String Name, (int, List<String>) Call }
type Item { Kind kind; }
type Table { List<String> names; }

ref String first_name(ref Item item, ref String fallback) {
    switch by item.kind {
        Kind::Name text => { return text; }
        Kind::Call (count, args) => {
            if (ref args).len() > 0 { return args[0]; }
        }
    }
    return fallback;
}

str name_view(ref Item item) {
    switch by item.kind {
        Kind::Name text => { return (ref text).as_str(); }
        default => {}
    }
    return "";
}

ref List<String> args_of(ref List<Item> items, copy int index, ref List<String> none_given) {
    switch by items[index].kind {
        Kind::Call (count, args) => { return args; }
        default => {}
    }
    return none_given;
}

int main() {
    mut List<Item> items = new List<Item>();
    (borrow items).push(new Item(Kind::Name(new String("alpha"))));
    mut List<String> args = new List<String>();
    (borrow args).push(new String("x"));
    (borrow items).push(new Item(Kind::Call(2, move args)));
    String fallback = new String("none");
    List<String> empty = new List<String>();
    println(first_name(ref items[0], ref fallback));
    println(first_name(ref items[1], ref fallback));
    println(name_view(ref items[0]));
    println(ref format "{(ref args_of(ref items, 1, ref empty)).len()} {(ref args_of(ref items, 0, ref empty)).len()}");
    return 0;
}
"#;
    let Some((text, code)) = run("arm_references", source) else { return };
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "alpha
x
alpha
1 0
");
    // A reference into a local value still cannot leave the function.
    let full = with_std("enum K { String Name, None } ref String f() { K k = K::Name(new String(\"x\")); switch by k { K::Name t => { return t; } K::None => {} } return f(); }");
    let diags = driver::check(&full).err().expect("expected an error");
    assert!(diags.iter().any(|d| d.msg.contains("is gone when the function returns")), "{diags:#?}");
}

#[test]
fn heap_values_are_compared_by_what_they_hold() {
    let source = r#"enum Ty { int Prim, (String, List<Ty>) Named, heap<Ty> Ref, heap<Ty> Failable, (heap<Ty>, uint64) Array, Unknown }
extend Ty with Deepcopy auto;

ref Ty strip(ref Ty ty) {
    switch by ty {
        Ty::Ref inner => { return strip(ref inner); }
        default => {}
    }
    return ty;
}

bool both(ref Ty a, ref Ty b) {
    switch by a {
        Ty::Named (n, xs) => {
            switch by b {
                Ty::Named (m, ys) => { return n == m && (ref xs).len() == (ref ys).len(); }
                default => {}
            }
        }
        default => {}
    }
    return false;
}

int main() {
    mut List<Ty> args = new List<Ty>();
    (borrow args).push(Ty::Prim(1));
    Ty list = Ty::Named(new String("List"), move args);
    Ty wrapped = Ty::Ref(heap Ty::Ref(heap deep list));
    Ty again = deep wrapped;
    bool same = wrapped == again;
    bool inner_same = strip(ref wrapped) == list;
    bool differs = list == Ty::Unknown;
    Ty arr = Ty::Array(heap Ty::Failable(heap Ty::Prim(2)), 3);
    Ty arr2 = Ty::Array(heap Ty::Failable(heap Ty::Prim(2)), 4);
    println(ref format "{same} {inner_same} {differs} {arr == arr2} {arr == deep arr} {both(ref list, strip(ref again))}");
    return 0;
}
"#;
    let Some((text, code)) = run("heap_equal", source) else { return };
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "true true false false true true
");
}

#[test]
fn a_value_made_on_a_skipped_side_is_released_once() {
    // The right side of `&&` and `||` makes a value in some rounds of the loop and
    // not in others.
    let source = r#"String make(ref str name) { return new String(ref name); }

int main() {
    mut List<int> sizes = new List<int>();
    (borrow sizes).push(1);
    (borrow sizes).push(0);
    (borrow sizes).push(1);
    (borrow sizes).push(0);
    String wanted = new String("x");
    mut int hits = 0;
    for (int i in 0..(ref sizes).len()) {
        if sizes[i] == 1 && make("x") == wanted {
            hits += 1;
        }
        bool either = sizes[i] == 1 || (ref make("yy")).len() == 2;
        if either { hits += 10; }
    }
    println(ref format "{hits}");
    return 0;
}
"#;
    let Some((text, code)) = run("skipped_side", source) else { return };
    assert_eq!(code, 0, "{text}");
    assert_eq!(text, "42
");
}

#[test]
fn embed_puts_the_content_of_a_file_in_the_program() {
    // Tests run in the directory of the package, so that is where the file is looked for.
    let cargo = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let decls = format!("{SHOW} const str cargo_text = embed \"Cargo.toml\";");
    let Some(text) = output("embed", &decls, "show((ref cargo_text).len()); show((ref embed \"Cargo.toml\").len()); print(cargo_text);") else { return };
    assert_eq!(text, format!("{0}\n{0}\n{cargo}", cargo.len()));

    let fails = |source: &str, text: &str| {
        let diags = driver::check(&with_std(source)).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    fails("str a = embed \"no/such/file.txt\"; int main() { return 0; }", "cannot read the file `no/such/file.txt`");
    fails("str a = embed 5; int main() { return 0; }", "`embed` is followed by the name of a file");
    fails("int embed = 5; int main() { return 0; }", "`embed`");
}

// ----- tasks -----

const ROUTINES: &str = "
routine int checksum(ref str text) {
    mut int sum = 0;
    for (int i in 0..(ref text).len()) {
        sum += (ref text).byte(copy i) as int;
    }
    return sum;
}
routine String label(copy int n) { return format \"task {n}\"; }
routine int twice(ref int n) { return n * 2; }
routine void add(borrow int total, copy int n) { total += n; }
routine int! risky(copy int n) { if n > 2 { return Error::InvalidArgument; } return n; }
";

#[test]
fn tasks_write_their_results_where_they_belong() {
    let body = "
group tasks;
mut int[4] sums = [0; 4];
for (int i in 0..4) {
    sums[i] = invoke checksum(\"abc\") in tasks;
}
int one = invoke checksum(\"hello\") in tasks;
String text = invoke label(7) in tasks;
Task<String> later = invoke label(8) in tasks;
mut int total = 0;
invoke add(borrow total, 5) in tasks;
int number = 21;
int doubled = invoke twice(ref number) in tasks;
wait tasks;
show(sums[0] + sums[3]);
show(copy one);
println(ref text);
String got = wait later;
println(ref got);
show(copy total);
show(copy doubled);
show(wait invoke checksum(\"abc\"));
";
    let decls = format!("{ROUTINES}{SHOW}");
    let Some(text) = output("tasks_results", &decls, body) else { return };
    assert_eq!(text, "588\n532\ntask 7\ntask 8\n5\n42\n294\n");
}

#[test]
fn the_tasks_of_a_function_are_done_when_it_returns() {
    let decls = format!(
        "{SHOW}
import std::sync;
Atomic hits = new Atomic(0);
routine void bump() {{
    for (int i in 0..1000) {{
        (ref hits).add(1);
    }}
}}
void all() {{
    for (int i in 0..8) {{
        invoke bump();
    }}
}}
routine int! careful(copy int n) {{ if n > 2 {{ return Error::InvalidArgument; }} return n; }}
"
    );
    let body = "
all();
show((ref hits).get());
int! good = wait invoke careful(1);
int! bad = wait invoke careful(5);
switch by good { ok n => { show(copy n); } error e => { show(-1); } }
switch by bad { ok n => { show(copy n); } error e => { show(-1); } }
";
    let Some(text) = output("tasks_of_a_function", &decls, body) else { return };
    assert_eq!(text, "8000\n1\n-1\n");
}

#[test]
fn every_task_has_its_own_mut_module_variables() {
    let decls = format!(
        "{SHOW}
mut int counter = 5;
mut String name = new String(\"start\");
routine int peek() {{
    counter += 1;
    (borrow name).push_str(\"!\");
    return counter + (ref name).len();
}}
"
    );
    let body = "
counter = 100;
int seen = wait invoke peek();
show(copy seen);
show(copy counter);
println(ref name);
";
    let Some(text) = output("tasks_module_variables", &decls, body) else { return };
    assert_eq!(text, "12\n100\nstart\n");
}

#[test]
fn the_address_of_a_place_and_what_depends_on_the_system() {
    let decls = format!("{SHOW}");
    let body = "
mut int n = 4;
ptr<int> at = (borrow n) as ptr<int>;
unsafe { at[0] = 9; }
show(copy n);
mut int which = 0;
if on_windows() { which = 1; } else { which = 2; }
if !on_windows() { which += 10; }
show(if which == 1 || which == 12 { 1; } else { 0; });
";
    let Some(text) = output("address_of", &decls, body) else { return };
    assert_eq!(text, "9\n1\n");
}

#[test]
fn tasks_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let main = |body: &str| format!("{ROUTINES}\nint plain(copy int n) {{ return n; }}\nroutine void nothing() {{ }}\nint main() {{\n{body}\nreturn 0;\n}}\n");
    fails(&main("group g; invoke plain(1) in g;"), "only a routine can be started as a task: write `routine` in front of the function");
    fails(&main("group g; invoke risky(1) in g;"), "this routine can fail, so its result must be taken");
    fails(&main("group g; Task<int> t = invoke nothing() in g;"), "this routine gives nothing back, so there is no result to wait for");
    fails(&main("int n = 1; wait n;"), "`wait` takes a group, the handle of a task or an `invoke`, not a `int`");
    fails(&main("int n = 1; invoke nothing() in n;"), "a task is put into a `group`, and this is a `int`");
    fails(
        &main("group g; mut int total = 0; invoke add(borrow total, 1) in g; invoke add(borrow total, 1) in g;"),
        "`total` cannot be borrowed for changing: a task of `g` may still be using it. It is free again after `wait g;`",
    );
    fails(
        &main("group g; int a = invoke checksum(\"x\") in g; int b = a + 1; wait g;"),
        "`a` cannot be used here: a task of `g` may still be using it. It is free again after `wait g;`",
    );
    fails(
        &main("group g; mut int x = 0; for (int i in 0..3) { x = invoke checksum(\"x\") in g; }"),
        "two tasks would write `x`: the result of each task needs a place of its own",
    );
    fails(
        &main("group g; for (int i in 0..3) { int inner = 5; invoke twice(ref inner) in g; }"),
        "`g` would keep a reference to `inner`, but `inner` does not live as long",
    );
    fails(&main("group g; Task<int> t = invoke checksum(\"x\") in g; int a = wait t; int b = wait t;"), "`t` was moved away and cannot be used any more");
    fails(
        &main("mut int total = 0; invoke add(borrow total, 1); total = 3;"),
        "`total` cannot be changed here: a task of this function may still be using it",
    );
    fails(
        &format!("{ROUTINES}\nvoid outside(ref group g) {{ int local = 3; invoke twice(ref local) in g; }}\nint main() {{ return 0; }}"),
        "a task that is put into `g` may run on after this function, so it cannot take a reference to `local`",
    );
    fails(
        &format!("{ROUTINES}\nvoid outside(ref group g) {{ int r = invoke checksum(\"x\") in g; }}\nint main() {{ return 0; }}"),
        "a task that is put into `g` may run on after this function, so its result cannot go to `r`",
    );
    fails("routine<none><big> void f() { } int main() { return 0; }", "the size of the stack is a whole number that is known when the program is compiled");
    fails("int n = 3; routine<none><n> void f() { } int main() { return 0; }", "the size of the stack is a whole number that is known when the program is compiled");
}

#[test]
fn tasks_share_through_the_standard_library() {
    let decls = r####"import std::io;
import std::list;
import std::string;
import std::sync;

Atomic hits = new Atomic(0);
Lock<List<int>> seen = new Lock<List<int>>(new List<int>());

routine void count(copy int n) {
    for (int i in 0..n) {
        (ref hits).add(1);
    }
    (ref seen).change(function void(borrow List<int> list) with (copy n) { (borrow list).push(copy n); });
}

routine void produce(move Sender<String> out, copy int n) {
    for (int i in 0..n) {
        (ref out).send(format "item {i}");
    }
}

routine int total(ref Shared<List<int>> numbers) {
    mut int sum = 0;
    ref List<int> list = (ref numbers).get();
    for (int i in 0..(ref list).len()) {
        sum += list[i];
    }
    return sum;
}

"####;
    let body = r####"
    group tasks;
    for (int i in 0..6) {
        invoke count(500) in tasks;
    }
    wait tasks;
    print_int((ref hits).get());
    println("");
    List<int> all = (ref seen).get();
    print_int((ref all).len());
    println("");

    Channel<String> pipe = new Channel<String>(2);
    mut Receiver<String> items = (ref pipe).receiver();
    invoke produce((ref pipe).sender(), 5) in tasks;
    invoke produce((ref pipe).sender(), 5) in tasks;
    mut int got = 0;
    for (int i in 0..10) {
        switch by (borrow items).next() {
            some text => { got += (ref text).len(); }
            none => {}
        }
    }
    wait tasks;
    print_int(copy got);
    println("");

    mut List<int> numbers = new List<int>();
    (borrow numbers).push(4);
    (borrow numbers).push(38);
    Shared<List<int>> shared = new Shared<List<int>>(move numbers);
    int a = invoke total(ref shared) in tasks;
    int b = invoke total(ref shared) in tasks;
    wait tasks;
    print_int(a + b);
    println("");
    "####;
    let Some(text) = output("tasks_sync", decls, body) else { return };
    assert_eq!(text, "3000
6
60
84
");
}

#[test]
fn tasks_are_asked_to_stop() {
    let decls = r####"import std::io;
import std::string;
import std::sync;
import std::time;

Atomic rounds = new Atomic(0);
Atomic stopped = new Atomic(0);

routine void! patient() {
    for (int i in 0..1000) {
        (ref rounds).add(1);
        pause(10)?;
    }
    return;
}

routine void spin() {
    switch by patient() {
        ok => {}
        error e => {
            if e == Error::Cancelled { (ref stopped).add(1); }
        }
    }
}

routine void! reader(move Receiver<int> values) {
    int first = (ref values).receive()?;
    return;
}

void! fails() {
    invoke spin();
    invoke spin();
    int never = invoke_fail()?;
    return;
}

int! invoke_fail() {
    return Error::NotFound;
}

"####;
    let body = r####"
    group tasks;
    invoke spin() in tasks;
    invoke spin() in tasks;
    switch by pause(60) { ok => {} error e => {} }
    cancel tasks;
    wait tasks;
    print_int((ref stopped).get());
    println("");

    group timed;
    (ref timed).limit(50);
    invoke spin() in timed;
    wait timed;
    print_int((ref stopped).get());
    println("");

    Channel<int> pipe = new Channel<int>(1);
    Sender<int> keep = (ref pipe).sender();
    void! result = invoke reader((ref pipe).receiver()) in tasks;
    cancel tasks;
    wait tasks;
    switch by result { ok => { println("ok"); } error e => { println(if e == Error::Cancelled { "cancelled"; } else { "other"; }); } }

    switch by fails() { ok => {} error e => { println("failed"); } }
    print_int((ref stopped).get());
    println("");
    "####;
    let Some(text) = output("tasks_cancel", decls, body) else { return };
    assert_eq!(text, "2
3
cancelled
failed
5
");
}

#[test]
fn what_goes_to_another_task_is_checked() {
    let source = with_std(r####"import std::io;
import std::list;
import std::sync;

type Raw { ptr<int> at; }
mut int counter = 0;
Cell<int> cell = new Cell<int>(0);
Atomic fine = new Atomic(0);

routine void takes_raw(copy Raw raw) { }
routine void takes_fn(copy function<void()> work) { }
routine void shares_cell(ref Cell<int> c) { }
routine ptr<int> gives_raw() { return 0 as ptr<int>; }
routine void okay(ref Atomic a, move List<int> list, borrow Cell<int> c) { }
routine T pass<T>(move T value) { return value; }
routine void uses() {
    counter += 1;
    counter += 1;
    (ref cell).set(1);
    (ref fine).add(1);
}

int main() {
    Raw raw = new Raw(0 as ptr<int>);
    Raw back = wait invoke pass::<Raw>(move raw);
    int n = wait invoke pass::<int>(3);
    return n;
}
"####);
    let diags = driver::check(&source).err().expect("expected errors");
    let said: Vec<&str> = diags.iter().map(|d| d.msg.as_str()).collect();
    for wanted in [
        "a routine cannot take a `Raw`: it cannot be sent to another task",
        "a routine cannot take a `function<void()>`: it cannot be sent to another task",
        "a routine cannot take a `Cell<int>` by `ref`: it cannot be shared between tasks",
        "the result of a routine goes to another task, and a `ptr<int>` cannot be sent to one",
        "`counter` is a `mut` module-level variable, and every task has its own: what this routine does to it is not seen by other tasks",
        "the module-level variable `cell` is a `Cell<int>`, which cannot be shared between tasks, so a routine cannot use it",
        "the result of a routine goes to another task, and a `Raw` cannot be sent to one",
    ] {
        assert!(said.contains(&wanted), "expected {wanted:?} in {said:#?}");
    }
    assert_eq!(diags.iter().filter(|d| !d.is_warning).count(), 7, "{said:#?}");
}

#[test]
fn a_routine_shows_live_values() {
    let decls = r####"import std::io;
import std::string;
import std::time;

type Status {
    int done;
    int total;
}

routine<float progress = 0.0, int stage = 0> int work(copy int steps) {
    for (int i in 0..steps) {
        switch by pause(5) { ok => {} error e => {} }
        progress = ((i + 1) as float) / (steps as float);
        stage += 1;
    }
    return steps * 2;
}

routine<Status status = new Status(0, 3)> void report() {
    for (int i in 0..3) {
        switch by pause(15) { ok => {} error e => {} }
        status = new Status(i + 1, 3);
    }
}

routine<(float, int) state = (0.0, 0)> void pair() {
    state = (0.5, 3);
}

"####;
    let body = r####"
    group tasks;
    live<float>[3] progress;
    live<int> stage;
    live<int>[3] stages;
    mut int[3] results = [0; 3];
    for (int i in 0..3) {
        results[i] = invoke<progress[i], stages[i]> work(4) in tasks;
    }
    int plain = work(2);
    int quiet = invoke work(3) in tasks;
    mut int looks = 0;
    while progress[1] < 1.0 {
        looks += 1;
    }
    wait tasks;
    print_int(results[0] + results[2] + plain + quiet);
    println("");
    println(if progress[0] == 1.0 && progress[2] == 1.0 { "all done"; } else { "not done"; });
    print_int(copy stages[2]);
    println("");

    live<Status> status;
    invoke<status> report() in tasks;
    mut int seen = 0;
    mut int last = 0;
    for (Status s in (ref status).update()) {
        seen += 1;
        last = copy s.done;
    }
    wait tasks;
    print_int(copy last);
    println(if seen >= 1 && seen <= 3 { " seen"; } else { " odd"; });

    live<float, int> both;
    invoke<both> pair() in tasks;
    wait tasks;
    (float, int) now = copy both;
    print_int(copy now.1);
    println("");
    "####;
    let Some(text) = output("tasks_live", decls, body) else { return };
    assert_eq!(text, "26
all done
4
3 seen
3
");
}

#[test]
fn live_values_are_checked() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let one = "routine<float progress = 0.0> void one() { progress = 1.0; }
";
    fails("routine<String name = new String(\"x\")> void f() { } int main() { return 0; }", "its type must be one that can be copied, and `String` is not");
    fails("routine<int n = true> void f() { } int main() { return 0; }", "expected `int`, found `bool`");
    fails("routine<int n = 0, int n = 1> void f() { } int main() { return 0; }", "`n` is already a parameter or a live value of this routine");
    fails(&format!("{one}int main() {{ group g; live<int> w; invoke<w> one() in g; return 0; }}"), "this live value is a `float`, so it is kept in a `live<float>`, not in a `Live<int>`");
    fails(&format!("{one}int main() {{ group g; live<float> p; live<float> q; invoke<p, q> one() in g; return 0; }}"), "this routine has 1 live value, but 2 were named");
    fails(
        &format!("{one}int main() {{ group g; live<float> p; invoke<p> one() in g; invoke<p> one() in g; return 0; }}"),
        "two tasks would show their live value in `p`: each task needs a `live` of its own",
    );
}

#[test]
fn a_variable_behind_a_pointer_is_not_a_module_level_one() {
    // `nowhere` is also the name of a variable in the built-in file.
    let Some(text) = output("local_named_like_a_constant", &format!("{SHOW}\nconst int nowhere = 7;"), "show(nowhere + 1);") else { return };
    assert_eq!(text, "8\n");
}

#[test]
fn routines_are_values() {
    let decls = r####"import std::io;
import std::string;

routine int twice(copy int n) { return n * 2; }
routine<none><512> int thrice(copy int n) { return n * 3; }
int plain_one(copy int n) { return n + 1; }

int apply(copy function<int(copy int)> f, copy int n) { return f(copy n); }

routine function<int(copy int)> chosen = thrice;

"####;
    let body = r####"
    group tasks;
    routine function<int(copy int)> worker = twice;
    int a = invoke worker(4) in tasks;
    int b = invoke chosen(5) in tasks;
    function<int(copy int)> plain = copy worker;
    int c = plain(6);
    int d = apply(copy worker, 7);
    int e = worker(8);
    wait tasks;
    print_int(a + b + c + d + e);
    println("");
    "####;
    let Some(text) = output("tasks_routine_values", decls, body) else { return };
    assert_eq!(text, "65
");

    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "routine int twice(copy int n) { return n * 2; }
int plain_one(copy int n) { return n + 1; }
";
    fails(&format!("{decls}int main() {{ routine function<int(copy int)> wrong = plain_one; return 0; }}"), "expected `RoutineFn<function<int(int)>>`, found `function<int(int)>`");
    fails(
        &format!("{decls}int main() {{ group g; function<int(copy int)> plain = plain_one; int a = invoke plain(1) in g; return 0; }}"),
        "`invoke` starts a routine that is named right there",
    );
}

#[test]
fn tasks_cannot_outlive_what_they_use() {
    let fails = |source: &str, text: &str| {
        let full = with_std(source);
        let diags = driver::check(&full).err().expect("expected an error");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    let decls = "routine int later(ref int n) { return n; }\nroutine String name(copy int j) { return format \"n{j}\"; }\nroutine<int step = 0> void work() { step = 1; }\n";
    // A group stays where it was declared.
    fails(
        &format!("{decls}Group make() {{ group g; int x = 5; invoke later(ref x) in g; return g; }}\nint main() {{ return 0; }}"),
        "`g` is a group, and a group is never moved or handed back: pass it with `ref`",
    );
    fails(&format!("{decls}int main() {{ group a; group b = move a; return 0; }}"), "`a` is a group, and a group is never moved or handed back");
    // Only the variable of the loop right around the `invoke` names a new element every round.
    fails(
        &format!("{decls}int main() {{ group g; mut String[2] names = [new String(\"\"), new String(\"\")]; for (int i in 0..2) {{ for (int j in 0..4) {{ names[i] = invoke name(copy j) in g; }} }} wait g; return 0; }}"),
        "two tasks would write `names`: the result of each task needs a place of its own",
    );
    // What `update()` gives refers to the live value.
    fails(
        &format!("{decls}Updates<int> leak() {{ group g; live<int> step; invoke<step> work() in g; return (ref step).update(); }}\nint main() {{ return 0; }}"),
        "this returns a reference to `step`, which is gone when the function returns",
    );
    // A routine is checked together with what it calls.
    fails(
        "Cell<int> counter = new Cell<int>(0);\nvoid bump() { (ref counter).set(1); }\nvoid indirect() { bump(); }\nroutine void racer() { indirect(); }\nint main() { return 0; }",
        "the routine `racer` calls `indirect`, which gets to the module-level variable `counter`: that is a `Cell<int>`, which cannot be shared between tasks",
    );
}

#[test]
fn a_group_is_as_good_as_new_after_its_wait() {
    let decls = format!(
        "{SHOW}
import std::sync;
import std::time;
routine void! tick(copy int times) {{
    for (int i in 0..times) {{
        if cancelled() {{ return Error::Cancelled; }}
        pause(5)?;
    }}
    return;
}}
"
    );
    let body = "
group tasks;
void! slow = invoke tick(1000) in tasks;
cancel tasks;
wait tasks;
void! quick = invoke tick(1) in tasks;
wait tasks;
switch by slow { ok => { show(1); } error e => { show(0); } }
switch by quick { ok => { show(1); } error e => { show(0); } }
Channel<int> pipe = new Channel<int>(2);
mut Receiver<int> values = (ref pipe).receiver();
{
    Sender<int> feed = (ref pipe).sender();
    switch by (ref feed).send(4) { ok => {} error e => {} }
    switch by (ref feed).send(5) { ok => {} error e => {} }
}
mut int sum = 0;
for (int value in borrow values) {
    sum += value;
}
show(copy sum);
";
    let Some(text) = output("tasks_group_reuse", &decls, body) else { return };
    assert_eq!(text, "0\n1\n9\n");
}
