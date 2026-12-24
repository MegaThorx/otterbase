//! Reads along with a connection for what `tokio-postgres` leaves out.
//!
//! The simple query protocol is the only one that takes any statement and
//! returns every value as the server prints it. The server also describes each
//! result's column types there, but `tokio-postgres` drops that part, along
//! with the command tag and the transaction status. [`Tap`] sits under it,
//! looks at the header of each message going by, and keeps a copy of the few
//! that hold these. Nothing is sent, delayed, or changed, with one exception:
//! a second "ready for query" in a row is left out. Its `copy_in` asks for one
//! too many if the server refuses before it reads any rows, and it would then
//! give up the connection.

use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, ready},
};

use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::message::backend::Message;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{TransactionState, session::Status, transport::BoxIo};

/// Longer messages of the interesting kinds don't occur: a result has at most
/// 1,664 columns with names of 63 bytes.
const MAX_CAPTURE: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct RawColumn {
    pub name: String,
    pub table_id: u32,
    pub column_number: i16,
    pub type_id: u32,
    pub type_modifier: i32,
}

/// What was seen since the query that is being read was sent.
#[derive(Default)]
struct Seen {
    /// How often the server reported being ready for a query. It does once at
    /// the start and then once per query, so this tells which query a message
    /// belongs to, even if the messages of an earlier one arrive late.
    ready: u64,
    columns: VecDeque<(u64, Vec<RawColumn>)>,
    tags: VecDeque<(u64, String)>,
    /// How many errors the server reported.
    errors: u64,
}

#[derive(Clone, Default)]
pub(super) struct Notes(Arc<Mutex<Seen>>);

impl Notes {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The description of the next result of query number `query`, counted
    /// from 1.
    pub fn next_columns(&self, query: u64) -> Option<Vec<RawColumn>> {
        next(&mut self.seen().columns, query)
    }

    /// How many queries the server is done with.
    pub fn finished(&self) -> u64 {
        self.seen().ready.saturating_sub(1)
    }

    /// The last command tag of any query, forgetting all of them.
    pub fn last_tag(&self) -> Option<String> {
        self.seen().tags.drain(..).next_back().map(|(_, tag)| tag)
    }

    /// Grows with each error, for noticing one before it is read.
    pub fn errors(&self) -> u64 {
        self.seen().errors
    }

    /// The command tag of the next finished statement of query number `query`.
    pub fn next_tag(&self, query: u64) -> Option<String> {
        next(&mut self.seen().tags, query)
    }
}

fn next<T>(queue: &mut VecDeque<(u64, T)>, query: u64) -> Option<T> {
    while queue.front().is_some_and(|(of, _)| *of < query) {
        queue.pop_front();
    }
    match queue.front() {
        Some((of, _)) if *of == query => queue.pop_front().map(|(_, value)| value),
        _ => None,
    }
}

pub(super) struct Tap {
    stream: BoxIo,
    scanner: Scanner,
}

impl Tap {
    /// `stream` must be readable, and at the very start of the protocol.
    pub fn new(stream: BoxIo, status: Arc<Status>) -> (Self, Notes) {
        let notes = Notes::default();
        let scanner = Scanner {
            header: [0; 5],
            header_len: 0,
            left: 0,
            capture: None,
            after_ready: false,
            surplus: false,
            notes: notes.clone(),
            status,
        };
        (Self { stream, scanner }, notes)
    }
}

struct Scanner {
    header: [u8; 5],
    header_len: usize,
    /// Bytes of the current message still to come.
    left: usize,
    capture: Option<BytesMut>,
    /// Nothing but unrelated messages came since the last "ready for query".
    after_ready: bool,
    /// The current message is to be left out.
    surplus: bool,
    notes: Notes,
    status: Arc<Status>,
}

impl Scanner {
    /// Reads along, moves what should be passed on to the front, and returns
    /// how much that is.
    fn scan(&mut self, bytes: &mut [u8]) -> usize {
        let (mut read, mut kept) = (0, 0);
        while read < bytes.len() {
            let len = self.step(&bytes[read..]);
            if !self.surplus {
                if kept != read {
                    bytes.copy_within(read..read + len, kept);
                }
                kept += len;
            }
            read += len;
        }
        kept
    }

    /// Takes at most the rest of one header or one message.
    fn step(&mut self, bytes: &[u8]) -> usize {
        if self.header_len == 0 {
            let tag = bytes[0];
            self.surplus = tag == b'Z' && self.after_ready;
            // Notices, notifications, and settings can come at any time.
            if !matches!(tag, b'N' | b'A' | b'S') {
                self.after_ready = tag == b'Z';
            }
            if tag == b'E' {
                self.notes.seen().errors += 1;
            }
        }
        if self.header_len < 5 {
            // Rows are most of the traffic, and nearly all of their headers
            // are in one piece.
            let take = (5 - self.header_len).min(bytes.len());
            self.header[self.header_len..self.header_len + take].copy_from_slice(&bytes[..take]);
            self.header_len += take;
            if self.header_len == 5 {
                let [tag, len @ ..] = self.header;
                self.left = (u32::from_be_bytes(len) as usize).saturating_sub(4);
                let wanted = matches!(tag, b'T' | b'C' | b'Z' | b'S')
                    && self.left <= MAX_CAPTURE
                    && !self.surplus;
                self.capture = wanted.then(|| BytesMut::from(&self.header[..]));
                self.end();
            }
            return take;
        }
        let take = self.left.min(bytes.len());
        if let Some(capture) = &mut self.capture {
            capture.extend_from_slice(&bytes[..take]);
        }
        self.left -= take;
        self.end();
        take
    }

    fn end(&mut self) {
        if self.left == 0 {
            self.header_len = 0;
            if let Some(message) = self.capture.take() {
                self.note(message);
            }
        }
    }

    /// A message that can't be read is left for `tokio-postgres` to report.
    fn note(&self, mut message: BytesMut) {
        let Ok(Some(message)) = Message::parse(&mut message) else {
            return;
        };
        match message {
            Message::RowDescription(body) => {
                let columns = body.fields().map(|field| {
                    Ok(RawColumn {
                        name: field.name().to_owned(),
                        table_id: field.table_oid(),
                        column_number: field.column_id(),
                        type_id: field.type_oid(),
                        type_modifier: field.type_modifier(),
                    })
                });
                let mut seen = self.notes.seen();
                let query = seen.ready;
                seen.columns
                    .push_back((query, columns.collect().unwrap_or_default()));
            }
            Message::CommandComplete(body) => {
                let mut seen = self.notes.seen();
                let query = seen.ready;
                let tag = body.tag().unwrap_or_default().to_owned();
                seen.tags.push_back((query, tag));
            }
            Message::ReadyForQuery(body) => {
                self.notes.seen().ready += 1;
                self.status.set_transaction(match body.status() {
                    b'T' => TransactionState::Open,
                    b'E' => TransactionState::Failed,
                    _ => TransactionState::None,
                });
            }
            Message::ParameterStatus(body)
                if body
                    .name()
                    .is_ok_and(|name| name == "default_transaction_read_only") =>
            {
                self.status
                    .set_writable(body.value().is_ok_and(|value| value == "off"));
            }
            _ => {}
        }
    }
}

impl AsyncRead for Tap {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        loop {
            ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
            let read = buf.filled().len() - before;
            let kept = self.scanner.scan(&mut buf.filled_mut()[before..]);
            buf.set_filled(before + kept);
            // Nothing at all would mean the end.
            if kept > 0 || read == 0 {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl AsyncWrite for Tap {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut message = vec![tag];
        message.extend((body.len() as u32 + 4).to_be_bytes());
        message.extend(body);
        message
    }

    fn column(name: &str, type_id: u32) -> Vec<u8> {
        let mut body = 1u16.to_be_bytes().to_vec();
        body.extend(name.as_bytes());
        body.push(0);
        body.extend(7u32.to_be_bytes());
        body.extend(2u16.to_be_bytes());
        body.extend(type_id.to_be_bytes());
        body.extend(4u16.to_be_bytes());
        body.extend((-1i32).to_be_bytes());
        body.extend(0u16.to_be_bytes());
        message(b'T', &body)
    }

    fn scanner() -> Scanner {
        let status = Arc::new(Status::default());
        Tap::new(Box::new(tokio::io::empty()), status).0.scanner
    }

    #[test]
    fn reads_messages_cut_anywhere() {
        let mut bytes = message(b'Z', b"I");
        bytes.extend(column("otter", 23));
        bytes.extend(message(b'D', &[1; 300]));
        bytes.extend(message(b'C', b"SELECT 1\0"));
        bytes.extend(message(b'S', b"default_transaction_read_only\0off\0"));
        bytes.extend(message(b'Z', b"T"));
        for size in 1..bytes.len() {
            let mut scanner = scanner();
            for piece in bytes.clone().chunks_mut(size) {
                assert_eq!(scanner.scan(piece), piece.len());
            }
            let columns = scanner.notes.next_columns(1).unwrap();
            assert_eq!(
                (columns[0].name.as_str(), columns[0].type_id),
                ("otter", 23)
            );
            assert_eq!((columns[0].table_id, columns[0].column_number), (7, 2));
            assert_eq!(scanner.notes.next_tag(1).as_deref(), Some("SELECT 1"));
            assert_eq!(scanner.status.transaction(), TransactionState::Open);
            assert!(scanner.status.is_writable());
        }
    }

    #[test]
    fn never_mixes_up_queries() {
        let mut scanner = scanner();
        scanner.scan(&mut message(b'Z', b"I"));
        scanner.scan(&mut column("late", 1));
        scanner.scan(&mut message(b'Z', b"I"));
        scanner.scan(&mut column("right", 1));
        assert_eq!(scanner.notes.next_columns(2).unwrap()[0].name, "right");
        assert_eq!(scanner.notes.next_columns(2), None);
    }

    #[test]
    fn leaves_out_a_second_ready() {
        let (ready, setting) = (message(b'Z', b"I"), message(b'S', b"a\0b\0"));
        let (error, closed) = (message(b'E', b"\0"), message(b'3', b""));
        let sent = [&error, &ready, &setting, &ready, &closed, &ready].map(|m| m.as_slice());
        let wanted = [&error, &ready, &setting, &closed, &ready].map(|m| m.as_slice());
        for size in 1..sent.concat().len() {
            let mut scanner = scanner();
            let mut kept = Vec::new();
            for piece in sent.concat().chunks_mut(size) {
                let len = scanner.scan(piece);
                kept.extend_from_slice(&piece[..len]);
            }
            assert_eq!(kept, wanted.concat());
            assert_eq!(scanner.notes.seen().ready, 2);
            assert_eq!(scanner.notes.errors(), 1);
        }
    }

    #[test]
    fn survives_nonsense() {
        let mut scanner = scanner();
        scanner.scan(&mut message(b'T', &[0xff; 9]));
        scanner.scan(&mut [b'T', 0, 0, 0, 0, b'C', 0xff, 0xff, 0xff, 0xff, 1, 2, 3]);
    }
}
