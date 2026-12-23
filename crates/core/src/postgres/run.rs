use std::sync::Arc;

use async_trait::async_trait;
use tokio_postgres::{Client, SimpleQueryMessage, error::ErrorPosition};

use super::{
    columns,
    connect::{Route, cancel},
    dialect::RULES,
    tap::Notes,
};
use crate::{
    ColumnInfo, DriverConnection, Notice, Outcome, QueryError, ServerInfo,
    dialect::{TokenKind, tokens},
    session::{Output, Status, Step},
};

pub(super) struct PgConnection {
    client: Client,
    route: Route,
    status: Arc<Status>,
    notes: Notes,
    notices: async_channel::Receiver<Notice>,
    server: ServerInfo,
    /// Queries sent so far. Everything goes through the simple protocol, where
    /// each gets exactly one "ready for query", which [`Notes`] relies on.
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

#[async_trait]
impl DriverConnection for PgConnection {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn status(&self) -> Arc<Status> {
        self.status.clone()
    }

    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError> {
        if copies_through_client(statement) {
            return Err(QueryError::new(
                "COPY from stdin or to stdout isn't supported in the editor yet.",
            ));
        }
        let messages = self.client.simple_query_raw(statement).await;
        let messages = messages.map_err(|error| in_statement(describe(&error), statement))?;
        self.queries += 1;
        let mut messages = std::pin::pin!(messages);
        let mut outcome = Outcome::default();
        let mut failed = None;
        loop {
            let message = match output.next(&mut messages).await {
                Step::Message(message) => message,
                Step::Cancel => {
                    cancel(&self.client, &self.route).await;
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
}

fn untyped(name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        ..ColumnInfo::default()
    }
}

/// The server would wait for data that never comes, or send some that
/// `tokio-postgres` doesn't expect here.
fn copies_through_client(statement: &str) -> bool {
    let mut words = tokens(statement, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| &statement[token.range]);
    let is = |word: &str, other: &str| word.eq_ignore_ascii_case(other);
    if !words.next().is_some_and(|word| is(word, "copy")) {
        return false;
    }
    let words: Vec<_> = words.collect();
    words.windows(2).any(|pair| {
        (is(pair[0], "from") && is(pair[1], "stdin"))
            || (is(pair[0], "to") && is(pair[1], "stdout"))
    })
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
        assert!(copies_through_client("copy a from stdin"));
        assert!(copies_through_client(
            "/* a */ COPY (select 1) TO /* b */ STDOUT csv"
        ));
        assert!(!copies_through_client("copy a to '/tmp/stdout'"));
        assert!(!copies_through_client("select 'copy a from stdin'"));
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
