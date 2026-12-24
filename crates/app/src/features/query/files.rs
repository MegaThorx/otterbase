//! Reading and writing `.sql` files. Everything here can block, so it never
//! runs on the interface thread.

use std::{
    fs,
    io::{self, Write as _},
    path::Path,
};

use otterbase_core::driver;

/// Larger files are for a tool that doesn't load them whole.
const MAX_BYTES: u64 = 50_000_000;

/// The file a tab was opened from or saved to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileLink {
    pub path: std::path::PathBuf,
    /// Of the text that was last read or written.
    pub hash: u64,
}

pub fn read(path: &Path) -> Result<String, String> {
    let name = path.display();
    let error = |error: io::Error| format!("{name} can't be read: {error}");
    if fs::metadata(path).map_err(error)?.len() > MAX_BYTES {
        return Err(format!("{name} is too large to open in an editor."));
    }
    let bytes = fs::read(path).map_err(error)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    String::from_utf8(bytes.to_vec())
        .map_err(|_| format!("{name} isn't a text file in UTF-8."))
        .map(|text| text.replace("\r\n", "\n"))
}

/// Whether the file holds something else than what was read or written last.
pub fn changed_meanwhile(link: &FileLink) -> bool {
    match read(&link.path) {
        Ok(text) => hash(&text) != link.hash,
        // Gone, so there is nothing to lose.
        Err(_) => link.path.exists(),
    }
}

/// Replaces the file as a whole, so that a crash never leaves half of it.
pub fn write(path: &Path, text: &str) -> Result<FileLink, String> {
    let error = |error: io::Error| format!("{} can't be saved: {error}", path.display());
    // Through links, so that they stay links.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if driver::is_database(&target) {
        return Err(format!("{} is a database.", path.display()));
    }
    let mut name = target.file_name().unwrap_or_default().to_owned();
    name.push(".otterbase-new");
    let new = target.with_file_name(name);
    let save = || {
        let mut file = fs::File::create(&new)?;
        file.write_all(text.as_bytes())?;
        if let Ok(old) = fs::metadata(&target) {
            fs::set_permissions(&new, old.permissions())?;
        }
        // Windows only does this for one that may write.
        file.sync_all()?;
        drop(file);
        fs::rename(&new, &target)
    };
    let written = save();
    if let Err(problem) = written {
        let _ = fs::remove_file(&new);
        return Err(error(problem));
    }
    Ok(FileLink {
        path: path.to_owned(),
        hash: hash(text),
    })
}

/// FNV-1a. It is saved, so it must stay the same in every version.
pub fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_replaced_as_a_whole() {
        let dir = std::env::temp_dir().join(format!("otterbase-files-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a b.sql");
        let link = write(&path, "select 'é🦦';\n").unwrap();
        assert_eq!(read(&path).unwrap(), "select 'é🦦';\n");
        assert!(!changed_meanwhile(&link));
        fs::write(&path, "\u{feff}select 1;\r\nselect 2;").unwrap();
        assert_eq!(read(&path).unwrap(), "select 1;\nselect 2;");
        assert!(changed_meanwhile(&link));
        let database = dir.join("shop");
        fs::write(&database, b"SQLite format 3\0 and more").unwrap();
        assert!(
            write(&database, "select 1")
                .unwrap_err()
                .contains("is a database")
        );
        assert_eq!(fs::read(&database).unwrap(), b"SQLite format 3\0 and more");
        fs::remove_file(&database).unwrap();
        fs::write(&path, b"\xff\xfe").unwrap();
        assert!(read(&path).unwrap_err().contains("UTF-8"));
        assert!(changed_meanwhile(&link));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(&path).unwrap();
        assert!(!changed_meanwhile(&link));
        assert!(write(&dir.join("missing/a.sql"), "").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
