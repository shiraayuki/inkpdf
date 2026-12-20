//! For Windows builds only: gives inkpdf.exe its icon and version details
//! (what Explorer, the taskbar and "Open with" show), compiled from a
//! resource script with the toolchain's windres and linked into the
//! program. Other systems need nothing here.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/inkpdf.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let icon = manifest_dir.join("packaging/windows/inkpdf.ico");
    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let numbers: Vec<u16> = version.split(['.', '-', '+']).filter_map(|part| part.parse().ok()).collect();
    let number = |i: usize| numbers.get(i).copied().unwrap_or(0);
    let binary = format!("{},{},{},0", number(0), number(1), number(2));

    let script = out.join("inkpdf.rc");
    std::fs::write(
        &script,
        format!(
            r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {binary}
PRODUCTVERSION {binary}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "shiraayuki"
      VALUE "FileDescription", "inkpdf - write on PDFs with a pen"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "inkpdf"
      VALUE "LegalCopyright", "MIT License; includes poppler (GPL)"
      VALUE "OriginalFilename", "inkpdf.exe"
      VALUE "ProductName", "inkpdf"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
            icon = icon.display().to_string().replace('\\', "/"),
        ),
    )
    .expect("could not write the resource script");

    // llvm-mingw and MSYS2 name it by target, plain, or after LLVM.
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let candidates = [env::var("WINDRES").ok(), Some(format!("{arch}-w64-mingw32-windres")), Some("windres".into()), Some("llvm-windres".into())];
    let object = out.join("inkpdf-resources.o");
    let compiled = candidates.into_iter().flatten().any(|tool| {
        Command::new(&tool)
            .arg("-i")
            .arg(&script)
            .arg("-o")
            .arg(&object)
            .args(["-O", "coff"])
            .status()
            .is_ok_and(|status| status.success())
    });
    if compiled {
        println!("cargo:rustc-link-arg-bins={}", object.display());
    } else {
        println!("cargo:warning=no windres found: inkpdf.exe gets no icon (set WINDRES to one)");
    }
}
