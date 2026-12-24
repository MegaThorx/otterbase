use std::collections::HashSet;

use super::{ArrayValue, delimited::write_field, json, parse_array};
use crate::{Cell, ColumnInfo, Dialect, Storage, TypeCategory, catalog::ObjectName};

/// How rows are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    /// Text in columns. NULL is written as `null`; if that is empty, empty
    /// text gets quotes, so that the two stay apart.
    Delimited {
        delimiter: char,
        header: bool,
        null: String,
    },
    /// An array of objects, or of arrays without the names.
    Json {
        names: bool,
    },
    /// An object or array for each line, for programs that read one at a time.
    JsonLines {
        names: bool,
    },
    Markdown {
        header: bool,
    },
    /// `INSERT` statements with up to so many rows each.
    Insert {
        table: SqlTarget,
        rows_per_statement: usize,
    },
    /// An `UPDATE` for each row. Columns in `key` find the row, the others are
    /// set.
    Update {
        table: SqlTarget,
        key: Vec<String>,
    },
    /// Every value once, as in `(1, 2, 3)`. NULL is left out, because
    /// `IN` never finds it.
    InList,
}

impl Format {
    pub fn csv(header: bool) -> Self {
        Self::Delimited {
            delimiter: ',',
            header,
            null: String::new(),
        }
    }

    pub fn tsv(header: bool) -> Self {
        Self::Delimited {
            delimiter: '\t',
            header,
            null: String::new(),
        }
    }
}

/// The table that written SQL refers to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SqlTarget {
    pub name: ObjectName,
    /// Write values into columns that count up by themselves and otherwise
    /// refuse them.
    pub overrides_identity: bool,
}

impl SqlTarget {
    pub fn new(name: ObjectName) -> Self {
        Self {
            name,
            overrides_identity: false,
        }
    }
}

/// What a writer has to know about a column.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputColumn {
    pub name: String,
    /// As in [`ColumnInfo::type_name`].
    pub type_name: String,
    pub category: TypeCategory,
}

impl From<&ColumnInfo> for OutputColumn {
    fn from(info: &ColumnInfo) -> Self {
        Self {
            name: info.name.clone(),
            type_name: info.type_name.clone(),
            category: info.category,
        }
    }
}

/// Writes rows one after another, so that a file of any size can be written
/// piece by piece: take what is in `out` whenever it gets large.
///
/// ```
/// use otterbase_core::{TypeCategory, data::{Format, OutputColumn, RowWriter}, driver};
///
/// let dialect = driver::by_id("postgres").unwrap().dialect();
/// let columns = [OutputColumn {
///     name: "id".into(),
///     type_name: "int4".into(),
///     category: TypeCategory::Number,
/// }];
/// let mut out = String::new();
/// let mut writer = RowWriter::new(Format::InList, &columns, dialect);
/// writer.start(&mut out);
/// writer.row(&mut out, &[Some("1")]);
/// writer.row(&mut out, &[Some("2")]);
/// writer.finish(&mut out);
/// assert_eq!(out, "(1, 2)");
/// ```
pub struct RowWriter<'a> {
    format: Format,
    columns: &'a [OutputColumn],
    dialect: &'a dyn Dialect,
    /// Names for JSON, each only once.
    names: Vec<String>,
    /// The start of every `INSERT` or `UPDATE`.
    head: String,
    rows: usize,
    listed: HashSet<String>,
}

impl<'a> RowWriter<'a> {
    pub fn new(format: Format, columns: &'a [OutputColumn], dialect: &'a dyn Dialect) -> Self {
        let names = match format {
            Format::Json { names: true } | Format::JsonLines { names: true } => {
                unique_names(columns)
            }
            _ => Vec::new(),
        };
        let table = |target: &SqlTarget| {
            let ObjectName { schema, name } = &target.name;
            dialect.qualified_name(schema, name)
        };
        let head = match &format {
            Format::Insert { table: target, .. } => {
                let names: Vec<_> = columns
                    .iter()
                    .map(|column| dialect.quote_identifier(&column.name))
                    .collect();
                let overriding = match target.overrides_identity {
                    true => " overriding system value",
                    false => "",
                };
                let names = names.join(", ");
                format!("insert into {} ({names}){overriding} values", table(target))
            }
            Format::Update { table: target, .. } => format!("update {} set ", table(target)),
            _ => String::new(),
        };
        Self {
            format,
            columns,
            dialect,
            names,
            head,
            rows: 0,
            listed: HashSet::new(),
        }
    }

    pub fn start(&mut self, out: &mut String) {
        match &self.format {
            Format::Delimited {
                delimiter,
                header: true,
                ..
            } => {
                for (ix, column) in self.columns.iter().enumerate() {
                    if ix > 0 {
                        out.push(*delimiter);
                    }
                    write_field(out, &column.name, *delimiter, column.name.is_empty());
                }
                out.push('\n');
            }
            Format::Json { .. } => out.push('['),
            Format::Markdown { header } => {
                // A table without a header isn't Markdown, so it gets an
                // empty one.
                out.push('|');
                for column in self.columns {
                    let name = if *header { &column.name } else { "" };
                    out.push_str(&format!(" {} |", markdown(name)));
                }
                out.push_str("\n|");
                for column in self.columns {
                    out.push_str(match column.category {
                        TypeCategory::Number => " ---: |",
                        _ => " --- |",
                    });
                }
                out.push('\n');
            }
            Format::InList => out.push('('),
            _ => {}
        }
    }

    /// Adds a row with one cell for each column.
    pub fn row<'c, C>(&mut self, out: &mut String, cells: &[C])
    where
        C: Into<Cell<'c>> + Copy,
    {
        let first = self.rows == 0;
        self.rows += 1;
        match &self.format {
            Format::Delimited {
                delimiter, null, ..
            } => {
                for (ix, cell) in cells.iter().enumerate() {
                    if ix > 0 {
                        out.push(*delimiter);
                    }
                    match (*cell).into().text {
                        Some(text) => write_field(out, text, *delimiter, text == null),
                        None => out.push_str(null),
                    }
                }
                out.push('\n');
            }
            Format::Json { .. } => {
                out.push_str(if first { "\n  " } else { ",\n  " });
                self.json_row(out, cells);
            }
            Format::JsonLines { .. } => {
                let start = out.len();
                self.json_row(out, cells);
                // A `json` value keeps the line breaks it was written with.
                // Within text they are escaped, so only those are found.
                if out[start..].contains(['\n', '\r']) {
                    let line = out.split_off(start).replace(['\n', '\r'], " ");
                    out.push_str(&line);
                }
                out.push('\n');
            }
            Format::Markdown { .. } => {
                out.push('|');
                for cell in cells {
                    let text = (*cell).into().text;
                    let text = text.map_or_else(|| "NULL".into(), markdown);
                    out.push_str(&format!(" {text} |"));
                }
                out.push('\n');
            }
            Format::Insert {
                rows_per_statement, ..
            } => {
                let place = (self.rows - 1) % (*rows_per_statement).max(1);
                if place == 0 {
                    out.push_str(if first { "" } else { ";\n" });
                    out.push_str(&self.head);
                    let one = *rows_per_statement <= 1;
                    out.push_str(if one { " " } else { "\n  " });
                } else {
                    out.push_str(",\n  ");
                }
                out.push('(');
                for (ix, cell) in cells.iter().enumerate() {
                    out.push_str(if ix > 0 { ", " } else { "" });
                    out.push_str(&self.value(ix, (*cell).into()));
                }
                out.push(')');
            }
            Format::Update { key, .. } => {
                let is_key = |ix: usize| key.contains(&self.columns[ix].name);
                let name = |ix: usize| self.dialect.quote_identifier(&self.columns[ix].name);
                let (keys, set): (Vec<_>, Vec<_>) = (0..cells.len()).partition(|ix| is_key(*ix));
                let set = set
                    .into_iter()
                    .map(|ix| format!("{} = {}", name(ix), self.value(ix, cells[ix].into())));
                let keys = keys.into_iter().map(|ix| match cells[ix].into().text {
                    Some(_) => format!("{} = {}", name(ix), self.value(ix, cells[ix].into())),
                    None => format!("{} is null", name(ix)),
                });
                out.push_str(&self.head);
                out.push_str(&set.collect::<Vec<_>>().join(", "));
                out.push_str(" where ");
                out.push_str(&keys.collect::<Vec<_>>().join(" and "));
                out.push_str(";\n");
            }
            Format::InList => {
                for (ix, cell) in cells.iter().enumerate() {
                    if (*cell).into().text.is_none() {
                        continue;
                    }
                    let value = self.value(ix, (*cell).into());
                    if !self.listed.contains(&value) {
                        out.push_str(if self.listed.is_empty() { "" } else { ", " });
                        out.push_str(&value);
                        self.listed.insert(value);
                    }
                }
            }
        }
    }

    pub fn finish(&mut self, out: &mut String) {
        match &self.format {
            Format::Json { .. } => out.push_str(if self.rows == 0 { "]\n" } else { "\n]\n" }),
            Format::Insert { .. } if self.rows > 0 => out.push_str(";\n"),
            Format::InList => out.push(')'),
            _ => {}
        }
    }

    /// Writes all rows at once.
    pub fn write_all<'r>(
        &mut self,
        rows: impl IntoIterator<Item = Vec<Option<&'r str>>>,
    ) -> String {
        let mut out = String::new();
        self.start(&mut out);
        for row in rows {
            self.row(&mut out, &row);
        }
        self.finish(&mut out);
        out
    }

    fn value(&self, column: usize, cell: Cell) -> String {
        let type_name = &self.columns[column].type_name;
        match (cell.text, cell.storage) {
            (Some(text), Some(storage)) => self.dialect.stored_literal(type_name, text, storage),
            (Some(text), None) => self.dialect.literal(type_name, text),
            (None, _) => "null".into(),
        }
    }

    fn json_row<'c, C: Into<Cell<'c>> + Copy>(&self, out: &mut String, cells: &[C]) {
        let with_names = !self.names.is_empty();
        out.push(if with_names { '{' } else { '[' });
        for (ix, cell) in cells.iter().enumerate() {
            out.push_str(if ix > 0 { ", " } else { "" });
            if with_names {
                json_string(out, &self.names[ix]);
                out.push_str(": ");
            }
            let Cell { text, storage } = (*cell).into();
            match text {
                Some(text) => json_value(out, &self.columns[ix], text, storage),
                None => out.push_str("null"),
            }
        }
        out.push(if with_names { '}' } else { ']' });
    }
}

/// A second `id` becomes `id_2`, because an object can't have both.
fn unique_names(columns: &[OutputColumn]) -> Vec<String> {
    let taken: HashSet<_> = columns.iter().map(|column| column.name.as_str()).collect();
    let mut used = HashSet::new();
    let mut names = Vec::new();
    for column in columns {
        let mut name = column.name.clone();
        let mut number = 2;
        while used.contains(&name) || (name != column.name && taken.contains(name.as_str())) {
            name = format!("{}_{number}", column.name);
            number += 1;
        }
        used.insert(name.clone());
        names.push(name);
    }
    names
}

fn markdown(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('|', "\\|");
    text.replace("\r\n", "<br>").replace(['\n', '\r'], "<br>")
}

fn json_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Whether JSON allows the text as a number just as it is.
fn is_json_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (digits, exponent) = match digits.split_once(['e', 'E']) {
        Some((digits, exponent)) => (
            digits,
            exponent.strip_prefix(['+', '-']).unwrap_or(exponent),
        ),
        None => (digits, "0"),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    all_digits(whole)
        && all_digits(fraction)
        && all_digits(exponent)
        && (whole.len() == 1 || !whole.starts_with('0'))
}

fn json_value(out: &mut String, column: &OutputColumn, text: &str, storage: Option<Storage>) {
    match (storage, column.category) {
        (Some(Storage::Integer | Storage::Real), _) if is_json_number(text) => {
            return out.push_str(text);
        }
        // Anything can be in such a column.
        (Some(Storage::Text), TypeCategory::Json) if json::check(text).is_ok() => {
            return out.push_str(text);
        }
        (Some(_), _) => return json_string(out, text),
        (None, _) => {}
    }
    match column.category {
        TypeCategory::Number if is_json_number(text) => out.push_str(text),
        TypeCategory::Boolean if matches!(text, "t" | "true") => out.push_str("true"),
        TypeCategory::Boolean if matches!(text, "f" | "false") => out.push_str("false"),
        // The server only prints valid JSON, but `jsonpath` counts as JSON too.
        TypeCategory::Json if !column.type_name.contains("path") => out.push_str(text),
        TypeCategory::Array => match parse_array(text, ',') {
            Some(array) => {
                let element = column.type_name.strip_suffix("[]").unwrap_or_default();
                json_list(out, &array.items, element);
            }
            None => json_string(out, text),
        },
        _ => json_string(out, text),
    }
}

fn json_list(out: &mut String, items: &[ArrayValue], element: &str) {
    let base = element.split('(').next().unwrap_or_default();
    let is_number = matches!(
        base,
        "int2"
            | "int4"
            | "int8"
            | "smallint"
            | "integer"
            | "bigint"
            | "numeric"
            | "float4"
            | "float8"
            | "real"
            | "double precision"
    );
    out.push('[');
    for (ix, item) in items.iter().enumerate() {
        out.push_str(if ix > 0 { ", " } else { "" });
        match item {
            ArrayValue::Null => out.push_str("null"),
            ArrayValue::List(items) => json_list(out, items, element),
            ArrayValue::Item(text) if is_number && is_json_number(text) => out.push_str(text),
            ArrayValue::Item(text) if matches!(base, "bool" | "boolean") => {
                out.push_str(if text == "t" { "true" } else { "false" });
            }
            ArrayValue::Item(text) if matches!(base, "json" | "jsonb") => out.push_str(text),
            ArrayValue::Item(text) => json_string(out, text),
        }
    }
    out.push(']');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::PostgresDialect;

    fn columns() -> Vec<OutputColumn> {
        [
            ("id", "int4", TypeCategory::Number),
            ("the \"name\"", "text", TypeCategory::Text),
            ("ok", "bool", TypeCategory::Boolean),
            ("doc", "jsonb", TypeCategory::Json),
            ("tags", "text[]", TypeCategory::Array),
        ]
        .map(|(name, type_name, category)| OutputColumn {
            name: name.into(),
            type_name: type_name.into(),
            category,
        })
        .into()
    }

    fn write(format: Format, rows: &[[Option<&str>; 5]]) -> String {
        let columns = columns();
        let mut writer = RowWriter::new(format, &columns, &PostgresDialect);
        writer.write_all(rows.iter().map(|row| row.to_vec()))
    }

    const ROWS: [[Option<&str>; 5]; 2] = [
        [
            Some("1"),
            Some("it's, \"a|b\"\nc\\"),
            Some("t"),
            Some("{\"a\": 1}"),
            Some("{x,NULL,\"y z\"}"),
        ],
        [Some("2"), Some(""), None, None, None],
    ];

    fn table() -> SqlTarget {
        SqlTarget::new(ObjectName::new("s", "Table"))
    }

    #[test]
    fn delimited() {
        assert_eq!(
            write(Format::csv(true), &ROWS),
            "id,\"the \"\"name\"\"\",ok,doc,tags\n\
             1,\"it's, \"\"a|b\"\"\nc\\\",t,\"{\"\"a\"\": 1}\",\"{x,NULL,\"\"y z\"\"}\"\n\
             2,\"\",,,\n"
        );
        let null = Format::Delimited {
            delimiter: '\t',
            header: false,
            null: "\\N".into(),
        };
        assert_eq!(write(null, &ROWS[1..]), "2\t\t\\N\t\\N\t\\N\n");
    }

    #[test]
    fn json() {
        let text = write(Format::Json { names: true }, &ROWS);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value,
            serde_json::json!([
                {"id": 1, "the \"name\"": "it's, \"a|b\"\nc\\", "ok": true,
                 "doc": {"a": 1}, "tags": ["x", null, "y z"]},
                {"id": 2, "the \"name\"": "", "ok": null, "doc": null, "tags": null},
            ])
        );
        assert_eq!(write(Format::Json { names: false }, &[]), "[]\n");
    }

    #[test]
    fn json_lines() {
        let mut rows = ROWS;
        rows[0][3] = Some("{\"a\":\n1}");
        assert_eq!(
            write(Format::JsonLines { names: false }, &rows),
            "[1, \"it's, \\\"a|b\\\"\\nc\\\\\", true, {\"a\": 1}, [\"x\", null, \"y z\"]]\n\
             [2, \"\", null, null, null]\n"
        );
    }

    #[test]
    fn json_numbers_stay_exact_and_names_unique() {
        let column = |name: &str| OutputColumn {
            name: name.into(),
            type_name: "numeric".into(),
            category: TypeCategory::Number,
        };
        let columns = [column("a"), column("a_2"), column("a")];
        let mut writer = RowWriter::new(Format::Json { names: true }, &columns, &PostgresDialect);
        let row = vec![Some("12345678901234567890.10"), Some("NaN"), Some("007")];
        assert_eq!(
            writer.write_all([row]),
            "[\n  {\"a\": 12345678901234567890.10, \"a_2\": \"NaN\", \"a_3\": \"007\"}\n]\n"
        );
    }

    #[test]
    fn markdown_table() {
        assert_eq!(
            write(Format::Markdown { header: true }, &ROWS[..1]),
            "| id | the \"name\" | ok | doc | tags |\n\
             | ---: | --- | --- | --- | --- |\n\
             | 1 | it's, \"a\\|b\"<br>c\\\\ | t | {\"a\": 1} | {x,NULL,\"y z\"} |\n"
        );
    }

    #[test]
    fn insert_statements() {
        let format = |rows_per_statement| Format::Insert {
            table: table(),
            rows_per_statement,
        };
        let head = "insert into \"s\".\"Table\" (\"id\", \"the \"\"name\"\"\", \"ok\", \"doc\", \
                    \"tags\") values";
        let first = "(1, E'it''s, \"a|b\"\nc\\\\', true, '{\"a\": 1}', '{x,NULL,\"y z\"}')";
        let second = "(2, '', null, null, null)";
        assert_eq!(
            write(format(1), &ROWS),
            format!("{head} {first};\n{head} {second};\n")
        );
        assert_eq!(
            write(format(100), &ROWS),
            format!("{head}\n  {first},\n  {second};\n")
        );
        assert_eq!(write(format(1), &[]), "");
    }

    #[test]
    fn update_statements() {
        let format = Format::Update {
            table: table(),
            key: vec!["id".into(), "ok".into()],
        };
        assert_eq!(
            write(format, &ROWS[1..]),
            "update \"s\".\"Table\" set \"the \"\"name\"\"\" = '', \"doc\" = null, \
             \"tags\" = null where \"id\" = 2 and \"ok\" is null;\n"
        );
    }

    #[test]
    fn in_lists_name_each_value_once() {
        let columns = &columns()[..1];
        let mut writer = RowWriter::new(Format::InList, columns, &PostgresDialect);
        let rows = [Some("2"), None, Some("1"), Some("2")].map(|cell| vec![cell]);
        assert_eq!(writer.write_all(rows), "(2, 1)");
    }
}
