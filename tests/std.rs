//! The standard library: programs that import `std::...`, compiled and run.
//! Skipped when clang is not installed.

use std::path::PathBuf;
use std::process::Command;

use hklc::driver;

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// Compiles and runs a program. Returns its output and exit code.
fn run_with(name: &str, source: &str, args: &[&str]) -> Option<(String, i32)> {
    if !clang_available() {
        eprintln!("clang not found: skipping {name}");
        return None;
    }
    let (map, result) = driver::check_text("main.hkl", source);
    let render = |diags: Vec<hklc::diag::Diag>| diags.iter().map(|d| map.render(d)).collect::<Vec<_>>().join("\n\n");
    let checked = result.unwrap_or_else(|diags| panic!("{}", render(diags)));
    let c = driver::emit_c(&checked).unwrap_or_else(|diags| panic!("{}", render(diags)));

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("std").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let c_path = dir.join("program.c");
    let runtime_path = dir.join("hkl_runtime.c");
    let exe = dir.join(format!("program{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&c_path, c).unwrap();
    std::fs::write(&runtime_path, driver::RUNTIME_C).unwrap();
    let compiled = Command::new("clang")
        .args(["-std=c11", "-O1", "-w", "-fno-builtin"])
        .arg(&c_path)
        .arg(&runtime_path)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "clang failed:\n{}", String::from_utf8_lossy(&compiled.stderr));

    let output = Command::new(&exe).args(args).env("HKL_LEAK_CHECK", "1").current_dir(&dir).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    Some((text, output.status.code().unwrap_or(-1)))
}

/// Runs a program made of imports, declarations and a `main` body; returns what it prints.
fn output(name: &str, imports: &str, decls: &str, body: &str) -> Option<String> {
    let source = format!("{imports}\n{decls}\nvoid show(copy int value) {{ print_int(copy value); println(\"\"); }}\nint main() {{\n{body}\nreturn 0;\n}}\n");
    let (text, code) = run_with(name, &source, &[])?;
    assert_eq!(code, 0, "program exited with {code}; output:\n{text}");
    Some(text)
}

#[test]
fn text_numbers() {
    let body = "
        println((ref int_to_text(0)).as_str()); println((ref int_to_text(12345)).as_str()); println((ref int_to_text(-7)).as_str());
        println((ref int_to_text(9223372036854775807)).as_str()); println((ref int_to_text(-9223372036854775807 - 1)).as_str());
        println((ref float_to_text(2.5)).as_str());
        int or_zero = switch by parse_int(\"42\") { some n => n, none => 0, }; show(copy or_zero);
        show(switch by parse_int(\"-17\") { some n => n, none => 0, });
        show(switch by parse_int(\"-9223372036854775808\") { some n => (n + 1), none => 0, });
        show(switch by parse_int(\"9223372036854775807\") { some n => (n - 9223372036854775800), none => 0, });
        show(switch by parse_int(\"9223372036854775808\") { some n => 1, none => -1, });
        show(switch by parse_int(\"12a\") { some n => 1, none => -1, });
        show(switch by parse_int(\"\") { some n => 1, none => -1, });
        show(switch by parse_int(\"-\") { some n => 1, none => -1, });
        mut String line = new String(\"n=\"); (borrow line).push_int(-250); println((ref line).as_str());";
    let Some(text) = output("numbers", "import std::text;", "", body) else { return };
    assert_eq!(text, "0\n12345\n-7\n9223372036854775807\n-9223372036854775808\n2.5\n42\n-17\n-9223372036854775807\n7\n-1\n-1\n-1\n-1\nn=-250\n");
}

#[test]
fn text_helpers() {
    let body = "
        show(starts_with(\"hello world\", \"hello\") as int); show(starts_with(\"hello\", \"world\") as int); show(starts_with(\"hi\", \"hello\") as int);
        show(ends_with(\"hello world\", \"world\") as int); show(ends_with(\"hello\", \"hell\") as int);
        show(switch by find(\"hello world\", \"o w\") { some at => at, none => -1, });
        show(switch by find(\"hello\", \"xyz\") { some at => at, none => -1, });
        show(contains(\"hello\", \"ell\") as int); show(contains(\"hello\", \"elx\") as int);
        print(\"[\"); print(trim(\"  padded \\t\\n\")); println(\"]\");
        print(\"[\"); print(trim(\"   \")); println(\"]\");
        List<str> parts = split(\"a,bb,,ccc\", 44);
        show((ref parts).len());
        for (str part in ref parts) { print(\"<\"); print(ref part); println(\">\"); }
        String joined = join(ref parts, \" | \");
        println((ref joined).as_str());
        String both = concat(\"left\", \"right\"); println((ref both).as_str());
        String owned = \"view\".to_string(); println((ref owned).as_str());
        show(is_digit(55) as int); show(is_letter(55) as int); show(is_letter(104) as int); show(is_space(32) as int);";
    let Some(text) = output("helpers", "import std::text;", "", body) else { return };
    assert_eq!(text, "1\n0\n0\n1\n0\n4\n-1\n1\n0\n[padded]\n[]\n4\n<a>\n<bb>\n<>\n<ccc>\na | bb |  | ccc\nleftright\nview\n1\n0\n1\n1\n");
}

#[test]
fn files() {
    let decls = "
        int! round_trip() {
            write_file(\"note.txt\", \"first line\\nsecond line\\n\")?;
            String text = read_file(\"note.txt\")?;
            print((ref text).as_str());
            return (ref text).len();
        }";
    let body = "
        show(file_exists(\"missing.txt\") as int);
        switch by round_trip() { ok size => { show(copy size); } error e => { show(-1); } }
        show(file_exists(\"note.txt\") as int);
        switch by read_file(\"missing.txt\") { ok text => { show(1); } error why => { show((why == Error::NotFound) as int + 10); } }";
    let Some(text) = output("files", "import std::fs;", decls, body) else { return };
    assert_eq!(text, "0\nfirst line\nsecond line\n23\n1\n11\n");
}

#[test]
fn command_line_and_exit() {
    let source = "import std::env; import std::process;
        int main() {
            List<String> words = args();
            print_int((ref words).len());
            for (int i in 1..(ref words).len()) { print(\" \"); print((ref words[i]).as_str()); }
            println(\"\");
            exit(7);
            println(\"never printed\");
            return 0;
        }";
    let Some((text, code)) = run_with("args", source, &["one", "two words"]) else { return };
    assert_eq!(text, "3 one two words\n");
    assert_eq!(code, 7);
}

#[test]
fn running_a_command() {
    let source = "import std::process; int main() { int code = run(\"exit 3\"); print_int(copy code); return 0; }";
    let Some((text, code)) = run_with("command", source, &[]) else { return };
    assert_eq!(code, 0);
    assert_eq!(text, "3");
}

#[test]
fn maps() {
    let decls = "
        type Res { int id; }
        extend Res with Drop { void drop(borrow self) { show(-self.id); } }
        void held() {
            mut Map<int, Res> owned = new Map<int, Res>();
            (borrow owned).insert(1, new Res(1)); (borrow owned).insert(2, new Res(2));
            (borrow owned).insert(1, new Res(3));
            show(copy owned[1].id);
        }";
    let body = "
        mut Map<int, int> squares = new Map<int, int>();
        show((ref squares).is_empty() as int); show((ref squares).contains(3) as int);
        for (int i in 0..100) { (borrow squares).insert(copy i, i * i); }
        show((ref squares).len()); show(copy squares[7]); show(copy squares[99]);
        show((ref squares).contains(50) as int); show((ref squares).contains(100) as int);
        (borrow squares).insert(7, -1);
        show(copy squares[7]); show((ref squares).len());
        squares[8] = 800; show(copy squares[8]);

        mut Map<String, int> ages = new Map<String, int>();
        (borrow ages).insert(new String(\"ada\"), 36); (borrow ages).insert(new String(\"bob\"), 41);
        (borrow ages).insert(new String(\"ada\"), 37);
        String who = new String(\"ada\");
        show(copy ages[who]); show((ref ages).len());
        show((ref ages).contains(new String(\"cy\")) as int);
        for (int i in 0..(ref ages).len()) { print((ref (ref ages).key_at(copy i)).as_str()); print(\"=\"); show(copy (ref ages).value_at(copy i)); }

        mut Map<str, List<int>> groups = new Map<str, List<int>>();
        (borrow groups).insert(\"even\", new List<int>()); (borrow groups).insert(\"odd\", new List<int>());
        for (int i in 0..6) { if i % 2 == 0 { (borrow groups[\"even\"]).push(copy i); } else { (borrow groups[\"odd\"]).push(copy i); } }
        show((ref groups[\"even\"]).len()); show(copy groups[\"odd\"][2]);
        held(); show(1000);";
    let Some(text) = output("maps", "import std::map;", decls, body) else { return };
    // `held`: replacing the value under key 1 releases the old one (1) at once; the map
    // releases what is left when it dies, the entry added last first (2, then 3).
    assert_eq!(text, "1\n0\n100\n49\n9801\n1\n0\n-1\n100\n800\n37\n2\n0\nada=37\nbob=41\n3\n5\n-1\n3\n-2\n-3\n1000\n");
}

#[test]
fn a_missing_key_stops_the_program() {
    let source = "import std::map; int main() { mut Map<int, int> m = new Map<int, int>(); (borrow m).insert(1, 1); println(\"before\"); int x = copy m[2]; println(\"after\"); return 0; }";
    let Some((text, code)) = run_with("missing_key", source, &[]) else { return };
    assert_eq!(text, "before\n");
    assert_eq!(code, 101);
}

#[test]
fn a_map_cannot_be_looped_over_directly() {
    let source = "import std::map; int main() { Map<int, int> m = new Map<int, int>(); for (int v in ref m) { } return 0; }";
    let (map, result) = driver::check_text("main.hkl", source);
    let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
    assert!(rendered[0].contains("a `for` loop needs a range, an array or a list"), "{rendered:#?}");
}

#[test]
fn a_key_type_needs_a_hash() {
    let source = "import std::map; type Point { int x; } int main() { Map<Point, int> m = new Map<Point, int>(); return 0; }";
    let (map, result) = driver::check_text("main.hkl", source);
    let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
    assert!(rendered.iter().any(|r| r.contains("needs `K` to implement `Hash`, but `Point` does not")), "{rendered:#?}");
}
