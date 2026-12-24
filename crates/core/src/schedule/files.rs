//! The files that a job wrote, so that it can delete old ones and nothing else.

use std::{
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use aws_lc_rs::digest;
use serde::{Deserialize, Serialize};

use crate::transfer::{Control, JobError};

/// A file or folder as it was when a job had just written it. Whoever changed
/// it since made it their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub path: PathBuf,
    /// Its files are listed on their own. Of the folder only the place counts.
    pub is_folder: bool,
    pub size: u64,
    /// Nanoseconds since 1970, as text because JSON has no such numbers.
    pub modified: String,
}

fn look(path: &Path) -> io::Result<Written> {
    // Never follows a link: it may lead anywhere by the time it counts.
    let found = fs::symlink_metadata(path)?;
    let modified = found.modified()?.duration_since(UNIX_EPOCH);
    let is_folder = found.is_dir();
    if !is_folder && !found.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(Written {
        path: path.to_owned(),
        is_folder,
        size: if is_folder { 0 } else { found.len() },
        modified: modified.map_or(0, |time| time.as_nanos()).to_string(),
    })
}

/// Takes down files that were just written. A folder counts with what is in
/// it, but only if the job made it: `made_folder` says so.
pub fn written(paths: &[PathBuf], made_folder: Option<&Path>) -> Vec<Written> {
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut found: Vec<Written> = Vec::new();
    let mut add = |path: &Path| {
        if let Ok(file) = look(&absolute(path))
            && !found.iter().any(|known| known.path == file.path)
        {
            found.push(file);
        }
    };
    for path in paths {
        add(path);
    }
    if let Some(folder) = made_folder {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                add(&entry.path());
            }
        }
        add(folder);
    }
    found
}

/// Whether it is still what the job wrote.
pub fn is_unchanged(file: &Written) -> bool {
    match look(&file.path) {
        Ok(now) if file.is_folder => now.is_folder,
        Ok(now) => now == *file,
        Err(_) => false,
    }
}

/// Deletes what a job wrote. Returns what it left alone, each with the reason.
/// What is gone already is fine.
pub fn remove(files: &[Written]) -> Vec<(PathBuf, String)> {
    let mut left = Vec::new();
    let (folders, single): (Vec<_>, Vec<_>) = files.iter().partition(|file| file.is_folder);
    for file in single {
        let result = match fs::symlink_metadata(&file.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            _ if !is_unchanged(file) => Err("it was changed since".to_owned()),
            _ => fs::remove_file(&file.path).map_err(|error| error.to_string()),
        };
        if let Err(reason) = result {
            left.push((file.path.clone(), reason));
        }
    }
    for folder in folders {
        // Fails if anything else is in it, as it should.
        match fs::remove_dir(&folder.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                left.push((folder.path.clone(), "other files are in it".into()));
            }
            Err(error) => left.push((folder.path.clone(), error.to_string())),
        }
    }
    left
}

/// The SHA-256 of a file, for something too large to look at.
pub fn checksum(path: &Path, control: &Control) -> Result<String, JobError> {
    let failed = |error: io::Error| JobError::file(path, "read", &error);
    let mut file = fs::File::open(path).map_err(failed)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0; 256 * 1024];
    loop {
        control.check()?;
        match file.read(&mut buffer).map_err(failed)? {
            0 => break,
            read => hash.update(&buffer[..read]),
        }
    }
    Ok(hex(hash.finish().as_ref()))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_only_its_own_files() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        for name in ["shop-1.dump", "shop-2.dump", "shop-3.dump"] {
            fs::write(at(name), "backup").unwrap();
        }
        // The third has a name like the others, but the job didn't write it.
        let files = written(&[at("shop-1.dump"), at("shop-2.dump"), at("gone")], None);
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(is_unchanged));
        fs::write(at("shop-2.dump"), "somebody's own").unwrap();
        let left = remove(&files);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, at("shop-2.dump"));
        assert!(!at("shop-1.dump").exists());
        assert!(at("shop-2.dump").exists() && at("shop-3.dump").exists());
        assert_eq!(remove(&files[..1]), []);
    }

    #[test]
    fn a_folder_goes_only_if_nothing_else_is_in_it() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("backup");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("toc.dat"), "x").unwrap();
        fs::write(folder.join("1.dat"), "y").unwrap();
        let files = written(&[], Some(&folder));
        assert_eq!(files.len(), 3);
        fs::write(folder.join("notes.txt"), "mine").unwrap();
        let left = remove(&files);
        assert_eq!(left, [(folder.clone(), "other files are in it".to_owned())]);
        assert!(folder.join("notes.txt").exists() && !folder.join("toc.dat").exists());
        fs::remove_file(folder.join("notes.txt")).unwrap();
        assert_eq!(remove(&files), []);
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let root = tempfile::tempdir().unwrap();
        let (file, other) = (root.path().join("a"), root.path().join("b"));
        fs::write(&file, "x").unwrap();
        let files = written(std::slice::from_ref(&file), None);
        fs::rename(&file, &other).unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        assert_eq!(remove(&files).len(), 1);
        assert!(other.exists() && written(&[file], None).is_empty());
    }
}
