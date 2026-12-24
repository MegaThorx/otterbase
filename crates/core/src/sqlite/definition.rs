//! Reads the statements that SQLite keeps for everything it creates. It has
//! nothing else to say about constraints, and to change a table means to
//! change this text, so each piece knows where it stands.

use std::ops::Range;

use super::dialect::{RULES, unquoted};
use crate::{
    catalog::{ForeignKeyAction, IndexKey},
    dialect::{TokenKind, tokens},
};

/// `create table`, taken apart.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TableText {
    pub name: Range<usize>,
    pub columns: Vec<ColumnText>,
    pub constraints: Vec<ConstraintText>,
    /// Between the outer parentheses.
    pub inner: Range<usize>,
    pub without_rowid: bool,
    pub strict: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ColumnText {
    /// Without the comma behind it.
    pub range: Range<usize>,
    pub name: String,
    pub name_range: Range<usize>,
    pub type_name: String,
    /// Empty, and right behind the name, if there is no type.
    pub type_range: Range<usize>,
    pub parts: Vec<ConstraintText>,
}

/// A constraint, or one of the other things that can follow a column.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ConstraintText {
    /// With `constraint name` in front of it.
    pub range: Range<usize>,
    pub name: Option<String>,
    /// Without that.
    pub body: Range<usize>,
    pub rule: Rule,
    /// What stands behind `on conflict`.
    pub conflict: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Rule {
    PrimaryKey {
        /// Empty behind a column.
        keys: Vec<IndexKey>,
        descending: bool,
        autoincrement: bool,
    },
    Unique {
        keys: Vec<IndexKey>,
    },
    NotNull,
    Null,
    Check(Range<usize>),
    Default(Range<usize>),
    Collate(String),
    ForeignKey(ForeignKeyText),
    Generated {
        expression: Range<usize>,
        stored: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ForeignKeyText {
    /// Empty behind a column.
    pub columns: Vec<String>,
    pub table: String,
    pub table_range: Range<usize>,
    /// Empty for the primary key of that table.
    pub referenced: Vec<String>,
    pub on_update: ForeignKeyAction,
    pub on_delete: ForeignKeyAction,
    pub deferrable: bool,
    pub initially_deferred: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct IndexText {
    pub unique: bool,
    pub name: Range<usize>,
    pub table: Range<usize>,
    pub keys: Vec<IndexKey>,
    pub predicate: Option<Range<usize>>,
}

/// `create view` or `create trigger`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct HeadText {
    pub is_trigger: bool,
    pub temporary: bool,
    /// With its schema, if that is written.
    pub schema: Option<String>,
    pub name: Range<usize>,
    /// The table of a trigger.
    pub table: Option<Range<usize>>,
    /// The names in parentheses behind the name of a view.
    pub columns: Vec<String>,
    /// The query of a view, or the statements of a trigger.
    pub body: usize,
}

struct Token<'a> {
    kind: TokenKind,
    text: &'a str,
    range: Range<usize>,
}

struct Reader<'a> {
    sql: &'a str,
    tokens: Vec<Token<'a>>,
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(sql: &'a str) -> Self {
        let tokens = tokens(sql, &RULES).filter(|token| token.kind != TokenKind::Comment);
        Self {
            sql,
            tokens: tokens
                .map(|token| Token {
                    kind: token.kind,
                    text: &sql[token.range.clone()],
                    range: token.range,
                })
                .collect(),
            at: 0,
        }
    }

    fn text(&self, ahead: usize) -> &'a str {
        self.tokens
            .get(self.at + ahead)
            .map_or("", |token| token.text)
    }

    /// Whether these words come next.
    fn sees(&self, words: &[&str]) -> bool {
        words
            .iter()
            .enumerate()
            .all(|(ix, word)| self.text(ix).eq_ignore_ascii_case(word))
    }

    fn take(&mut self, words: &[&str]) -> bool {
        let sees = self.sees(words);
        if sees {
            self.at += words.len();
        }
        sees
    }

    fn start(&self) -> usize {
        self.tokens
            .get(self.at)
            .map_or(self.sql.len(), |token| token.range.start)
    }

    /// Where the last token ended.
    fn end(&self) -> usize {
        let last = self.at.checked_sub(1).and_then(|ix| self.tokens.get(ix));
        last.map_or(0, |token| token.range.end)
    }

    fn name(&mut self) -> Option<(String, Range<usize>)> {
        let token = self.tokens.get(self.at)?;
        let is_name = matches!(
            token.kind,
            TokenKind::Word | TokenKind::QuotedIdentifier | TokenKind::String
        );
        if !is_name {
            return None;
        }
        self.at += 1;
        Some((unquoted(token.text), token.range.clone()))
    }

    /// `schema.name`
    fn qualified(&mut self) -> Option<(Option<String>, Range<usize>)> {
        let (first, range) = self.name()?;
        match self.take(&["."]) {
            true => Some((Some(first), self.name()?.1)),
            false => Some((None, range)),
        }
    }

    /// Everything between parentheses, which come next.
    fn parentheses(&mut self) -> Option<Range<usize>> {
        if !self.take(&["("]) {
            return None;
        }
        let start = self.end();
        self.skip_to_closing()?;
        let end = self.tokens.get(self.at - 1)?.range.start;
        let inner = &self.sql[start..end];
        let lead = inner.len() - inner.trim_start().len();
        Some(start + lead..start + lead + inner.trim().len())
    }

    /// Goes behind the parenthesis that closes an open one.
    fn skip_to_closing(&mut self) -> Option<()> {
        let mut depth = 1;
        while depth > 0 {
            match self.tokens.get(self.at)?.text {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
            self.at += 1;
        }
        Some(())
    }

    fn names(&mut self) -> Option<Vec<String>> {
        let mut names = Vec::new();
        if self.take(&["("]) {
            loop {
                names.push(self.name()?.0);
                if self.take(&[")"]) {
                    break;
                }
                self.take(&[","]).then_some(())?;
            }
        }
        Some(names)
    }

    /// `(a collate nocase desc, lower(b))`
    fn keys(&mut self) -> Option<Vec<IndexKey>> {
        self.take(&["("]).then_some(())?;
        let mut keys = Vec::new();
        loop {
            let start = self.start();
            let first = self.at;
            let mut depth = 0;
            loop {
                match self.tokens.get(self.at)?.text {
                    "(" => depth += 1,
                    ")" if depth == 0 => break,
                    ")" => depth -= 1,
                    "," if depth == 0 => break,
                    _ => {}
                }
                self.at += 1;
            }
            let is = |ix: usize, word: &str| self.tokens[ix].text.eq_ignore_ascii_case(word);
            let mut last = self.at;
            let mut key = IndexKey::default();
            if last > first + 1 && (is(last - 1, "asc") || is(last - 1, "desc")) {
                key.descending = is(last - 1, "desc");
                last -= 1;
            }
            // Of several collations the last one counts, so only that may go.
            if last > first + 2 && is(last - 2, "collate") {
                key.collation = Some(unquoted(self.tokens[last - 1].text));
                last -= 2;
            }
            if last == first {
                return None;
            }
            key.expression = self.sql[start..self.tokens[last - 1].range.end].to_owned();
            key.nulls_first = !key.descending;
            keys.push(key);
            self.at += 1;
            if self.tokens[self.at - 1].text == ")" {
                return Some(keys);
            }
        }
    }

    /// `on conflict replace`
    fn conflict(&mut self) -> Option<String> {
        self.take(&["on", "conflict"]).then(|| {
            self.at += 1;
            self.tokens
                .get(self.at - 1)
                .map_or_else(String::new, |token| token.text.to_owned())
        })
    }

    fn action(&mut self) -> Option<ForeignKeyAction> {
        Some(if self.take(&["set", "null"]) {
            ForeignKeyAction::SetNull
        } else if self.take(&["set", "default"]) {
            ForeignKeyAction::SetDefault
        } else if self.take(&["cascade"]) {
            ForeignKeyAction::Cascade
        } else if self.take(&["restrict"]) {
            ForeignKeyAction::Restrict
        } else if self.take(&["no", "action"]) {
            ForeignKeyAction::NoAction
        } else {
            return None;
        })
    }

    /// Behind `references`.
    fn foreign_key(&mut self, columns: Vec<String>) -> Option<ForeignKeyText> {
        let (table, table_range) = self.name()?;
        let mut key = ForeignKeyText {
            columns,
            table,
            table_range,
            referenced: self.names()?,
            ..ForeignKeyText::default()
        };
        loop {
            if self.take(&["on", "delete"]) {
                key.on_delete = self.action()?;
            } else if self.take(&["on", "update"]) {
                key.on_update = self.action()?;
            } else if self.take(&["match"]) {
                self.name()?;
            } else if self.sees(&["deferrable"]) || self.sees(&["not", "deferrable"]) {
                key.deferrable = !self.take(&["not"]);
                self.at += 1;
                key.initially_deferred = false;
                if self.take(&["initially", "deferred"]) {
                    key.initially_deferred = key.deferrable;
                } else {
                    self.take(&["initially", "immediate"]);
                }
            } else {
                return Some(key);
            }
        }
    }

    /// The value behind `default`.
    fn default(&mut self) -> Option<Range<usize>> {
        let start = self.start();
        if self.text(0) == "(" {
            self.at += 1;
            self.skip_to_closing()?;
        } else {
            if matches!(self.text(0), "+" | "-") {
                self.at += 1;
            }
            self.tokens.get(self.at)?;
            self.at += 1;
        }
        Some(start..self.end())
    }

    /// A constraint of a table, or something behind a column. `Some(None)` if
    /// there is none.
    fn constraint(&mut self, of_column: bool) -> Option<Option<ConstraintText>> {
        let start = self.start();
        let mut name = None;
        while self.take(&["constraint"]) {
            name = Some(self.name()?.0);
        }
        let body = self.start();
        let mut conflict = None;
        let rule = if self.take(&["primary", "key"]) {
            let keys = match of_column {
                true => Vec::new(),
                false => self.primary_keys()?,
            };
            let descending = self.take(&["desc"]);
            self.take(&["asc"]);
            conflict = self.conflict();
            Rule::PrimaryKey {
                autoincrement: self.take(&["autoincrement"]) || self.was_autoincrement(body),
                keys,
                descending,
            }
        } else if self.take(&["unique"]) {
            let keys = match of_column {
                true => Vec::new(),
                false => self.keys()?,
            };
            conflict = self.conflict();
            Rule::Unique { keys }
        } else if self.take(&["check"]) {
            let inner = self.parentheses()?;
            conflict = self.conflict();
            Rule::Check(inner)
        } else if !of_column && self.take(&["foreign", "key"]) {
            let columns = self.names()?;
            self.take(&["references"]).then_some(())?;
            Rule::ForeignKey(self.foreign_key(columns)?)
        } else if !of_column {
            return Some(self.nothing(name.is_some(), start));
        } else if self.take(&["not", "null"]) {
            conflict = self.conflict();
            Rule::NotNull
        } else if self.take(&["null"]) {
            conflict = self.conflict();
            Rule::Null
        } else if self.take(&["default"]) {
            Rule::Default(self.default()?)
        } else if self.take(&["collate"]) {
            Rule::Collate(self.name()?.0)
        } else if self.take(&["references"]) {
            Rule::ForeignKey(self.foreign_key(Vec::new())?)
        } else if self.take(&["generated", "always", "as"]) || self.take(&["as"]) {
            let expression = self.parentheses()?;
            let stored = self.take(&["stored"]);
            self.take(&["virtual"]);
            Rule::Generated { expression, stored }
        } else {
            return Some(self.nothing(name.is_some(), start));
        };
        Some(Some(ConstraintText {
            range: start..self.end(),
            name,
            body: body..self.end(),
            rule,
            conflict,
        }))
    }

    /// SQLite accepts `constraint name` without anything behind it.
    fn nothing(&self, has_name: bool, start: usize) -> Option<ConstraintText> {
        has_name.then(|| ConstraintText {
            range: start..self.end(),
            name: None,
            body: self.end()..self.end(),
            rule: Rule::Null,
            conflict: None,
        })
    }

    /// `primary key (a autoincrement)` is allowed as well.
    fn primary_keys(&mut self) -> Option<Vec<IndexKey>> {
        let mut keys = self.keys()?;
        for key in &mut keys {
            let mut inner = Reader::new(&key.expression);
            let is_last = |reader: &Reader| {
                let last = reader.tokens.last();
                reader.tokens.len() > 1
                    && last.is_some_and(|last| last.text.eq_ignore_ascii_case("autoincrement"))
            };
            if is_last(&inner) {
                inner.tokens.pop();
                let end = inner.tokens.last().map_or(0, |token| token.range.end);
                key.expression.truncate(end);
            }
        }
        Some(keys)
    }

    fn was_autoincrement(&self, from: usize) -> bool {
        let read = self.tokens[..self.at].iter().rev();
        read.take_while(|token| token.range.start >= from)
            .any(|token| {
                token.kind == TokenKind::Word && token.text.eq_ignore_ascii_case("autoincrement")
            })
    }

    fn column(&mut self) -> Option<ColumnText> {
        let (name, name_range) = self.name()?;
        let mut column = ColumnText {
            type_range: name_range.end..name_range.end,
            range: name_range.clone(),
            name,
            name_range,
            ..ColumnText::default()
        };
        let start = self.start();
        let first = self.at;
        while let Some(token) = self.tokens.get(self.at) {
            let ends = [
                "constraint",
                "primary",
                "not",
                "null",
                "unique",
                "check",
                "default",
                "collate",
                "references",
                "as",
            ];
            let is_word = matches!(
                token.kind,
                TokenKind::Word | TokenKind::QuotedIdentifier | TokenKind::String
            );
            let is_end = token.kind == TokenKind::Word
                && ends.iter().any(|end| token.text.eq_ignore_ascii_case(end));
            if !is_word || is_end || self.sees(&["generated", "always"]) {
                break;
            }
            self.at += 1;
        }
        if self.at > first {
            if self.text(0) == "(" {
                self.at += 1;
                self.skip_to_closing()?;
            }
            column.type_range = start..self.end();
            column.type_name = self.sql[column.type_range.clone()].to_owned();
        }
        while let Some(part) = self.constraint(true)? {
            // Belongs to the foreign key before it.
            column.parts.push(part);
            if self.sees(&["deferrable"]) || self.sees(&["not", "deferrable"]) {
                return None;
            }
        }
        column.range.end = self.end();
        Some(column)
    }
}

impl TableText {
    /// `None` if it isn't such a statement, or one with something in it that
    /// isn't known here. Then nothing may be changed about the table.
    pub fn read(sql: &str) -> Option<Self> {
        let mut reader = Reader::new(sql);
        reader.take(&["create"]).then_some(())?;
        _ = reader.take(&["temp"]) || reader.take(&["temporary"]);
        reader.take(&["table"]).then_some(())?;
        reader.take(&["if", "not", "exists"]);
        let (_, name) = reader.qualified()?;
        let mut table = Self {
            name,
            ..Self::default()
        };
        reader.take(&["("]).then_some(())?;
        table.inner = reader.end()..reader.end();
        loop {
            // Constraints come last, and don't even need commas.
            let is_constraint = !table.columns.is_empty()
                && ["constraint", "check"]
                    .iter()
                    .any(|word| reader.sees(&[word]))
                || reader.sees(&["primary", "key"])
                || reader.sees(&["foreign", "key"])
                || reader.sees(&["unique", "("]);
            if is_constraint || !table.constraints.is_empty() {
                table.constraints.push(reader.constraint(false)??);
            } else {
                table.columns.push(reader.column()?);
            }
            table.inner.end = reader.start();
            if reader.take(&[")"]) {
                break;
            }
            let has_comma = reader.take(&[","]);
            if !has_comma && table.constraints.is_empty() {
                return None;
            }
        }
        while reader.at < reader.tokens.len() {
            if reader.take(&["without", "rowid"]) {
                table.without_rowid = true;
            } else if reader.take(&["strict"]) {
                table.strict = true;
            } else if !reader.take(&[","]) {
                return None;
            }
        }
        Some(table)
    }
}

impl IndexText {
    pub fn read(sql: &str) -> Option<Self> {
        let mut reader = Reader::new(sql);
        reader.take(&["create"]).then_some(())?;
        let unique = reader.take(&["unique"]);
        reader.take(&["index"]).then_some(())?;
        reader.take(&["if", "not", "exists"]);
        let (_, name) = reader.qualified()?;
        reader.take(&["on"]).then_some(())?;
        let (_, table) = reader.name()?;
        let keys = reader.keys()?;
        let predicate = reader.take(&["where"]).then(|| {
            let end = reader
                .tokens
                .last()
                .map_or(sql.len(), |token| token.range.end);
            reader.start()..end
        });
        Some(Self {
            unique,
            name,
            table,
            keys,
            predicate,
        })
    }
}

/// What an index is sorted by, as it stands between the parentheses.
pub(super) fn index_keys(sql: &str) -> Vec<IndexKey> {
    let text = format!("({sql}\n)");
    Reader::new(&text).keys().unwrap_or_default()
}

impl HeadText {
    pub fn read(sql: &str) -> Option<Self> {
        let mut reader = Reader::new(sql);
        reader.take(&["create"]).then_some(())?;
        let mut head = Self {
            temporary: reader.take(&["temp"]) || reader.take(&["temporary"]),
            is_trigger: reader.take(&["trigger"]),
            ..Self::default()
        };
        if !head.is_trigger {
            reader.take(&["view"]).then_some(())?;
        }
        reader.take(&["if", "not", "exists"]);
        (head.schema, head.name) = reader.qualified()?;
        if head.is_trigger {
            while !reader.take(&["on"]) {
                reader.tokens.get(reader.at)?;
                reader.at += 1;
            }
            head.table = Some(reader.name()?.1);
            while !reader.sees(&["begin"]) {
                reader.tokens.get(reader.at)?;
                reader.at += 1;
            }
        } else {
            head.columns = reader.names()?;
            reader.take(&["as"]).then_some(())?;
        }
        head.body = reader.start();
        Some(head)
    }
}

/// What a `create` statement makes, and where its name stands.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Created {
    /// `table`, `index`, `view`, or `trigger`.
    pub kind: String,
    pub is_virtual: bool,
    pub schema: Option<String>,
    pub name: String,
    /// With its schema.
    pub range: Range<usize>,
}

pub(super) fn created(sql: &str) -> Option<Created> {
    let mut reader = Reader::new(sql);
    reader.take(&["create"]).then_some(())?;
    let mut is_virtual = false;
    loop {
        if reader.take(&["virtual"]) {
            is_virtual = true;
        } else if !reader.take(&["temp"])
            && !reader.take(&["temporary"])
            && !reader.take(&["unique"])
        {
            break;
        }
    }
    let kind = reader.text(0).to_ascii_lowercase();
    reader.at += 1;
    reader.take(&["if", "not", "exists"]);
    let start = reader.start();
    let (schema, name) = reader.qualified()?;
    matches!(kind.as_str(), "table" | "index" | "view" | "trigger").then(|| Created {
        kind,
        is_virtual,
        schema,
        name: unquoted(&sql[name.clone()]),
        range: start..name.end,
    })
}

/// Whether two texts mean the same: comments, spaces, quotes around names, and
/// the case of words don't count.
pub(super) fn same_sql(a: &str, b: &str) -> bool {
    let read = |sql: &str| -> Vec<(bool, String)> {
        let tokens = tokens(sql, &RULES).filter(|token| token.kind != TokenKind::Comment);
        let mut read: Vec<_> = tokens
            .map(|token| {
                let text = &sql[token.range];
                match token.kind {
                    TokenKind::Word | TokenKind::QuotedIdentifier => {
                        (false, unquoted(text).to_ascii_lowercase())
                    }
                    kind => (kind == TokenKind::String, text.to_owned()),
                }
            })
            .collect();
        while read.last().is_some_and(|(_, text)| text == ";") {
            read.pop();
        }
        read
    };
    a == b || read(a) == read(b)
}

/// Whether the definition of a table says `name.column` of itself.
pub(super) fn structure_mentions(sql: &str, name: &str) -> bool {
    let reader = Reader::new(sql);
    let inner = TableText::read(sql).map_or(0, |table| table.inner.start);
    (0..reader.tokens.len()).any(|ix| {
        let token = &reader.tokens[ix];
        token.range.start >= inner
            && matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier)
            && reader
                .tokens
                .get(ix + 1)
                .is_some_and(|next| next.text == ".")
            && unquoted(token.text).eq_ignore_ascii_case(name)
    })
}

/// The module and arguments of `create virtual table a using fts5(b, c)`.
pub(super) fn module(sql: &str) -> Option<String> {
    let mut reader = Reader::new(sql);
    reader.take(&["create", "virtual", "table"]).then_some(())?;
    reader.take(&["if", "not", "exists"]);
    reader.qualified()?;
    reader.take(&["using"]).then_some(())?;
    Some(
        sql[reader.start()..]
            .trim()
            .trim_end_matches(';')
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_tables_apart() {
        let sql = "CREATE TABLE \"a b\" ( -- comment\n\
            id INTEGER PRIMARY KEY DESC ON CONFLICT REPLACE AUTOINCREMENT, /* , */\n\
            [n o] varchar (10, 2) constraint nn NOT NULL on conflict ignore default 'it''s, (' \
              collate nocase,\n\
            c, d unsigned big int default -1 check (d > (0)) references \"o\"(x) on delete set null \
              on update cascade deferrable initially deferred,\n\
            e text as (c || ')') stored, f generated always as (1),\n\
            constraint pk unique (c, d desc) on conflict rollback check (c <> ',')\n\
            foreign key (c, d) references p match full not deferrable\n) without rowid, STRICT";
        let table = TableText::read(sql).unwrap();
        let text = |range: &Range<usize>| &sql[range.clone()];
        assert_eq!(text(&table.name), "\"a b\"");
        assert!(table.without_rowid && table.strict);
        let columns: Vec<_> = table
            .columns
            .iter()
            .map(|column| {
                (
                    column.name.as_str(),
                    column.type_name.as_str(),
                    column.parts.len(),
                )
            })
            .collect();
        assert_eq!(
            columns,
            [
                ("id", "INTEGER", 1),
                ("n o", "varchar (10, 2)", 3),
                ("c", "", 0),
                ("d", "unsigned big int", 3),
                ("e", "text", 1),
                ("f", "", 1),
            ]
        );
        let part = |column: usize, part: usize| &table.columns[column].parts[part];
        assert!(matches!(
            &part(0, 0).rule,
            Rule::PrimaryKey {
                autoincrement: true,
                descending: true,
                ..
            }
        ));
        assert_eq!(part(1, 0).name.as_deref(), Some("nn"));
        assert_eq!(
            text(&part(1, 0).range),
            "constraint nn NOT NULL on conflict ignore"
        );
        assert!(matches!(&part(1, 1).rule, Rule::Default(range) if text(range) == "'it''s, ('"));
        assert!(matches!(&part(3, 0).rule, Rule::Default(range) if text(range) == "-1"));
        assert!(matches!(&part(3, 1).rule, Rule::Check(range) if text(range) == "d > (0)"));
        let Rule::ForeignKey(key) = &part(3, 2).rule else {
            panic!("{:?}", part(3, 2));
        };
        assert_eq!(
            (key.table.as_str(), key.referenced.as_slice()),
            ("o", &["x".to_owned()][..])
        );
        assert_eq!(key.on_delete, ForeignKeyAction::SetNull);
        assert_eq!(key.on_update, ForeignKeyAction::Cascade);
        assert!(key.deferrable && key.initially_deferred);
        assert!(matches!(
            &part(4, 0).rule,
            Rule::Generated { stored: true, .. }
        ));
        assert_eq!(table.constraints.len(), 3);
        let Rule::Unique { keys } = &table.constraints[0].rule else {
            panic!();
        };
        assert!(keys[1].descending && keys[1].expression == "d");
        assert!(sql[..table.inner.end].ends_with("not deferrable\n"));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        for sql in [
            "create view a as select 1",
            "create table a (b",
            "create table a (b) x",
            "",
        ] {
            assert_eq!(TableText::read(sql), None, "{sql}");
        }
    }

    #[test]
    fn takes_indexes_views_and_triggers_apart() {
        let sql = "create unique index if not exists main.i on \"t\"(a collate nocase desc, \
                   lower(b, ','), c) where a > 1 -- x";
        let index = IndexText::read(sql).unwrap();
        let keys: Vec<_> = index
            .keys
            .iter()
            .map(|key| {
                (
                    key.expression.as_str(),
                    key.collation.as_deref(),
                    key.descending,
                )
            })
            .collect();
        let expected = [
            ("a", Some("nocase"), true),
            ("lower(b, ',')", None, false),
            ("c", None, false),
        ];
        assert_eq!(keys, expected);
        assert_eq!(&sql[index.predicate.unwrap()], "a > 1");
        assert!(index.unique);

        let sql = "CREATE TEMP VIEW v(a, \"b c\") as select 1, 2";
        let view = HeadText::read(sql).unwrap();
        assert_eq!(view.columns, ["a", "b c"]);
        assert_eq!(&sql[view.body..], "select 1, 2");
        let sql =
            "create trigger t instead of update of a, b on [v] when new.a begin select 1; end";
        let trigger = HeadText::read(sql).unwrap();
        assert_eq!(&sql[trigger.table.unwrap()], "[v]");
        assert!(sql[trigger.body..].starts_with("begin"));
        assert_eq!(
            module("create virtual table x using fts5(a, b);").as_deref(),
            Some("fts5(a, b)")
        );
    }
}
