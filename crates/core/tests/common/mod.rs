//! Tests run against a real server. See docs/DEVELOPMENT.md for how to start
//! one. They are skipped, loudly, when OTTERBASE_TEST_URL is not set.
#![allow(dead_code, reason = "each test file uses some of these")]

pub mod catalogs;
pub mod place;
pub mod server;
pub mod shop;

use otterbase_core::{
    ConnectError, Connection, ConnectionProfile, Core, Credentials, Prompt, Prompts, Query,
    QueryError, QueryEvent, Rows, Session, parse_url,
};

pub fn url() -> Option<String> {
    let url = std::env::var("OTTERBASE_TEST_URL").ok();
    if url.is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_URL is not set");
    }
    url
}

pub fn connect() -> Option<(Core, Session)> {
    let core = Core::new().unwrap();
    let session = core.connect(&url()?).recv_blocking().unwrap().unwrap();
    Some((core, session))
}

/// A saved connection, after `change` has been applied to it.
pub fn open(change: impl FnOnce(&mut ConnectionProfile)) -> Option<(Core, Connection)> {
    Some(open_url(&url()?, change))
}

pub fn open_url(url: &str, change: impl FnOnce(&mut ConnectionProfile)) -> (Core, Connection) {
    let core = Core::new().unwrap();
    let (params, credentials) = parse_url(url).unwrap();
    let mut profile = ConnectionProfile::new(params);
    change(&mut profile);
    let connection = core.open(&profile, credentials);
    (core, connection.recv_blocking().unwrap().unwrap())
}

/// Servers on which a test may create roles and databases, which others on the
/// same server would see. `scripts/test-servers up` prints them.
pub fn own_servers() -> Vec<String> {
    let urls = std::env::var("OTTERBASE_TEST_SERVERS").unwrap_or_default();
    if urls.is_empty() {
        eprintln!("SKIPPED: OTTERBASE_TEST_SERVERS is not set");
    }
    urls.split_whitespace().map(str::to_owned).collect()
}

pub fn events(query: &Query) -> Vec<QueryEvent> {
    let rx = query.events();
    std::iter::from_fn(|| rx.recv_blocking().ok()).collect()
}

pub fn fetch(session: &Session, sql: &str) -> Result<Rows, QueryError> {
    block_on(session.fetch(sql))
}

/// Waits on this thread, to show that no async runtime is needed.
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::sync::Arc::new(Unpark(std::thread::current())).into();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        std::thread::park();
    }
}

/// Runs a script that must work.
pub fn run(session: &Session, sql: &str) {
    if let Err(error) = fetch(session, sql) {
        panic!("{error}\n{sql}");
    }
}

/// The folder of `scripts/test-conn up`, which has servers for encryption and
/// SSH.
pub fn test_conn() -> Option<std::path::PathBuf> {
    let folder = std::env::var_os("OTTERBASE_TEST_CONN");
    if folder.is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_CONN is not set");
    }
    folder.map(Into::into)
}

/// Opens a connection while `user` answers its questions.
pub fn open_with(
    core: &Core,
    profile: &ConnectionProfile,
    credentials: Credentials,
    user: impl Fn(Prompt) + Send + 'static,
) -> Result<Connection, ConnectError> {
    let (prompts, asked) = Prompts::new();
    std::thread::spawn(move || {
        while let Ok(prompt) = asked.recv_blocking() {
            user(prompt);
        }
    });
    core.open_with(profile, credentials, Some(prompts))
        .recv_blocking()
        .unwrap()
}

/// A long query stops at once if the cancel request gets through.
pub fn assert_cancel_works(session: &Session) {
    let started = std::time::Instant::now();
    let query = session.execute("select pg_sleep(20)", 1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    query.cancel();
    let events = events(&query);
    assert!(
        matches!(events.last(), Some(QueryEvent::Failed(error)) if error.code.as_deref() == Some("57014")),
        "{events:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(fetch(session, "select 1").unwrap().len(), 1);
}
