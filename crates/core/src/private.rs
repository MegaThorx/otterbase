//! Files and folders that only the user may open.

use std::{
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

#[cfg_attr(unix, path = "private/unix.rs")]
#[cfg_attr(windows, path = "private/windows.rs")]
mod system;

#[cfg(windows)]
pub(crate) use system::OnlyUser;

/// Names of sockets have to be short, so not every place will do.
const LONGEST: usize = 60;

/// A folder for sockets and secrets, which is gone when this is dropped.
pub fn private_folder() -> io::Result<TempDir> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let places = runtime.into_iter().chain([std::env::temp_dir()]);
    let places = places.chain(cfg!(unix).then(|| PathBuf::from("/tmp")));
    let mut last = io::Error::other("the folder for temporary files has a path that is too long");
    for place in places {
        if place.as_os_str().len() >= LONGEST {
            continue;
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("otterbase-");
        match system::temporary_folder(&mut builder, &place) {
            Ok(folder) => return Ok(folder),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Makes a folder that nobody else may look into, with those above it. One
/// that is there stays as it is.
pub fn make_folder(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    system::make_folder(path)
}

/// Writes a new file that nobody else can read.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    system::open_private(&mut options, path)?.write_all(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_places_can_be_used() {
        let folder = private_folder().unwrap();
        let file = folder.path().join("a");
        write_private(&file, b"secret").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"secret");
        assert!(write_private(&file, b"other").is_err());
        let inner = folder.path().join("b/c");
        make_folder(&inner).unwrap();
        make_folder(&inner).unwrap();
        fs::write(inner.join("d"), "x").unwrap();
        for path in [folder.path(), &file, &inner] {
            assert!(system::is_private(path), "{}", path.display());
        }
        let path = folder.path().to_owned();
        drop(folder);
        assert!(!path.exists());
    }
}
