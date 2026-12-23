use std::path::PathBuf;

/// Where Otterbase keeps its files: `OTTERBASE_DATA_DIR` if that is set,
/// otherwise the usual place of the system, such as `~/.local/share/otterbase`.
pub fn data_dir() -> Option<PathBuf> {
    match std::env::var_os("OTTERBASE_DATA_DIR") {
        Some(folder) if !folder.is_empty() => Some(folder.into()),
        _ => Some(dirs::data_dir()?.join("otterbase")),
    }
}
