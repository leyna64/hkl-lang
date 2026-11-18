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
    let output = Command::new(compiler).arg(command).arg(file).env("HKL_LEAK_CHECK", "1").output().unwrap();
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
