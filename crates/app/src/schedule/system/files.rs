//! Files that tell a system about a job.

use std::{fs, io, path::Path};

/// Whether the file had something else in it.
pub fn write(path: &Path, content: &[u8]) -> Result<bool, String> {
    if fs::read(path).is_ok_and(|found| found == content) {
        return Ok(false);
    }
    let failed = |error: io::Error| format!("{} can't be written: {error}.", path.display());
    // Nobody ever sees half of it.
    let part = path.with_extension("otterbase-part");
    fs::write(&part, content).map_err(failed)?;
    fs::rename(&part, path).map_err(failed)?;
    Ok(true)
}

pub fn delete(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("{} can't be deleted: {error}.", path.display()))
        }
        _ => Ok(()),
    }
}

/// Text between two tags of XML.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn xml(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;")
}
