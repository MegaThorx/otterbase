//! Other programs that this one starts, and that must never outlive it.

use std::{
    io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

/// Sockets have short names, so not every place will do.
pub fn private_folder() -> io::Result<TempDir> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let places = runtime.into_iter().chain([std::env::temp_dir()]);
    let mut builder = tempfile::Builder::new();
    builder
        .prefix("otterbase-")
        .permissions(std::fs::Permissions::from_mode(0o700));
    for place in places {
        if place.as_os_str().len() < 60
            && let Ok(folder) = builder.tempdir_in(&place)
        {
            return Ok(folder);
        }
    }
    builder.tempdir_in(Path::new("/tmp"))
}
