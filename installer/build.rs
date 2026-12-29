//! Packs `defaults/` (the first settings and dock pictures / videos)
//! into the installer. Without that folder the installer carries just the dock.
#[path = "../build.rs"]
mod icon; // the dock's icon, for the setup exe too

use std::fmt::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=defaults");
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("defaults");
    let mut list = String::from("pub const EXTRA: &[(&str, &[u8])] = &[\n");
    for sub in ["", "stickers"] {
        for e in std::fs::read_dir(dir.join(sub)).into_iter().flatten().flatten().filter(|e| e.path().is_file()) {
            let name = PathBuf::from(sub).join(e.file_name());
            println!("cargo:rerun-if-changed={}", e.path().display());
            writeln!(list, "    ({:?}, include_bytes!({:?})),", name.to_str().unwrap(), e.path().to_str().unwrap()).unwrap();
        }
    }
    list.push_str("];\n");
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("extra.rs"), list).unwrap();
    // Last: its paths start at the project folder.
    std::env::set_current_dir("..").unwrap();
    icon::main();
}
