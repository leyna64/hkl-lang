//! Collects the sources of hkl's standard library (`std/` next to the compiler) into
//! a table, the way the compiler's driver has them. The driver keeps its own table
//! private; reading the directory here means a module added to the standard library
//! reaches the language server with the next build, without a list to keep in step.

use std::path::{Path, PathBuf};

fn collect(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if path.is_dir() {
            collect(&path, &format!("{prefix}{stem}/"), out);
        } else if path.extension().is_some_and(|e| e == "hkl") {
            out.push((format!("{prefix}{stem}"), path));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let std_dir = manifest.join("../../std");
    println!("cargo:rerun-if-changed={}", std_dir.display());

    let mut modules = Vec::new();
    collect(&std_dir, "", &mut modules);
    modules.sort();
    assert!(!modules.is_empty(), "no standard library found in {}", std_dir.display());

    let mut code = String::from("/// The standard library: the name of each module after `std::`, and its source.\n");
    code.push_str("pub const STD: &[(&str, &str)] = &[\n");
    for (name, path) in &modules {
        let path = path.canonicalize().unwrap_or(path.clone());
        code.push_str(&format!("    ({name:?}, include_str!({:?})),\n", path.display().to_string()));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("std_modules.rs");
    std::fs::write(out, code).unwrap();
}
