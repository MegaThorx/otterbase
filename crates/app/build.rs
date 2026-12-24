//! Gives the program for Windows its icon and its version.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo::rerun-if-changed=../../assets/icon/otterbase.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let number = |name: &str| env::var(name).expect("set by Cargo");
    let version = number("CARGO_PKG_VERSION");
    let numbers =
        ["MAJOR", "MINOR", "PATCH"].map(|part| number(&format!("CARGO_PKG_VERSION_{part}")));
    let icon = Path::new(&number("CARGO_MANIFEST_DIR")).join("../../assets/icon/otterbase.ico");
    let icon = icon.display().to_string().replace('\\', "/");
    // The interface toolkit shows the icon with the number 1, and brings the
    // manifest itself.
    let resource = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Otterbase"
      VALUE "ProductName", "Otterbase"
      VALUE "OriginalFilename", "otterbase.exe"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        numbers = numbers.join(",")
    );
    let file = Path::new(&number("OUT_DIR")).join("otterbase.rc");
    fs::write(&file, resource).expect("the resource file can be written");
    embed_resource::compile(&file, embed_resource::NONE)
        .manifest_required()
        .expect("the icon can be compiled");
}
