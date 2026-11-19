//! Programs made of several files: `import` and `public`.

use std::path::PathBuf;

use hklc::driver;

/// Writes the files of a program into a fresh directory and returns the path of `main.hkl`.
fn program(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("modules").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir.join("main.hkl")
}

/// The rendered messages of a program that must not check.
fn errors(name: &str, files: &[(&str, &str)]) -> Vec<String> {
    let (map, result) = driver::check_files(&program(name, files));
    match result {
        Ok(_) => panic!("expected errors in {name}"),
        Err(diags) => diags.iter().map(|d| map.render(d)).collect(),
    }
}

fn one_error(name: &str, files: &[(&str, &str)], text: &str) {
    let found = errors(name, files);
    assert!(found.len() == 1 && found[0].contains(text), "expected one error containing {text:?}, got {found:#?}");
}

fn ok(name: &str, files: &[(&str, &str)]) {
    let (map, result) = driver::check_files(&program(name, files));
    if let Err(diags) = result {
        let rendered: Vec<String> = diags.iter().map(|d| map.render(d)).collect();
        panic!("{}", rendered.join("\n\n"));
    }
}

const LIB: &str = "
public type Rect { public int width; public int height; }
extend Rect { public int area(ref self) { return self.width * self.height; } int secret(ref self) { return 1; } }
public int double(copy int n) { return helper(copy n) * 2; }
int helper(copy int n) { return n; }
type Hidden { int x; }
public type Sealed { int inside; }
extend Sealed { public Sealed new() { return Sealed { inside = 1; }; } }
";

#[test]
fn public_names_are_visible_in_other_files() {
    ok("visible", &[
        ("main.hkl", "import lib; int main() { Rect r = new Rect(2, 3); Sealed s = new Sealed(); return double((ref r).area()) + r.width; }"),
        ("lib.hkl", LIB),
    ]);
}

#[test]
fn private_names_stay_in_their_file() {
    let main = |body: &str| format!("import lib; int main() {{ {body} return 0; }}");
    let check = |name: &str, body: &str, text: &str| {
        one_error(name, &[("main.hkl", &main(body)), ("lib.hkl", LIB)], text);
    };
    check("private_fn", "int x = helper(1);", "`helper` is private to its file");
    check("private_type", "Hidden h;", "`Hidden` is private to its file");
    check("private_method", "Rect r = new Rect(1, 2); int x = (ref r).secret();", "the method `secret` of `Rect` is private");
    check("private_field", "Sealed s = new Sealed(); int x = copy s.inside;", "the field `inside` of `Sealed` is private");
}

#[test]
fn a_type_with_private_fields_needs_its_constructor() {
    // `Locked` has a private field and no constructor, so only its own file can make one.
    let lib = "public type Locked { int n; } public Locked make() { return new Locked(1); }";
    one_error(
        "locked_new",
        &[("main.hkl", "import lib; int main() { Locked l = new Locked(1); return 0; }"), ("lib.hkl", lib)],
        "`Locked` has private fields",
    );
    ok("locked_make", &[("main.hkl", "import lib; int main() { Locked l = make(); return 0; }"), ("lib.hkl", lib)]);
    // In its own file a type can always be made.
    ok("local_new", &[("main.hkl", "type Local { int n; } int main() { Local l = new Local(1); return l.n; }")]);
}

#[test]
fn imports_are_followed_and_read_once() {
    ok("nested", &[
        ("main.hkl", "import a::first; import second; import a::third; int main() { return one() + two() + three(); }"),
        ("a/first.hkl", "import second; public int one() { return two() - 1; }"),
        ("second.hkl", "import a::third; public int two() { return 2; }"),
        ("a/third.hkl", "public int three() { return 3; }"),
    ]);
}

#[test]
fn a_missing_module_is_reported_at_the_import() {
    let found = errors("missing", &[("main.hkl", "import nothing::here;\nint main() { return 0; }")]);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("cannot find module `nothing::here`"), "{found:#?}");
    assert!(found[0].contains("main.hkl:1:1"), "{found:#?}");
}

#[test]
fn errors_name_the_file_they_are_in() {
    let found = errors("located", &[
        ("main.hkl", "import lib;\nint main() { return 0; }"),
        ("lib.hkl", "public int f() {\n    return true;\n}"),
    ]);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("lib.hkl:2:12: error: expected `int`, found `bool`"), "{found:#?}");
}

#[test]
fn a_name_must_be_imported_to_be_used() {
    let files = [
        ("main.hkl", "import first; int main() { return one() + two(); }"),
        ("first.hkl", "import second; public int one() { return two(); }"),
        ("second.hkl", "public int two() { return 2; }"),
    ];
    one_error("not_imported", &files, "`two` is declared in a module this file does not import: add `import second;`");
}

#[test]
fn private_names_may_repeat_across_files() {
    ok("private_repeat", &[
        ("main.hkl", "import lib; int helper() { return 1; } type Local { int n; } int main() { Local l = new Local(helper()); return l.n + other(); }"),
        ("lib.hkl", "int helper() { return 10; } type Local { bool flag; } public int other() { Local l = new Local(true); return helper(); }"),
    ]);
}

#[test]
fn a_name_from_two_imports_must_say_which() {
    let libs = [
        ("circles.hkl", "public int area(copy int r) { return 3 * r * r; } public type Shape { public int r; }"),
        ("squares.hkl", "public int area(copy int side) { return side * side; } public type Shape { public int side; }"),
    ];
    let with = |main: &'static str| vec![("main.hkl", main), libs[0], libs[1]];
    one_error("ambiguous_fn", &with("import circles; import squares; int main() { return area(2); }"), "`area` is declared by more than one imported module");
    one_error("ambiguous_type", &with("import circles; import squares; void f(ref Shape s) { } int main() { return 0; }"), "`Shape` is declared by more than one imported module");
    ok("qualified", &with(
        "import circles; import squares; int main() { circles::Shape c = new circles::Shape(2); squares::Shape s = new squares::Shape(3); return circles::area(copy c.r) + squares::area(copy s.side); }",
    ));
    // The file's own declaration wins over an imported one.
    ok("own_wins", &with("import circles; int area(copy int n) { return n; } int main() { return area(1) + circles::area(2); }"));
    one_error("no_such", &with("import circles; int main() { return circles::volume(1); }"), "the module `circles` has no public `volume`");
}

#[test]
fn qualified_names_work_for_nested_modules() {
    ok("nested_qualified", &[
        ("main.hkl", "import geometry::shapes; int main() { shapes::Rect r = new geometry::shapes::Rect(2, 3); return shapes::area(ref r) + geometry::shapes::area(ref r); }"),
        ("geometry/shapes.hkl", "public type Rect { public int w; public int h; } public int area(ref Rect r) { return r.w * r.h; }"),
    ]);
}

#[test]
fn a_package_imports_from_its_dependencies() {
    let files = [
        ("app/hkl.toml", "name = \"app\"

[dependencies]
geometry = \"../geometry\"
tools = { path = \"../tools\" }
"),
        ("app/src/main.hkl", "import geometry::shapes; import geometry; import tools::counting; import helpers; int main() { return area(new Rect(2, 3)) + origin() + count() + local(); }"),
        ("app/helpers.hkl", "public int local() { return 1; }"),
        ("geometry/hkl.toml", "name = \"geometry\"
"),
        ("geometry/shapes.hkl", "import inner; public type Rect { public int w; public int h; } public int area(move Rect r) { return scale(r.w * r.h); }"),
        ("geometry/inner.hkl", "public int scale(copy int n) { return n; }"),
        ("geometry/lib.hkl", "public int origin() { return 0; }"),
        ("tools/counting.hkl", "public int count() { return 5; }"),
    ];
    let dir = program("packages", &files).parent().unwrap().to_path_buf();
    let (map, result) = driver::check_files(&dir.join("app/src/main.hkl"));
    if let Err(diags) = result {
        let rendered: Vec<String> = diags.iter().map(|d| map.render(d)).collect();
        panic!("{}", rendered.join("

"));
    }
    // A package only sees its own dependencies.
    let (map, result) = driver::check_files(&dir.join("geometry/shapes.hkl"));
    assert!(result.is_ok(), "{:?}", result.err().map(|d| d.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
    std::fs::write(dir.join("geometry/uses_tools.hkl"), "import tools::counting; int main() { return count(); }").unwrap();
    let (map, result) = driver::check_files(&dir.join("geometry/uses_tools.hkl"));
    let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
    assert!(rendered[0].contains("cannot find module `tools::counting`"), "{rendered:#?}");
}

#[test]
fn the_standard_library_is_imported_by_name() {
    ok("std_import", &[("main.hkl", "import std::text; import std::map; int main() { return 0; }")]);
    one_error("std_missing", &[("main.hkl", "import std::nothing; int main() { return 0; }")], "cannot find module `std::nothing`: the standard library has");
}

#[test]
fn library_internals_are_out_of_reach() {
    one_error("library_private", &[("main.hkl", "import std::io; int main() { unsafe { getchar(); } return 0; }")], "`getchar` is private");
    one_error(
        "library_field",
        &[("main.hkl", "import std::list; int main() { List<int> xs = new List<int>(); int n = copy xs.len; return 0; }")],
        "the field `len` of `List` is private",
    );
}

#[test]
fn modules_example_runs() {
    let main = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/modules/main.hkl");
    let (map, result) = driver::check_files(&main);
    let checked = result.unwrap_or_else(|diags| {
        let rendered: Vec<String> = diags.iter().map(|d| map.render(d)).collect();
        panic!("{}", rendered.join("\n\n"));
    });
    let c = driver::emit(&checked).unwrap_or_else(|diags| {
        let rendered: Vec<String> = diags.iter().map(|d| map.render(d)).collect();
        panic!("{}", rendered.join("\n\n"));
    });
    assert!(c.contains("hkl_f_double_area"));
}

const SHAPES: &str = "public type Rect { public int w; public int h; } public int area(ref Rect r) { return r.w * r.h; } public int perimeter(ref Rect r) { return 2 * (r.w + r.h); } int hidden() { return 0; }";

#[test]
fn a_module_can_be_given_another_name() {
    ok("alias", &[
        ("main.hkl", "import geometry::shapes as geo; int main() { geo::Rect r = new geo::Rect(2, 3); return geo::area(ref r) + perimeter(ref r); }"),
        ("geometry/shapes.hkl", SHAPES),
    ]);
    // The original name no longer names the module.
    let found = errors("alias_only", &[
        ("main.hkl", "import geometry::shapes as geo; int main() { Rect r = new Rect(2, 3); return shapes::area(ref r); }"),
        ("geometry/shapes.hkl", SHAPES),
    ]);
    assert!(found.iter().any(|e| e.contains("cannot find module `shapes`")), "{found:#?}");
}

#[test]
fn only_the_listed_names_are_imported() {
    ok("selected", &[
        ("main.hkl", "import geometry::shapes::{Rect, area}; int main() { Rect r = new Rect(2, 3); return area(ref r) + shapes::area(ref r); }"),
        ("geometry/shapes.hkl", SHAPES),
    ]);
    one_error(
        "not_selected",
        &[("main.hkl", "import geometry::shapes::{Rect, area}; int main() { Rect r = new Rect(2, 3); return perimeter(ref r); }"), ("geometry/shapes.hkl", SHAPES)],
        "`perimeter` is not among the names this file imports from its module",
    );
    one_error(
        "not_selected_qualified",
        &[("main.hkl", "import geometry::shapes::{Rect}; int main() { Rect r = new Rect(2, 3); return shapes::perimeter(ref r); }"), ("geometry/shapes.hkl", SHAPES)],
        "`perimeter` is not among the names this file imports from `shapes`",
    );
    one_error(
        "selected_missing",
        &[("main.hkl", "import geometry::shapes::{Rect, volume}; int main() { return 0; }"), ("geometry/shapes.hkl", SHAPES)],
        "the imported module has no public `volume`",
    );
    one_error(
        "selected_private",
        &[("main.hkl", "import geometry::shapes::{hidden}; int main() { return 0; }"), ("geometry/shapes.hkl", SHAPES)],
        "the imported module has no public `hidden`",
    );
    // Listing names is how two modules with the same names are used side by side.
    ok("selected_no_clash", &[
        ("main.hkl", "import circles::{round_area}; import squares::{area}; int main() { return area(2) + round_area(2); }"),
        ("circles.hkl", "public int area(copy int r) { return 3 * r * r; } public int round_area(copy int r) { return area(copy r); }"),
        ("squares.hkl", "public int area(copy int side) { return side * side; }"),
    ]);
}

#[test]
fn every_syntax_error_is_reported() {
    let main = "import lib;
int main() {
    int a = ;
    int b = 2
    int c = 3;
    if a > { b = 1; }
    return a + b + c;
}

void broken(int x) {
    return;
}

type Point {
    int x
    int y;
}

int fine() {
    return 1;
}
";
    let found = errors("syntax_errors", &[("main.hkl", main), ("lib.hkl", "public int f() { return 1 +; }\npublic int g() { return 2; }")]);
    let lines: Vec<String> = found.iter().map(|e| e.lines().next().unwrap_or("").to_string()).collect();
    let has = |place: &str, text: &str| lines.iter().any(|l| l.contains(place) && l.contains(text));
    assert!(has("main.hkl:3:13", "expected an expression"), "{lines:#?}");
    assert!(has("main.hkl:4:14", "expected `;`"), "{lines:#?}");
    // `a > { b = 1; }` reads as a comparison with a block, so the body is missed next.
    assert!(has("main.hkl:7:5", "expected `{`"), "{lines:#?}");
    assert!(has("main.hkl:10:13", "every parameter needs a passing mode"), "{lines:#?}");
    assert!(has("main.hkl:15:10", "expected `;`"), "{lines:#?}");
    assert!(has("lib.hkl:1:28", "expected an expression"), "{lines:#?}");
    assert_eq!(lines.len(), 6, "{lines:#?}");
}

#[test]
fn nothing_of_the_library_is_there_without_an_import() {
    one_error("no_io", &[("main.hkl", "int main() { println(\"hi\"); return 0; }")], "cannot find `println`: add `import std::io;`");
    one_error("no_list", &[("main.hkl", "void f(ref List<int> xs) { }")], "cannot find the type `List`: add `import std::list;`");
    one_error("no_string", &[("main.hkl", "void f(ref String s) { }")], "cannot find the type `String`: add `import std::string;`");
    // What belongs to the language needs no import.
    ok("built_in", &[(
        "main.hkl",
        "type Id { int n; } extend Id with Equal { bool equal(ref self, ref Id other) { return self.n == other.n; } }
         int! half(copy int n) { if n % 2 == 1 { return Error::InvalidArgument; } return n / 2; }
         int main() { assert(\"abc\".len() == 3, \"length\"); if size_of::<int>() != 8 { panic(\"size\"); } return 0; }",
    )]);
}

#[test]
fn a_debug_build_names_the_hkl_lines() {
    let main = program("debug_lines", &[("main.hkl", "import helper;\n\nint main() {\n    int a = twice(2);\n    return a - 4;\n}\n"), ("helper.hkl", "public int twice(copy int n) {\n    return n * 2;\n}\n")]);
    let (map, result) = driver::check_files(&main);
    let checked = result.unwrap_or_else(|diags| panic!("{:?}", diags.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
    let options = hklc::codegen::Options { opaque_pointers: driver::opaque_pointers(), release: false, debug: driver::debug_files(&map), everything: false };
    let ir = driver::emit_llvm(&checked, options).unwrap();
    // Every function and every line that has a statement is known to the debugger.
    for wanted in ["DISubprogram(name: \"main\"", "DISubprogram(name: \"twice\"", "!DILocation(line: 4,", "!DILocation(line: 5,", "!DILocation(line: 2,"] {
        assert!(ir.contains(wanted), "missing {wanted}");
    }
    assert!(ir.contains("!DIFile(filename: \"main.hkl\"") && ir.contains("!DIFile(filename: \"helper.hkl\""));
    // Paths are written with `/`, which every debugger reads.
    let files: Vec<&str> = ir.lines().filter(|line| line.contains("!DIFile(")).collect();
    assert!(files.iter().all(|line| !line.contains('\\')), "{files:#?}");
    // Variables are known by their hkl names, with their types.
    assert!(ir.contains("!DILocalVariable(name: \"a\"") && ir.contains("!DILocalVariable(name: \"n\""), "variables are missing");
    assert!(ir.contains("!DIBasicType(name: \"int\", size: 64, encoding: DW_ATE_signed)"));
    assert!(ir.contains("@llvm.dbg.declare"));
    // A normal build has none of it.
    assert!(!driver::emit(&checked).unwrap().contains("!dbg"));
}

#[test]
fn the_code_is_written_for_both_kinds_of_llvm() {
    let main = program("dialects", &[("main.hkl", "import std::io; import std::string; int main() { String s = new String(\"hi\"); println((ref s).as_str()); return 0; }")]);
    let (map, result) = driver::check_files(&main);
    let checked = result.unwrap_or_else(|diags| panic!("{:?}", diags.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
    let with = |opaque_pointers: bool| {
        let options = hklc::codegen::Options { opaque_pointers, release: false, debug: Vec::new(), everything: false };
        driver::emit_llvm(&checked, options).unwrap()
    };
    // From LLVM 15 on every pointer is `ptr`; before that pointers have a type.
    let new = with(true);
    assert!(new.contains("ptr") && !new.contains("i8*") && !new.contains("bitcast"), "typed pointers in the new form");
    let old = with(false);
    assert!(old.contains("i8*") && !old.contains(" ptr "), "untyped pointers in the old form");
    // A release build has no overflow checks.
    let release = driver::emit_llvm(&checked, hklc::codegen::Options { release: true, ..Default::default() }).unwrap();
    assert!(new.contains("with.overflow") && !release.contains("with.overflow"));
}

/// Runs the compiler itself on a program, the way a user does. Returns what the program
/// printed and what the compiler said.
fn hklc_run(main: &std::path::Path) -> Option<(String, String, i32)> {
    if !driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("no C compiler found: skipping");
        return None;
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_hklc")).arg("run").arg(main).env("HKL_LEAK_CHECK", "1").output().unwrap();
    Some((
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    ))
}

const C_HELPER: &str = "#include <stdint.h>
#include <stdlib.h>
int64_t each_number(int64_t count, int64_t (*visit)(int64_t, void*), void* data) {
    int64_t sum = 0;
    for (int64_t i = 1; i <= count; i++) { sum += visit(i, data); }
    return sum;
}
void sort_numbers(int64_t* numbers, int64_t count, int (*order)(const void*, const void*)) {
    qsort(numbers, (size_t)count, sizeof(int64_t), order);
}
";

#[test]
fn c_code_is_linked_and_calls_back() {
    let main = "import std::io; import std::list; import std::string;
extern \"C\" {
    int each_number(copy int count, copy function<int(copy int, copy ptr<int>)> visit, copy ptr<int> data);
    void sort_numbers(copy ptr<int> numbers, copy int count, copy function<int32(copy ptr<int>, copy ptr<int>)> order);
}
int square_and_count(copy int n, copy ptr<int> calls) { unsafe { calls[0] = calls[0] + 1; } return n * n; }
int32 descending(copy ptr<int> a, copy ptr<int> b) {
    int x = unsafe { a[0]; };
    int y = unsafe { b[0]; };
    if x < y { return 1; }
    if x > y { return -1; }
    return 0;
}
int main() {
    mut List<int> calls = new List<int>();
    (borrow calls).push(0);
    mut List<int> numbers = new List<int>();
    (borrow numbers).push(3); (borrow numbers).push(9); (borrow numbers).push(1);
    int sum = unsafe { each_number(4, square_and_count, (ref calls).as_ptr()); };
    println(ref format \"sum {sum}, calls {calls[0]}\");
    unsafe { sort_numbers((ref numbers).as_ptr(), 3, descending); }
    println(ref format \"{numbers[0]} {numbers[1]} {numbers[2]}\");
    return 0;
}
";
    let path = program("c_link", &[
        ("main.hkl", main),
        ("hkl.toml", "[package]\nname = \"c_link\"\n\n[link]\nsources = [\"native/helper.c\"]  # compiled with the program\n"),
        ("native/helper.c", C_HELPER),
    ]);
    // The manifest is read: the C file is named with its full path.
    let (map, result) = driver::check_files(&path);
    assert!(result.is_ok(), "{:?}", result.err().map(|d| d.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
    assert_eq!(map.link.sources.len(), 1);
    assert!(map.link.sources[0].ends_with("native/helper.c") && map.link.sources[0].is_file(), "{:?}", map.link.sources);

    let Some((out, err, code)) = hklc_run(&path) else { return };
    assert_eq!((out.as_str(), code), ("sum 30, calls 4\n9 3 1\n", 0), "{err}");
}

#[test]
fn only_a_named_function_goes_to_c() {
    let decls = "extern \"C\" { int each_number(copy int count, copy function<int(copy int, copy ptr<int>)> visit, copy ptr<int> data); }
int plain(copy int n, copy ptr<int> data) { return n; }
";
    let refused = |name: &str, body: &str, text: &str| {
        let path = program(name, &[("main.hkl", &format!("import std::list;\n{decls}int main() {{ mut List<int> data = new List<int>(); {body} return 0; }}\n"))]);
        let (map, result) = driver::check_files(&path);
        let checked = result.unwrap_or_else(|diags| panic!("{:?}", diags.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
        let diags = driver::emit(&checked).expect_err("expected the code generator to refuse this");
        assert!(diags.iter().any(|d| d.msg.contains(text)), "expected {text:?} in {diags:#?}");
    };
    refused(
        "c_closure",
        "int k = 2; int r = unsafe { each_number(3, function int(copy int n, copy ptr<int> d) with (copy k) { return n * k; }, (ref data).as_ptr()); };",
        "only a function named right here can be handed to C",
    );
    refused(
        "c_variable",
        "function<int(copy int, copy ptr<int>)> f = plain; int r = unsafe { each_number(3, copy f, (ref data).as_ptr()); };",
        "only a function named right here can be handed to C",
    );
}

#[test]
fn a_program_is_one_file_of_llvm_ir() {
    // Nothing is compiled beside the generated code: the runtime is part of it.
    let main = program("no_c", &[("main.hkl", "import std::io; int main() { println(\"hi\"); return 0; }")]);
    let (map, result) = driver::check_files(&main);
    let checked = result.unwrap_or_else(|diags| panic!("{:?}", diags.iter().map(|d| map.render(d)).collect::<Vec<_>>()));
    let ir = driver::emit(&checked).unwrap();
    let defined = |name: &str| ir.lines().any(|line| line.starts_with("define ") && line.contains(&format!("@{name}(")));
    // The runtime is hkl code in the same file, and what it needs from the system are
    // functions of the C library.
    assert!(defined("hkl_f_println") && defined("hkl_f_hkl_out_line") && defined("hkl_f_hkl_flush"), "the runtime is not part of the program");
    assert!(ir.contains("@malloc(") && ir.contains("@memcpy("));
    assert!(ir.lines().filter(|line| line.starts_with("declare ")).all(|line| !line.contains("@hkl_")), "a function is left to C");
    // Only what `main` reaches is there.
    for unused in ["hkl_f_read_line", "hkl_f_print_float", "hkl_f_hkl_exit", "hkl_f_hkl_c_string", "hkl_m_String_push_float", "hkl_f_unused"] {
        assert!(!defined(unused), "`{unused}` is generated, but nothing calls it");
    }
    let count = ir.lines().filter(|line| line.starts_with("define ")).count();
    assert!(count < 80, "{count} functions for a program that prints one line");
    // A tool that wants to know whether everything can be built asks for all of it.
    let all = driver::emit_llvm(&checked, hklc::codegen::Options { opaque_pointers: driver::opaque_pointers(), ..Default::default() }).unwrap();
    assert!(all.contains("@hkl_f_read_line(") && all.lines().filter(|line| line.starts_with("define ")).count() > count);
}

#[test]
fn the_generated_code_is_not_left_behind() {
    if !driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let main = program("no_ll", &[("main.hkl", "import std::io; int unused() { return 1; } int main() { println(\"hi\"); return 0; }")]);
    let dir = main.parent().unwrap().to_path_buf();
    let build = |extra: &[&str]| {
        let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_hklc")).arg("build").arg(&main).arg("-o").arg(&exe).args(extra).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(exe.is_file());
    };
    let has_ir = || std::fs::read_dir(&dir).unwrap().any(|entry| entry.unwrap().path().extension().is_some_and(|ext| ext == "ll" || ext == "c"));
    build(&[]);
    assert!(!has_ir(), "the generated code was left next to the program");
    build(&["--keep-llvm"]);
    let kept = std::fs::read_to_string(dir.join("app.ll")).expect("`--keep-llvm` keeps the generated code");
    assert!(kept.contains("@hkl_f_main(") && !kept.contains("@hkl_f_unused("));
}

#[test]
fn c_functions_with_more_arguments_and_other_names() {
    let source = "import std::io; import std::string;
extern \"C\" {
    int32 snprintf(copy ptr<uint8> buffer, copy uint64 size, copy ptr<uint8> pattern, ...);
    float root(copy float value) as \"sqrt\";
    float power(copy float base, copy float exponent) as \"pow\" windows \"pow\" linux \"pow\" macos \"pow\";
}
int main() {
    ptr<uint8> buffer = hkl_mem_alloc(64);
    int8 small = -3;
    float32 half = 0.5;
    int32 count = unsafe { snprintf(copy buffer, 64, str_start(\"%d %g %g %s\"), copy small, copy half, root(power(2.0, 4.0)), str_start(\"end\")); };
    println(str_from(copy buffer, count as int));
    hkl_mem_free(copy buffer);
    return 0;
}
";
    let path = program("c_variadic", &[("main.hkl", source)]);
    let Some((out, err, code)) = hklc_run(&path) else { return };
    assert_eq!((out.as_str(), code), ("-3 0.5 4 end\n", 0), "{err}");

    let fails = |name: &str, source: &str, text: &str| {
        let path = program(name, &[("main.hkl", source)]);
        let (map, result) = driver::check_files(&path);
        let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
        assert!(rendered.iter().any(|r| r.contains(text)), "expected {text:?} in {rendered:#?}");
    };
    fails(
        "c_variadic_text",
        "extern \"C\" { int32 printf(copy ptr<uint8> pattern, ...); } int main() { unsafe { printf(str_start(\"%s\"), \"text\"); } return 0; }",
        "only numbers and `ptr` values can be passed here, not a `str`",
    );
    fails("c_variadic_few", "extern \"C\" { int32 printf(copy ptr<uint8> pattern, ...); } int main() { unsafe { printf(); } return 0; }", "takes 1 argument, but 0 were given");
    fails("c_name_system", "extern \"C\" { int32 f() as \"f\" amiga \"g\"; } int main() { return 0; }", "`amiga` is not a system this knows");
    fails("c_dots_elsewhere", "int f(copy int a, ...) { return a; } int main() { return 0; }", "only a C function, declared in `extern`, takes more arguments");
}

#[test]
#[cfg(windows)]
fn the_c_library_can_be_shared() {
    // Only clang's own setup knows Microsoft's libraries by name.
    if std::env::var("HKL_CC").is_ok() || !driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success()) {
        return;
    }
    let main = program("shared_libc", &[("main.hkl", "import std::io; import std::string; int main() { float half = 0.5; println(ref format \"half is {half}\"); return 0; }")]);
    let dir = main.parent().unwrap().to_path_buf();
    let build = |name: &str, extra: &[&str]| {
        let exe = dir.join(name);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_hklc")).arg("build").arg(&main).arg("-o").arg(&exe).args(extra).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let said = std::process::Command::new(&exe).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&said.stdout).replace("\r\n", "\n"), "half is 0.5\n");
        std::fs::metadata(&exe).unwrap().len()
    };
    let own_copy = build("own.exe", &[]);
    let shared = build("shared.exe", &["--shared-libc"]);
    assert!(shared * 3 < own_copy, "shared {shared} bytes, with its own copy {own_copy} bytes");
}
