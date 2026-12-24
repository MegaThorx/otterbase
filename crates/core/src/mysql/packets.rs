//! What the server sends, as far as running statements needs it. The formats
//! are described at <https://dev.mysql.com/doc/dev/mysql-server/latest/PAGE_PROTOCOL.html>.

use bytes::{Buf as _, Bytes, BytesMut};

use crate::QueryError;

/// A packet of this length goes on in the next one.
pub(super) const FULL: usize = 0xff_ffff;

/// Puts packets together from whatever pieces the network delivers.
#[derive(Default)]
pub(super) struct Decoder {
    buffer: BytesMut,
    /// The start of a packet that is longer than [`FULL`].
    long: Option<BytesMut>,
    /// The number the next packet of this exchange must carry.
    pub sequence: u8,
}

impl Decoder {
    pub fn push(&mut self, chunk: BytesMut) {
        match self.buffer.is_empty() {
            true => self.buffer = chunk,
            false => self.buffer.extend_from_slice(&chunk),
        }
    }

    /// The next packet, if all of it has arrived.
    pub fn next(&mut self) -> Option<Bytes> {
        loop {
            let header = self.buffer.get(..4)?;
            let length =
                usize::from(header[0]) | usize::from(header[1]) << 8 | usize::from(header[2]) << 16;
            let sequence = header[3];
            if self.buffer.len() < 4 + length {
                return None;
            }
            self.buffer.advance(4);
            let part = self.buffer.split_to(length);
            self.sequence = sequence.wrapping_add(1);
            match (&mut self.long, length == FULL) {
                (None, false) => return Some(part.freeze()),
                (None, true) => self.long = Some(part),
                (Some(long), more) => {
                    long.extend_from_slice(&part);
                    if !more {
                        return self.long.take().map(BytesMut::freeze);
                    }
                }
            }
        }
    }
}

/// Reads the fields of a packet. A packet that is too short gives `None`.
pub(super) struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    pub fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    pub fn number(&mut self, width: usize) -> Option<u64> {
        let bytes = self.bytes(width)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0, |number, byte| number << 8 | u64::from(*byte)),
        )
    }

    fn small<T: TryFrom<u64>>(&mut self, width: usize) -> Option<T> {
        self.number(width)?.try_into().ok()
    }

    /// A number whose first byte says how long it is.
    pub fn length(&mut self) -> Option<u64> {
        match self.number(1)? {
            small @ 0..=0xfa => Some(small),
            0xfc => self.number(2),
            0xfd => self.number(3),
            0xfe => self.number(8),
            _ => None,
        }
    }

    pub fn string(&mut self) -> Option<&'a [u8]> {
        let length = self.length()?;
        self.bytes(length.try_into().ok()?)
    }

    fn text(&mut self) -> Option<String> {
        self.string()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
    }

    /// A cell of a row, where `Some(None)` is NULL.
    pub fn cell(&mut self) -> Option<Option<&'a [u8]>> {
        if self.0.first() == Some(&0xfb) {
            self.0 = &self.0[1..];
            return Some(None);
        }
        self.string().map(Some)
    }
}

/// How a statement, or one of its results, ended well.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Done {
    pub affected: u64,
    pub status: u16,
    pub warnings: u16,
    /// Such as `Rows matched: 1  Changed: 1  Warnings: 0`.
    pub info: String,
}

impl Done {
    const IN_TRANSACTION: u16 = 0x0001;
    const MORE_RESULTS: u16 = 0x0008;

    /// An OK packet, whichever header it has.
    pub fn parse(packet: &[u8]) -> Option<Self> {
        let mut fields = Fields(packet);
        fields.number(1)?;
        let affected = fields.length()?;
        let _last_insert_id = fields.length()?;
        Some(Self {
            affected,
            status: fields.small(2)?,
            warnings: fields.small(2)?,
            info: fields.text().unwrap_or_default(),
        })
    }

    /// The end of a result, in the old form for servers that lack
    /// `CLIENT_DEPRECATE_EOF`.
    pub fn parse_end(packet: &[u8], old: bool) -> Option<Self> {
        if !old {
            return Self::parse(packet);
        }
        let mut fields = Fields(packet);
        fields.number(1)?;
        Some(Self {
            warnings: fields.small(2)?,
            status: fields.small(2)?,
            ..Self::default()
        })
    }

    pub fn in_transaction(&self) -> bool {
        self.status & Self::IN_TRANSACTION != 0
    }

    pub fn more_results(&self) -> bool {
        self.status & Self::MORE_RESULTS != 0
    }
}

/// A row can start with the same byte, but only if it is huge.
pub(super) fn is_end(packet: &[u8], old: bool) -> bool {
    packet.first() == Some(&0xfe) && packet.len() < if old { 9 } else { FULL }
}

pub(super) fn is_error(packet: &[u8]) -> bool {
    packet.first() == Some(&0xff)
}

pub(super) fn error_code(packet: &[u8]) -> u16 {
    let mut fields = Fields(packet);
    fields.number(1);
    fields.small(2).unwrap_or_default()
}

/// As the `mysql` program shows it, such as `ERROR 1146 (42S02): …`.
pub(super) fn error(packet: &[u8]) -> QueryError {
    let code = error_code(packet);
    let rest = packet.get(3..).unwrap_or_default();
    let (state, message) = match rest {
        [b'#', rest @ ..] if rest.len() >= 5 => rest.split_at(5),
        _ => (&b"HY000"[..], rest),
    };
    let (state, message) = (
        String::from_utf8_lossy(state),
        String::from_utf8_lossy(message),
    );
    QueryError {
        message: format!("ERROR {code} ({state}): {message}"),
        code: Some(code.to_string()),
        ..QueryError::default()
    }
}

/// How the server describes a column of a result.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct RawColumn {
    pub schema: String,
    pub table: String,
    pub name: String,
    /// The column of `table`, empty for a computed one.
    pub original_name: String,
    /// What MariaDB adds, such as `json` or `uuid`.
    pub format: Option<String>,
    pub charset: u16,
    /// In bytes, as wide as a value can get.
    pub length: u32,
    pub kind: u8,
    pub flags: u16,
    pub decimals: u8,
}

impl RawColumn {
    pub fn parse(packet: &[u8], extended: bool) -> Option<Self> {
        let mut fields = Fields(packet);
        let _catalog = fields.string()?;
        let schema = fields.text()?;
        let _alias = fields.string()?;
        let table = fields.text()?;
        let name = fields.text()?;
        let original_name = fields.text()?;
        let mut format = None;
        if extended {
            let mut extra = Fields(fields.string()?);
            // Each entry has a kind: 0 is a type, 1 is a format.
            while extra.number(1).is_some() {
                format = Some(extra.text()?);
            }
        }
        let _length_of_the_rest = fields.length()?;
        Some(Self {
            schema,
            table,
            name,
            original_name,
            format,
            charset: fields.small(2)?,
            length: fields.small(4)?,
            kind: fields.small(1)?,
            flags: fields.small(2)?,
            decimals: fields.small(1)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(sequence: u8, body: &[u8]) -> Vec<u8> {
        let mut packet = (body.len() as u32).to_le_bytes()[..3].to_vec();
        packet.push(sequence);
        packet.extend_from_slice(body);
        packet
    }

    #[test]
    fn packets_survive_any_cut() {
        let bytes = [packet(0, b"one"), packet(1, b""), packet(2, b"three")].concat();
        for size in 1..=bytes.len() {
            let mut decoder = Decoder::default();
            let mut packets = Vec::new();
            for chunk in bytes.chunks(size) {
                decoder.push(chunk.into());
                while let Some(packet) = decoder.next() {
                    packets.push(packet);
                }
            }
            assert_eq!(packets, [&b"one"[..], b"", b"three"]);
            assert_eq!(decoder.sequence, 3);
        }
    }

    #[test]
    fn long_packets_are_put_together() {
        let mut decoder = Decoder::default();
        decoder.push(packet(0, &vec![b'a'; FULL])[..].into());
        assert!(decoder.next().is_none());
        decoder.push(packet(1, b"b")[..].into());
        let whole = decoder.next().unwrap();
        assert_eq!((whole.len(), whole.last()), (FULL + 1, Some(&b'b')));
        // One that ends exactly at the limit is followed by an empty one.
        decoder.push(packet(0, &vec![b'a'; FULL])[..].into());
        decoder.push(packet(1, b"")[..].into());
        assert_eq!(decoder.next().unwrap().len(), FULL);
    }

    #[test]
    fn broken_packets_do_no_harm() {
        let column = [
            &b"\x03def\x01s\x01a\x01t\x01n\x01o\x0c"[..],
            &[45, 0, 80, 0, 0, 0, 253, 0, 0, 0, 0, 0],
        ]
        .concat();
        let parsed = RawColumn::parse(&column, false).unwrap();
        assert_eq!((parsed.table.as_str(), parsed.length), ("t", 80));
        for end in 0..column.len() - 2 {
            assert_eq!(RawColumn::parse(&column[..end], false), None, "{end}");
            RawColumn::parse(&column[..end], true);
        }
        assert_eq!(Done::parse(&[0, 0xfe, 1]), None);
        assert_eq!(error(&[0xff]).code.as_deref(), Some("0"));
        assert_eq!(
            error(b"\xff\x10\x04Too many connections").message,
            "ERROR 1040 (HY000): Too many connections"
        );
    }
}
