use std::{sync::Arc, task::Poll, time::Duration};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, Stream as _, StreamExt, TryStreamExt};
use tokio_postgres::{
    Client, SimpleQueryMessage,
    error::{DbError, ErrorPosition},
};

use super::{
    columns,
    connect::{Route, cancel},
    dialect::RULES,
    tap::Notes,
};
use crate::{
    ColumnInfo, DriverConnection, Notice, Outcome, QueryError, ServerInfo,
    dialect::{TokenKind, tokens},
    session::{CopyChunk, CopyError, CopySink, CopySource, CopyStep, Output, Status, Step},
};

pub(super) struct PgConnection {
    client: Client,
    route: Route,
    status: Arc<Status>,
    notes: Notes,
    notices: async_channel::Receiver<Notice>,
    server: ServerInfo,
    /// Queries sent so far. Nearly everything goes through the simple
    /// protocol, where each gets exactly one "ready for query", which
    /// [`Notes`] relies on. Copying doesn't, and [counts](Self::catch_up) then.
    queries: u64,
}

impl PgConnection {
    pub fn new(
        client: Client,
        route: Route,
        status: Arc<Status>,
        notes: Notes,
        notices: async_channel::Receiver<Notice>,
        server: ServerInfo,
    ) -> Self {
        Self {
            client,
            route,
            status,
            notes,
            notices,
            server,
            queries: 0,
        }
    }

    async fn pass_on_notices(&self, output: &mut Output) {
        while let Ok(notice) = self.notices.try_recv() {
            output.notice(notice).await;
        }
    }
}

/// How long to wait for a cancelled statement to end before asking again.
const CANCEL_AGAIN: Duration = Duration::from_secs(1);

/// What comes from the server while a statement runs.
enum Said {
    Message(Result<SimpleQueryMessage, tokio_postgres::Error>),
    Notice(Notice),
}

#[async_trait]
impl DriverConnection for PgConnection {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn status(&self) -> Arc<Status> {
        self.status.clone()
    }

    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError> {
        if copies_through_client(statement).is_some() {
            return Err(QueryError::new(
                "COPY from stdin or to stdout has no file to work with here. \
                 Use import or export instead.",
            ));
        }
        let messages = self.client.simple_query_raw(statement).await;
        let messages = messages.map_err(|error| in_statement(describe(&error), statement))?;
        self.queries += 1;
        let mut messages = std::pin::pin!(messages);
        let mut notices = std::pin::pin!(self.notices.clone());
        // What the server says along the way is passed on at once, not only
        // when a long statement ends.
        let mut said = futures_util::stream::poll_fn(|cx| {
            if let Poll::Ready(message) = messages.as_mut().poll_next(cx) {
                return Poll::Ready(message.map(Said::Message));
            }
            match notices.as_mut().poll_next(cx) {
                Poll::Ready(Some(notice)) => Poll::Ready(Some(Said::Notice(notice))),
                _ => Poll::Pending,
            }
        });
        let mut outcome = Outcome::default();
        let mut failed = None;
        let mut again: Option<tokio::time::Interval> = None;
        loop {
            let step = match &mut again {
                None => output.next(&mut said).await,
                Some(again) => tokio::select! {
                    biased;
                    step = output.next(&mut said) => step,
                    _ = again.tick() => {
                        cancel(&self.client, &self.route).await;
                        continue;
                    }
                },
            };
            let message = match step {
                Step::Message(Some(Said::Notice(notice))) => {
                    output.notice(notice).await;
                    continue;
                }
                Step::Message(Some(Said::Message(message))) => Some(message),
                Step::Message(None) => None,
                Step::Cancel => {
                    // No rows come after this, so nothing gets lost when the
                    // wait for the next message is given up.
                    output.flush().await;
                    cancel(&self.client, &self.route).await;
                    // It may have been faster than the statement.
                    let first = tokio::time::Instant::now() + CANCEL_AGAIN;
                    again = Some(tokio::time::interval_at(first, CANCEL_AGAIN));
                    continue;
                }
            };
            match message {
                Some(Ok(SimpleQueryMessage::Row(row))) => {
                    output.row(|| (0..row.len()).map(|ix| row.get(ix))).await;
                }
                Some(Ok(SimpleQueryMessage::RowDescription(names))) => {
                    let described = self.notes.next_columns(self.queries);
                    let columns = match described {
                        Some(raw) if raw.len() == names.len() => {
                            raw.into_iter().map(columns::describe).collect()
                        }
                        // Can't happen, but names alone are still useful.
                        _ => names.iter().map(|column| untyped(column.name())).collect(),
                    };
                    output.start_result(columns).await;
                }
                Some(Ok(SimpleQueryMessage::CommandComplete(rows))) => {
                    outcome.rows = rows;
                    outcome.tag = self.notes.next_tag(self.queries);
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    let goes_on = failed.is_none() && error.as_db_error().is_some();
                    let error = failed.unwrap_or_else(|| in_statement(describe(&error), statement));
                    if !goes_on {
                        self.pass_on_notices(output).await;
                        return Err(error);
                    }
                    // The server isn't done before it says so.
                    failed = Some(error);
                }
                None => {
                    self.pass_on_notices(output).await;
                    return match failed {
                        Some(error) => Err(error),
                        None => Ok(outcome),
                    };
                }
            }
        }
    }

    /// The extended protocol takes a single statement and only plans it once it
    /// is run, so nothing in it can have an effect.
    async fn examine(&mut self, statement: &str) -> Option<Result<(), QueryError>> {
        let result = self.client.prepare_typed(statement, &[]).await;
        self.catch_up().await;
        Some(match result {
            Ok(_) => Ok(()),
            Err(error) => Err(in_statement(describe(&error), statement)),
        })
    }

    async fn copy_in(
        &mut self,
        statement: &str,
        rows: &mut CopySource,
    ) -> Result<Outcome, CopyError> {
        expect_copy(statement, Copies::In)?;
        let result = self.send_rows(statement, rows).await;
        self.finish_copy(statement, result).await
    }

    async fn copy_out(
        &mut self,
        statement: &str,
        rows: &mut CopySink,
    ) -> Result<Outcome, CopyError> {
        expect_copy(statement, Copies::Out)?;
        let result = self.receive_rows(statement, rows).await;
        self.finish_copy(statement, result).await
    }
}

/// Why copying ended early.
enum Stopped {
    Server(tokio_postgres::Error),
    Cancelled,
}

impl From<tokio_postgres::Error> for Stopped {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Server(error)
    }
}

/// How long a statement may go on after it was told to stop.
const ASK_AGAIN: std::time::Duration = std::time::Duration::from_millis(500);

/// Pieces are handed on once they have this size.
const CHUNK: usize = 128 * 1024;

impl PgConnection {
    async fn send_rows(&self, statement: &str, rows: &mut CopySource) -> Result<(), Stopped> {
        let errors = self.notes.errors();
        let start = self.client.copy_in::<_, Bytes>(statement);
        let sink = self.or_cancel(start, rows.aborted()).await?;
        let mut sink = std::pin::pin!(Some(sink));
        loop {
            let step = match rows.next().await {
                CopyStep::End => break,
                CopyStep::Abort => None,
                CopyStep::Data(data) => {
                    let Some(open) = sink.as_mut().as_pin_mut() else {
                        break;
                    };
                    let mut open = open;
                    tokio::select! {
                        sent = open.feed(data) => Some(sent),
                        () = rows.aborted() => None,
                    }
                }
            };
            match step {
                Some(sent) => sent?,
                None => {
                    // It may be busy with the rows it has, or wait for more.
                    cancel(&self.client, &self.route).await;
                    sink.set(None);
                    return Err(Stopped::Cancelled);
                }
            }
            // The rest would only be thrown away. Finishing returns the error.
            if self.notes.errors() > errors {
                break;
            }
        }
        if let Some(open) = sink.as_mut().as_pin_mut() {
            self.or_cancel(open.finish(), rows.aborted()).await?;
        }
        Ok(())
    }

    async fn receive_rows(&self, statement: &str, rows: &mut CopySink) -> Result<(), Stopped> {
        let start = self.client.copy_out(statement);
        let stream = self.or_cancel(start, rows.aborted()).await?;
        let mut stream = std::pin::pin!(stream);
        let mut data = BytesMut::with_capacity(CHUNK);
        let mut count = 0;
        loop {
            let row = self.or_cancel(stream.try_next(), rows.aborted()).await?;
            if let Some(row) = &row {
                // The server sends each row as a message.
                data.extend_from_slice(row);
                count += 1;
            }
            if data.len() >= CHUNK || (row.is_none() && count > 0) {
                let chunk = CopyChunk {
                    data: std::mem::replace(&mut data, BytesMut::with_capacity(CHUNK)).freeze(),
                    rows: std::mem::take(&mut count),
                };
                if !rows.send(chunk).await {
                    cancel(&self.client, &self.route).await;
                    while let Some(Ok(_)) = stream.next().await {}
                    return Err(Stopped::Cancelled);
                }
            }
            if row.is_none() {
                return Ok(());
            }
        }
    }

    /// Waits for the server to the end, but tells it to stop once `aborted`.
    async fn or_cancel<T>(
        &self,
        work: impl Future<Output = Result<T, tokio_postgres::Error>>,
        aborted: impl Future<Output = ()>,
    ) -> Result<T, Stopped> {
        let mut work = std::pin::pin!(work);
        tokio::select! {
            biased;
            result = &mut work => return Ok(result?),
            () = aborted => {}
        }
        // The server ignores a request that comes before the statement has begun.
        loop {
            cancel(&self.client, &self.route).await;
            // Too late to stop it, or stopped: nobody wants the result.
            if tokio::time::timeout(ASK_AGAIN, &mut work).await.is_ok() {
                return Err(Stopped::Cancelled);
            }
        }
    }

    async fn finish_copy(
        &mut self,
        statement: &str,
        result: Result<(), Stopped>,
    ) -> Result<Outcome, CopyError> {
        self.catch_up().await;
        while self.notices.try_recv().is_ok() {}
        let tag = self.notes.last_tag();
        match result {
            Ok(()) => {
                let count = tag.as_deref().and_then(|tag| tag.rsplit(' ').next());
                Ok(Outcome {
                    rows: count.and_then(|count| count.parse().ok()).unwrap_or(0),
                    tag,
                })
            }
            Err(Stopped::Cancelled) => Err(QueryError::new("Cancelled.").into()),
            Err(Stopped::Server(error)) => {
                let place = error.as_db_error().and_then(DbError::where_);
                let (row, column) = place.map(place_of_error).unwrap_or_default();
                Err(CopyError {
                    error: in_statement(describe(&error), statement),
                    row,
                    column,
                })
            }
        }
    }

    /// Waits until the server is done with everything, however many messages
    /// that took, and counts from there.
    async fn catch_up(&mut self) {
        // An empty query is allowed even in a failed transaction. If it fails,
        // it was hit by a cancel request or the connection is gone.
        let _ = self.client.simple_query("").await;
        self.queries = self.notes.finished();
    }
}

/// `COPY otters, line 3, column age: "old"`, in the server's language. Names
/// aren't quoted, so this is only a hint.
fn place_of_error(place: &str) -> (Option<u64>, Option<String>) {
    let place = place.lines().find(|line| line.starts_with("COPY "));
    let mut parts = place.unwrap_or_default().split(", ").skip(1);
    let row = parts.by_ref().find_map(|part| {
        let (_, number) = part.split_once(' ')?;
        let digits = number.split(':').next()?;
        digits.parse().ok()
    });
    let column = parts.next().and_then(|part| {
        let (_, name) = part.split_once(' ')?;
        Some(name.split(": ").next()?.to_owned())
    });
    (row, column)
}

fn untyped(name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        ..ColumnInfo::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copies {
    In,
    Out,
}

/// Whether the statement would make the server wait for data from here, or
/// send some that `tokio-postgres` only expects from its own methods.
fn copies_through_client(statement: &str) -> Option<Copies> {
    let mut words = tokens(statement, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| &statement[token.range]);
    let is = |word: &str, other: &str| word.eq_ignore_ascii_case(other);
    if !words.next().is_some_and(|word| is(word, "copy")) {
        return None;
    }
    let words: Vec<_> = words.collect();
    words.windows(2).find_map(|pair| match pair {
        [from, stdin] if is(from, "from") && is(stdin, "stdin") => Some(Copies::In),
        [to, stdout] if is(to, "to") && is(stdout, "stdout") => Some(Copies::Out),
        _ => None,
    })
}

fn expect_copy(statement: &str, wanted: Copies) -> Result<(), QueryError> {
    if copies_through_client(statement) == Some(wanted) {
        return Ok(());
    }
    Err(QueryError::new(match wanted {
        Copies::In => "This isn't a COPY from stdin.",
        Copies::Out => "This isn't a COPY to stdout.",
    }))
}

/// Turns the position, which Postgres counts in characters from 1, into an
/// offset in bytes.
fn in_statement(mut error: QueryError, statement: &str) -> QueryError {
    error.offset = error.offset.map(|position| {
        statement
            .char_indices()
            .nth(position.saturating_sub(1))
            .map_or(statement.len(), |(offset, _)| offset)
    });
    error
}

/// The offset of the result still counts as Postgres does.
pub(super) fn describe(error: &tokio_postgres::Error) -> QueryError {
    if let Some(db) = error.as_db_error() {
        let mut message = format!("{}: {} ({})", db.severity(), db.message(), db.code().code());
        if let Some(detail) = db.detail() {
            message.push_str(&format!("\n{detail}"));
        }
        if let Some(hint) = db.hint() {
            message.push_str(&format!("\nHint: {hint}"));
        }
        return QueryError {
            message,
            code: Some(db.code().code().to_owned()),
            offset: match db.position() {
                Some(ErrorPosition::Original(position)) => Some(*position as usize),
                _ => None,
            },
            context: db.where_().map(Into::into),
        };
    }
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !message.contains(&cause_text) {
            message.push_str(&format!(": {cause_text}"));
        }
        source = cause.source();
    }
    QueryError::new(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_copying_through_the_client() {
        let copies = copies_through_client;
        assert_eq!(copies("copy a from stdin"), Some(Copies::In));
        assert_eq!(
            copies("/* a */ COPY (select 1) TO /* b */ STDOUT csv"),
            Some(Copies::Out)
        );
        assert_eq!(copies("copy a to '/tmp/stdout'"), None);
        assert_eq!(copies("select 'copy a from stdin'"), None);
    }

    #[test]
    fn finds_the_row_that_was_refused() {
        let place = |text| place_of_error(text);
        assert_eq!(
            place("COPY otters, line 3, column age: \"a, line 9\""),
            (Some(3), Some("age".to_owned()))
        );
        assert_eq!(place("COPY otters, Zeile 12"), (Some(12), None));
        assert_eq!(place("COPY otters, line 4: \"1\t2\""), (Some(4), None));
        assert_eq!(place("SQL function \"f\" statement 1"), (None, None));
    }

    #[test]
    fn positions_count_characters() {
        let error = |position| QueryError {
            offset: Some(position),
            ..QueryError::default()
        };
        assert_eq!(in_statement(error(3), "é🦦x").offset, Some(6));
        assert_eq!(in_statement(error(99), "é").offset, Some(2));
    }
}
