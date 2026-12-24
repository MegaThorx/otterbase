use std::path::PathBuf;

/// What the folder is called. macOS and Windows show it to people.
const NAME: &str = match cfg!(any(windows, target_os = "macos")) {
    true => "Otterbase",
    false => "otterbase",
};

/// Where Otterbase keeps its files: `OTTERBASE_DATA_DIR` if that is set,
/// otherwise the usual place of the system: `~/.local/share/otterbase`,
/// `~/Library/Application Support/Otterbase`, or `%LOCALAPPDATA%\Otterbase`.
/// On Windows that is the place that isn't copied to other computers.
pub fn data_dir() -> Option<PathBuf> {
    match std::env::var_os("OTTERBASE_DATA_DIR") {
        Some(folder) if !folder.is_empty() => Some(folder.into()),
        _ => Some(dirs::data_local_dir()?.join(NAME)),
    }
}
