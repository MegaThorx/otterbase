use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use flate2::{read::MultiGzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use tempfile::TempPath;

use super::{IfExists, JobError, Target};

const BUFFER: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    #[default]
    None,
    Gzip,
    Zstd,
}

impl Compression {
    pub const ALL: [Self; 3] = [Self::None, Self::Gzip, Self::Zstd];

    /// With the dot, to be added to a file name.
    pub fn extension(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Gzip => ".gz",
            Self::Zstd => ".zst",
        }
    }

    pub fn of(path: &Path) -> Self {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("gz") => Self::Gzip,
            Some("zst") => Self::Zstd,
            _ => Self::None,
        }
    }
}

/// Where the bytes end up.
///
/// A new file is written next to the final one under another name, and only
/// [`Output::commit`] gives it the final name. Until then, and if that never
/// happens, whatever had the name before is untouched. Devices and pipes are
/// written directly, as there is nothing to replace.
pub struct Output {
    /// What errors call it.
    path: PathBuf,
    writer: Encoder,
}

enum Encoder {
    Plain(BufWriter<Raw>),
    Gzip(GzEncoder<BufWriter<Raw>>),
    Zstd(zstd::Encoder<'static, BufWriter<Raw>>),
}

struct Raw {
    sink: Sink,
    /// `None` once it has its final name, and if it never needed another.
    replace: Option<Replace>,
    written: u64,
}

enum Sink {
    File(File),
    /// Bytes for somebody else, such as a test or standard output.
    Other(Box<dyn Write + Send>),
}

struct Replace {
    temp: TempPath,
    target: PathBuf,
    if_exists: IfExists,
}

impl Output {
    pub fn create(
        target: &Target,
        if_exists: IfExists,
        compression: Compression,
    ) -> Result<Self, JobError> {
        match target {
            Target::Stdout => Self::to(
                Box::new(io::stdout()),
                "Standard output".into(),
                compression,
            ),
            Target::File(path) => Self::file(path, if_exists, compression),
        }
    }

    fn file(path: &Path, if_exists: IfExists, compression: Compression) -> Result<Self, JobError> {
        let error = |error: io::Error| JobError::file(path, "written", &error);
        // Through links, so that they stay links.
        let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let old = fs::metadata(&target).ok();
        if old.as_ref().is_some_and(fs::Metadata::is_dir) {
            return Err(error(io::ErrorKind::IsADirectory.into()));
        }
        if old.as_ref().is_some_and(|old| !old.is_file()) {
            let file = File::options().write(true).open(&target).map_err(error)?;
            return Self::new(Sink::File(file), None, path.to_owned(), compression);
        }
        if old.is_some() && if_exists == IfExists::Fail {
            return Err(exists(path));
        }
        if crate::driver::is_database(&target) {
            return Err(JobError::new(
                super::ErrorKind::File,
                format!("{} is a database, which stays as it is.", path.display()),
            ));
        }
        let folder = match target.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder,
            _ => Path::new("."),
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix(".otterbase-").suffix(".part");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // What a new file usually gets, less the user's umask.
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        let (file, temp) = builder.tempfile_in(folder).map_err(error)?.into_parts();
        if let Some(old) = old {
            fs::set_permissions(&temp, old.permissions()).map_err(error)?;
        }
        let replace = Replace {
            temp,
            target,
            if_exists,
        };
        Self::new(
            Sink::File(file),
            Some(replace),
            path.to_owned(),
            compression,
        )
    }

    /// Writes to anything. `name` is for errors.
    pub fn to(
        writer: Box<dyn Write + Send>,
        name: PathBuf,
        compression: Compression,
    ) -> Result<Self, JobError> {
        Self::new(Sink::Other(writer), None, name, compression)
    }

    fn new(
        sink: Sink,
        replace: Option<Replace>,
        path: PathBuf,
        compression: Compression,
    ) -> Result<Self, JobError> {
        let raw = BufWriter::with_capacity(
            BUFFER,
            Raw {
                sink,
                replace,
                written: 0,
            },
        );
        let writer = match compression {
            Compression::None => Encoder::Plain(raw),
            Compression::Gzip => Encoder::Gzip(GzEncoder::new(raw, flate2::Compression::default())),
            Compression::Zstd => match zstd::Encoder::new(raw, 0) {
                Ok(encoder) => Encoder::Zstd(encoder),
                Err(error) => return Err(JobError::file(&path, "written", &error)),
            },
        };
        Ok(Self { path, writer })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file as it is called until it is complete, for whatever writes it
    /// by itself. `None` if it isn't a file that gets its name later.
    pub fn temporary(&self) -> Option<&Path> {
        let raw = match &self.writer {
            Encoder::Plain(writer) => writer.get_ref(),
            Encoder::Gzip(_) | Encoder::Zstd(_) => return None,
        };
        raw.replace.as_ref().map(|replace| &*replace.temp)
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), JobError> {
        let written = match &mut self.writer {
            Encoder::Plain(writer) => writer.write_all(bytes),
            Encoder::Gzip(writer) => writer.write_all(bytes),
            Encoder::Zstd(writer) => writer.write_all(bytes),
        };
        written.map_err(|error| JobError::file(&self.path, "written", &error))
    }

    /// Writes the end and makes sure that everything is on the disk. The file
    /// still has no name.
    pub fn finish(self) -> Result<Finished, JobError> {
        let Self { path, writer } = self;
        let error = |error: io::Error| JobError::file(&path, "written", &error);
        let raw = match writer {
            Encoder::Plain(writer) => writer,
            Encoder::Gzip(writer) => writer.finish().map_err(error)?,
            Encoder::Zstd(writer) => writer.finish().map_err(error)?,
        };
        let mut raw = raw.into_inner().map_err(|e| error(e.into_error()))?;
        raw.flush().map_err(error)?;
        if let (Sink::File(file), Some(_)) = (&raw.sink, &raw.replace) {
            file.sync_all().map_err(error)?;
        }
        Ok(Finished {
            bytes: raw.written,
            replace: raw.replace,
            path,
        })
    }

    /// Finishes the file and gives it its name. Returns its size.
    pub fn commit(self) -> Result<u64, JobError> {
        self.finish()?.publish()
    }
}

/// A complete file that only lacks its name. Dropping it deletes it.
pub struct Finished {
    path: PathBuf,
    replace: Option<Replace>,
    bytes: u64,
}

impl Finished {
    pub fn publish(self) -> Result<u64, JobError> {
        let error = |error: io::Error| match error.kind() {
            io::ErrorKind::AlreadyExists => exists(&self.path),
            _ => JobError::file(&self.path, "written", &error),
        };
        if let Some(Replace {
            temp,
            target,
            if_exists,
        }) = self.replace
        {
            match if_exists {
                IfExists::Replace => temp.persist(&target).map_err(|e| error(e.error))?,
                IfExists::Fail => temp
                    .persist_noclobber(&target)
                    .map_err(|e| error(e.error))?,
            }
        }
        Ok(self.bytes)
    }
}

fn exists(path: &Path) -> JobError {
    JobError::new(
        super::ErrorKind::File,
        format!("{} exists already.", path.display()),
    )
}

impl Write for Raw {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = match &mut self.sink {
            Sink::File(file) => file.write(bytes)?,
            Sink::Other(writer) => writer.write(bytes)?,
        };
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.sink {
            Sink::File(file) => file.flush(),
            Sink::Other(writer) => writer.flush(),
        }
    }
}

/// For formats that go back to fill in what they know only at the end.
pub(super) fn scratch() -> Result<File, JobError> {
    tempfile::tempfile().map_err(|error| {
        JobError::new(
            super::ErrorKind::File,
            format!("There is no place for a temporary file: {error}."),
        )
    })
}

/// Copies what was collected in [`scratch`].
pub(super) fn copy_scratch(mut scratch: File, output: &mut Output) -> Result<(), JobError> {
    let failed = |error: io::Error| {
        JobError::new(
            super::ErrorKind::File,
            format!("The temporary file can't be read: {error}."),
        )
    };
    scratch.seek(SeekFrom::Start(0)).map_err(failed)?;
    let mut buffer = vec![0; BUFFER];
    loop {
        match scratch.read(&mut buffer).map_err(failed)? {
            0 => return Ok(()),
            read => output.write(&buffer[..read])?,
        }
    }
}

/// Counts what was read from the file itself, for progress.
pub(super) struct Counted<R> {
    inner: R,
    read: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        self.read.fetch_add(read as u64, relaxed);
        Ok(read)
    }
}

/// A file to read, already unpacked.
pub struct Input {
    pub reader: Box<dyn Read + Send>,
    /// The size of the file as it is on the disk, 0 if unknown.
    pub size: u64,
    /// How much of that has been read.
    pub read: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// Opens a file and unpacks gzip and zstd, which it recognizes by content.
pub fn open_input(path: &Path) -> Result<Input, JobError> {
    let error = |error: io::Error| JobError::file(path, "read", &error);
    if crate::sqlite::is_database(path) {
        return Err(JobError::invalid(format!(
            "{} is an SQLite database. Open it as a connection to get at its tables.",
            path.display()
        )));
    }
    let file = File::open(path).map_err(error)?;
    let metadata = file.metadata().map_err(error)?;
    if metadata.is_dir() {
        return Err(error(io::ErrorKind::IsADirectory.into()));
    }
    let read = std::sync::Arc::default();
    let mut file = BufReader::with_capacity(
        BUFFER,
        Counted {
            inner: file,
            read: std::sync::Arc::clone(&read),
        },
    );
    let start = io::BufRead::fill_buf(&mut file).map_err(error)?;
    let reader: Box<dyn Read + Send> = if start.starts_with(&[0x1f, 0x8b]) {
        Box::new(MultiGzDecoder::new(file))
    } else if start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::Decoder::with_buffer(file).map_err(error)?)
    } else {
        Box::new(file)
    };
    Ok(Input {
        reader,
        size: metadata.len(),
        read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn create(path: &Path, if_exists: IfExists) -> Result<Output, JobError> {
        Output::create(&Target::File(path.to_owned()), if_exists, Compression::None)
    }

    #[test]
    fn the_old_file_stays_until_the_new_one_is_done() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a b.csv");
        fs::write(&path, "old").unwrap();

        let mut output = create(&path, IfExists::Replace).unwrap();
        output.write(b"new").unwrap();
        drop(output);
        assert_eq!(files(folder.path()), ["a b.csv"]);
        assert_eq!(fs::read(&path).unwrap(), b"old");

        assert!(create(&path, IfExists::Fail).is_err());
        let mut output = create(&path, IfExists::Replace).unwrap();
        output.write(b"new").unwrap();
        assert_eq!(output.commit(), Ok(3));
        assert_eq!(files(folder.path()), ["a b.csv"]);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn never_replaces_a_file_that_came_in_between() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a");
        let output = create(&path, IfExists::Fail).unwrap();
        fs::write(&path, "other").unwrap();
        assert!(
            output
                .commit()
                .unwrap_err()
                .message
                .contains("exists already")
        );
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert_eq!(files(folder.path()), ["a"]);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_links_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let folder = tempfile::tempdir().unwrap();
        let (path, link) = (folder.path().join("a"), folder.path().join("link"));
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&path, &link).unwrap();
        let mut output = create(&link, IfExists::Replace).unwrap();
        output.write(b"new").unwrap();
        output.commit().unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn says_why_a_place_is_no_good() {
        let folder = tempfile::tempdir().unwrap();
        let message = |path: &Path| create(path, IfExists::Replace).err().unwrap().message;
        assert!(message(folder.path()).contains("it is a folder"));
        assert!(message(&folder.path().join("no/a")).contains("its folder doesn't exist"));
    }

    /// A disk with space for so many bytes.
    struct Full(usize);

    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            let written = bytes.len().min(self.0);
            self.0 -= written;
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_disk_is_an_error_whenever_it_shows() {
        for compression in Compression::ALL {
            for space in [0, 5, BUFFER + 7] {
                let name = PathBuf::from("full");
                let mut output = Output::to(Box::new(Full(space)), name, compression).unwrap();
                // Not to be compressed much.
                let mut state = 1_u32;
                let bytes: Vec<u8> = std::iter::repeat_with(|| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .take(2 * BUFFER)
                .collect();
                let result = output.write(&bytes).and_then(|()| output.commit());
                let message = result.unwrap_err().message;
                assert_eq!(message, "full can't be written: there is no space left.");
            }
        }
    }

    #[test]
    fn reads_what_it_packed() {
        let folder = tempfile::tempdir().unwrap();
        for compression in Compression::ALL {
            let path = folder.path().join(format!("a{}", compression.extension()));
            let target = Target::File(path.clone());
            let mut output = Output::create(&target, IfExists::Fail, compression).unwrap();
            output.write("🦦 otter\n".repeat(1000).as_bytes()).unwrap();
            output.commit().unwrap();
            let mut text = String::new();
            let mut input = open_input(&path).unwrap();
            input.reader.read_to_string(&mut text).unwrap();
            assert_eq!(text, "🦦 otter\n".repeat(1000));
            assert_eq!(
                input.read.load(std::sync::atomic::Ordering::Relaxed),
                input.size
            );
            assert_eq!(Compression::of(&path), compression);
        }
    }
}
