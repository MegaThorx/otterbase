//! Reads along with a connection for what `tokio-postgres` leaves out.
//!
//! The simple query protocol is the only one that takes any statement and
//! returns every value as the server prints it. The server also describes each
//! result's column types there, but `tokio-postgres` drops that part, along
//! with the command tag and the transaction status. [`Tap`] sits under it,
//! looks at the header of each message going by, and keeps a copy of the few
//! that hold these. Nothing is sent, delayed, or changed.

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
    notes: Notes,
    status: Arc<Status>,
}

impl Scanner {
    fn scan(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.header_len < 5 {
                // Rows are most of the traffic, and nearly all of their
                // headers are in one piece.
                let take = (5 - self.header_len).min(bytes.len());
                self.header[self.header_len..self.header_len + take]
                    .copy_from_slice(&bytes[..take]);
                self.header_len += take;
                bytes = &bytes[take..];
                if self.header_len < 5 {
                    return;
                }
                let [tag, len @ ..] = self.header;
                self.left = (u32::from_be_bytes(len) as usize).saturating_sub(4);
                let wanted = matches!(tag, b'T' | b'C' | b'Z' | b'S') && self.left <= MAX_CAPTURE;
                self.capture = wanted.then(|| BytesMut::from(&self.header[..]));
            }
            let take = self.left.min(bytes.len());
            if let Some(capture) = &mut self.capture {
                capture.extend_from_slice(&bytes[..take]);
            }
            self.left -= take;
            bytes = &bytes[take..];
            if self.left == 0 {
                self.header_len = 0;
                if let Some(message) = self.capture.take() {
                    self.note(message);
                }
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
        ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        self.scanner.scan(&buf.filled()[before..]);
        Poll::Ready(Ok(()))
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
            for piece in bytes.chunks(size) {
                scanner.scan(piece);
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
        scanner.scan(&message(b'Z', b"I"));
        scanner.scan(&column("late", 1));
        scanner.scan(&message(b'Z', b"I"));
        scanner.scan(&column("right", 1));
        assert_eq!(scanner.notes.next_columns(2).unwrap()[0].name, "right");
        assert_eq!(scanner.notes.next_columns(2), None);
    }

    #[test]
    fn survives_nonsense() {
        let mut scanner = scanner();
        scanner.scan(&message(b'T', &[0xff; 9]));
        scanner.scan(&[b'T', 0, 0, 0, 0, b'C', 0xff, 0xff, 0xff, 0xff, 1, 2, 3]);
    }
}
