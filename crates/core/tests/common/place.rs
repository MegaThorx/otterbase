//! One server of every kind.

use otterbase_core::{
    Connection, ConnectionProfile, Core, Session,
    transfer::{Control, JobError, Running},
};

use super::{open_url, run};

const SERVERS: [&str; 3] = [
    "OTTERBASE_TEST_URL",
    "OTTERBASE_TEST_MYSQL_URL",
    "OTTERBASE_TEST_MARIADB_URL",
];

pub struct Place {
    _core: Core,
    pub connection: Connection,
    pub session: Session,
}

impl Place {
    pub fn all() -> Vec<Self> {
        Self::open(|_| {})
    }

    /// The same servers, for reading only.
    #[allow(dead_code, reason = "not every program with tests needs it")]
    pub fn readers() -> Vec<Self> {
        Self::open(|profile| profile.params.read_only = true)
    }

    fn open(change: fn(&mut ConnectionProfile)) -> Vec<Self> {
        let urls = SERVERS.iter().filter_map(|variable| {
            let url = std::env::var(variable).ok();
            if url.is_none() {
                eprintln!("SKIPPED: {variable} is not set");
            }
            url
        });
        let places = urls.map(|url| {
            let (core, connection) = open_url(&url, change);
            let session = connection.open_session().recv_blocking().unwrap().unwrap();
            Self {
                _core: core,
                connection,
                session,
            }
        });
        places.collect()
    }

    pub fn is_postgres(&self) -> bool {
        self.connection.driver().id() == "postgres"
    }

    pub fn work<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection, &Control) -> Result<T, JobError> + Send + 'static,
    ) -> Result<T, JobError> {
        let connection = self.connection.clone();
        Running::start(move |control| work(&connection, control)).result_blocking()
    }

    /// Makes an empty schema.
    pub fn schema(&self, name: &str) {
        let cascade = if self.is_postgres() { " cascade" } else { "" };
        run(
            &self.session,
            &format!("drop schema if exists {name}{cascade}"),
        );
        run(&self.session, &format!("create schema {name}"));
    }

    pub fn drop_schema(&self, name: &str) {
        let cascade = if self.is_postgres() { " cascade" } else { "" };
        run(&self.session, &format!("drop schema {name}{cascade}"));
    }
}
