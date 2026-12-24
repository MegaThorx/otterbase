//! Catalogs from servers, and in files.

use std::{io::Read as _, path::Path, sync::Arc, time::SystemTime};

use serde::{Deserialize, Serialize};

use crate::{
    Connection, ServerInfo,
    catalog::*,
    transfer::{Compression, Control, IfExists, JobError, Output, Target, closed, open_input},
};

/// A catalog, and what kind of server it is from.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub catalog: Arc<Catalog>,
    /// See [`Driver::id`](crate::Driver::id).
    pub driver: String,
    /// As the server writes it.
    pub version: String,
    /// How it was read, for a server that can be asked again.
    pub what: Option<Introspect>,
    /// What was left out, or should be known.
    pub notes: Vec<String>,
}

impl Loaded {
    /// The server as far as it matters for its definitions.
    pub fn server(&self) -> ServerInfo {
        ServerInfo {
            version: self.version.clone(),
            ..ServerInfo::default()
        }
    }

    /// Reads definitions, and extensions if it is about a whole database.
    pub fn read(
        connection: &Connection,
        schemas: Schemas,
        control: &Control,
    ) -> Result<Self, JobError> {
        let what = Introspect {
            server_objects: schemas == Schemas::User,
            schemas,
            definitions: true,
            ..Introspect::default()
        };
        control.progress(|progress| {
            progress.step = format!("Reading {}", connection.label());
        });
        let read = control.wait(connection.introspect(what.clone()).recv())?;
        let catalog = read.map_err(|_| closed())??;
        Ok(Self {
            catalog: Arc::new(catalog),
            driver: connection.driver().id().to_owned(),
            version: connection.server().version.clone(),
            what: Some(what),
            notes: Vec::new(),
        })
    }
}

/// The definitions of a database at some moment, in a file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Tells the file apart from any other JSON.
    otterbase: String,
    version: u32,
    pub driver: String,
    pub server: String,
    pub database: String,
    /// Seconds since 1970.
    #[serde(default)]
    pub taken: u64,
    pub catalog: Catalog,
}

const KIND: &str = "schema snapshot";
const VERSION: u32 = 1;

impl Snapshot {
    /// Of schemas that were read already. Roles and databases aren't kept, as
    /// they are nobody's business who gets the file.
    pub fn new(loaded: &Loaded, database: &str) -> Self {
        let server = loaded.catalog.server.as_ref().map(|server| {
            Arc::new(ServerObjects {
                extensions: server.extensions.clone(),
                ..ServerObjects::default()
            })
        });
        let schemas = loaded.catalog.schemas.iter();
        let schemas = schemas.filter(|schema| schema.loaded && !schema.system);
        let taken = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        Self {
            otterbase: KIND.into(),
            version: VERSION,
            driver: loaded.driver.clone(),
            server: loaded.version.clone(),
            database: database.into(),
            taken: taken.map_or(0, |time| time.as_secs()),
            catalog: Catalog {
                schemas: schemas.cloned().collect(),
                server,
            },
        }
    }

    pub fn write(&self, path: &Path, if_exists: IfExists) -> Result<(), JobError> {
        let target = Target::File(path.to_owned());
        let mut output = Output::create(&target, if_exists, Compression::of(path))?;
        let text = serde_json::to_vec_pretty(self)
            .map_err(|error| JobError::data(format!("This can't be saved: {error}.")))?;
        output.write(&text)?;
        output.write(b"\n")?;
        output.commit()?;
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Self, JobError> {
        let mut text = Vec::new();
        open_input(path)?
            .reader
            .read_to_end(&mut text)
            .map_err(|error| JobError::file(path, "read", &error))?;
        let wrong = |why: &str| JobError::data(format!("{} {why}", path.display()));
        #[derive(Deserialize)]
        struct Head {
            otterbase: String,
            version: u32,
        }
        let head: Head = serde_json::from_slice(&text)
            .map_err(|_| wrong("isn't a snapshot of a database from Otterbase."))?;
        if head.otterbase != KIND {
            return Err(wrong("isn't a snapshot of a database from Otterbase."));
        }
        if head.version > VERSION {
            return Err(wrong("was written by a newer version of Otterbase."));
        }
        serde_json::from_slice(&text).map_err(|error| wrong(&format!("is damaged: {error}.")))
    }

    /// Whether this file looks like a snapshot, rather than SQL.
    pub fn is_one(path: &Path) -> bool {
        let Ok(mut input) = open_input(path) else {
            return false;
        };
        let mut start = [0; 256];
        let read = input.reader.read(&mut start).unwrap_or(0);
        let start = String::from_utf8_lossy(&start[..read]);
        start.trim_start().starts_with('{') && start.contains(KIND)
    }

    pub fn loaded(self) -> Loaded {
        Loaded {
            catalog: Arc::new(self.catalog),
            driver: self.driver,
            version: self.server,
            what: None,
            notes: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let loaded = Loaded {
            catalog: Arc::new(Catalog {
                schemas: vec![Arc::new(Schema {
                    name: "a".into(),
                    loaded: true,
                    ..Schema::default()
                })],
                server: Some(Arc::new(ServerObjects {
                    roles: vec![Role::default()],
                    ..ServerObjects::default()
                })),
            }),
            driver: "postgres".into(),
            version: "18.1".into(),
            what: None,
            notes: Vec::new(),
        };
        let snapshot = Snapshot::new(&loaded, "shop");
        for name in ["a.json", "a.json.zst"] {
            let path = folder.path().join(name);
            snapshot.write(&path, IfExists::Fail).unwrap();
            assert!(Snapshot::is_one(&path));
            assert_eq!(Snapshot::read(&path).unwrap(), snapshot);
            assert!(snapshot.write(&path, IfExists::Fail).is_err());
        }
        assert!(snapshot.catalog.server.as_ref().unwrap().roles.is_empty());
        let other = folder.path().join("other.json");
        for (text, says) in [
            ("{}", "isn't a snapshot"),
            ("select 1", "isn't a snapshot"),
            (r#"{"otterbase": "schema snapshot", "version": 9}"#, "newer"),
            (
                r#"{"otterbase": "schema snapshot", "version": 1}"#,
                "damaged",
            ),
        ] {
            std::fs::write(&other, text).unwrap();
            let error = Snapshot::read(&other).unwrap_err().message;
            assert!(error.contains(says), "{error}");
        }
    }
}
