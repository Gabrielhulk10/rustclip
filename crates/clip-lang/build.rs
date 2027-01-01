//! Turns `po/<language>/LC_MESSAGES/programs.po` into tables that the programs carry inside. The window's own texts are
//! in the file next to it, which Slint reads by itself.

use std::fmt::Write;
use std::path::Path;

#[path = "src/po.rs"]
mod po;

fn main() {
    println!("cargo:rerun-if-changed=po");
    println!("cargo:rerun-if-changed=src/po.rs");
    let mut languages: Vec<String> = std::fs::read_dir("po")
        .expect("the folder po")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    languages.sort();
    let mut code = String::from("static TABLES: &[(&str, &[(&str, &str)])] = &[\n");
    for language in languages {
        let path = Path::new("po").join(&language).join("LC_MESSAGES/programs.po");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut entries: Vec<_> = po::read(&text).into_iter().map(|e| (e.id, e.text)).collect();
        // The programs look for a text by halves.
        entries.sort();
        writeln!(code, "    ({language:?}, &[").unwrap();
        for (id, text) in entries {
            writeln!(code, "        ({id:?}, {text:?}),").unwrap();
        }
        code.push_str("    ]),\n");
    }
    code.push_str("];\n");
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join("tables.rs"), code).unwrap();
}
