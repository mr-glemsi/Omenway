use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(out) = Command::new("where").arg("rc.exe").output() {
        if out.status.success() {
            if let Some(line) = String::from_utf8_lossy(&out.stdout).lines().next() {
                let p = PathBuf::from(line.trim());
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_bin) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        candidates.sort();
        if let Some(latest) = candidates.pop() {
            return Some(latest);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/omenway.ico");
    println!("cargo:rerun-if-changed=assets/omenway.rc");
    println!("cargo:rerun-if-changed=web/fluent.css");
    println!("cargo:rerun-if-changed=web/main.html");
    println!("cargo:rerun-if-changed=web/main.js");
    println!("cargo:rerun-if-changed=web/popup.html");
    println!("cargo:rerun-if-changed=web/popup.js");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let manifest_path = manifest_dir.join("app.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest_path.display()
        );

        // Compile & embed assets/omenway.ico as Win32 application icon resource into omenway.exe
        let rc_path = manifest_dir.join("assets").join("omenway.rc");
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let res_path = out_dir.join("omenway.res");
        if let Some(rc_exe) = find_rc_exe() {
            let status = Command::new(&rc_exe)
                .arg("/nologo")
                .arg("/fo")
                .arg(&res_path)
                .arg(&rc_path)
                .status();
            if status.map(|s| s.success()).unwrap_or(false) && res_path.is_file() {
                println!("cargo:rustc-link-arg-bins={}", res_path.display());
            } else {
                println!("cargo:warning=rc.exe failed to compile assets/omenway.rc");
            }
        } else {
            println!("cargo:warning=rc.exe not found; skipping .exe icon embedding");
        }
    }
}
