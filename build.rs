// Embeds assets/app.ico as the exe's icon (Explorer, shortcuts, Task Manager) with the Windows SDK's rc.exe.
use std::path::PathBuf;

fn rc_exe() -> Option<PathBuf> {
    let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut vers: Vec<PathBuf> = std::fs::read_dir(&kits).ok()?.flatten().map(|e| e.path()).filter(|p| p.join(r"x64\rc.exe").exists()).collect();
    vers.sort();
    vers.pop().map(|v| v.join(r"x64\rc.exe"))
}

pub fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    let Some(rc) = rc_exe() else {
        println!("cargo:warning=rc.exe not found: building without an exe icon");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.res");
    let ok = std::process::Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&out)
        .arg("assets/app.rc")
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        // Only the binary: test executables don't need it.
        println!("cargo:rustc-link-arg-bins={}", out.display());
    } else {
        println!("cargo:warning=rc.exe failed: building without an exe icon");
    }
}
