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
        ("main.hkl", "import a::first; import second; int main() { return one() + two() + three(); }"),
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
fn the_same_name_in_two_files_is_an_error() {
    one_error(
        "clash",
        &[("main.hkl", "import lib; int helper() { return 0; } int main() { return 0; }"), ("lib.hkl", "int helper() { return 1; }")],
        "`helper` is already used",
    );
}

#[test]
fn prelude_internals_are_out_of_reach() {
    one_error("prelude_private", &[("main.hkl", "int main() { unsafe { hkl_print_int(1); } return 0; }")], "`hkl_print_int` is private");
    one_error(
        "prelude_field",
        &[("main.hkl", "int main() { List<int> xs = new List<int>(); int n = copy xs.len; return 0; }")],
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
    let c = driver::emit_c(&checked).unwrap_or_else(|diags| {
        let rendered: Vec<String> = diags.iter().map(|d| map.render(d)).collect();
        panic!("{}", rendered.join("\n\n"));
    });
    assert!(c.contains("hkl_f_double_area"));
}
