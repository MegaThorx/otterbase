use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
};

use super::{
    dialect::MySqlDialect,
    packets::{Fields, RawColumn},
};
use crate::{ColumnInfo, ColumnSource, Dialect as _, QueryError, Session, catalog::ObjectName};

mod kind {
    pub const DECIMAL: u8 = 0;
    pub const TINY: u8 = 1;
    pub const SHORT: u8 = 2;
    pub const LONG: u8 = 3;
    pub const FLOAT: u8 = 4;
    pub const DOUBLE: u8 = 5;
    pub const NULL: u8 = 6;
    pub const TIMESTAMP: u8 = 7;
    pub const LONGLONG: u8 = 8;
    pub const INT24: u8 = 9;
    pub const DATE: u8 = 10;
    pub const TIME: u8 = 11;
    pub const DATETIME: u8 = 12;
    pub const YEAR: u8 = 13;
    pub const NEWDATE: u8 = 14;
    pub const VARCHAR: u8 = 15;
    pub const BIT: u8 = 16;
    pub const VECTOR: u8 = 242;
    pub const JSON: u8 = 245;
    pub const NEWDECIMAL: u8 = 246;
    pub const ENUM: u8 = 247;
    pub const SET: u8 = 248;
    pub const TINY_BLOB: u8 = 249;
    pub const BLOB: u8 = 252;
    pub const VAR_STRING: u8 = 253;
    pub const STRING: u8 = 254;
    pub const GEOMETRY: u8 = 255;
}

mod flag {
    pub const UNSIGNED: u16 = 0x0020;
    pub const ENUM: u16 = 0x0100;
    pub const SET: u16 = 0x0800;
}

/// The character set of bytes that aren't text.
const BINARY: u16 = 63;

/// The most bytes a character takes in `utf8mb4`, which we ask for.
const CHARACTER: u32 = 4;

/// How a column's bytes become text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    /// `0x` and two digits for each byte, as it is written in SQL.
    Hex,
    /// This many binary digits.
    Bits(u32),
}

/// Reads the rows of one result.
pub(super) struct Reader {
    shapes: Vec<Shape>,
}

impl Reader {
    pub fn new(columns: &[RawColumn]) -> Self {
        Self {
            shapes: columns.iter().map(shape).collect(),
        }
    }

    pub fn row<'a>(&self, packet: &'a [u8]) -> Option<Vec<Option<Cow<'a, str>>>> {
        let mut fields = Fields(packet);
        let mut cells = Vec::with_capacity(self.shapes.len());
        for shape in &self.shapes {
            cells.push(fields.cell()?.map(|bytes| text(bytes, *shape)));
        }
        Some(cells)
    }
}

fn shape(column: &RawColumn) -> Shape {
    match column.kind {
        kind::BIT => Shape::Bits(column.length),
        kind::GEOMETRY | kind::VECTOR => Shape::Hex,
        kind::VARCHAR | kind::TINY_BLOB..=kind::STRING if column.charset == BINARY => Shape::Hex,
        _ => Shape::Text,
    }
}

fn text(bytes: &[u8], shape: Shape) -> Cow<'_, str> {
    match shape {
        Shape::Text => match std::str::from_utf8(bytes) {
            Ok(text) => Cow::Borrowed(text),
            // Only after `set names`. This way nothing is lost.
            Err(_) => Cow::Owned(hex(bytes)),
        },
        Shape::Hex => Cow::Owned(hex(bytes)),
        Shape::Bits(count) => {
            let mut digits = String::with_capacity(bytes.len() * 8);
            for byte in bytes {
                let _ = write!(digits, "{byte:08b}");
            }
            let spare = digits.len().saturating_sub(count as usize);
            Cow::Owned(digits.split_off(spare))
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut text = String::with_capacity(bytes.len() * 2 + 2);
    text.push_str("0x");
    for byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)].into());
        text.push(DIGITS[usize::from(byte & 15)].into());
    }
    text
}

/// What the server's description of a result says without asking further.
pub(super) fn describe(raw: RawColumn) -> ColumnInfo {
    let type_name = type_name(&raw);
    let has_source = !raw.schema.is_empty() && !raw.table.is_empty();
    ColumnInfo {
        category: MySqlDialect.type_category(&type_name),
        type_id: 0,
        type_name,
        source: (has_source && !raw.original_name.is_empty()).then(|| ColumnSource {
            table_id: 0,
            column_number: 0,
            table: Some(ObjectName::new(raw.schema, raw.table)),
            column: Some(raw.original_name),
        }),
        name: raw.name,
    }
}

/// `bigint unsigned`, `decimal(10,2)`, `varchar(20)`, as close as the
/// description gets to how the column was declared.
fn type_name(raw: &RawColumn) -> String {
    let is_binary = raw.charset == BINARY;
    if let Some(format) = &raw.format {
        return format.clone();
    }
    let unsigned = match raw.flags & flag::UNSIGNED != 0 {
        true => " unsigned",
        false => "",
    };
    let fraction = match raw.decimals {
        digits @ 1..=6 => format!("({digits})"),
        _ => String::new(),
    };
    let characters = raw.length / if is_binary { 1 } else { CHARACTER };
    let name = match raw.kind {
        kind::DECIMAL | kind::NEWDECIMAL => {
            // The length counts the sign and the point.
            let extra = u32::from(raw.decimals > 0) + u32::from(unsigned.is_empty());
            let digits = raw.length.saturating_sub(extra);
            return format!("decimal({digits},{}){unsigned}", raw.decimals);
        }
        // The only width that still means something.
        kind::TINY if raw.length == 1 && unsigned.is_empty() => "tinyint(1)",
        kind::TINY => return format!("tinyint{unsigned}"),
        kind::SHORT => return format!("smallint{unsigned}"),
        kind::INT24 => return format!("mediumint{unsigned}"),
        kind::LONG => return format!("int{unsigned}"),
        kind::LONGLONG => return format!("bigint{unsigned}"),
        kind::FLOAT => return format!("float{unsigned}"),
        kind::DOUBLE => return format!("double{unsigned}"),
        kind::NULL => "null",
        kind::TIMESTAMP => return format!("timestamp{fraction}"),
        kind::DATETIME => return format!("datetime{fraction}"),
        kind::TIME => return format!("time{fraction}"),
        kind::DATE | kind::NEWDATE => "date",
        kind::YEAR => "year",
        kind::BIT => return format!("bit({})", raw.length),
        kind::JSON => "json",
        kind::VECTOR => "vector",
        kind::GEOMETRY => "geometry",
        kind::ENUM => "enum",
        kind::SET => "set",
        _ if raw.flags & flag::ENUM != 0 => "enum",
        _ if raw.flags & flag::SET != 0 => "set",
        kind::STRING if is_binary => return format!("binary({characters})"),
        kind::STRING => return format!("char({characters})"),
        kind::VARCHAR | kind::VAR_STRING if is_binary => {
            return format!("varbinary({characters})");
        }
        kind::VARCHAR | kind::VAR_STRING => return format!("varchar({characters})"),
        kind::TINY_BLOB..=kind::BLOB => match (characters, is_binary) {
            (..=0xff, true) => "tinyblob",
            (..=0xffff, true) => "blob",
            (..=0xff_ffff, true) => "mediumblob",
            (_, true) => "longblob",
            (..=0xff, false) => "tinytext",
            (..=0xffff, false) => "text",
            (..=0xff_ffff, false) => "mediumtext",
            (_, false) => "longtext",
        },
        _ => "",
    };
    name.to_owned()
}

/// Looks up what the description leaves out: the place of a column in its
/// table, and its type as it was declared.
pub(super) async fn resolve(
    session: &Session,
    columns: &mut [ColumnInfo],
) -> Result<(), QueryError> {
    let tables: BTreeSet<_> = columns
        .iter()
        .filter_map(|column| column.source.as_ref()?.table.clone())
        .collect();
    if tables.is_empty() {
        return Ok(());
    }
    // One lookup for each table, because MariaDB opens every table there is
    // unless both names are given.
    let lookups: Vec<_> = tables
        .iter()
        .map(|table| {
            format!(
                "select table_schema, table_name, column_name, ordinal_position, column_type \
                 from information_schema.columns where table_schema = {} and table_name = {}",
                MySqlDialect.quote_literal(&table.schema),
                MySqlDialect.quote_literal(&table.name),
            )
        })
        .collect();
    let rows = session.fetch(&lookups.join(" union all ")).await?;
    let known: HashMap<_, _> = rows
        .iter()
        .map(|row| ((row.text(0), row.text(1), row.text(2)), row))
        .collect();
    for column in columns {
        let Some(source) = &mut column.source else {
            continue;
        };
        let (Some(table), Some(name)) = (&source.table, &source.column) else {
            continue;
        };
        let Some(row) = known.get(&(table.schema.as_str(), table.name.as_str(), name.as_str()))
        else {
            continue;
        };
        source.column_number = row.parse(3).unwrap_or_default();
        // For MariaDB, JSON is only text with a check.
        if column.type_name != "json" {
            column.type_name = row.text(4).to_owned();
            column.category = MySqlDialect.type_category(&column.type_name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_text_without_loss() {
        assert_eq!(text("é".as_bytes(), Shape::Text), "é");
        assert_eq!(text(b"\xff'", Shape::Text), "0xFF27");
        assert_eq!(text(b"\x00\x0a", Shape::Hex), "0x000A");
        assert_eq!(text(b"", Shape::Hex), "0x");
        assert_eq!(text(b"\x05", Shape::Bits(4)), "0101");
        assert_eq!(text(b"\x01\x02", Shape::Bits(10)), "0100000010");
    }

    #[test]
    fn names_types_as_declared() {
        let name = |kind, charset, length, flags, decimals| {
            type_name(&RawColumn {
                kind,
                charset,
                length,
                flags,
                decimals,
                ..RawColumn::default()
            })
        };
        assert_eq!(name(kind::LONGLONG, 63, 20, 0x20, 0), "bigint unsigned");
        assert_eq!(name(kind::NEWDECIMAL, 63, 12, 0, 2), "decimal(10,2)");
        assert_eq!(
            name(kind::NEWDECIMAL, 63, 5, 0x20, 0),
            "decimal(5,0) unsigned"
        );
        assert_eq!(name(kind::TINY, 63, 1, 0, 0), "tinyint(1)");
        assert_eq!(name(kind::DATETIME, 63, 26, 0, 6), "datetime(6)");
        assert_eq!(name(kind::VAR_STRING, 45, 80, 0, 0), "varchar(20)");
        assert_eq!(name(kind::STRING, 45, 12, 0x100, 0), "enum");
        assert_eq!(name(kind::BLOB, 63, 65535, 0, 0), "blob");
        assert_eq!(name(kind::BLOB, 45, u32::MAX, 0, 0), "longtext");
        assert_eq!(name(99, 63, 1, 0, 0), "");
    }
}
