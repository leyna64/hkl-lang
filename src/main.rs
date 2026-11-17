use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use hklc::diag::Diag;
use hklc::{driver, lexer, parser};

const USAGE: &str = "usage:
  hklc lex <file.hkl>               print the tokens
  hklc parse <file.hkl>             print the syntax tree
  hklc check <file.hkl>             report syntax, name and type errors
  hklc emit-c <file.hkl>            print the generated C
  hklc build <file.hkl> [-o <exe>]  compile to a program (needs clang)
  hklc run <file.hkl>               compile and run";

fn report(diags: &[Diag], file: &str, source: &str) {
    for diag in diags {
        eprintln!("{}\n", diag.render(file, source));
    }
    let errors = diags.iter().filter(|d| !d.is_warning).count();
    if errors > 1 {
        eprintln!("{errors} errors");
    }
}

/// Checks the program and generates C. Prints every message.
fn compile(file: &str, user_source: &str) -> Option<(driver::Checked, String)> {
    let source = driver::with_prelude(user_source);
    let checked = match driver::check(&source) {
        Ok(checked) => checked,
        Err(diags) => {
            report(&diags, file, &source);
            return None;
        }
    };
    report(&checked.warnings, file, &source);
    match driver::emit_c(&checked) {
        Ok(c) => Some((checked, c)),
        Err(diags) => {
            report(&diags, file, &source);
            None
        }
    }
}

/// Writes the C files next to the program and compiles them with clang.
fn build(file: &str, user_source: &str, exe: &Path) -> bool {
    let Some((_, c)) = compile(file, user_source) else { return false };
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
    let status = Command::new("clang")
        .args(["-std=c11", "-O1", "-w", "-fno-builtin"])
        .arg(&c_path)
        .arg(&runtime_path)
        .arg("-o")
        .arg(exe)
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, file, rest) = match args.as_slice() {
        [command, file, rest @ ..] => (command.as_str(), file.as_str(), rest),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let source = match std::fs::read_to_string(file) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("cannot read {file}: {e}");
            return ExitCode::from(2);
        }
    };
    let exe_suffix = std::env::consts::EXE_SUFFIX;

    let ok = match (command, rest) {
        ("lex", []) => match lexer::lex(&source) {
            Ok(tokens) => {
                for token in tokens {
                    println!("{:?}\t{:?}", token.span, token.tok);
                }
                true
            }
            Err(diag) => {
                report(&[diag], file, &source);
                false
            }
        },
        ("parse", []) => match parser::parse(&source) {
            Ok(module) => {
                println!("{module:#?}");
                true
            }
            Err(diag) => {
                report(&[diag], file, &source);
                false
            }
        },
        ("check", []) => {
            let full = driver::with_prelude(&source);
            match driver::check(&full) {
                Ok(checked) => {
                    report(&checked.warnings, file, &full);
                    let own = checked.module.items.iter().filter(|i| (i.span.start as usize) < source.len()).count();
                    println!("{file}: ok, {own} declarations");
                    true
                }
                Err(diags) => {
                    report(&diags, file, &full);
                    false
                }
            }
        }
        ("emit-c", []) => match compile(file, &source) {
            Some((_, c)) => {
                println!("{c}");
                true
            }
            None => false,
        },
        ("build", []) => build(file, &source, &PathBuf::from(file).with_extension(exe_suffix.trim_start_matches('.'))),
        ("build", [flag, exe]) if flag == "-o" => build(file, &source, Path::new(exe)),
        ("run", []) => {
            let dir = std::env::temp_dir().join(format!("hklc-run-{}", std::process::id()));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("cannot create {}: {e}", dir.display());
                return ExitCode::from(2);
            }
            let exe = dir.join(format!("program{exe_suffix}"));
            let code = if build(file, &source, &exe) {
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
