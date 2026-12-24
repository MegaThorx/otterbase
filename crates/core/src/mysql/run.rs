use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt as _;

use super::{
    columns::{self, Reader},
    connect::{Agreed, Greeting, IDENTITY, READ_ONLY, Route, STOP_TIMEOUT},
    dialect::{MySqlDialect, names},
    packets::{self, Done, Fields, RawColumn},
    place,
    stream::{self, Answer, PING, Packets, QUERY, Writer, garbled, lost},
};
use crate::{
    Dialect as _, DriverConnection, Notice, Outcome, QueryError, ServerInfo, TransactionState,
    session::{CopyError, CopySource, CopyStep, Output, Status, Step},
};

pub(super) struct MySqlConnection {
    packets: Packets,
    writer: Writer,
    agreed: Agreed,
    stopper: Stopper,
    status: Arc<Status>,
    server: ServerInfo,
    read_only: bool,
}

/// What became of the wish to stop a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// The server was never asked, so it goes on.
    No,
    Yes,
    /// It was asked but didn't answer, so the request can still arrive.
    Unknown,
}

/// Reaches the same server again to stop what a session is doing.
struct Stopper {
    route: Route,
    /// The server's number for the session.
    session: u64,
    identity: String,
}

impl Stopper {
    /// Asks the server, over a connection of its own, to stop the statement.
    async fn stop(&self, statement: &str, wanted: bool) -> Stopped {
        let mut sent = false;
        let request = async {
            let (mut channel, agreed) = self.route.reopen().await.ok()?;
            let old = agreed.old_ends;
            // Behind a load balancer this can be another server, where the same
            // number belongs to somebody else.
            let sql = format!("select {IDENTITY}");
            let rows = stream::query(&mut channel, &sql, old).await.ok()?;
            if rows.first()?.first()?.as_deref() != Some(self.identity.as_str()) {
                return None;
            }
            if !wanted && !only_reads(&mut channel, statement, self.session, old).await? {
                channel.close().await;
                return None;
            }
            sent = true;
            let killed =
                stream::execute(&mut channel, &format!("kill query {}", self.session)).await;
            channel.close().await;
            // An error is an answer too, unless the connection broke.
            match killed {
                Ok(()) => Some(true),
                Err(error) => error.code.is_some().then_some(false),
            }
        };
        let answer = tokio::time::timeout(STOP_TIMEOUT, request).await;
        match answer {
            Ok(Some(true)) => Stopped::Yes,
            Ok(Some(false)) => Stopped::No,
            _ if sent => Stopped::Unknown,
            _ => Stopped::No,
        }
    }
}

impl MySqlConnection {
    pub fn new(
        packets: Packets,
        writer: Writer,
        agreed: Agreed,
        route: Route,
        status: Arc<Status>,
        greeting: Greeting,
        read_only: bool,
    ) -> Self {
        Self {
            packets,
            writer,
            agreed,
            stopper: Stopper {
                route,
                session: greeting.id,
                identity: greeting.identity,
            },
            status,
            server: greeting.info,
            read_only,
        }
    }

    /// Runs a statement and returns what it says once the server is done.
    async fn exchange(
        &mut self,
        statement: &str,
        output: &mut Output,
        stopped: &mut Stopped,
    ) -> Result<Outcome, QueryError> {
        self.writer
            .command(QUERY, statement)
            .await
            .map_err(|error| self.gone(lost(error)))?;
        let mut outcome = Outcome::default();
        let mut problem = None;
        loop {
            let packet = self.next(statement, output, stopped).await?;
            let done = match packet.first() {
                Some(0) => {
                    let done = Done::parse(&packet).ok_or_else(|| self.confused())?;
                    outcome.rows += done.affected;
                    if !done.info.is_empty() {
                        outcome.tag = Some(done.info.clone());
                    }
                    done
                }
                Some(0xff) => return Err(packets::error(&packet)),
                Some(0xfb) => {
                    // The server wants a file from this computer. It only gets
                    // rows of ours, see `copy_in`. An empty one gets us on.
                    let sequence = self.packets.sequence();
                    self.writer
                        .reply(sequence, &[])
                        .await
                        .map_err(|error| self.gone(lost(error)))?;
                    problem = Some(QueryError::new(
                        "LOAD DATA LOCAL isn't supported in the editor yet.",
                    ));
                    continue;
                }
                _ => {
                    let count = Fields(&packet).length().ok_or_else(|| self.confused())?;
                    let (rows, done) = self
                        .result(count, statement, output, stopped, &mut problem)
                        .await?;
                    outcome.rows += rows;
                    done
                }
            };
            self.note_transaction(&done);
            if done.more_results() {
                continue;
            }
            if done.warnings > 0 {
                self.pass_on_warnings(statement, output).await;
            }
            return match problem {
                Some(problem) => Err(problem),
                None => Ok(outcome),
            };
        }
    }

    /// Reads one result set to its end.
    async fn result(
        &mut self,
        count: u64,
        statement: &str,
        output: &mut Output,
        stopped: &mut Stopped,
        problem: &mut Option<QueryError>,
    ) -> Result<(u64, Done), QueryError> {
        let mut raw = Vec::new();
        for _ in 0..count {
            let packet = self.next(statement, output, stopped).await?;
            if packets::is_error(&packet) {
                return Err(packets::error(&packet));
            }
            let column = RawColumn::parse(&packet, self.agreed.extended);
            raw.push(column.ok_or_else(|| self.confused())?);
        }
        if self.agreed.old_ends {
            self.next(statement, output, stopped).await?;
        }
        let reader = Reader::new(&raw);
        output
            .start_result(raw.into_iter().map(columns::describe).collect())
            .await;
        let mut rows = 0;
        loop {
            let packet = self.next(statement, output, stopped).await?;
            if packets::is_error(&packet) {
                return Err(packets::error(&packet));
            }
            if packets::is_end(&packet, self.agreed.old_ends) {
                let done = Done::parse_end(&packet, self.agreed.old_ends);
                return Ok((rows, done.ok_or_else(|| self.confused())?));
            }
            rows += 1;
            let cells = reader.row(&packet).ok_or_else(|| self.confused())?;
            if cells.iter().flatten().map(|cell| cell.len()).sum::<usize>() > LARGEST_ROW {
                problem.get_or_insert_with(|| QueryError::new("A row is too large to show."));
                continue;
            }
            output.row(|| cells.iter().map(Option::as_deref)).await;
        }
    }

    /// The next packet. If the statement is to be stopped, that is done first.
    async fn next(
        &mut self,
        statement: &str,
        output: &mut Output,
        stopped: &mut Stopped,
    ) -> Result<Bytes, QueryError> {
        loop {
            match output.next(&mut self.packets).await {
                Step::Message(Some(packet)) => return Ok(packet),
                Step::Message(None) => {
                    let text = "The connection was closed by the server.";
                    return Err(self.gone(QueryError::new(text)));
                }
                Step::Cancel => {
                    // Without an answer, it isn't known what a second request
                    // would hit.
                    if *stopped != Stopped::Unknown {
                        let wanted = output.is_cancelled();
                        let again = self.stopper.stop(statement, wanted).await;
                        // Once sent, one can still be on its way.
                        if again != Stopped::No {
                            *stopped = again;
                        }
                    }
                }
            }
        }
    }

    /// Runs statements that take up whatever is left of a request to stop, as
    /// that can arrive after the statement it was meant for has ended.
    async fn settle(&mut self) -> Result<(), QueryError> {
        const INTERRUPTED: &str = "1317";
        for _ in 0..3 {
            match self.ask("do 0").await {
                Ok(_) => return Ok(()),
                Err(error) if error.code.as_deref() == Some(INTERRUPTED) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Runs a small statement of our own, unseen by the user.
    async fn ask(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>, QueryError> {
        self.send(QUERY, sql).await?;
        let mut answer = Answer::new(self.agreed.old_ends);
        loop {
            let packet = self.receive().await?;
            if let Some(rows) = answer.packet(&packet)? {
                return Ok(rows);
            }
        }
    }

    async fn send(&mut self, command: u8, text: &str) -> Result<(), QueryError> {
        let sent = self.writer.command(command, text).await;
        sent.map_err(|error| self.gone(lost(error)))
    }

    async fn receive(&mut self) -> Result<Bytes, QueryError> {
        let packet = self.packets.next().await;
        packet.ok_or_else(|| self.gone(QueryError::new("The connection was closed.")))
    }

    /// An error doesn't say what became of the transaction, and some, such as a
    /// deadlock, end it.
    async fn refresh_transaction(&mut self) -> Result<(), QueryError> {
        self.send(PING, "").await?;
        let packet = self.receive().await?;
        if let Some(done) = Done::parse(&packet) {
            self.note_transaction(&done);
        }
        Ok(())
    }

    fn note_transaction(&self, done: &Done) {
        self.status.set_transaction(match done.in_transaction() {
            true => TransactionState::Open,
            false => TransactionState::None,
        });
    }

    async fn pass_on_warnings(&mut self, statement: &str, output: &mut Output) {
        // They would only be shown twice, and lost for `show warnings`.
        if MySqlDialect::first_word(statement) == "show" {
            return;
        }
        for row in self.ask("show warnings").await.unwrap_or_default() {
            let mut cells = row.into_iter().map(Option::unwrap_or_default);
            let mut next = || cells.next().unwrap_or_default();
            let (level, code, message) = (next(), next(), next());
            let notice = Notice {
                severity: level.to_uppercase(),
                message: format!("{message} ({code})"),
            };
            output.notice(notice).await;
        }
    }

    /// The connection can't be used any more.
    fn gone(&mut self, error: QueryError) -> QueryError {
        self.writer.close();
        self.status.set_closed();
        error
    }

    fn confused(&mut self) -> QueryError {
        self.gone(garbled())
    }
}

/// More doesn't fit a batch.
const LARGEST_ROW: usize = 1 << 30;

#[async_trait]
impl DriverConnection for MySqlConnection {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn status(&self) -> Arc<Status> {
        self.status.clone()
    }

    async fn run(&mut self, statement: &str, output: &mut Output) -> Result<Outcome, QueryError> {
        if self.status.is_closed() {
            return Err(self.gone(QueryError::new("The connection was closed.")));
        }
        // A function that an earlier query called may have switched read-only
        // mode off. An open transaction keeps the mode it has started with.
        if self.read_only
            && self.status.transaction() == TransactionState::None
            && !MySqlDialect::only_shows(statement)
        {
            self.ask(READ_ONLY).await?;
        }
        let mut stopped = Stopped::No;
        let result = self.exchange(statement, output, &mut stopped).await;
        if self.status.is_closed() {
            return result;
        }
        match stopped {
            Stopped::No => {}
            Stopped::Yes => self.settle().await?,
            Stopped::Unknown => {
                return Err(self.gone(QueryError::new(
                    "The server didn't confirm that it stopped, so the connection was closed.",
                )));
            }
        }
        match result {
            Err(mut error) => {
                self.refresh_transaction().await?;
                // Nothing but a comment for another version is no mistake.
                const EMPTY_QUERY: &str = "1065";
                if error.code.as_deref() == Some(EMPTY_QUERY) {
                    return Ok(Outcome::default());
                }
                error.offset = place::find(&error, statement);
                Err(error)
            }
            result => result,
        }
    }

    /// `LOAD DATA LOCAL`, whose file is what `rows` hands over: the server
    /// never gets to choose one of this computer. It takes values that don't
    /// fit as well as it can and only warns, so any warning takes back all.
    async fn copy_in(
        &mut self,
        statement: &str,
        rows: &mut CopySource,
    ) -> Result<Outcome, CopyError> {
        if self.status.is_closed() {
            return Err(self
                .gone(QueryError::new("The connection was closed."))
                .into());
        }
        let is_inside = self.status.transaction() != TransactionState::None;
        if self.read_only && !is_inside {
            self.ask(READ_ONLY).await?;
        }
        let (begin, undo, keep) = match is_inside {
            true => (
                "savepoint otterbase_load",
                "rollback to savepoint otterbase_load",
                "release savepoint otterbase_load",
            ),
            false => ("start transaction", "rollback", "commit"),
        };
        self.ask(begin).await?;
        let loaded = self.load(statement, rows).await;
        if self.status.is_closed() {
            return loaded;
        }
        match loaded {
            Ok(outcome) => {
                self.ask(keep).await?;
                self.refresh_transaction().await?;
                Ok(outcome)
            }
            Err(error) => {
                // A deadlock has taken back everything already.
                let _ = self.ask(undo).await;
                self.refresh_transaction().await?;
                Err(error)
            }
        }
    }
}

impl MySqlConnection {
    async fn load(&mut self, statement: &str, rows: &mut CopySource) -> Result<Outcome, CopyError> {
        self.send(QUERY, statement).await?;
        let packet = self.receive().await?;
        match packet.first() {
            Some(0xfb) => {}
            Some(0xff) => return Err(packets::error(&packet).into()),
            _ => return Err(self.confused().into()),
        }
        let mut sequence = self.packets.sequence();
        loop {
            match rows.next().await {
                CopyStep::Data(data) => {
                    // An empty packet would be the end.
                    for part in data.chunks(FILE_PART) {
                        let sent = self.writer.reply(sequence, part).await;
                        sent.map_err(|error| self.gone(lost(error)))?;
                        sequence = sequence.wrapping_add(1);
                    }
                }
                CopyStep::End => break,
                // There is no way to say that these rows are unwanted.
                CopyStep::Abort => {
                    return Err(self.gone(QueryError::new("Cancelled.")).into());
                }
            }
        }
        let sent = self.writer.reply(sequence, &[]).await;
        sent.map_err(|error| self.gone(lost(error)))?;
        let packet = tokio::select! {
            biased;
            packet = self.packets.next() => packet,
            () = rows.aborted() => {
                return Err(self.gone(QueryError::new("Cancelled.")).into());
            }
        };
        let Some(packet) = packet else {
            return Err(self
                .gone(QueryError::new("The connection was closed."))
                .into());
        };
        if packets::is_error(&packet) {
            return Err(packets::error(&packet).into());
        }
        let done = Done::parse(&packet).ok_or_else(|| self.confused())?;
        self.note_transaction(&done);
        if done.warnings > 0 {
            for row in self.ask("show warnings").await? {
                let mut cells = row.into_iter().map(Option::unwrap_or_default);
                let mut next = || cells.next().unwrap_or_default();
                let (level, code, message) = (next(), next(), next());
                // Such as spaces at the end that don't fit, which nobody misses.
                if level != "Note" {
                    let mut error = QueryError::new(message);
                    error.code = Some(code);
                    return Err(error.into());
                }
            }
        }
        Ok(Outcome {
            rows: done.affected,
            ..Outcome::default()
        })
    }
}

/// What goes into one packet of a file.
const FILE_PART: usize = 1 << 20;

/// Whether nothing the statement reads can write. Its own text was checked
/// before, but it can read views, and these can call functions.
async fn only_reads(
    channel: &mut stream::Channel,
    statement: &str,
    session: u64,
    old_ends: bool,
) -> Option<bool> {
    let sql = format!("select db from information_schema.processlist where id = {session}");
    let rows = stream::query(channel, &sql, old_ends).await.ok()?;
    let mut schemas: BTreeSet<String> = rows.into_iter().flatten().flatten().collect();
    let mut seen = BTreeSet::new();
    let mut to_check = names(statement);
    while !to_check.is_empty() {
        schemas.extend(to_check.iter().cloned());
        let list = |names: &BTreeSet<String>| {
            let quoted: Vec<_> = names
                .iter()
                .map(|name| MySqlDialect.quote_literal(name))
                .collect();
            quoted.join(",")
        };
        let sql = format!(
            "select view_definition from information_schema.views \
             where table_schema in ({}) and table_name in ({})",
            list(&schemas),
            list(&to_check),
        );
        let rows = stream::query(channel, &sql, old_ends).await.ok()?;
        seen.append(&mut to_check);
        for definition in rows.into_iter().flatten() {
            // Without the right to see it, it is empty.
            let definition = definition.filter(|definition| !definition.is_empty())?;
            if !MySqlDialect.only_reads(&definition) {
                return Some(false);
            }
            to_check.extend(names(&definition));
        }
        to_check.retain(|name| !seen.contains(name));
    }
    Some(true)
}
