//! Embed the application icon (and version info) into glide.exe so Explorer
//! and the taskbar show an icon for the program.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/glide.ico");
    println!("cargo:rerun-if-changed=assets/glide.rc");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let obj = out_dir.join("glide_icon.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".to_owned());

    // windres turns the .rc (icon + version info) into a COFF object that
    // the linker adds to the executable.
    let status = Command::new(&windres)
        .current_dir(manifest.join("assets"))
        .args(["-i", "glide.rc", "-O", "coff", "-o"])
        .arg(&obj)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", obj.display());
        }
        other => {
            println!(
                "cargo:warning=could not embed the Glide icon ({windres}: {other:?})"
            );
        }
    }
}
