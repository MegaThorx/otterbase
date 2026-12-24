//! Notices when somebody else changes, deletes, or replaces the files.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use async_trait::async_trait;

use super::{dialect::SqliteDialect, open::MEMORY_NAME, place};
use crate::{
    ConnectionParams, Dialect as _, QueryError, Session,
    driver::{Outside, Watcher},
};

/// Counts what the sessions of this program change in each file, to tell it
/// from what others do.
static OWN: LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> = LazyLock::new(Mutex::default);

/// The counters of the files that a session works on.
pub(super) struct Own(Vec<Arc<AtomicU64>>);

impl Own {
    pub fn new(params: &ConnectionParams) -> Self {
        let attached = place::attached(params).map(|(_, path)| path);
        let paths = [params.file.as_str()].into_iter().chain(attached);
        let mut known = OWN.lock().unwrap_or_else(PoisonError::into_inner);
        Self(
            paths
                .map(|path| known.entry(path.to_owned()).or_default().clone())
                .collect(),
        )
    }

    pub fn changed(&self) {
        for count in &self.0 {
            count.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn count(&self) -> u64 {
        let counts = self.0.iter().map(|count| count.load(Ordering::Acquire));
        counts.sum()
    }
}

pub(super) struct FileWatcher {
    files: Vec<File>,
    /// How often one of them wasn't there in a row.
    missing: u8,
    own: Own,
    counted: u64,
}

struct File {
    schema: String,
    path: PathBuf,
    is: Option<Identity>,
    looked: Option<Look>,
    versions: Option<(i64, i64)>,
}

/// Tells a file from another one of the same name.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);

/// If nothing of it is different, nobody wrote.
#[derive(PartialEq, Eq)]
struct Look([Option<(u64, SystemTime)>; 2]);

#[cfg(unix)]
fn identity(found: &std::fs::Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt as _;
    Identity(found.dev(), found.ino())
}

/// Windows doesn't let others delete a file that is open.
#[cfg(not(unix))]
fn identity(_: &std::fs::Metadata) -> Identity {
    Identity(0, 0)
}

impl File {
    fn new(schema: &str, path: &str) -> Self {
        let path = PathBuf::from(path);
        Self {
            schema: schema.to_owned(),
            is: std::fs::metadata(&path).ok().map(|found| identity(&found)),
            path,
            looked: None,
            versions: None,
        }
    }

    /// `None` if it isn't there, or is another one.
    fn look(&self) -> Option<Look> {
        let of = |found: std::fs::Metadata| Some((found.len(), found.modified().ok()?));
        let found = std::fs::metadata(&self.path).ok()?;
        if self.is.is_some_and(|is| is != identity(&found)) {
            return None;
        }
        let mut log = self.path.clone().into_os_string();
        log.push("-wal");
        Some(Look([of(found), std::fs::metadata(log).ok().and_then(of)]))
    }

    /// What rises with each change of the rows, and of the tables.
    async fn versions(&self, session: &Session) -> Result<(i64, i64), QueryError> {
        let name = SqliteDialect.quote_identifier(&self.schema);
        let mut found = [0; 2];
        for (ix, pragma) in ["data_version", "schema_version"].iter().enumerate() {
            let rows = session.fetch(&format!("pragma {name}.{pragma}")).await?;
            found[ix] = rows.iter().next().and_then(|row| row.parse(0)).unwrap_or(0);
        }
        Ok((found[0], found[1]))
    }
}

impl FileWatcher {
    /// `None` if there is nothing to watch.
    pub fn new(params: &ConnectionParams) -> Option<Self> {
        let is_memory =
            params.file == ConnectionParams::IN_MEMORY || params.options.contains_key(MEMORY_NAME);
        let is_immutable = params.options.contains_key(place::IMMUTABLE);
        let main = (!is_memory && !is_immutable).then_some(("main", params.file.as_str()));
        let files = main.into_iter().chain(place::attached(params));
        let files: Vec<_> = files.map(|(name, path)| File::new(name, path)).collect();
        let own = Own::new(params);
        (!files.is_empty()).then(|| Self {
            files,
            missing: 0,
            counted: own.count(),
            own,
        })
    }
}

#[async_trait]
impl Watcher for FileWatcher {
    async fn look(&mut self, session: &Session) -> Option<Outside> {
        let looks: Vec<_> = self.files.iter().map(File::look).collect();
        if let Some(gone) = looks.iter().position(Option::is_none) {
            // Some programs replace a file in two steps, and network drives
            // are away for a moment.
            self.missing += 1;
            let path = self.files[gone].path.display().to_string();
            return (self.missing >= 3).then_some(Outside::Gone(path));
        }
        self.missing = 0;
        let counted = self.own.count();
        let by_others = counted == self.counted;
        let (mut rows, mut tables) = (false, false);
        for (file, look) in self.files.iter_mut().zip(looks) {
            if file.looked == look {
                continue;
            }
            // Somebody may be writing just now. Then the next look has it.
            let Ok(versions) = file.versions(session).await else {
                continue;
            };
            file.looked = look;
            if let Some(before) = file.versions.replace(versions) {
                rows |= before.0 != versions.0;
                tables |= before.1 != versions.1;
            }
        }
        self.counted = counted;
        (rows || tables).then_some(Outside::Changed { tables, by_others })
    }
}
