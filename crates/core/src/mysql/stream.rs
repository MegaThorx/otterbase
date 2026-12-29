//! Moves packets over a stream.
//!
//! [`Channel`] is a plain exchange, for logging in and for the short-lived
//! connection that stops a query. [`Packets`] and [`Writer`] are the two halves
//! of one that stays open: a task reads ahead a little, which is also how a
//! server that hangs up is noticed while nothing runs.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};

use async_channel::Receiver;
use bytes::{Bytes, BytesMut};
use futures_util::Stream;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf},
    runtime::Handle,
    task::AbortHandle,
};

use super::packets::{self, Decoder, FULL};
use crate::{QueryError, session::Status, transport::BoxIo};

pub(super) const QUERY: u8 = 0x03;
pub(super) const PING: u8 = 0x0e;
pub(super) const PREPARE: u8 = 0x16;
/// Forgets a prepared statement.
pub(super) const CLOSE: u8 = 0x19;
const QUIT: u8 = 0x01;
/// Chooses the database.
pub(super) const INIT_DB: u8 = 0x02;

const CHUNK: usize = 64 << 10;

/// Chunks that are read ahead. With what the system buffers on both ends, this
/// is all a server can send before it has to wait.
const READ_AHEAD: usize = 2;

fn frame(mut sequence: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut framed = Vec::with_capacity(body.len() + 8);
    let mut rest = &body[..];
    loop {
        let (part, after) = rest.split_at(rest.len().min(FULL));
        framed.extend_from_slice(&(part.len() as u32).to_le_bytes()[..3]);
        framed.push(sequence);
        framed.extend_from_slice(part);
        sequence = sequence.wrapping_add(1);
        rest = after;
        if part.len() < FULL {
            return framed;
        }
    }
}

pub(super) struct Channel {
    io: BoxIo,
    decoder: Decoder,
}

impl Channel {
    pub fn new(io: BoxIo) -> Self {
        Self {
            io,
            decoder: Decoder::default(),
        }
    }

    pub async fn read(&mut self) -> io::Result<Bytes> {
        loop {
            if let Some(packet) = self.decoder.next() {
                return Ok(packet);
            }
            let mut chunk = BytesMut::with_capacity(4 << 10);
            if self.io.read_buf(&mut chunk).await? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the server closed the connection",
                ));
            }
            self.decoder.push(chunk);
        }
    }

    /// Answers the packet that was read last.
    pub async fn reply(&mut self, body: &[u8]) -> io::Result<()> {
        self.io
            .write_all(&frame(self.decoder.sequence, &[body]))
            .await?;
        self.decoder.sequence = self.decoder.sequence.wrapping_add(1);
        self.io.flush().await
    }

    /// Starts a new exchange with a command.
    pub async fn command(&mut self, command: u8, text: &str) -> io::Result<()> {
        self.io
            .write_all(&frame(0, &[&[command], text.as_bytes()]))
            .await?;
        self.io.flush().await
    }

    /// The stream, to wrap it in encryption. Only right while the server waits
    /// for us, as anything read ahead is lost.
    pub fn into_inner(self) -> (BoxIo, u8) {
        (self.io, self.decoder.sequence)
    }

    /// Goes on over another stream where [`Channel::into_inner`] left off.
    pub fn resume(io: BoxIo, sequence: u8) -> Self {
        let mut channel = Self::new(io);
        channel.decoder.sequence = sequence;
        channel
    }

    pub async fn close(mut self) {
        let _ = self.command(QUIT, "").await;
    }

    pub fn split(self, status: Arc<Status>) -> (Packets, Writer) {
        let (mut read, write) = tokio::io::split(self.io);
        let (tx, chunks) = async_channel::bounded(READ_AHEAD);
        let reader = tokio::spawn(async move {
            loop {
                let mut chunk = BytesMut::with_capacity(CHUNK);
                match read.read_buf(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if tx.send(chunk).await.is_err() => break,
                    Ok(_) => {}
                }
            }
            status.set_closed();
            // Dropping the stream tells the server.
            drop::<ReadHalf<BoxIo>>(read);
        });
        let packets = Packets {
            chunks: Box::pin(chunks),
            decoder: self.decoder,
        };
        let writer = Writer {
            io: Some(write),
            reader: reader.abort_handle(),
            handle: Handle::current(),
        };
        (packets, writer)
    }
}

/// What the server sends, packet by packet. Ends when the connection does.
pub(super) struct Packets {
    chunks: Pin<Box<Receiver<BytesMut>>>,
    decoder: Decoder,
}

impl Packets {
    pub fn sequence(&self) -> u8 {
        self.decoder.sequence
    }
}

impl Stream for Packets {
    type Item = Bytes;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        loop {
            if let Some(packet) = self.decoder.next() {
                return Poll::Ready(Some(packet));
            }
            match ready!(self.chunks.as_mut().poll_next(cx)) {
                Some(chunk) => self.decoder.push(chunk),
                None => return Poll::Ready(None),
            }
        }
    }
}

pub(super) struct Writer {
    io: Option<WriteHalf<BoxIo>>,
    reader: AbortHandle,
    handle: Handle,
}

impl Writer {
    pub async fn command(&mut self, command: u8, text: &str) -> io::Result<()> {
        self.command_bytes(command, text.as_bytes()).await
    }

    pub async fn command_bytes(&mut self, command: u8, body: &[u8]) -> io::Result<()> {
        self.write(&frame(0, &[&[command], body])).await
    }

    pub async fn reply(&mut self, sequence: u8, body: &[u8]) -> io::Result<()> {
        self.write(&frame(sequence, &[body])).await
    }

    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let io = self.io.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        io.write_all(bytes).await?;
        io.flush().await
    }

    /// Ends the connection. The server throws away an open transaction.
    pub fn close(&mut self) {
        let Some(mut io) = self.io.take() else {
            return;
        };
        let reader = self.reader.clone();
        self.handle.spawn(async move {
            // Without the farewell the server logs a lost connection.
            let _ = io.write_all(&frame(0, &[&[QUIT]])).await;
            let _ = io.shutdown().await;
            reader.abort();
        });
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.close();
    }
}

/// Runs a statement whose rows don't matter.
pub(super) async fn execute(channel: &mut Channel, sql: &str) -> Result<(), QueryError> {
    query(channel, sql, false).await.map(drop)
}

/// Runs a statement of our own that returns at most a few rows.
pub(super) async fn query(
    channel: &mut Channel,
    sql: &str,
    old_ends: bool,
) -> Result<Vec<Vec<Option<String>>>, QueryError> {
    channel.command(QUERY, sql).await.map_err(lost)?;
    let mut answer = Answer::new(old_ends);
    loop {
        let packet = channel.read().await.map_err(lost)?;
        if let Some(rows) = answer.packet(&packet)? {
            return Ok(rows);
        }
    }
}

pub(super) fn lost(error: io::Error) -> QueryError {
    QueryError::new(format!("The connection was lost: {error}"))
}

/// Collects one small result.
pub(super) struct Answer {
    old_ends: bool,
    columns: Option<u64>,
    /// Column descriptions, and the end marker behind them in the old form.
    to_skip: u64,
    rows: Vec<Vec<Option<String>>>,
}

impl Answer {
    pub fn new(old_ends: bool) -> Self {
        Self {
            old_ends,
            columns: None,
            to_skip: 0,
            rows: Vec::new(),
        }
    }

    /// Returns the rows once the last packet is there.
    pub fn packet(
        &mut self,
        packet: &[u8],
    ) -> Result<Option<Vec<Vec<Option<String>>>>, QueryError> {
        if packets::is_error(packet) {
            return Err(packets::error(packet));
        }
        let Some(columns) = self.columns else {
            if packet.first() == Some(&0) {
                return Ok(Some(Vec::new()));
            }
            let count = packets::Fields(packet).length().ok_or_else(garbled)?;
            self.columns = Some(count);
            self.to_skip = count.saturating_add(u64::from(self.old_ends));
            return Ok(None);
        };
        if self.to_skip > 0 {
            self.to_skip -= 1;
            return Ok(None);
        }
        if packets::is_end(packet, self.old_ends) {
            return Ok(Some(std::mem::take(&mut self.rows)));
        }
        let mut fields = packets::Fields(packet);
        let row = (0..columns).map(|_| {
            let cell = fields.cell().ok_or_else(garbled)?;
            Ok(cell.map(|bytes| String::from_utf8_lossy(bytes).into_owned()))
        });
        self.rows.push(row.collect::<Result<_, QueryError>>()?);
        Ok(None)
    }
}

pub(super) fn garbled() -> QueryError {
    QueryError::new("The server sent something that makes no sense.")
}
