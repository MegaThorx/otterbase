//! The search itself, as a job on a session of its own.

use std::time::Duration;

use gpui_kit::{App, AsyncApp, WeakEntity};
use otterbase_core::{
    ConnectError, Connection, QueryError, Session,
    admin::{SearchHit, SearchTable, ValueSearch},
};

use super::view::SearchView;
use crate::{
    state::jobs::{self, JobHandle},
    ui,
};

/// Rows shown of each table.
pub const ROWS_PER_TABLE: usize = 100;
/// It stops when it has this many. Nobody reads more.
pub const MOST: usize = 10_000;

/// What became of one table.
#[derive(Clone, Debug, PartialEq)]
pub enum Fate {
    Waiting,
    Searching,
    /// None of its columns can hold the value.
    Skipped,
    Found(usize),
    Failed(String),
}

pub async fn session(connection: &Connection) -> Result<Session, QueryError> {
    let failed = |error: ConnectError| QueryError::new(error.message);
    let session = connection.open_session().recv().await;
    let session = session.map_err(|_| QueryError::new("The connection was closed."))?;
    session.map_err(failed)
}

/// Starts it and gives the number of the job. The view hears about each table.
pub fn start(
    view: WeakEntity<SearchView>,
    connection: Connection,
    search: ValueSearch,
    tables: Vec<(usize, SearchTable)>,
    cx: &mut App,
) -> u64 {
    // The value could be personal, so the title doesn't name it.
    let title = format!("Search in {}", ui::count(tables.len(), "table", "tables"));
    jobs::start(title, cx, async move |job, cx| {
        let result = work(&view, connection, search, tables, job, cx).await;
        let _ = view.update(cx, |view, cx| view.ended(cx));
        result
    })
}

async fn work(
    view: &WeakEntity<SearchView>,
    connection: Connection,
    search: ValueSearch,
    tables: Vec<(usize, SearchTable)>,
    job: JobHandle,
    cx: &mut AsyncApp,
) -> Result<(), QueryError> {
    let Some(admin) = connection.driver().administration() else {
        return Ok(());
    };
    let session = session(&connection).await?;
    for setting in admin.search_settings(connection.server(), &search) {
        session.fetch(&setting).await?;
    }
    let count = tables.len();
    let mut found = 0;
    for (done, (ix, table)) in tables.into_iter().enumerate() {
        let progress = done as f32 / count as f32;
        job.report(Some(progress), table.name.to_string(), cx);
        let Some(query) = admin.search_table(&search, &table) else {
            tell(view, ix, Fate::Skipped, Vec::new(), cx)?;
            continue;
        };
        tell(view, ix, Fate::Searching, Vec::new(), cx)?;
        // Most servers stop by themselves, a file has nobody who does. Giving
        // up on a query cancels it.
        let limit = search.time_per_table + Duration::from_secs(1);
        let late = async {
            cx.background_executor().timer(limit).await;
            let seconds = search.time_per_table.as_secs();
            Err(QueryError::new(format!("Took longer than {seconds} s.")))
        };
        let answer = futures_lite::future::or(session.fetch(&query.sql), late).await;
        let (fate, hits) = match answer {
            Ok(rows) => {
                let hits: Vec<_> = rows.iter().map(|row| query.hit(&table.name, row)).collect();
                (Fate::Found(hits.len()), hits)
            }
            Err(error) if session.is_closed() => return Err(error),
            // The others may still work.
            Err(error) => (Fate::Failed(error.message), Vec::new()),
        };
        found += hits.len();
        tell(view, ix, fate, hits, cx)?;
        if found >= MOST {
            break;
        }
    }
    Ok(())
}

/// Fails if the tab was closed, which ends the search.
fn tell(
    view: &WeakEntity<SearchView>,
    table: usize,
    fate: Fate,
    hits: Vec<SearchHit>,
    cx: &mut AsyncApp,
) -> Result<(), QueryError> {
    let told = view.update(cx, |view, cx| view.heard(table, fate, hits, cx));
    told.map_err(|_| QueryError::new("The tab was closed."))
}
