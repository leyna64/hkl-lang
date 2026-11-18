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
