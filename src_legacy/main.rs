use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use hklc::diag::Diag;
use hklc::codegen::Options;
use hklc::driver::{self, SourceMap};
use hklc::dump::hex_bytes;
use hklc::token::{FormatPiece, Tok, Token};
use hklc::{lexer, parser};

const USAGE: &str = "usage:
  hklc lex <file.hkl>               print the tokens
  hklc tokens <file.hkl>            print the tokens, one per line, in a fixed form
  hklc tree <file.hkl>              print the syntax tree of one file in a fixed form
  hklc linked <file.hkl>            print the tree of a program with all its modules put together
  hklc resolved <file.hkl>          print what name resolution says about a program
  hklc expanded <file.hkl>          print the tree with constants, aliases, `format` and `auto` put in
  hklc typed <file.hkl>             print what the type checker says about a program
  hklc borrowed <file.hkl>          print what the borrow checker says about a program
  hklc ir <file.hkl>                print the LLVM IR of a program in a fixed form
  hklc parse <file.hkl>             print the syntax tree
  hklc check <file.hkl>             report syntax, name and type errors
  hklc emit-llvm <file.hkl>         print the generated LLVM IR
  hklc build <file.hkl> [-o <exe>]  compile to a program (needs clang)
  hklc run <file.hkl>               compile and run

`build` and `run` take `--release` to leave out the overflow checks, or `--debug`
to build for a debugger: it then steps through the hkl source.

`--shared-libc` (Windows) uses the C library that is installed on the machine instead
of putting a copy of it into the program: about 10 KB instead of 110 KB, but the
program then needs the Visual C++ runtime to be installed where it runs.

`build --keep-llvm` leaves the generated LLVM IR next to the program, as `<name>.ll`.";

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
        everything: false,
    };
    match driver::emit_llvm(&checked, options) {
        Ok(c) => Some((c, map.link.clone())),
        Err(diags) => {
            report(&diags, &map);
            None
        }
    }
}

/// Compiles the generated code with clang. The program is linked with the C library
/// and nothing else. The generated code is an in-between step: it is put where
/// temporary files go and removed again, unless `keep` asks for it next to the program.
fn build(file: &str, exe: &Path, kind: Kind, shared_libc: bool, keep: bool) -> bool {
    let Some((ir, link)) = compile(file, kind) else { return false };
    let dir = exe.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let stem = exe.file_stem().map_or("program".into(), |s| s.to_string_lossy().into_owned());
    let ir_path = if keep { dir.join(format!("{stem}.ll")) } else { std::env::temp_dir().join(format!("hklc-{}-{stem}.ll", std::process::id())) };
    if let Err(e) = std::fs::write(&ir_path, &ir) {
        eprintln!("cannot write {}: {e}", ir_path.display());
        return false;
    }
    // A release build optimises harder; its code was generated without overflow checks.
    // A debug build is not optimised, so every line and variable is there to look at.
    let mode: &[&str] = match kind {
        Kind::Release => &["-O2"],
        Kind::Debug => &["-O0", "-g"],
        Kind::Plain => &["-O1"],
    };
    let status = driver::compiler()
        .arg("-w")
        .args(mode)
        .arg(&ir_path)
        // What `[link]` in `hkl.toml` asks for.
        .args(&link.sources)
        .args(link.search.iter().map(|dir| format!("-L{}", dir.display())))
        .args(link.libraries.iter().map(|library| format!("-l{library}")))
        .args(if shared_libc { SHARED_LIBC } else { &[] })
        .arg("-o")
        .arg(exe)
        // The math functions are a separate library everywhere but on Windows.
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
        .status();
    let built = matches!(&status, Ok(status) if status.success());
    // Kept after a failure too: it is what the message is about.
    if !keep && built {
        let _ = std::fs::remove_file(&ir_path);
    }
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

/// What tells Microsoft's linker to use the C library of the machine instead of
/// putting a copy into the program. Elsewhere the C library is shared already.
const SHARED_LIBC: &[&str] = if cfg!(windows) {
    &[
        "-Xlinker",
        "/NODEFAULTLIB:libcmt",
        "-Xlinker",
        "/NODEFAULTLIB:libucrt",
        "-Xlinker",
        "/NODEFAULTLIB:libvcruntime",
        "-Xlinker",
        "/DEFAULTLIB:msvcrt",
        "-Xlinker",
        "/DEFAULTLIB:ucrt",
        "-Xlinker",
        "/DEFAULTLIB:vcruntime",
        // `snprintf` and its relatives are only in here when the library is shared.
        "-Xlinker",
        "/DEFAULTLIB:legacy_stdio_definitions",
    ]
} else {
    &[]
};

/// Writes one line per token: where it is, what kind it is, and its text or value. The
/// compiler written in hkl prints the same, which is how the two are kept in step.
fn dump_tokens(tokens: &[Token], src: &str, indent: &str, out: &mut String) {
    for token in tokens {
        let text = src.get(token.span.start as usize..token.span.end as usize).unwrap_or("");
        out.push_str(&format!("{indent}{}..{} ", token.span.start, token.span.end));
        match &token.tok {
            Tok::Ident(_) => out.push_str(&format!("ident {text}")),
            Tok::TypeIdent(_) => out.push_str(&format!("type {text}")),
            Tok::Kw(_) => out.push_str(&format!("kw {text}")),
            Tok::Prim(_) => out.push_str(&format!("prim {text}")),
            Tok::Int(value) => out.push_str(&format!("int {value}")),
            Tok::Float(value) => out.push_str(&format!("float {:016x}", value.to_bits())),
            Tok::Str(value) => out.push_str(&format!("str {}", hex_bytes(value))),
            Tok::FormatStr(pieces) => {
                out.push_str(&format!("format {}\n", pieces.len()));
                for piece in pieces {
                    match piece {
                        FormatPiece::Text(value) => out.push_str(&format!("{indent}  text {}\n", hex_bytes(value))),
                        FormatPiece::Code(inside) => {
                            out.push_str(&format!("{indent}  code {}\n", inside.len()));
                            dump_tokens(inside, src, &format!("{indent}    "), out);
                        }
                    }
                }
                continue;
            }
            Tok::Char(value) => out.push_str(&format!("char {}", *value as u32)),
            Tok::Eof => out.push_str("eof"),
            _ => out.push_str(&format!("punct {text}")),
        }
        out.push('\n');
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
    // Only clang's own linker setup on Windows knows these libraries by these names.
    let shared_libc = flag("--shared-libc") && std::env::var("HKL_CC").is_err();
    let keep = flag("--keep-llvm");
    let args: Vec<String> = args.into_iter().filter(|a| !["--release", "--debug", "--shared-libc", "--keep-llvm"].contains(&a.as_str())).collect();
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
        ("tokens", []) => {
            let Some((source, _)) = read(file) else { return ExitCode::from(2) };
            let mut out = String::new();
            match lexer::lex_in(&source, 0, Path::new(file).parent()) {
                Ok(tokens) => dump_tokens(&tokens, &source, "", &mut out),
                Err(diag) => out.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg)),
            }
            print!("{out}");
            true
        }
        ("linked", []) => {
            let (map, result) = driver::link_files(Path::new(file));
            let files: Vec<(String, u32)> = map.files.iter().map(|f| (f.name.clone(), f.start)).collect();
            print!("{}", hklc::dump::linked(&files, &result));
            true
        }
        ("resolved", []) => {
            let (_, result) = driver::link_files(Path::new(file));
            let mut out = String::new();
            match result {
                Ok(module) => {
                    let (diags, modes) = hklc::resolve::resolve_modes(&module);
                    for diag in &diags {
                        let kind = if diag.is_warning { "warning" } else { "error" };
                        out.push_str(&format!("{kind} {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                    }
                    let mut modes: Vec<_> = modes.into_iter().collect();
                    modes.sort_by_key(|(span, _)| (span.start, span.end));
                    for (span, mode) in modes {
                        let word = match mode {
                            hklc::ast::Mode::Copy => "copy",
                            hklc::ast::Mode::Deep => "deep",
                            hklc::ast::Mode::Ref => "ref",
                            hklc::ast::Mode::Borrow => "borrow",
                            hklc::ast::Mode::Move => "move",
                        };
                        out.push_str(&format!("mode {}..{} {word}\n", span.start, span.end));
                    }
                }
                Err(diags) => {
                    for diag in &diags {
                        out.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                    }
                }
            }
            print!("{out}");
            true
        }
        ("expanded", []) => {
            let (_, result) = driver::link_files(Path::new(file));
            let mut out = String::new();
            match result {
                Ok(mut module) => {
                    let (diags, _) = hklc::resolve::resolve_modes(&module);
                    if diags.iter().any(|d| !d.is_warning) {
                        for diag in diags.iter().filter(|d| !d.is_warning) {
                            out.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                        }
                    } else {
                        let diags = hklc::expand::expand(&mut module);
                        out.push_str(&hklc::dump::tree(&module, &diags));
                        for piece in &module.written {
                            out.push_str(&format!("written {}..{} {}\n", piece.span.start, piece.span.end, piece.what));
                        }
                    }
                }
                Err(diags) => {
                    for diag in &diags {
                        out.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                    }
                }
            }
            print!("{out}");
            true
        }
        ("borrowed", []) => {
            let (_, result) = driver::link_files(Path::new(file));
            let say = |diags: &[hklc::diag::Diag]| {
                let mut text = String::new();
                for diag in diags.iter().filter(|d| !d.is_warning) {
                    text.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                }
                text
            };
            let out = match result {
                Ok(mut module) => {
                    let (diags, modes) = hklc::resolve::resolve_modes(&module);
                    let mut wrong = say(&diags);
                    if wrong.is_empty() {
                        wrong = say(&hklc::expand::expand(&mut module));
                    }
                    if wrong.is_empty() {
                        let (mut diags, info) = hklc::typeck::check_types(&module, &modes);
                        if diags.is_empty() {
                            diags = hklc::borrowck::check(&module, &info, &modes);
                        }
                        hklc::expand::relocate(&module, &mut diags);
                        diags.sort_by_key(|d| d.span.start);
                        wrong = say(&diags);
                    }
                    wrong
                }
                Err(diags) => say(&diags),
            };
            print!("{out}");
            true
        }
        ("ir" | "ir-all" | "ir-typed" | "ir-release" | "ir-debug", []) => {
            let (map, result) = driver::link_files(Path::new(file));
            let say = |diags: &[hklc::diag::Diag]| {
                let mut text = String::new();
                for diag in diags.iter().filter(|d| !d.is_warning) {
                    text.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                }
                text
            };
            let out = match result {
                Ok(mut module) => {
                    let (diags, modes) = hklc::resolve::resolve_modes(&module);
                    let mut wrong = say(&diags);
                    if wrong.is_empty() {
                        wrong = say(&hklc::expand::expand(&mut module));
                    }
                    if wrong.is_empty() {
                        let (mut diags, info) = hklc::typeck::check_types(&module, &modes);
                        if diags.is_empty() {
                            diags = hklc::borrowck::check(&module, &info, &modes);
                        }
                        let mut text = String::new();
                        if diags.is_empty() {
                            // The same on every machine: nothing here asks the clang that is installed.
                            let mut options = hklc::codegen::Options { opaque_pointers: true, release: false, debug: Vec::new(), everything: false };
                            match command {
                                "ir-all" => options.everything = true,
                                "ir-typed" => options.opaque_pointers = false,
                                "ir-release" => options.release = true,
                                "ir-debug" => {
                                    for file in &map.files {
                                        let mut line_starts = vec![file.start];
                                        line_starts.extend(file.text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| file.start + i as u32 + 1));
                                        options.debug.push(hklc::codegen::DebugFile { start: file.start, path: file.name.replace('\\', "/"), line_starts });
                                    }
                                }
                                _ => {}
                            }
                            match hklc::codegen::generate_with(&module, &info, &modes, options) {
                                Ok(ir) => text = ir,
                                Err(found) => diags = found,
                            }
                        }
                        hklc::expand::relocate(&module, &mut diags);
                        diags.sort_by_key(|d| d.span.start);
                        wrong = say(&diags) + &text;
                    }
                    wrong
                }
                Err(diags) => say(&diags),
            };
            print!("{out}");
            true
        }
        ("typed", []) => {
            let (_, result) = driver::link_files(Path::new(file));
            let mut out = String::new();
            let say = |diags: &[hklc::diag::Diag]| {
                let mut text = String::new();
                for diag in diags.iter().filter(|d| !d.is_warning) {
                    text.push_str(&format!("error {}..{} {}\n", diag.span.start, diag.span.end, diag.msg));
                }
                text
            };
            match result {
                Ok(mut module) => {
                    let (diags, modes) = hklc::resolve::resolve_modes(&module);
                    let mut wrong = say(&diags);
                    if wrong.is_empty() {
                        wrong = say(&hklc::expand::expand(&mut module));
                    }
                    if !wrong.is_empty() {
                        out.push_str(&wrong);
                    } else {
                        let (mut diags, info) = hklc::typeck::check_types(&module, &modes);
                        hklc::expand::relocate(&module, &mut diags);
                        diags.sort_by_key(|d| d.span.start);
                        out.push_str(&say(&diags));
                        let mut lines: Vec<(u32, u32, u8, String)> = Vec::new();
                        for (span, ty) in &info.types {
                            lines.push((span.start, span.end, 0, format!("type {}..{} {ty}", span.start, span.end)));
                        }
                        for (span, map) in &info.call_maps {
                            let mut bound: Vec<String> = map.iter().map(|(name, ty)| format!("{name}={ty}")).collect();
                            bound.sort();
                            lines.push((span.start, span.end, 1, format!("call {}..{} {}", span.start, span.end, bound.join(" "))));
                        }
                        for span in &info.copy_moves {
                            lines.push((span.start, span.end, 2, format!("copy {}..{}", span.start, span.end)));
                        }
                        for span in &info.iterations {
                            lines.push((span.start, span.end, 3, format!("iter {}..{}", span.start, span.end)));
                        }
                        for (span, naming) in &info.switches {
                            let how = match naming {
                                hklc::typeck::Naming::View => "view",
                                hklc::typeck::Naming::Change => "change",
                                hklc::typeck::Naming::Own => "own",
                            };
                            lines.push((span.start, span.end, 4, format!("switch {}..{} {how}", span.start, span.end)));
                        }
                        lines.sort();
                        for (_, _, _, line) in lines {
                            out.push_str(&line);
                            out.push('\n');
                        }
                    }
                }
                Err(diags) => out.push_str(&say(&diags)),
            }
            print!("{out}");
            true
        }
        ("tree", []) => {
            let Some((source, _)) = read(file) else { return ExitCode::from(2) };
            let (module, diags) = parser::parse_all_in(&source, 0, Path::new(file).parent());
            print!("{}", hklc::dump::tree(&module, &diags));
            true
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
        ("build", []) => build(file, &PathBuf::from(file).with_extension(exe_suffix.trim_start_matches('.')), kind, shared_libc, keep),
        ("build", [flag, exe]) if flag == "-o" => build(file, Path::new(exe), kind, shared_libc, keep),
        ("run", []) => {
            let dir = std::env::temp_dir().join(format!("hklc-run-{}", std::process::id()));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("cannot create {}: {e}", dir.display());
                return ExitCode::from(2);
            }
            let exe = dir.join(format!("program{exe_suffix}"));
            let code = if build(file, &exe, kind, shared_libc, false) {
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
