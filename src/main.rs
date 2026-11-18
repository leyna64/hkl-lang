use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use hklc::diag::Diag;
use hklc::driver::{self, SourceMap};
use hklc::{lexer, parser};

const USAGE: &str = "usage:
  hklc lex <file.hkl>               print the tokens
  hklc parse <file.hkl>             print the syntax tree
  hklc check <file.hkl>             report syntax, name and type errors
  hklc emit-c <file.hkl>            print the generated C
  hklc build <file.hkl> [-o <exe>]  compile to a program (needs clang)
  hklc run <file.hkl>               compile and run

`build` and `run` take `--release` to leave out the overflow checks, or `--debug`
to build for a debugger: it then steps through the hkl source.";

fn report(diags: &[Diag], map: &SourceMap) {
    for diag in diags {
        eprintln!("{}\n", map.render(diag));
    }
    let errors = diags.iter().filter(|d| !d.is_warning).count();
    if errors > 1 {
        eprintln!("{errors} errors");
    }
}

/// Loads and checks the program with everything it imports. Prints every message.
fn check(file: &str) -> Option<driver::Checked> {
    let (map, result) = driver::check_files(Path::new(file));
    match result {
        Ok(checked) => {
            report(&checked.warnings, &map);
            Some(checked)
        }
        Err(diags) => {
            report(&diags, &map);
            None
        }
    }
}

/// Checks the program and generates C. Prints every message.
fn compile(file: &str, debug: bool) -> Option<String> {
    let (map, result) = driver::check_files(Path::new(file));
    let checked = match result {
        Ok(checked) => checked,
        Err(diags) => {
            report(&diags, &map);
            return None;
        }
    };
    report(&checked.warnings, &map);
    let generated = if debug { driver::emit_c_debug(&checked, &map) } else { driver::emit_c(&checked) };
    match generated {
        Ok(c) => Some(c),
        Err(diags) => {
            report(&diags, &map);
            None
        }
    }
}

/// Writes the C files next to the program and compiles them with clang.
fn build(file: &str, exe: &Path, kind: Kind) -> bool {
    let Some(c) = compile(file, kind == Kind::Debug) else { return false };
    let dir = exe.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stem = exe.file_stem().map_or("program".into(), |s| s.to_string_lossy().into_owned());
    let c_path = dir.join(format!("{stem}.c"));
    let runtime_path = dir.join("hkl_runtime.c");
    for (path, text) in [(&c_path, c.as_str()), (&runtime_path, driver::RUNTIME_C)] {
        if let Err(e) = std::fs::write(path, text) {
            eprintln!("cannot write {}: {e}", path.display());
            return false;
        }
    }
    // `-fno-builtin`: the program may declare C functions like `malloc` with its own types.
    // A release build leaves out the overflow checks and optimises harder.
    // A debug build is not optimised, so every line and variable is there to look at.
    let mode: &[&str] = match kind {
        Kind::Release => &["-O2", "-DHKL_RELEASE"],
        Kind::Debug => &["-O0", "-g"],
        Kind::Plain => &["-O1"],
    };
    let status = Command::new("clang")
        .args(["-std=c11", "-w", "-fno-builtin"])
        .args(mode)
        .arg(&c_path)
        .arg(&runtime_path)
        .arg("-o")
        .arg(exe)
        // The math functions are a separate library everywhere but on Windows.
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
        .status();
    match status {
        Ok(status) if status.success() => true,
        Ok(_) => {
            eprintln!("clang could not compile the generated C in {}", c_path.display());
            false
        }
        Err(e) => {
            eprintln!("cannot run clang: {e}");
            false
        }
    }
}

/// How a program is built.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Release,
    Debug,
}

/// Reads one file for the commands that work on a single file.
fn read(file: &str) -> Option<(String, SourceMap)> {
    match std::fs::read_to_string(file) {
        Ok(text) => {
            let files = vec![driver::SourceFile { name: file.to_string(), start: 0, text: text.clone() }];
            Some((text, SourceMap { files }))
        }
        Err(e) => {
            eprintln!("cannot read {file}: {e}");
            None
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let kind = if flag("--debug") {
        Kind::Debug
    } else if flag("--release") {
        Kind::Release
    } else {
        Kind::Plain
    };
    let args: Vec<String> = args.into_iter().filter(|a| a != "--release" && a != "--debug").collect();
    let (command, file, rest) = match args.as_slice() {
        [command, file, rest @ ..] => (command.as_str(), file.as_str(), rest),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let exe_suffix = std::env::consts::EXE_SUFFIX;

    let ok = match (command, rest) {
        ("lex", []) => {
            let Some((source, map)) = read(file) else { return ExitCode::from(2) };
            match lexer::lex(&source) {
                Ok(tokens) => {
                    for token in tokens {
                        println!("{:?}\t{:?}", token.span, token.tok);
                    }
                    true
                }
                Err(diag) => {
                    report(&[diag], &map);
                    false
                }
            }
        }
        ("parse", []) => {
            let Some((source, map)) = read(file) else { return ExitCode::from(2) };
            match parser::parse(&source) {
                Ok(module) => {
                    println!("{module:#?}");
                    true
                }
                Err(diag) => {
                    report(&[diag], &map);
                    false
                }
            }
        }
        ("check", []) => match check(file) {
            Some(checked) => {
                let second_file = checked.module.file_starts.get(1).copied().unwrap_or(u32::MAX);
                let own = checked.module.items.iter().filter(|i| i.span.start < second_file).count();
                println!("{file}: ok, {own} declarations");
                true
            }
            None => false,
        },
        ("emit-c", []) => match compile(file, kind == Kind::Debug) {
            Some(c) => {
                println!("{c}");
                true
            }
            None => false,
        },
        ("build", []) => build(file, &PathBuf::from(file).with_extension(exe_suffix.trim_start_matches('.')), kind),
        ("build", [flag, exe]) if flag == "-o" => build(file, Path::new(exe), kind),
        ("run", []) => {
            let dir = std::env::temp_dir().join(format!("hklc-run-{}", std::process::id()));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("cannot create {}: {e}", dir.display());
                return ExitCode::from(2);
            }
            let exe = dir.join(format!("program{exe_suffix}"));
            let code = if build(file, &exe, kind) {
                match Command::new(&exe).status() {
                    Ok(status) => status.code().unwrap_or(1),
                    Err(e) => {
                        eprintln!("cannot run {}: {e}", exe.display());
                        1
                    }
                }
            } else {
                1
            };
            let _ = std::fs::remove_dir_all(&dir);
            return ExitCode::from(code.clamp(0, 255) as u8);
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
