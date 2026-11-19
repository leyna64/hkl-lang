//! The standard library: programs that import `std::...`, compiled and run.
//! Skipped when clang is not installed.

use std::path::PathBuf;
use std::process::Command;

use hklc::driver;

fn clang_available() -> bool {
    driver::compiler().arg("--version").output().is_ok_and(|o| o.status.success())
}

/// The program with the imports nearly every test needs, unless it has them already.
fn with_std(source: &str) -> String {
    let mut full = source.to_string();
    for module in ["io", "list", "string"] {
        let import = format!("import std::{module};");
        if !source.contains(&import) {
            full.push_str(&format!("
{import}"));
        }
    }
    full
}

/// Compiles and runs a program. Returns its output and exit code.
fn run_with(name: &str, source: &str, args: &[&str]) -> Option<(String, i32)> {
    if !clang_available() {
        eprintln!("clang not found: skipping {name}");
        return None;
    }
    let (map, result) = driver::check_text("main.hkl", &with_std(source));
    let render = |diags: Vec<hklc::diag::Diag>| diags.iter().map(|d| map.render(d)).collect::<Vec<_>>().join("\n\n");
    let checked = result.unwrap_or_else(|diags| panic!("{}", render(diags)));
    let c = driver::emit(&checked).unwrap_or_else(|diags| panic!("{}", render(diags)));

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("std").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let c_path = dir.join("program.ll");
    let exe = dir.join(format!("program{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&c_path, c).unwrap();
    let compiled = driver::compiler()
        .args(["-O1", "-w"])
        .arg(&c_path)
        .arg("-o")
        .arg(&exe)
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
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
    let (map, result) = driver::check_text("main.hkl", &with_std(source));
    let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
    assert!(rendered[0].contains("a `for` loop needs a range, an array, a list, or something with a `next` method"), "{rendered:#?}");
}

#[test]
fn a_key_type_needs_a_hash() {
    let source = "import std::map; type Point { int x; } int main() { Map<Point, int> m = new Map<Point, int>(); return 0; }";
    let (map, result) = driver::check_text("main.hkl", &with_std(source));
    let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
    assert!(rendered.iter().any(|r| r.contains("needs `K` to implement `Hash`, but `Point` does not")), "{rendered:#?}");
}

#[test]
fn ordering_and_sorting() {
    let decls = "
        type Version { int major; int minor; }
        extend Version with Ordered {
            bool less(ref self, ref Version other) {
                if self.major != other.major { return self.major < other.major; }
                return self.minor < other.minor;
            }
        }
        type Plain { int n; }";
    let body = "
        show((\"apple\" < \"banana\") as int); show((\"apple\" > \"banana\") as int); show((\"a\" <= \"a\") as int); show((\"ab\" >= \"abc\") as int);
        String first = new String(\"pear\"); String second = new String(\"plum\");
        show((first < second) as int); show((first >= second) as int);
        Version old = new Version(1, 9); Version new_one = new Version(2, 0);
        show((old < new_one) as int); show((old > new_one) as int); show((old <= old) as int);
        show(min(3, 8)); show(max(3, 8)); show(clamp(15, 0, 10)); show(clamp(-4, 0, 10));
        println(min(\"pear\", \"apple\"));
        Version newest = max(copy old, copy new_one); show(copy newest.major);

        mut List<int> numbers = new List<int>();
        for (int i in 0..10) { (borrow numbers).push((i * 7 + 3) % 10); }
        (borrow numbers).sort();
        for (int n in ref numbers) { print_int(copy n); } println(\"\");
        (borrow numbers).reverse();
        for (int n in ref numbers) { print_int(copy n); } println(\"\");

        mut List<String> words = new List<String>();
        (borrow words).push(new String(\"pear\")); (borrow words).push(new String(\"fig\")); (borrow words).push(new String(\"apple\")); (borrow words).push(new String(\"plum\"));
        (borrow words).sort();
        for (String word in ref words) { print((ref word).as_str()); print(\" \"); } println(\"\");

        mut List<Version> versions = new List<Version>();
        (borrow versions).push(new Version(2, 1)); (borrow versions).push(new Version(1, 5)); (borrow versions).push(new Version(2, 0));
        (borrow versions).sort();
        for (Version v in ref versions) { print_int(copy v.major); print(\".\"); print_int(copy v.minor); print(\" \"); } println(\"\");";
    let Some(text) = output("ordering", "import std::math;", decls, body) else { return };
    assert_eq!(text, "1\n0\n1\n0\n1\n0\n1\n0\n1\n3\n8\n10\n0\napple\n2\n0123456789\n9876543210\napple fig pear plum \n1.5 2.0 2.1 \n");
}

#[test]
fn a_type_without_an_order_cannot_be_compared_or_sorted() {
    let fails = |source: &str, text: &str| {
        let (map, result) = driver::check_text("main.hkl", &with_std(source));
        let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
        assert!(rendered.iter().any(|r| r.contains(text)), "expected {text:?} in {rendered:#?}");
    };
    fails("type Plain { int n; } int main() { Plain a = new Plain(1); bool b = a < a; return 0; }", "a `Plain` has no order: implement `Ordered` for it to use `<`");
    fails("type Plain { int n; } int main() { mut List<Plain> xs = new List<Plain>(); (borrow xs).sort(); return 0; }", "needs `T` to implement `Ordered`, but `Plain` does not");
    fails("bool f<T>(ref T a, ref T b) { return a < b; } int main() { return 0; }", "add the bound `T: Ordered`");
    fails("int main() { bool b = \"a\" < 1; return 0; }", "cannot be compared");
}

#[test]
fn list_essentials() {
    let decls = "
        type Res { int id; }
        extend Res with Drop { void drop(borrow self) { show(-self.id); } }
        int sum(ref int[] values) { mut int total = 0; for (int v in ref values) { total += v; } return total; }
        void line(ref List<int> xs) { for (int x in ref xs) { print_int(copy x); print(\" \"); } println(\"\"); }
        void owned() {
            mut List<Res> held = new List<Res>();
            (borrow held).push(new Res(1)); (borrow held).push(new Res(2)); (borrow held).push(new Res(3));
            Res taken = (borrow held).remove(1);
            show(copy taken.id); show((ref held).len());
            (borrow held).insert(0, new Res(4));
            (borrow held).swap(0, 2);
            show(copy held[0].id);
        }";
    let body = "
        mut List<int> xs = new List<int>();
        for (int i in 0..6) { (borrow xs).push(i * 10); }
        (borrow xs).insert(0, -1); (borrow xs).insert(4, 25); (borrow xs).insert((ref xs).len(), 99);
        line(ref xs);
        show((borrow xs).remove(0)); show((borrow xs).remove(3)); show((borrow xs).remove((ref xs).len() - 1));
        line(ref xs);
        (borrow xs).swap(0, 5); line(ref xs);
        show((ref xs).contains(30) as int); show((ref xs).contains(31) as int);
        show(sum((ref xs).as_slice())); show(sum(xs[1..4])); show(sum(xs[0..0]));
        int[] middle = xs[2..5];
        show((ref middle).len()); show(copy middle[0]);
        owned(); show(1000);";
    let Some(text) = output("list_essentials", "", decls, body) else { return };
    // `owned`: the list ends as [3, 1, 4] and is released last element first; the element
    // that was taken out (2) was declared after the list, so it is released before it.
    assert_eq!(text, "-1 0 10 20 25 30 40 50 99 \n-1\n25\n99\n0 10 20 30 40 50 \n50 10 20 30 40 0 \n1\n0\n150\n60\n0\n3\n20\n2\n2\n3\n-2\n-4\n-1\n-3\n1000\n");
}

#[test]
fn characters() {
    let body = "
        mut String text = new String(\"\");
        (borrow text).push_char('a'); (borrow text).push_char('\\u{e9}'); (borrow text).push_char('\\u{20ac}'); (borrow text).push_char('\\u{1f600}');
        show((ref text).len());
        List<char> letters = chars((ref text).as_str());
        show((ref letters).len());
        for (char c in ref letters) { show(c as int); }
        mut String again = new String(\"\");
        for (char c in ref letters) { (borrow again).push_char(copy c); }
        show((text == again) as int);
        println((ref to_upper(\"Hello, World 1\")).as_str()); println((ref to_lower(\"Hello, World 1\")).as_str());
        (borrow text).clear(); show((ref text).len());";
    let Some(text) = output("characters", "import std::text;", "", body) else { return };
    assert_eq!(text, "10\n4\n97\n233\n8364\n128512\n1\nHELLO, WORLD 1\nhello, world 1\n0\n");
}

#[test]
fn map_removal_and_keys() {
    let decls = "
        type Res { int id; }
        extend Res with Drop { void drop(borrow self) { show(-self.id); } }
        void owned() {
            mut Map<int, Res> held = new Map<int, Res>();
            (borrow held).insert(1, new Res(1)); (borrow held).insert(2, new Res(2)); (borrow held).insert(3, new Res(3));
            switch by (borrow held).remove(2) { some taken => { show(copy taken.id); } none => { show(0); } }
            show((ref held).len());
            switch by (borrow held).remove(9) { some taken => { show(copy taken.id); } none => { show(0); } }
        }";
    let body = "
        mut Map<int, int> squares = new Map<int, int>();
        for (int i in 0..20) { (borrow squares).insert(copy i, i * i); }
        for (int i in 0..20) { if i % 2 == 0 { (borrow squares).remove(copy i); } }
        show((ref squares).len()); show((ref squares).contains(4) as int); show(copy squares[5]); show(copy squares[19]);
        show(copy (ref squares).key_at(0));
        (borrow squares).insert(4, 16); show(copy squares[4]);
        (borrow squares).clear(); show((ref squares).len()); show((ref squares).contains(5) as int);
        (borrow squares).insert(7, 49); show(copy squares[7]);
        mut Map<char, bool> seen = new Map<char, bool>();
        (borrow seen).insert('x', true); show((ref seen).contains('x') as int); show((ref seen).contains('y') as int);
        mut Map<uint8, int> small = new Map<uint8, int>();
        (borrow small).insert(200, 1); show(copy small[200]);
        owned(); show(1000);";
    let Some(text) = output("map_removal", "import std::map;", decls, body) else { return };
    assert_eq!(text, "10\n0\n25\n361\n1\n16\n0\n0\n49\n1\n0\n1\n2\n-2\n2\n0\n-3\n-1\n1000\n");
}

#[test]
fn math_time_and_assert() {
    let body = "
        show(abs(-5)); show(abs(5)); show((abs_float(-2.5) * 2.0) as int);
        show(sqrt(144.0) as int); show(pow(2.0, 10.0) as int);
        show(floor(2.7) as int); show(ceil(2.1) as int); show(round(2.5) as int); show(floor(-2.5) as int);
        int before = now_ms(); show((before > 1600000000000) as int); show((cpu_ms() >= 0) as int);
        assert(1 + 1 == 2, \"arithmetic works\"); show(1);
        assert(1 + 1 == 3, \"arithmetic is broken\"); show(2);";
    let source = format!("import std::math; import std::time;\nvoid show(copy int value) {{ print_int(copy value); println(\"\"); }}\nint main() {{\n{body}\nreturn 0;\n}}\n");
    let Some((text, code)) = run_with("math", &source, &[]) else { return };
    assert_eq!(text, "5\n5\n5\n12\n1024\n2\n3\n3\n-3\n1\n1\n1\n");
    assert_eq!(code, 101);
}

#[test]
fn reading_lines() {
    let source = "import std::io; int main() {
        mut int count = 0;
        while true {
            switch by read_line() {
                some line => { count += 1; print_int(copy count); print(\": \"); println((ref line).as_str()); }
                none => { break; }
            }
        }
        eprintln(\"done\");
        return 0;
    }";
    // Build through `run_with`, then run again with something to read.
    let Some(_) = run_with("lines", source, &[]) else { return };
    let exe = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("std/lines").join(format!("program{}", std::env::consts::EXE_SUFFIX));
    let mut child = Command::new(&exe)
        .env("HKL_LEAK_CHECK", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(b"first\r\nsecond line\n\nlast").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"), "1: first\n2: second line\n3: \n4: last\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("done"));
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn formatting_text() {
    let source = "import std::io; import std::string; import std::text; import std::list;
        type Vec2 { int x; int y; }
        extend Vec2 with Show {
            void show(ref self, borrow String out) { (borrow out).push_str(ref format \"({self.x}, {self.y})\"); }
        }
        int main() {
            int a = 3; int8 small = -7; uint64 big = 18446744073709551615; float ratio = 2.5; float32 third = 0.5;
            String name = new String(\"hkl\");
            Vec2 point = new Vec2(1, 2);
            mut List<int> xs = new List<int>();
            (borrow xs).push(4);
            println(ref format \"a = {a}, a + 1 = {a + 1}, small = {small}, big = {big}\");
            println(ref format \"ratio = {ratio}, third = {third}, flag {a > 2}, char {'x'}, text {\"lit\"}\");
            println(ref format \"name: {name}, len {(ref name).len()}, first {xs[0]}, point {point}\");
            println(ref format \"braces {{}} and {{{a}}}\");
            println(ref format \"\");
            println(ref format \"{a}{a}\");
            String kept = format \"kept {a}\";
            println(ref kept);
            // A `String` is passed where a `str` is wanted.
            println(ref name);
            print_int((ref trim(ref kept)).len()); println(\"\");
            mut String numbers = new String(\"\");
            (borrow numbers).push_int(-9223372036854775807 - 1); (borrow numbers).push_str(\" \"); (borrow numbers).push_int(0);
            println(ref numbers);
            return 0;
        }";
    let Some((text, code)) = run_with("formatting", source, &[]) else { return };
    assert_eq!(code, 0);
    assert_eq!(
        text,
        "a = 3, a + 1 = 4, small = -7, big = 18446744073709551615\nratio = 2.5, third = 0.5, flag true, char x, text lit\nname: hkl, len 3, first 4, point (1, 2)\nbraces {} and {3}\n\n33\nkept 3\nhkl\n6\n-9223372036854775808 0\n"
    );
}

#[test]
fn formatting_is_checked() {
    let fails = |source: &str, text: &str| {
        let (map, result) = driver::check_text("main.hkl", source);
        let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
        assert!(rendered.iter().any(|r| r.contains(text)), "expected {text:?} in {rendered:#?}");
    };
    fails("import std::io; int main() { int a = 1; println(ref format \"{a}\"); return 0; }", "`format` makes a `String`: add `import std::string;`");
    fails("import std::string; type P { int x; } int main() { P p = new P(1); String s = format \"{p}\"; return 0; }", "`show`");
    fails("import std::string; int main() { String s = format \"{missing}\"; return 0; }", "cannot find `missing`");
    fails("import std::string; int main() { String s = format \"a } b\"; return 0; }", "a `}` in a `format` text is written `}}`");
    fails("import std::string; int main() { String s = format \"a { b\"; return 0; }", "this `{` is never closed");
    fails("import std::string; int main() { String s = format \"a {} b\"; return 0; }", "there is nothing between `{` and `}`");
    fails("import std::string; int main() { String s = format \"{1 2}\"; return 0; }", "expected `}`");
    fails("import std::string; int main() { String s = format 5; return 0; }", "a text after `format`");
    // The error is where the value is written, inside the text.
    fails("import std::string;\nint main() {\n    String s = format \"abc {missing}\";\n    return 0;\n}\n", "main.hkl:3:29");
    // A `str` is still not a `String`.
    fails("import std::string; void f(ref String s) { } int main() { f(\"x\"); return 0; }", "expected `ref String`");
}

#[test]
fn a_map_is_walked_through_its_entries() {
    let source = "import std::io; import std::map; import std::string;
        int main() {
            mut Map<int, String> names = new Map<int, String>();
            (borrow names).insert(3, new String(\"three\"));
            (borrow names).insert(1, new String(\"one\"));
            (borrow names).insert(2, new String(\"two\"));
            (borrow names).remove(1);
            mut int sum = 0;
            for (Entry<int, String> entry in (ref names).entries()) {
                println(ref format \"{entry.key} is {entry.value}\");
                sum += entry.key;
            }
            print_int(copy sum); println(\"\");
            return 0;
        }";
    let Some((text, code)) = run_with("map_entries", source, &[]) else { return };
    assert_eq!(code, 0);
    assert_eq!(text, "3 is three\n2 is two\n5\n");
}

#[test]
fn main_takes_the_arguments() {
    let source = "import std::io; import std::string;
        int main(copy str[] args) {
            for (str arg in ref args[1..(ref args).len()]) { println(ref arg); }
            return (ref args).len();
        }";
    let Some((text, code)) = run_with("main_args", source, &["one", "two words"]) else { return };
    assert_eq!(text, "one\ntwo words\n");
    assert_eq!(code, 3);
    // By reference works too; anything else is refused.
    let by_ref = "import std::io; void main(ref str[] args) { println(ref args[1]); }";
    let Some((text, _)) = run_with("main_args_ref", by_ref, &["x"]) else { return };
    assert_eq!(text, "x\n");
    let (_, result) = driver::check_text("main.hkl", "int main(copy int n) { return n; }");
    let diags = driver::emit(&result.unwrap()).expect_err("expected the code generator to refuse this");
    assert!(diags[0].msg.contains("the arguments of the program as `copy str[] args`"), "{diags:#?}");
}

#[test]
fn output_is_buffered_and_keeps_its_order() {
    // More than the buffer holds, and the error output in between.
    let source = "import std::io; import std::string;
        int main() {
            for (int i in 0..3000) { println(ref format \"line {i}\"); }
            eprintln(\"note\");
            print(\"end\");
            return 0;
        }";
    let Some((text, code)) = run_with("output_buffer", source, &[]) else { return };
    assert_eq!(code, 0);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3001, "{}", &text[..text.len().min(200)]);
    assert_eq!((lines[0], lines[1234], lines[2999], lines[3000]), ("line 0", "line 1234", "line 2999", "end"));
}

#[test]
fn loops_over_a_next_method() {
    let source = "import std::io; import std::string; import std::list;
        type Countdown { int left; }
        extend Countdown {
            public int? next(borrow self) {
                if self.left == 0 { return none; }
                self.left -= 1;
                return self.left + 1;
            }
        }
        type Words { String text; int at; }
        extend Words {
            public String? next(borrow self) {
                str all = (ref self.text).as_str();
                int size = (ref all).len();
                while self.at < size && (ref all).byte(copy self.at) == 32 { self.at += 1; }
                if self.at >= size { return none; }
                int start = copy self.at;
                while self.at < size && (ref all).byte(copy self.at) != 32 { self.at += 1; }
                return new String(ref all[start..self.at]);
            }
        }
        type Evens<T> { List<T> items; int at; }
        extend<T> Evens<T> {
            public T? next(borrow self) {
                if self.at >= (ref self.items).len() { return none; }
                self.at += 2;
                return copy self.items[self.at - 2];
            }
        }
        int main() {
            mut Countdown c = new Countdown(3);
            for (int n in borrow c) { print_int(copy n); print(\" \"); }
            println(\"\");
            // The loop is over, so the countdown can be used again; it is used up.
            for (int n in borrow c) { print_int(copy n); }
            mut List<String> kept = new List<String>();
            for (String word in new Words(new String(\"  the quick  brown fox \"), 0)) {
                if (ref word).len() == 3 { (borrow kept).push(move word); } else { println(ref word); }
            }
            println(ref format \"{(ref kept).len()} kept, first {kept[0]}\");
            mut Words more = new Words(new String(\"a b c d\"), 0);
            for (String word in borrow more) {
                if (ref word).as_str() == \"b\" { continue; }
                if (ref word).as_str() == \"d\" { break; }
                print(ref word);
            }
            println(\"\");
            mut List<int> numbers = new List<int>();
            for (int i in 0..5) { (borrow numbers).push(i * 10); }
            for (int n in new Evens<int>(move numbers, 0)) { print_int(copy n); print(\" \"); }
            println(\"\");
            return 0;
        }";
    let Some((text, code)) = run_with("next_loops", source, &[]) else { return };
    assert_eq!(code, 0);
    assert_eq!(text, "3 2 1 \nquick\nbrown\n2 kept, first the\nac\n0 20 40 \n");
}

#[test]
fn loops_over_next_are_checked() {
    let fails = |source: &str, text: &str| {
        let (map, result) = driver::check_text("main.hkl", source);
        let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
        assert!(rendered.iter().any(|r| r.contains(text)), "expected {text:?} in {rendered:#?}");
    };
    let countdown = "type Countdown { int left; } extend Countdown { public int? next(borrow self) { if self.left == 0 { return none; } self.left -= 1; return self.left + 1; } }";
    fails(&format!("{countdown} int main() {{ Countdown c = new Countdown(3); for (int n in ref c) {{ }} return 0; }}"), "write `borrow` instead of `ref`");
    fails(&format!("{countdown} int main() {{ mut Countdown c = new Countdown(3); for (bool n in borrow c) {{ }} return 0; }}"), "expected `bool`, found `int`");
    fails(
        &format!("{countdown} int main() {{ mut Countdown c = new Countdown(3); for (int n in borrow c) {{ c.left = 9; }} return 0; }}"),
        "`c` cannot be changed here",
    );
    fails("type Plain { int x; } int main() { Plain p = new Plain(1); for (int n in ref p) { } return 0; }", "or something with a `next` method, found `Plain`");
    fails(
        "type Odd { int x; } extend Odd { public int next(borrow self) { return 1; } } int main() { mut Odd o = new Odd(1); for (int n in borrow o) { } return 0; }",
        "or something with a `next` method, found `Odd`",
    );
}

#[test]
fn auto_writes_methods_from_the_fields() {
    let source = "import std::io; import std::string; import std::list;
        type Vec2 { int x; int y; }
        extend Vec2 with Show auto;
        type Player { String name; int hp; Vec2 at; bool alive; }
        extend Player with Show auto;
        enum Shape { int Circle, (int, int) Rect, Empty }
        extend Shape with Show auto;
        type Pair<A, B> { A first; B second; }
        extend<A: Show, B: Show> Pair<A, B> with Show auto;
        type Nothing { }
        extend Nothing with Show auto;

        interface Weight {
            int weight(ref self);
            int doubled(ref self) { return (ref self).weight() * 2; }
            auto int weight(ref self) {
                mut int total = 0;
                for part in self { total += (ref part.value).weight(); }
                return total;
            }
        }
        extend int with Weight { int weight(ref self) { return 1; } }
        extend bool with Weight { int weight(ref self) { return 1; } }
        extend String with Weight { int weight(ref self) { return (ref self).len(); } }
        extend Vec2 with Weight auto;
        extend Player with Weight auto;
        extend Shape with Weight auto;

        // The names of the fields, as texts.
        interface Described {
            void names(ref self, borrow List<str> out);
            auto void names(ref self, borrow List<str> out) {
                (borrow out).push(type_name);
                for field in self { (borrow out).push(field.name); }
            }
        }
        extend Player with Described auto;

        int main() {
            Player p = new Player(new String(\"Ann\"), 10, new Vec2(3, 4), true);
            println(ref format \"{p}\");
            println(ref format \"{Shape::Circle(3)} {Shape::Rect(2, 5)} {Shape::Empty}\");
            println(ref format \"{new Pair<int, bool>(1, false)} {new Nothing()}\");
            println(ref format \"{(ref p).weight()} {(ref p).doubled()} {(ref Shape::Rect(2, 5)).weight()} {(ref Shape::Empty).weight()}\");
            mut List<str> names = new List<str>();
            (ref p).names(borrow names);
            for (str name in ref names) { print(ref name); print(\" \"); }
            println(\"\");
            return 0;
        }";
    let Some((text, code)) = run_with("auto_fields", source, &[]) else { return };
    assert_eq!(code, 0);
    assert_eq!(
        text,
        "Player { name: Ann hp: 10 at: Vec2 { x: 3 y: 4 } alive: true }\nShape::Circle { 0: 3 } Shape::Rect { 0: 2 1: 5 } Shape::Empty { }\nPair { first: 1 second: false } Nothing { }\n7 14 2 0\nPlayer name hp at alive \n"
    );
}

#[test]
fn auto_methods_are_checked() {
    let fails = |source: &str, text: &str| {
        let (map, result) = driver::check_text("main.hkl", source);
        let rendered: Vec<String> = result.err().expect("expected an error").iter().map(|d| map.render(d)).collect();
        assert!(rendered.iter().any(|r| r.contains(text)), "expected {text:?} in {rendered:#?}");
    };
    let weight = "interface Weight { int weight(ref self); auto int weight(ref self) { mut int total = 0; for part in self { total += (ref part.value).weight(); } return total; } } extend int with Weight { int weight(ref self) { return 1; } }";
    // A field that cannot do what the method asks of it is named where `auto` is written.
    fails(
        &format!("{weight}\ntype Tag {{ bool on; }}\nextend Tag with Weight auto;\nint main() {{ return 0; }}"),
        "main.hkl:3:1",
    );
    fails(&format!("{weight} type Tag {{ bool on; }} extend Tag with Weight auto; int main() {{ return 0; }}"), "`weight`");
    // The loop belongs to `auto` methods.
    fails("type T { int a; } extend T { int f(ref self) { for field in self { } return 0; } } int main() { return 0; }", "it belongs in an `auto` method of an interface");
    fails(
        "interface I { int f(ref self); auto int f(ref self) { for a in self { for b in self { } } return 0; } } int main() { return 0; }",
        "a loop over the fields cannot be inside another one",
    );
    fails(
        "interface I { int f(ref self); auto int f(ref self) { for a in self { int n = a.size; } return 0; } } type T { int x; } extend T with I auto; int main() { return 0; }",
        "a field has a `name` and a `value`, but no `size`",
    );
    fails("interface I { int f(ref self); auto int g(ref self) { return 0; } } int main() { return 0; }", "`I` has no method `g` that this could be the `auto` version of");
    fails(
        "interface I { int f(ref self); int g(ref self); auto int f(ref self) { return 0; } } type T { int x; } extend T with I auto; int main() { return 0; }",
        "it has no `auto` version of it",
    );
    fails("interface I { int f(ref self); auto int f(ref self) { return 0; } } extend int with I auto; int main() { return 0; }", "can only be written out for a `type` or an `enum`");
    fails("interface I { int f(ref self); auto int f(ref self); } int main() { return 0; }", "a function needs a body here");
    fails("int main() { for field in other { } return 0; }", "the fields of a value are walked with `for field in self { ... }`");
}
