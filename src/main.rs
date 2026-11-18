use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use hklc::diag::Diag;
use hklc::codegen::Options;
use hklc::driver::{self, SourceMap};
use hklc::{lexer, parser};

const USAGE: &str = "usage:
  hklc lex <file.hkl>               print the tokens
  hklc parse <file.hkl>             print the syntax tree
  hklc check <file.hkl>             report syntax, name and type errors
  hklc emit-llvm <file.hkl>         print the generated LLVM IR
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

/// Checks the program and generates LLVM IR. Prints every message.
fn compile(file: &str, kind: Kind) -> Option<(String, driver::Link)> {
    let (map, result) = driver::check_files(Path::new(file));
    let checked = match result {
        Ok(checked) => checked,
        Err(diags) => {
            report(&diags, &map);
            return None;
        }
    };
    report(&checked.warnings, &map);
    let options = Options {
        opaque_pointers: driver::opaque_pointers(),
        release: kind == Kind::Release,
        debug: if kind == Kind::Debug { driver::debug_files(&map) } else { Vec::new() },
    };
    match driver::emit_llvm(&checked, options) {
        Ok(c) => Some((c, map.link.clone())),
        Err(diags) => {
            report(&diags, &map);
            None
        }
    }
}

/// Writes the generated code and the runtime next to the program and compiles them
/// with clang.
fn build(file: &str, exe: &Path, kind: Kind) -> bool {
    let Some((ir, link)) = compile(file, kind) else { return false };
    let dir = exe.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stem = exe.file_stem().map_or("program".into(), |s| s.to_string_lossy().into_owned());
    let ir_path = dir.join(format!("{stem}.ll"));
    let runtime_path = dir.join("hkl_runtime.c");
    for (path, text) in [(&ir_path, ir.as_str()), (&runtime_path, driver::RUNTIME_C)] {
        if let Err(e) = std::fs::write(path, text) {
            eprintln!("cannot write {}: {e}", path.display());
            return false;
        }
    }
    // `-fno-builtin`: the program may declare C functions like `malloc` with its own types.
    // A release build optimises harder; its code was generated without overflow checks.
    // A debug build is not optimised, so every line and variable is there to look at.
    let mode: &[&str] = match kind {
        Kind::Release => &["-O2"],
        Kind::Debug => &["-O0", "-g"],
        Kind::Plain => &["-O1"],
    };
    let status = driver::compiler()
        .args(["-std=c11", "-w", "-fno-builtin"])
        .args(mode)
        .arg(&ir_path)
        .arg(&runtime_path)
        // What `[link]` in `hkl.toml` asks for.
        .args(&link.sources)
        .args(link.search.iter().map(|dir| format!("-L{}", dir.display())))
        .args(link.libraries.iter().map(|library| format!("-l{library}")))
        .arg("-o")
        .arg(exe)
        // The math functions are a separate library everywhere but on Windows.
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
        .status();
    match status {
        Ok(status) if status.success() => true,
        Ok(_) => {
            eprintln!("clang could not compile the generated code in {}", ir_path.display());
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
            Some((text, SourceMap { files, ..Default::default() }))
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
        ("emit-llvm", []) => match compile(file, kind) {
            Some((ir, _)) => {
                println!("{ir}");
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
