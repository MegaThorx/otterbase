use crate::common::{self, run};
use otterbase_core::{
    Connection, ConnectionProfile, Core, Query, QueryEvent, Session, StatementSummary, parse_url,
};

/// A server to test, and a database on it that only one test uses.
pub struct Server {
    pub core: Core,
    pub session: Session,
    pub url: String,
    pub is_maria: bool,
    database: String,
}

impl Server {
    /// Opens a saved connection to the test's database, after `change`.
    pub fn open(&self, change: impl FnOnce(&mut ConnectionProfile)) -> Connection {
        let (mut params, credentials) = parse_url(&self.url).unwrap();
        params.database.clone_from(&self.database);
        let mut profile = ConnectionProfile::new(params);
        change(&mut profile);
        let connection = self.core.open(&profile, credentials);
        connection.recv_blocking().unwrap().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // The session itself can be closed or in any state.
        let session = self.core.connect(&self.url).recv_blocking().unwrap();
        run(
            &session.unwrap(),
            &format!("drop database if exists {}", self.database),
        );
    }
}

/// Runs a test on every server there is.
pub fn each(name: &str, test: impl Fn(&Server)) {
    each_of(&SERVERS, name, test);
}

/// Also on those that take rows in bulk, which MySQL doesn't by default.
pub fn each_and_bulk(name: &str, test: impl Fn(&Server)) {
    let [mysql, maria] = SERVERS;
    each_of(&[mysql, maria, "OTTERBASE_TEST_ADMIN_MYSQL"], name, test);
}

const SERVERS: [&str; 2] = ["OTTERBASE_TEST_MYSQL_URL", "OTTERBASE_TEST_MARIADB_URL"];

fn each_of(variables: &[&str], name: &str, test: impl Fn(&Server)) {
    let mut urls = Vec::new();
    for variable in variables {
        match std::env::var(variable) {
            Ok(found) => urls.extend(found.split_whitespace().map(str::to_owned)),
            Err(_) => eprintln!("SKIPPED: {variable} is not set"),
        }
    }
    for url in urls {
        eprintln!("on {url}");
        let core = Core::new().unwrap();
        let database = format!("otter_{name}");
        let session = core.connect(&url).recv_blocking().unwrap().unwrap();
        run(
            &session,
            &format!(
                "drop database if exists {database}; create database {database}; use {database}"
            ),
        );
        let server = Server {
            is_maria: session.server().version.contains("MariaDB"),
            core,
            session,
            url,
            database,
        };
        test(&server);
    }
}

pub fn done(events: &[QueryEvent]) -> Vec<&StatementSummary> {
    let done = events.iter().filter_map(|event| match event {
        QueryEvent::StatementDone(done) => Some(done),
        _ => None,
    });
    done.collect()
}

pub fn until_paused(query: &Query) -> usize {
    let events = query.events();
    let mut rows = 0;
    loop {
        match events.recv_blocking().unwrap() {
            QueryEvent::Rows(batch) => rows += batch.rows(),
            QueryEvent::Paused => return rows,
            QueryEvent::Failed(error) => panic!("{error}"),
            _ => {}
        }
    }
}

/// The only cell of a small result.
pub fn cell(session: &Session, sql: &str) -> String {
    let rows = common::fetch(session, sql).unwrap_or_else(|error| panic!("{error}\n{sql}"));
    rows.iter()
        .next()
        .unwrap()
        .get(0)
        .unwrap_or("NULL")
        .to_owned()
}

/// `count` numbered rows, as a query. Neither server has a function for it.
pub fn series(count: u32) -> String {
    let digits: Vec<_> = (0..count.ilog10())
        .map(|place| format!("(select 0 d union all select 1 union all select 2 union all select 3 union all select 4 union all select 5 union all select 6 union all select 7 union all select 8 union all select 9) d{place}"))
        .collect();
    let sum: Vec<_> = (0..count.ilog10())
        .map(|place| format!("d{place}.d * {}", 10u32.pow(place)))
        .collect();
    format!(
        "select {} + 1 a from {}",
        sum.join(" + "),
        digits.join(", ")
    )
}
