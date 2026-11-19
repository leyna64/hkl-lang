//! The compiler written in hkl (in `compiler/`) against the one written in Rust. Each
//! stage that exists in both prints its result in a fixed form, and the two must agree
//! line for line on every hkl file in the repository.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use hklc::driver;

/// Builds the compiler written in hkl, once for all tests. `None` without a C compiler.
fn hklc2() -> Option<&'static PathBuf> {
    static BUILT: OnceLock<Option<PathBuf>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            if !driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success()) {
                eprintln!("no C compiler found: skipping");
                return None;
            }
            let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost");
            std::fs::create_dir_all(&dir).unwrap();
            let exe = dir.join(format!("hklc2{}", std::env::consts::EXE_SUFFIX));
            let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("compiler/main.hkl");
            let output = Command::new(env!("CARGO_BIN_EXE_hklc")).arg("build").arg(&main).arg("-o").arg(&exe).output().unwrap();
            assert!(output.status.success(), "the compiler written in hkl does not build:\n{}", String::from_utf8_lossy(&output.stderr));
            Some(exe)
        })
        .as_ref()
}

/// What a compiler prints for a command on a file.
fn said(compiler: &Path, command: &str, file: &Path) -> String {
    let output = Command::new(compiler).arg(command).arg(file).env("HKL_LEAK_CHECK", "1")
        .env_remove("HKL_STD")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {command} {} failed:\n{}",
        compiler.display(),
        file.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

/// Every hkl file below `dir`.
fn hkl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "build" && name != "target") {
                hkl_files(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "hkl") {
            out.push(path);
        }
    }
}

/// Runs `command` of both compilers on `file` and compares what they print.
fn agree(command: &str, file: &Path) {
    let Some(hklc2) = hklc2() else { return };
    let rust = said(Path::new(env!("CARGO_BIN_EXE_hklc")), command, file);
    let hkl = said(hklc2, command, file);
    if rust != hkl {
        let line = rust.lines().zip(hkl.lines()).position(|(a, b)| a != b).unwrap_or(rust.lines().count().min(hkl.lines().count()));
        panic!(
            "`{command}` differs for {} at line {}:\n  rust: {}\n  hkl:  {}",
            file.display(),
            line + 1,
            rust.lines().nth(line).unwrap_or("<nothing>"),
            hkl.lines().nth(line).unwrap_or("<nothing>")
        );
    }
    assert!(!rust.is_empty(), "nothing was printed for {}", file.display());
}

#[test]
fn the_lexers_agree_on_every_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "std", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 20, "found only {} hkl files", files.len());
    for file in &files {
        agree("tokens", file);
    }
}

#[test]
fn the_lexers_agree_on_hard_cases() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost").join("cases");
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[(&str, &str)] = &[
        ("numbers", "0 7 1_000 0xFF 0b1010_1010 0xffffffffffffffff 18446744073709551615 1.5 0.1 1e10 2.5e-3 1E+2 12.75e0 pair.0.1 1..5 3.f"),
        ("texts", r#""" "plain" "tab\tnew\nquote\"back\\zero\0" "\x41\x7f" "\u{1F600}\u{e9}" "ümlaut ✓ 😀" 'a' '\n' '\'' 'é' '😀' '\u{41}'"#),
        ("format", r#"format "a {x} b {y + 1}{{}} {f("}{")} end" format "" format "{a}" format "{ {1} }""#),
        ("signs", ":: => == != <= >= << && || += -= *= /= %= .. ( ) { } [ ] , ; . : = < > + - * / % ! ? & | ^ ~ >> >>="),
        ("comments", "a // to the end\nb /* over\nlines */ c /* one */ d //"),
        ("words", "type Type _x x_1 Self self int8 uint64 float256 formatted format none None"),
        ("empty", ""),
        // What is wrong, and where, is said the same way.
        ("bad_number_fit", "x = 99999999999999999999;"),
        ("bad_number_hex", "x = 0x;"),
        ("bad_number_base", "x = 0b102;"),
        ("bad_number_letters", "x = 12abc;"),
        ("bad_string", "x = \"never closed\ny"),
        ("bad_string_end", "x = \"never closed"),
        ("bad_escape", r#"x = "a\qb";"#),
        ("bad_escape_x", r#"x = "\xZZ";"#),
        ("bad_escape_x_high", r#"x = "\xFF";"#),
        ("bad_escape_u", r#"x = "\u{110000}";"#),
        ("bad_escape_u_open", r#"x = "\u41";"#),
        ("bad_char_empty", "x = '';"),
        ("bad_char_long", "x = 'ab';"),
        ("bad_char_end", "x = 'a"),
        ("bad_comment", "x /* never closed"),
        ("bad_sign", "x = a # b;"),
        ("bad_sign_wide", "x = a € b;"),
        ("bad_format_close", r#"format "a } b""#),
        ("bad_format_open", r#"format "a { b""#),
        ("bad_format_empty", r#"format "a { } b""#),
        ("bad_format_inside", r#"format "a {1 # 2} b""#),
        ("bad_format_end", "format \"abc"),
    ];
    for (name, text) in cases {
        let file = dir.join(format!("{name}.hkl"));
        std::fs::write(&file, text).unwrap();
        agree("tokens", &file);
    }
}

#[test]
fn the_parsers_agree_on_every_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "std", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 20, "found only {} hkl files", files.len());
    for file in &files {
        agree("tree", file);
    }
}

#[test]
fn the_parsers_agree_on_hard_cases() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost").join("trees");
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[&str] = &[
        // Declarations.
        "import a; import a::b as c; import a::B::{x, Y,}; public import std::io;",
        "type A { int x; public List<int> y; } type B<T: Ordered + Deepcopy, a> { T value; } type C = function<bool(ref int, borrow A)>; type P<T> = (T, T);",
        "enum E { A, int B, (int, float) C, List<int>? D, ((int, int)) F, (int) G, (int, int)[] H, }",
        "interface I<T>: Equal + Ordered { int f(ref self); auto int f(ref self) { for field in self { g(ref field.value); } return 0; } public T make(); }",
        "extend<T: Ordered> List<T> with Sorted { void sort(borrow self) {} } extend A with Deepcopy auto; extend A { A new(copy int x) { return A { x = copy x; }; } }",
        "extern \"C\" { int printf(copy ptr<uint8> text, ...); int w(copy int fd) as \"write\" windows \"_write\" linux \"write\"; } extern \"C\" int abs(copy int x);",
        "const int width = 4; mut int counter = 0; int limit = width * 2; public const str name = \"x\";",
        "ref<a> str longest<a>(ref<a> str x, ref<a> str y) { return x; } copy int get(ref self) { return 1; } std::io::File open() { return f(); }",
        // Types.
        "int[4] a; int[size] b; int[] c; int?[] d; int!E e; int! f; heap<Node>? g; ptr<ptr<uint8>> h; dynamic<A, B::C> i; errorable<int, E> j; failable<int> k; (int, (str, bool)) l; function<ref int(copy int)> m; Parser<a> n; borrow<a> List<List<int>> o;",
        // Statements and expressions.
        "void f() { mut int a = 1; stack int b; heap Node n = new Node(); heap<Node> m = heap new Node(); Shape s = Shape::Circle(1.0); Shape::Circle(1.0); List<int> xs = List<int>::filled(3); x = max::<int>(1, 2); }",
        "void f() { a = b + c * d - e / f % g; a += 1; a -= 1; a *= 2; a /= 2; a %= 2; x = a < b == c > d; y = a << 2 >> 1 > > 2; z = a | b ^ c & d || e && !f; w = -a as int8 as float; v = ~a; u = *p; }",
        "void f() { a.b.0.1; a[1][2]; a.f(1, 2).g(); f()?; (a, b); (a); (); [1, 2, 3]; [0; n * 2]; []; 1..2; a..b + 1; x = y = z; }",
        "void f() { take(ref a, borrow b, move c, copy d, deep e); (borrow xs).push(heap move x); mode borrow { a = b; } mode copy (a, self) { a; } unsafe { *p = 1; } { nested(); } }",
        "int f() { if a { 1; } else if b { 2; } else { 3; } while x < 3 { break; continue; } for (int i in 0..n) {} for (mut String s in borrow it) {} return; }",
        "int f() { return switch by x { 1 => a, -2 => b, \"s\" => c, 'c' => d, true => e, none => f, some v => g, ok Shape::Circle r => h, error _ => i, Tree::Branch (Tree::Leaf a, right) => j, Maybe::Just some => k, name => l, default => m, }; }",
        "void f() { switch by v { some => { a(); } ok ok => {} error (x) => {}, std::io::Kind::A<int> (some, ok 1, error) => {} some some some x => {} } }",
        "void f() { if (A { x = 1; }).x == 1 {} A a = A { x = 1; y = B {}; }; if a == A {} while A {} switch by A { default => {} } }",
        "void f() { g(function int(copy int x) with (copy n, ref self, borrow total) { return x + n; }); h(heap function void() with (move s) {}); k(heap (function void() {})); m(heap function void() {}()); }",
        "void f() { String s = format \"a {x} b {(ref xs).len() + 1}{{}} {format \"in {y}\"} end\"; println(ref format \"\"); t = format \"{a}{b}\"; }",
        "void f() { x = 'a'; y = 1.5e3; z = 0xFF; w = \"t\\n\"; v = none; u = self; t = true; s = false; r = new List<List<int>>(); q = new A(1)?; }",
        "",
        // Broken programs: what is said, where, and how the parser goes on.
        "int f() { int = 1; x = ; return 0; } int g() { return 1 }",
        "int f() { a b c; d = 1; if { } e = 2; }",
        "type a { int x; } type B { int X; } enum E { a } int F() {}",
        "int f(int x) {} int g(copy int) {} int h(copy int new) {}",
        "import; import a::; import a::{}; import a::{1}; import a as B;",
        "void f() { for i in xs {} for field of self {} for (int i of xs) {} }",
        "void f() { switch x {} switch by x { else => 1 } switch by x { 1 => 2 3 => 4 } switch by x { => 1 } }",
        "void f() { g(function int(ref self) {}); h(function int() with (deep a) {}); k(function int() with (a) {}); m(function int {}); }",
        "void f() { x = format 1; y = format \"{a b}\"; z = format \"{}\"; }",
        "void f() { mode { } mode borrow () { } new A; a.; a[1; (1, 2; [1, 2; }",
        "extend A auto; extend A with B auto extern C {} extern \"C\" { int f() { return 1; } } int g(copy int x, ...) { return 1; }",
        "extern \"C\" { int w() as 1; int v() as \"a\" windows 2; int u() as \"a\" plan9 \"b\"; }",
        "ref int x = 1; copy int y; int z() int w; dynamic<> d; function<int> e; int[x + 1] g; int[-1] h;",
        "interface I { int f(ref self) } interface J { auto int g(ref self); } type T<1> {} type U<T: > {}",
        "void f() { int x = 1 } } void g() { ok(); }",
        "void f() { { { a(; } } b(); } void g() {",
        "void f() { 1.5 = ; 2 3; \"a\" 'b'; + ; }",
        "const x = 1; const int y; const int = 2; public; public 5; type;",
        "void f() { heap<Node> n; heap<Node> = 1; int? ; errorable<int> x y; ptr<int>(1); }",
        "void f() { x = \"never closed\n }",
    ];
    for (index, text) in cases.iter().enumerate() {
        let file = dir.join(format!("case_{index}.hkl"));
        std::fs::write(&file, text).unwrap();
        agree("tree", &file);
        // The same, cut off at every third of its length: programs that end too early.
        for part in 1..3 {
            let mut cut = text.len() * part / 3;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let file = dir.join(format!("case_{index}_cut_{part}.hkl"));
            std::fs::write(&file, &text[..cut]).unwrap();
            agree("tree", &file);
        }
    }
}

#[test]
fn the_parsers_agree_on_damaged_files() {
    // Every hkl file of the compiler itself with a token knocked out here and there:
    // hundreds of different syntax errors in real code.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost").join("damaged");
    std::fs::create_dir_all(&dir).unwrap();
    let mut files = Vec::new();
    hkl_files(&root.join("compiler"), &mut files);
    hkl_files(&root.join("examples"), &mut files);
    let mut seed = 12345u64;
    for (index, file) in files.iter().enumerate() {
        let source = std::fs::read_to_string(file).unwrap();
        for round in 0..3 {
            let mut text = source.clone();
            // Take out a few short stretches at places that depend on the seed.
            for _ in 0..4 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let mut at = (seed >> 33) as usize % text.len().max(1);
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                let mut end = (at + 1 + (seed >> 60) as usize).min(text.len());
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                text.replace_range(at..end, "");
            }
            let damaged = dir.join(format!("file_{index}_{round}.hkl"));
            std::fs::write(&damaged, &text).unwrap();
            agree("tree", &damaged);
        }
    }
}

/// Writes the files of a program below a directory of its own and gives that directory.
fn program_files(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost").join("programs").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (path, text) in files {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
    }
    dir
}

#[test]
fn the_linkers_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree("linked", file);
    }
}

#[test]
fn the_linkers_agree_on_hard_cases() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "shared_names",
            &[
                ("main.hkl", "import a; import b; import std::io;\ntype Local { int x; }\nint make() { return 1; }\nint main() { Thing t = a::make(); b::Thing u = b::make(); Local l = new Local(make()); a::Thing::Kind k = a::Thing::Kind(1); println(\"x\"); return 0; }"),
                ("a.hkl", "public type Thing { int x; }\npublic Thing make() { return new Thing(1); }\nint helper() { return make().x; }"),
                ("b.hkl", "public enum Thing { int Kind, None }\npublic Thing make() { return Thing::None; }\npublic int size(ref Thing t) { return switch by t { Thing::Kind n => n, Thing::None => 0, }; }"),
            ],
        ),
        (
            "ambiguous",
            &[
                ("main.hkl", "import a; import b;\nint main() { Thing t = make(); int n = a::size() + b::size(); return size(); }"),
                ("a.hkl", "public type Thing { int x; }\npublic Thing make() { return new Thing(1); }\npublic int size() { return 1; }"),
                ("b.hkl", "public type Thing { int y; }\npublic Thing make() { return new Thing(2); }\npublic int size() { return 2; }"),
            ],
        ),
        (
            "qualified_errors",
            &[
                ("main.hkl", "import a; import geometry::shapes::{area, Rect}; import b::{nothing, hidden, shown};\nint main() { a::hidden(); a::nothing(); a::Secret s; shapes::perimeter(1); geometry::shapes::area(1); Rect r; shapes::Circle c; other::thing(); return shown(); }"),
                ("a.hkl", "int hidden() { return 1; }\ntype Secret { int x; }\npublic int shown() { return 2; }"),
                ("b.hkl", "int hidden() { return 1; }\npublic int shown() { return 2; }"),
                ("geometry/shapes.hkl", "public type Rect { int w; }\npublic type Circle { int r; }\npublic int area(copy int x) { return x; }\npublic int perimeter(copy int x) { return x; }"),
            ],
        ),
        (
            "aliases",
            &[
                ("main.hkl", "import geometry::shapes as geo; import geometry::deep::more as m; import std::list as lists;\nint main() { geo::Rect r = geo::make(2); m::Rect q = m::make(); lists::List<int> xs = new lists::List<int>(); return geo::area(ref r) + m::area(); }"),
                ("geometry/shapes.hkl", "import geometry::deep::more;\npublic type Rect { public int w; }\npublic Rect make(copy int w) { return new Rect(copy w); }\npublic int area(ref Rect r) { return r.w + more::area(); }"),
                ("geometry/deep/more.hkl", "public type Rect { int h; }\npublic Rect make() { return new Rect(1); }\npublic int area() { return 3; }"),
            ],
        ),
        (
            "missing_modules",
            &[
                ("main.hkl", "import nowhere; import std::nothing; import std; import a::b::c; import helper;\nint main() { return 0; }"),
                ("helper.hkl", "import also::missing;\npublic int f() { return 1; }"),
            ],
        ),
        (
            "packages",
            &[
                ("app/main.hkl", "import mathlib; import mathlib::stats; import tools::text::{shout}; import local;\nint main() { return double(2) + stats::sum(1, 2) + local::double(1) + shout(3); }"),
                ("app/hkl.toml", "[package]\nname = \"app\"\n\n[dependencies]\nmathlib = \"../mathlib\" # a comment\ntools = { path = \"../tools\" }\n\n[link]\nlibraries = [\"m\", \"z\"]\nsources = [\"native/glue.c\"]\n"),
                ("app/local.hkl", "public int double(copy int n) { return n * 2; }"),
                ("mathlib/hkl.toml", "[package]\nname = \"mathlib\"\n[dependencies]\ntools = \"../tools\"\n"),
                ("mathlib/lib.hkl", "import tools::text;\npublic int double(copy int n) { return n + n + text::shout(0); }"),
                ("mathlib/stats.hkl", "public int sum(copy int a, copy int b) { return a + b; }"),
                ("tools/text.hkl", "public int shout(copy int n) { return n; }\npublic int whisper(copy int n) { return n; }"),
            ],
        ),
        (
            "syntax_errors_everywhere",
            &[
                ("main.hkl", "import a; import b;\nint main() { return a::f( }\nint g() { x = ; }"),
                ("a.hkl", "public int f() { return 1 }\npublic int h( { }"),
                ("b.hkl", "import c;\npublic type { }"),
                ("c.hkl", "int x = \"never closed"),
            ],
        ),
        (
            "externs_and_builtins",
            &[
                ("main.hkl", "import a;\nextern \"C\" { int puts(copy ptr<uint8> text); int other(copy int x) as \"abs\"; }\nint assert(copy int x) { return x; }\ntype Error { int code; }\nint main() { Error e = new Error(assert(1)); a::puts(a::text()); panic(\"x\"); return e.code; }"),
                ("a.hkl", "extern \"C\" { public int puts(copy ptr<uint8> text); }\npublic ptr<uint8> text() { return str_start(\"x\"); }\npublic int other() { return 1; }"),
            ],
        ),
        (
            "listed_imports",
            &[
                ("main.hkl", "import a::{f, Thing, private_one, missing}; import a::{g};\nint main() { Thing t; Other o; a::Other p; return f() + g() + h() + a::h(); }"),
                ("a.hkl", "public type Thing { int x; }\npublic type Other { int y; }\npublic int f() { return 1; }\npublic int g() { return 2; }\npublic int h() { return 3; }\nint private_one() { return 4; }"),
            ],
        ),
        (
            "everything_renamed",
            &[
                ("main.hkl", "import a;\ninterface Shape<T: Shape<T>> { T make(ref self); auto T make(ref self) { for field in self { Shape s; } return self; } }\nenum Kind { Shape<Kind> One, (Kind, heap<Kind>?) Two }\ntype Alias = function<Kind(ref Shape<int>, borrow Kind[])>;\nextend<T: Shape<T>> Kind with Shape<T> { T make(ref self) { Kind k = Kind::One(make::<Kind>(1)); dynamic<Kind, Kind::One> d; return switch by k { Kind::One Kind::Two (x, some y) => x, a::Kind::Leaf => y, default => function Kind(copy Kind k) with (ref k) { return format \"{Kind::make(k)}\"; }, }; } }\nKind make<T: Shape<T>>(copy int x) { Kind[2] ks = [Kind::Two(x, none); 2]; return Kind { x = a::make(1) as Kind; }; }\nconst int limit = 3;\nmut Kind global = make(limit);"),
                ("a.hkl", "public enum Kind { Leaf }\npublic interface Shape { }\npublic int make(copy int x) { return x; }"),
            ],
        ),
    ];
    for (name, files) in cases {
        // Every file of the program as the main file, the first one first.
        let dir = program_files(name, files);
        for (path, _) in files.iter() {
            if path.ends_with(".hkl") {
                agree("linked", &dir.join(path));
            }
        }
    }
}

#[test]
fn the_resolvers_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree_or_silent("resolved", file);
    }
}

/// Like `agree`, for a command that prints nothing when there is nothing to say.
fn agree_or_silent(command: &str, file: &Path) {
    let Some(hklc2) = hklc2() else { return };
    let rust = said(Path::new(env!("CARGO_BIN_EXE_hklc")), command, file);
    let hkl = said(hklc2, command, file);
    if rust != hkl {
        let line = rust.lines().zip(hkl.lines()).position(|(a, b)| a != b).unwrap_or(rust.lines().count().min(hkl.lines().count()));
        panic!(
            "`{command}` differs for {} at line {}:\n  rust: {}\n  hkl:  {}",
            file.display(),
            line + 1,
            rust.lines().nth(line).unwrap_or("<nothing>"),
            hkl.lines().nth(line).unwrap_or("<nothing>")
        );
    }
}

#[test]
fn the_resolvers_agree_on_hard_cases() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "declarations",
            &[(
                "main.hkl",
                "type A { int x; int x; }
type A { int y; }
enum E { One, One, int Two }
int f() { return 1; }
int f() { return 2; }
int g = 1;
const int g = 2;
interface I { int m(ref self); int m(ref self); auto int nope(ref self) { return 1; } int n(ref self) { return 2; } }
type G<T, T, a, a> { T x; }
extend A { int f(ref self) { return 1; } int f(ref self) { return 2; } }
extend (int, int) { }
extend<T> T { int k(ref self) { return 1; } }
extend A with I { int other(ref self) { return 1; } }
extend A with Drop { }
extend A with Drop { void drop(borrow self) {} void more(borrow self) {} }
extend A with A { }
extend A with Missing { }
int h(ref self) { return 1; }
extend A { int k(copy int a, ref self, copy int a) { return 1; } }
ref<a> int l(ref<b> int x) { return x; }
ref<a> int ll<a, b>(ref<b> int x, borrow<c> int y) { return x; }
extend E with From<int> { E from(move int n) { return E::Two(n); } }
extend int { int twice(ref self) { return Self::twice(ref self); } }
",
            )],
        ),
        (
            "types",
            &[(
                "main.hkl",
                "type A { int x; }
type G<T, a> { T x; }
enum E { One, int Two }
interface I { int m(ref self); }
const int n = 3;
int size = 4;
type Al<T> = (T, T);
type B { Missing m; lower::Thing t; T u; List<int> l; String s; Map<int, int> mm; }
type C<T> { T<int> a; T::X b; Self c; }
type D { A<int> a; G g; G<int> g1; G<int, a> g2; G<int, int, int> g3; E::Nope v; E::One::Two w; I i; heap<I> hi; ref I ri; int[n] arr; int[size] arr2; int[nope] arr3; }
type F { dynamic<A, E, E::One, I, int, Missing> d; function<ref I(ref I, copy I, borrow A)> f; ref<q> int r; Error e; Error::NotFound en; Error::A::B eab; Drop dr; From<int, int> fr; From fr2; Al<int> al; Al al2; Al::X al3; Al::X::Y al4; A::B ab; G<Missing> gm; }
interface J: A + I + Missing + E::One { Self me(ref self); }
void f<T: A + I, U: T, V: E::One>(copy T t) { }
",
            )],
        ),
        (
            "expressions",
            &[(
                "main.hkl",
                "import std::list;
import std::string;
import std::io;
type P { int x; int y; }
enum Sh { int Circle, (int, int) Rect, Empty }
extend P {
    P new(copy int x) { return P { x = copy x; y = 0; }; }
    int get(ref self) { return self.x; }
    P make() { return Self { x = 1; x = 2; z = 3; }; }
    P other() { int v = 1; return P { x = v; y = copy v; }; }
}
type Q { int a; }
int add(copy int a, ref int b) { return a + b; }
void take(move String s) { }
mut int counter = 0;
const int limit = 3;
extern \"C\" { int printf(copy ptr<uint8> text, ...); }
int main() {
    int a = 1; int a = 2; int limit = 4; int _ = 1; int _ = 2;
    int b = a; int c = copy a; int d = counter; int e = limit; int g = d + a;
    add(a, a); add(copy a, copy a); add(ref a, ref a); add(1); add(copy a, ref b, 3); add(move a, borrow b);
    nothing(); println(\"x\"); self; a.method(); (ref a).method(b, copy c); counter.go(); limit.go();
    P p = new P(1, 2); Q q = new Q(); Q q2 = new Q(a); Sh s = new Sh(1); P z = P { x = 1; y = 2; }; Q w = Sh { }; Q v = Q { b = 1; }; Missing m = Missing { }; List<int> xs = new List<int>(a);
    Sh::Circle; Sh::Circle(1, 2); Sh::Empty(1); Sh::Empty; Sh::Nope; Sh::Rect(1, 2); Sh::lower(); P::get; P::nope(); P::get(ref p, 1); P; Sh::a::b; lower::f(); Missing::z; Error::NotFound; Self::y;
    printf(str_start(\"x\")); printf(str_start(\"x\"), a, 2); printf(); add; String s2 = new String(\"x\"); take(s2); take(copy s2); take(deep s2);
    break; while true { continue; } for (int i in a) {} for (int i in ref a) { break; } for (int a in 0..3) { int a = 1; }
    mode borrow (a, nope, self) { a = b; add(a, a); c = 1; } mode copy { a = 1; counter = 2; add(a, a); } (copy a) = 3; (deep counter) = 4; (ref a) = 5;
    mode ref (b) { mode copy (a) { add(a, b); add(b, a); a.x; b[0]; } }
    a = b; a += b; counter = a; p.x = a; p.x = copy p.y; xs[0] = a; xs[1..2] = a;
    add(heap a, heap move a); [a, b]; (a, b); a as int; a?; -a; a..b; a[b]; [a; limit];
    switch by s { Sh::Circle (x, y) => {} Sh::Rect r => {} Sh::Nope => {} P => {} Sh => {} some v => {} x => {} limit => {} Sh::Circle 1 => {} Sh::Rect (k, k) => {} ok Sh::Empty => {} default => {} }
    for field in self {} type_name; variant_name;
    String t = format \"{a} {nothing} {add(a, a)}\";
    add(1, function int(copy int x, copy int x) with (copy a, copy a, move b, ref counter, ref nope, ref self) { return x + a + c + counter + limit; });
    add(heap function int() with (move a) { return a; }, 1);
    add(function void() with (copy a) { self; break; }, 2);
    return 0;
}
interface Auto {
    int w(ref self);
    auto int w(ref self) {
        for f in self { for g in self { } (ref f.value).w(); take(f.value); take(f.name); take(move f.value); f.other; }
        return type_name;
    }
}
extend P with Auto auto;
",
            )],
        ),
        (
            "without_imports",
            &[("main.hkl", "int main() { List<int> xs = new List<int>(); String s = format \"{xs}\"; Map<int, int> m; println(\"x\"); print_int(1); read_line(); eprintln(\"y\"); return 0; }")],
        ),
        (
            "reach",
            &[
                ("main.hkl", "import a::{f, T};\nimport b as bee;\nint main() { f(); g(); h(); hidden(); T t; U u; Hidden hd; deep_one(); bee::b1(); b1(); Far far; return limit + secret; }"),
                ("a.hkl", "import c;\npublic type T { int x; }\npublic type U { int y; }\ntype Hidden { int z; }\npublic int f() { return deep_one(); }\npublic int g() { return 1; }\nint hidden() { return 2; }\npublic int h() { return 3; }\npublic const int limit = 3;\nint secret = 4;"),
                ("b.hkl", "public int b1() { return 1; }"),
                ("c.hkl", "public int deep_one() { return 1; }\npublic type Far { int q; }"),
            ],
        ),
    ];
    for (name, files) in cases {
        let dir = program_files(name, files);
        for (path, _) in files.iter() {
            agree_or_silent("resolved", &dir.join(path));
        }
        // The first file must really get as far as name resolution, and find something.
        let rust = said(Path::new(env!("CARGO_BIN_EXE_hklc")), "linked", &dir.join(files[0].0));
        assert!(!rust.lines().any(|line| line.starts_with("error")), "{name} does not get to name resolution:\n{rust}");
        let found = said(Path::new(env!("CARGO_BIN_EXE_hklc")), "resolved", &dir.join(files[0].0));
        assert!(found.lines().count() > 3, "{name} has too little to say:\n{found}");
    }
}

#[test]
fn the_expanders_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree("expanded", file);
    }
}

#[test]
fn the_expanders_agree_on_hard_cases() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "constants",
            &[(
                "main.hkl",
                "const int a = 4;
const int b = a * 8 + 2 - 1;
const int8 small = -128;
const int8 too_small = -129;
const uint8 byte = 255;
const uint8 too_big = 256;
const uint64 most = 0xFFFFFFFFFFFFFFFF;
const uint64 more = 0xFFFFFFFFFFFFFFFF + 1;
const int twice = 0xFFFFFFFFFFFFFFFF * 2;
const int huge = 0xFFFFFFFFFFFFFFFF * 0xFFFFFFFFFFFFFFFF * 0xFFFFFFFFFFFFFFFF;
const int least = -9223372036854775807 - 1;
const int below = -9223372036854775807 - 2;
const int shifted = 1 << 62;
const int shifted_far = 1 << 100;
const int shifted_out = 1 << 200;
const int shifted_back = -1024 >> 3;
const int shifted_wrong = 1 << -1;
const int bits = (0xF0 | 0x0F) & ~0x3C ^ 0x81;
const int negative_bits = ~0 & -8 | -16 ^ 5;
const int divided = -17 / 5 + -17 % 5 + 17 / -5 + 17 % -5;
const int by_zero = 1 / 0;
const int rest_zero = 1 % (a - 4);
const float half = 1.0 / 2;
const float whole = 3;
const float mixed = 2 * 1.5 - half;
const float32 narrow = -0.25;
const bool yes = a < b && half <= 0.5 || !false;
const bool same = \"a\" == \"a\" && 'x' != 'y' && 1 == 1.0;
const bool strange = 1 == 'a';
const bool not_ordered = \"a\" < \"b\";
const char letter = 'x';
const char next = (letter as int + 1) as char;
const char wrong_char = 0x110000 as char;
const uint8 letter_byte = 'a';
const uint8 wide_letter = 'é';
const int code = 'é';
const str name = \"hkl\";
const str wrong_text = 5;
const int wrong_number = \"five\";
const bool wrong_bool = 1;
const int from_float = 2.9 as int + (-2.9) as int;
const int from_bool = true as int + 'a' as int;
const float from_int = (a as float) / 3;
const int cast_text = \"a\" as int;
const int negated_text = -\"a\";
const int first = second;
const int second = first + 1;
const int alone = alone;
const int called = f();
const int unknown_op = a && b;
const (int, int) pair = (1, 2);
const float16 tiny = 1.5;
const void nothing = 1;
int f() { return 1; }
void take(copy int a1, copy int a2, ref str a3, copy bool a4, copy char a5, copy float32 a6, copy int a7) { }
mut int counter = a;
int main() {
    int[a] xs = [0; a];
    int[b] ys = [1; a * 2];
    int[letter] zs = [0; 3];
    int[small] ws = [0; 3];
    int[first] vs = [0; 3];
    int local = 3;
    int[3] us = [0; local];
    int[3] ts = [0; -1];
    int[3] rs = [0; 0x100000000];
    int[3] qs = [0; 1.5];
    int[3] ps = [0; 0xFFFFFFFF];
    a = 5;
    counter = copy a + a + (copy small) + half + most;
    counter += a;
    take(a, copy a, ref name, yes, letter, narrow, least);
    return switch by local { 4 => a, -128 => small, default => b, };
}
",
            )],
        ),
        (
            "aliases",
            &[(
                "main.hkl",
                "import std::list;
import std::string;
type Vec2 { int x; int y; }
enum Shape { int Circle, (int, int) Rect, Empty }
enum Maybe<T> { T Just, Nil }
const int size = 3;
type Point = Vec2;
type Pair<T> = (T, T);
type Grid = int[size];
type Rows = List<Grid>;
type Compare = function<bool(ref Point, ref Point)>;
type Figure = Shape;
type Other = Figure;
type Opt<T> = Maybe<T>;
type OptInt = Opt<int>;
type Nested<T> = Pair<Pair<T>>;
type Borrowed<a, T> = ref<a> T;
type Loop = Loop;
type Ping = Pong;
type Pong = Ping;
type Text = String;
type Fail = int!Shape;
type Strange = int[b];
const bool b = true;
Point origin() { return new Point(0, 0); }
Pair<int> both(copy int n) { return (n, n); }
Nested<bool> deep_pair() { return ((true, false), (false, true)); }
int area(ref Figure f) {
    return switch by f { Figure::Circle r => r, Other::Rect (w, h) => w * h, Shape::Empty => 0, };
}
Opt<int> wrap(copy int n) { return Opt<int>::Just(copy n); }
OptInt wrap_again(copy int n) { return OptInt::Just(copy n); }
int unwrap(ref OptInt value) {
    return switch by value { OptInt::Just n => n, Opt::Nil => 0, };
}
bool less(ref Point a, ref Point other) { return a.x < other.x; }
extend Vec2 { int sum(ref self) { return self.x + self.y; } }
int main() {
    Point p = origin();
    Grid g = [0; size];
    mut Rows rows = new Rows();
    Compare c = less;
    Figure f = Figure::Circle(2);
    Other o = Other::Empty;
    Text t = new Text(\"x\");
    Pair<Point> two = (new Point(1, 2), origin());
    Pair<int>::first(ref two);
    Grid::len(ref g);
    Grid::X bad_member;
    Loop forever;
    Ping pong;
    Strange s;
    Borrowed<int> view = ref p.x;
    function Pair<int>(copy Grid grid) with (copy p) { return (grid[0], p.x); };
    for (Point q in ref rows) { Point::sum(ref q); }
    return (p as Point).x + Point::sum(ref p) + area(ref f) + unwrap(ref wrap(1));
}
",
            )],
        ),
        (
            "formats",
            &[(
                "main.hkl",
                "import std::string;
import std::io;
const int limit = 3;
const str name = \"hkl\";
type P { int x; String label; }
extend P with Show auto;
String describe(ref P p, copy int n) {
    String inner = format \"{n}\";
    println(ref format \"{p} has {p.x + limit} of {limit} in {name}: {inner} {format \"[{n}{n}]\"} {{braces}}\");
    return format \"\";
}
String modes(ref P p, copy int n) {
    mut String out = new String(\"\");
    out = format \"{ref p}{copy n}{ref p.label}{(ref p.label).len()}{copy limit}\";
    return format \"{out}{if n > 0 { 1; } else { 2; }}{[n; limit][0]}\";
}
int main() { return 0; }
",
            )],
        ),
        (
            "autos",
            &[(
                "main.hkl",
                "import std::string;
interface Weight {
    int weight(ref self);
    str kind(ref self);
    int twice(ref self) { return (ref self).weight() * 2; }
    auto int weight(ref self) {
        mut int total = 0;
        for field in self {
            total += (ref field.value).weight() + (ref field.name).len();
            if total > 100 { str label = field.name; total = (ref label).len(); }
        }
        return total + (ref type_name).len();
    }
    auto str kind(ref self) {
        for part in self { str other = part.other; }
        return variant_name;
    }
}
interface Half {
    int one(ref self);
    int two(ref self);
    auto int one(ref self) { return 1; }
}
interface Plain { int p(ref self); }
extend int with Weight { int weight(ref self) { return 1; } str kind(ref self) { return \"int\"; } }
extend String with Weight { int weight(ref self) { return (ref self).len(); } str kind(ref self) { return \"text\"; } }
type Player { String name; int hp; int level; }
type Empty { }
enum Shape { int Circle, (int, String) Rect, None }
enum Wrapped<T> { T Just, Nil }
extend Player with Weight auto;
extend Empty with Weight auto;
extend Shape with Weight auto;
extend Wrapped<int> with Weight auto;
extend Player with Show auto;
extend Shape with Show auto;
extend Player with Half auto;
extend int with Half auto;
extend Player with Plain auto;
extend Player with Deepcopy auto;
int main() { return 0; }
",
            )],
        ),
        (
            "autos_in_modules",
            &[
                ("main.hkl", "import shapes;\nimport std::string;\ntype Thing { int a; shapes::Thing b; }\nextend Thing with shapes::Measure auto;\nextend Thing with Show auto;\nint main() { return 0; }"),
                ("shapes.hkl", "public type Thing { public int size; }\npublic interface Measure { int measure(ref self); auto int measure(ref self) { mut int total = 0; for field in self { total += (ref field.value).measure(); } return total + (ref type_name).len(); } }\nextend int with Measure { int measure(ref self) { return 1; } }\nextend Thing with Measure auto;"),
            ],
        ),
    ];
    for (name, files) in cases {
        let dir = program_files(name, files);
        for (path, _) in files.iter() {
            agree("expanded", &dir.join(path));
        }
        // The first file must really get as far as this stage.
        let said = said(Path::new(env!("CARGO_BIN_EXE_hklc")), "expanded", &dir.join(files[0].0));
        assert!(said.starts_with("module"), "{name} does not get to this stage:\n{said}");
    }
}

/// Every program the tests of the compiler written in Rust check, as collected in
/// `tests/corpus`. To collect them anew, remove the directory and run all tests with
/// `HKL_SAVE_PROGRAMS` set to its path.
fn corpus() -> Vec<PathBuf> {
    let mut files = Vec::new();
    hkl_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus"), &mut files);
    files.sort();
    assert!(files.len() > 400, "found only {} programs in tests/corpus", files.len());
    files
}

#[test]
fn every_stage_agrees_on_the_corpus() {
    for file in corpus() {
        for command in ["tree", "linked"] {
            agree(command, &file);
        }
        for command in ["resolved", "expanded", "typed", "borrowed"] {
            agree_or_silent(command, &file);
        }
    }
}

#[test]
fn the_type_checkers_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree("typed", file);
    }
}

#[test]
fn the_type_checkers_agree_on_hard_cases() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "rare_messages",
            &[(
                "main.hkl",
                "import std::list;
import std::string;
type P { int x; int y; }
extend P { int get(ref self) { return self.x; } void set(borrow self, copy int v) { self.x = copy v; } }
extern \"C\" { int printf(copy ptr<uint8> text, ...); }
extend int with Drop auto;
void f(borrow P p, ref P r) {
    (int, int) pair = (1, 2);
    int a = copy pair.5;
    int b = copy p.x.0;
    int c = ~1.5;
    int d = copy pair.z;
    str s = \"abc\";
    uint8 e = copy s[true];
    unsafe { printf(str_start(\"x\"), copy s, copy pair, 1, 2.5, true, 'c'); }
    1 + 2 = 3;
    -a = 4;
    (move p).get();
    (copy r).set(1);
    borrow P q = ref r;
    (ref r).set(2);
    (borrow p).nothing();
}
int main() { return 0; }
",
            )],
        ),
        (
            "private_parts",
            &[
                ("main.hkl", "import a;\nint main() { T t = T::open(); T u = T::make(); T v = new T(1); U w = new U(2); int n = t.x + w.y; return (ref t).hidden() + (ref t).shown(); }"),
                ("a.hkl", "public type T { int x; }\npublic type U { public int y; }\nextend T { T make() { return T { x = 1; }; } int hidden(ref self) { return self.x; } public int shown(ref self) { return (ref self).hidden(); } public T open() { return T::make(); } }"),
            ],
        ),
        (
            "switch_names",
            &[(
                "main.hkl",
                "import std::list;
import std::string;
enum Kind { String Name, (int, List<String>) Call, heap<Kind>? Maybe, None }
enum Whole { String Text, Nothing }
extend Whole with Drop { void drop(borrow self) { } }
String make() { return new String(\"x\"); }
Kind!String build() { return Kind::None; }
void take(move String s) { }
void look(ref String s) { }
ref String first(ref Kind k, ref String other) {
    switch by k { Kind::Name text => { return text; } Kind::Call (n, args) => { return args[0]; } default => {} }
    return other;
}
void change(borrow Kind k) {
    switch by borrow k {
        Kind::Name text => { text = make(); (borrow text).push_str(\"!\"); }
        Kind::Call (n, args) => { n = n + 1; (borrow args).push(make()); }
        Kind::Maybe some inner => { change(borrow inner); }
        default => {}
    }
}
void own(move Kind k, move Whole w) {
    switch by move k {
        Kind::Name text => { take(move text); }
        Kind::Call (n, args) => { List<String> mine = move args; }
        Kind::Maybe some inner => { own(Kind::None, Whole::Nothing); }
        Kind::Maybe none => {}
        Kind::None => {}
    }
    switch by build() { ok made => { own(move made, Whole::Nothing); } error why => { take(move why); } }
    switch by move w { Whole::Text t => { look(ref t); } Whole::Nothing => {} }
    switch by Whole::Text(make()) { Whole::Text t => { look(ref t); } Whole::Nothing => {} }
    String kept = switch by build() { ok made => make(), error why => why, };
}
void wrong(move Kind k) {
    switch by k { Kind::Name text => { text = make(); take(move text); } default => {} }
    switch by ref k { Kind::Name text => { take(copy text); } default => {} }
}
int main() { return 0; }
",
            )],
        ),
    ];
    for (name, files) in cases {
        let dir = program_files(name, files);
        for (path, _) in files.iter() {
            agree_or_silent("typed", &dir.join(path));
        }
        // The first file must really get as far as the type checker.
        let said = said(Path::new(env!("CARGO_BIN_EXE_hklc")), "typed", &dir.join(files[0].0));
        assert!(said.lines().any(|line| line.starts_with("type ")), "{name} does not get to the type checker:\n{said}");
    }
}

#[test]
fn the_standard_library_can_come_from_a_directory() {
    // The standard library is part of the compiler. `HKL_STD` names a directory to
    // read it from instead.
    let Some(hklc2) = hklc2() else { return };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let file = root.join("examples/hello.hkl");
    let inside = said(hklc2, "typed", &file);
    let run = |dir: &Path| {
        let output = Command::new(hklc2).arg("typed").arg(&file).env("HKL_STD", dir).output().unwrap();
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
    };
    assert_eq!(run(&root.join("std")), inside);

    // Another library: here, one in which `println` is gone.
    let other = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost").join("other_std");
    std::fs::create_dir_all(&other).unwrap();
    for entry in std::fs::read_dir(root.join("std")).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap().replace("public void println(", "public void print_line(");
        std::fs::write(other.join(path.file_name().unwrap()), text).unwrap();
    }
    let changed = run(&other);
    assert!(changed.contains("cannot find `println`"), "{changed}");
    // And none at all.
    let missing = run(&other.join("nowhere"));
    assert!(missing.contains("cannot read"), "{missing}");
}

#[test]
fn both_compilers_embed_files() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "embedding",
            &[
                ("main.hkl", "import std::io; import std::string; import parts::more;\nconst str note = embed \"note.txt\";\nint main() { print(note); print(embed\n  \"data/other.txt\"); println(ref format \"{(ref embed \"note.txt\").len()} {more::size()}\"); return 0; }"),
                ("note.txt", "hello\nthere \"x\" \\ {y}\n"),
                ("data/other.txt", "\u{e9}t\u{e9} \u{1F600}\n"),
                ("parts/more.hkl", "public int size() { return (ref embed \"inner.txt\").len(); }"),
                ("parts/inner.txt", "inside parts"),
            ],
        ),
        ("embed_missing", &[("main.hkl", "str a = embed \"nowhere.txt\";")]),
        ("embed_no_name", &[("main.hkl", "str a = embed 5;")]),
        ("embed_end", &[("main.hkl", "str a = embed")]),
        ("embed_open", &[("main.hkl", "str a = embed \"note")]),
    ];
    for (name, files) in cases {
        let dir = program_files(name, files);
        for (path, _) in files.iter().filter(|(path, _)| path.ends_with(".hkl")) {
            for command in ["tokens", "tree", "linked"] {
                agree(command, &dir.join(path));
            }
            agree_or_silent("typed", &dir.join(path));
        }
    }
}

#[test]
fn the_borrow_checkers_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree_or_silent("borrowed", file);
    }
}

#[test]
fn the_borrow_checkers_agree_on_hard_cases() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "captured_and_borrowed",
            &[(
                "main.hkl",
                "import std::list;
import std::string;
enum Kind { String Name, (int, List<String>) Call, None }
void take(move String s) { }
String make() { return new String(\"x\"); }
int main() {
    mut int total = 0;
    function<int()> read = function int() with (ref total) { return total; };
    borrow int change = borrow total;
    int a = read();
    change = 5;
    mut Kind k = Kind::Name(make());
    switch by borrow k {
        Kind::Name text => { ref Kind other = ref k; text = make(); }
        default => {}
    }
    switch by k {
        Kind::Name text => { k = Kind::None; }
        default => {}
    }
    switch by move k {
        Kind::Name text => { take(move text); take(move text); }
        Kind::Call (n, args) => { List<String> mine = move args; }
        Kind::None => {}
    }
    switch by k { default => {} }
    for (int i in 0..3) {
        switch by make_kind() { Kind::Name text => { take(move text); } default => {} }
    }
    return a;
}
Kind make_kind() { return Kind::None; }
ref String first(ref Kind k, ref String other) {
    Kind local = Kind::Name(make());
    switch by local { Kind::Name text => { return text; } default => {} }
    switch by k { Kind::Name text => { return text; } default => {} }
    return other;
}
",
            )],
        ),
    ];
    for (name, files) in cases {
        let dir = program_files(name, files);
        agree_or_silent("borrowed", &dir.join(files[0].0));
        let rust = said(Path::new(env!("CARGO_BIN_EXE_hklc")), "borrowed", &dir.join(files[0].0));
        assert!(rust.contains("still refers to it") && rust.contains("moved away"), "{name} says too little:
{rust}");
    }
}

#[test]
fn the_code_generators_agree_on_every_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["examples", "compiler"] {
        hkl_files(&root.join(dir), &mut files);
    }
    for file in &files {
        agree_or_silent("ir", file);
    }
}

#[test]
fn the_code_generators_agree_on_the_corpus() {
    for (i, file) in corpus().iter().enumerate() {
        agree_or_silent("ir", file);
        agree_or_silent("ir-all", file);
        // The other ways to build, on a part of the programs.
        if i % 4 == 0 {
            for command in ["ir-typed", "ir-release", "ir-debug"] {
                agree_or_silent(command, file);
            }
        }
    }
}

/// Everything a compiler says for `check` on a file: what it prints, the messages,
/// and whether it was content.
fn checked(compiler: &Path, file: &Path) -> String {
    let output = Command::new(compiler).arg("check").arg(file).env_remove("HKL_STD").output().unwrap();
    format!(
        "{}\n--- messages\n{}\n--- {}",
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
        output.status.code().unwrap_or(-1)
    )
}

#[test]
fn both_compilers_check_alike() {
    let Some(hklc2) = hklc2() else { return };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = corpus();
    hkl_files(&root.join("examples"), &mut files);
    for file in &files {
        let rust = checked(Path::new(env!("CARGO_BIN_EXE_hklc")), file);
        let hkl = checked(hklc2, file);
        assert_eq!(rust, hkl, "`check` differs for {}", file.display());
    }
}

#[test]
fn the_compiler_written_in_hkl_compiles_itself() {
    let Some(hklc2) = hklc2() else { return };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("selfhost");
    let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("compiler/main.hkl");
    let hklc3 = dir.join(format!("hklc3{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new(hklc2).arg("build").arg(&main).arg("-o").arg(&hklc3).env_remove("HKL_STD").output().unwrap();
    assert!(output.status.success(), "it does not build itself:\n{}", String::from_utf8_lossy(&output.stderr));

    // What it built is the same compiler: both write the same code for its source,
    // and that is the code the compiler written in Rust writes too.
    let ir = |compiler: &Path| {
        let output = Command::new(compiler).arg("ir").arg(&main).env_remove("HKL_STD").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
    };
    let second = ir(hklc2);
    assert!(second.contains("define i32 @main("), "no code was written");
    assert!(second == ir(&hklc3), "the compiler it built writes other code than it does");
    assert!(second == ir(Path::new(env!("CARGO_BIN_EXE_hklc"))), "the compiler written in Rust writes other code");

    // And it builds and runs programs.
    let hello = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hello.hkl");
    let output = Command::new(&hklc3).arg("run").arg(&hello).env_remove("HKL_STD").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let expected = Command::new(env!("CARGO_BIN_EXE_hklc")).arg("run").arg(&hello).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&expected.stdout));
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from hkl"));
}

#[test]
fn a_constant_out_of_sight_does_not_take_a_name() {
    // `limit` is a constant of another file, and private to it. In this file the name
    // is free: a parameter or variable called `limit` is just that.
    let dir = program_files(
        "constant_out_of_sight",
        &[
            (
                "main.hkl",
                "import other;
int twice(copy int limit) {
    int size = limit * 2;
    return size;
}
int main() {
    int limit = 1;
    return twice(3 + limit) + capped(50);
}
",
            ),
            (
                "other.hkl",
                "const int limit = 20;
const int size = 7;
public int capped(copy int n) {
    if n > limit { return limit; }
    return n;
}
",
            ),
        ],
    );
    let main = dir.join("main.hkl");
    agree_or_silent("ir", &main);
    if hklc2().is_none() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_hklc")).arg("run").arg(&main).output().unwrap();
    assert_eq!(output.status.code(), Some(28), "{}", String::from_utf8_lossy(&output.stderr));
}
