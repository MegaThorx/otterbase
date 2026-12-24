use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
};

use tempfile::{Builder, TempDir};

pub fn temporary_folder(builder: &mut Builder<'_, '_>, place: &Path) -> io::Result<TempDir> {
    let builder = builder.permissions(fs::Permissions::from_mode(0o700));
    builder.tempdir_in(place)
}

pub fn make_folder(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

pub fn open_private(options: &mut fs::OpenOptions, path: &Path) -> io::Result<fs::File> {
    options.mode(0o600).open(path)
}

#[cfg(test)]
pub fn is_private(path: &Path) -> bool {
    fs::metadata(path).unwrap().permissions().mode() & 0o077 == 0
}
