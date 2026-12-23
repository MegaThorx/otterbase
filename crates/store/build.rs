//! Lists the files in `migrations`, so that adding one means adding a file and
//! nothing else.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo::rerun-if-changed=migrations");
    let root = env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
    let folder = Path::new(&root).join("migrations");
    let mut names: Vec<_> = fs::read_dir(&folder)
        .expect("the migrations folder exists")
        .map(|entry| entry.expect("a readable entry").file_name())
        .map(|name| name.into_string().expect("a plain file name"))
        .filter(|name| name.ends_with(".sql"))
        .collect();
    names.sort();
    let mut code = String::from("&[\n");
    for name in names {
        let path = folder.join(&name);
        let name = name.trim_end_matches(".sql");
        code.push_str(&format!("    ({name:?}, include_str!({path:?})),\n"));
    }
    code.push(']');
    let out = env::var("OUT_DIR").expect("cargo sets it");
    fs::write(Path::new(&out).join("migrations.rs"), code).expect("a writable folder");
}
