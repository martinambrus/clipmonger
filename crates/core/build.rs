//! Compiles the shipped translation catalogs into the program.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let folder = manifest.join("../../locales");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", folder.display());

    let mut catalogs: Vec<(String, PathBuf)> = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml") && path.is_file())
        .filter_map(|path| Some((path.file_stem()?.to_str()?.to_owned(), path)))
        // en.toml is the template generated from the English in the program.
        .filter(|(tag, _)| !tag.eq_ignore_ascii_case("en"))
        .collect();
    catalogs.sort();

    let mut code = String::from("const SHIPPED: &[(&str, &str)] = &[\n");
    for (tag, path) in catalogs {
        let path = path.to_str().expect("catalog path is UTF-8");
        writeln!(code, "    ({tag:?}, include_str!({path:?})),").expect("write to a String");
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo"));
    fs::write(out.join("shipped_locales.rs"), code).expect("write the catalog list");
}
