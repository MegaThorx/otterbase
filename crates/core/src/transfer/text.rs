//! CSV with everything the programs that read it may want.

use serde::{Deserialize, Serialize};

use crate::Cell;
use crate::data::{OutputColumn, delimited::write_field};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CsvOptions {
    pub delimiter: char,
    /// The names of the columns come first.
    pub header: bool,
    /// Stands for NULL. The same as text gets quotes, and so does empty text,
    /// so that they stay apart whatever the reader takes for NULL.
    pub null: String,
    /// Quotes every value but NULL.
    pub quote_all: bool,
    /// Lines end as on Windows.
    pub crlf: bool,
    /// Starts with a mark by which Excel recognizes UTF-8.
    pub bom: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: ',',
            header: true,
            null: String::new(),
            quote_all: false,
            crlf: false,
            bom: false,
        }
    }
}

impl CsvOptions {
    pub(super) fn start(&self, out: &mut String, columns: &[OutputColumn]) {
        if self.bom {
            out.push('\u{feff}');
        }
        if self.header {
            let names: Vec<_> = columns.iter().map(|c| Some(c.name.as_str())).collect();
            self.row(out, &names);
        }
    }

    /// Adds one row.
    pub fn row<'c, C: Into<Cell<'c>> + Copy>(&self, out: &mut String, cells: &[C]) {
        for (ix, cell) in cells.iter().enumerate() {
            if ix > 0 {
                out.push(self.delimiter);
            }
            match (*cell).into().text {
                Some(text) => {
                    // Programs take the usual words for NULL as well.
                    let is_null = matches!(text, "" | "NULL" | "null" | "\\N");
                    let force = self.quote_all || is_null || text == self.null;
                    write_field(out, text, self.delimiter, force);
                }
                None => out.push_str(&self.null),
            }
        }
        out.push_str(if self.crlf { "\r\n" } else { "\n" });
    }

    pub(super) fn problem(&self) -> Option<&'static str> {
        let breaks = |c| matches!(c, '"' | '\n' | '\r');
        if breaks(self.delimiter) {
            return Some("Quotes and line breaks can't separate columns.");
        }
        let is_bad = self.null.contains(breaks) || self.null.contains(self.delimiter);
        is_bad.then_some("The text for NULL can't contain quotes, line breaks, or the separator.")
    }
}
