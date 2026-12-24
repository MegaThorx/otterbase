use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Sort, TableColumn};
use crate::{
    Dialect, Stored,
    catalog::{ForeignKey, Generated, Index, ObjectName, Relation, RelationKind},
    dialect::{TokenKind, tokens},
};

/// Everything about one table that matters for showing and changing its rows,
/// read just now. See [`Connection::describe_table`](crate::Connection::describe_table).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableDetails {
    pub name: ObjectName,
    /// Without triggers and policies.
    pub relation: Relation,
    /// Sets of columns that find at most one row and are never NULL, the
    /// primary key first.
    pub keys: Vec<Vec<String>>,
    /// Foreign keys of any table that point at this one.
    pub referenced_by: Vec<Reference>,
    /// The labels of enum columns, by column.
    pub labels: BTreeMap<String, Vec<String>>,
    pub may_insert: bool,
    pub may_delete: bool,
    /// Columns this user may change.
    pub may_update: BTreeSet<String>,
    /// The table is kept in a way that can't undo anything.
    pub is_final: bool,
    /// What finds a row where that differs between tables. `None` for
    /// [`Dialect::row_address`], and empty if this one has nothing like that.
    pub address: Option<Vec<String>>,
    /// `returning` doesn't work here, although the database has it.
    pub no_returning: bool,
}

/// A foreign key, seen from the table it points at.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reference {
    pub table: ObjectName,
    pub key: ForeignKey,
}

impl TableDetails {
    /// See [`Dialect::row_address`].
    pub fn row_address(&self, dialect: &dyn Dialect) -> Vec<String> {
        let usual = || dialect.row_address().iter().map(|name| (*name).to_owned());
        self.address.clone().unwrap_or_else(|| usual().collect())
    }

    pub fn columns(&self) -> Vec<TableColumn> {
        self.relation
            .columns
            .iter()
            .map(TableColumn::from)
            .collect()
    }

    /// An index with the rows in this order.
    pub fn index_for(&self, sort: &[Sort]) -> Option<String> {
        let is_sorted = |index: &&Index| {
            index.valid
                && index.columns.len() >= sort.len()
                && index
                    .columns
                    .iter()
                    .zip(sort)
                    .all(|(column, sort)| column.as_ref() == Some(&sort.column))
        };
        let index = self.relation.indexes.iter().find(is_sorted)?;
        (!sort.is_empty()).then(|| index.name.clone())
    }
}

/// How a single row is found again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locator {
    /// By the values of these columns.
    Key(Vec<String>),
    /// By [`Dialect::row_address`], together with every value, because an
    /// address can be given to another row.
    Address(Vec<String>),
}

impl Locator {
    pub fn columns(&self) -> &[String] {
        match self {
            Self::Key(columns) | Self::Address(columns) => columns,
        }
    }
}

/// A table whose rows can be changed one by one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTarget {
    pub name: ObjectName,
    pub columns: Vec<TableColumn>,
    pub locator: Locator,
    /// The column that the server numbers by itself, unless told otherwise.
    pub numbered: Option<String>,
    /// See [`TableDetails::is_final`].
    pub is_final: bool,
    /// What columns get by themselves, in SQL, for databases without the
    /// keyword `default`.
    pub defaults: BTreeMap<String, String>,
    /// See [`TableDetails::no_returning`].
    pub no_returning: bool,
}

impl EditTarget {
    /// For rows that are found this way.
    pub fn new(details: &TableDetails, locator: Locator) -> Self {
        let mut columns = details.relation.columns.iter();
        let numbered = columns.find(|column| {
            matches!(
                column.generated,
                Generated::IdentityAlways | Generated::IdentityByDefault
            )
        });
        let numbered = numbered.map(|column| column.name.clone());
        let numbered = match &locator {
            // Without `returning`, this is what tells a new row's place.
            Locator::Address(address) if details.no_returning => address.first().cloned(),
            _ => numbered,
        };
        Self {
            name: details.name.clone(),
            columns: details.columns(),
            locator,
            numbered,
            no_returning: details.no_returning,
            is_final: details.is_final,
            defaults: details
                .relation
                .columns
                .iter()
                .filter_map(|column| Some((column.name.clone(), column.default.clone()?)))
                .collect(),
        }
    }

    /// Whether rows that show the columns `shown` can be changed. If not, the
    /// error says why, ready for the user. `with_address` says that the rows
    /// were read with [`Dialect::row_address`].
    pub fn find(
        details: &TableDetails,
        shown: &[&str],
        with_address: bool,
        dialect: &dyn Dialect,
    ) -> Result<Self, String> {
        let name = &details.relation.name;
        let kind = match details.relation.kind {
            RelationKind::Table | RelationKind::PartitionedTable => None,
            RelationKind::ForeignTable => Some("lives on another server"),
            RelationKind::View => Some("is a view"),
            RelationKind::MaterializedView => Some("is a materialized view"),
        };
        if let Some(kind) = kind {
            return Err(format!("Rows can't be changed here because {name} {kind}."));
        }
        if !details.may_insert && !details.may_delete && details.may_update.is_empty() {
            return Err(format!(
                "You don't have permission to change rows of {name}."
            ));
        }
        let mut keys = details.keys.iter();
        let key = keys.find(|key| key.iter().all(|column| shown.contains(&column.as_str())));
        let locator = match key {
            Some(key) => Locator::Key(key.clone()),
            None if with_address && !details.row_address(dialect).is_empty() => {
                Locator::Address(details.row_address(dialect))
            }
            None => {
                return Err(match details.keys.first() {
                    Some(key) => format!(
                        "To change rows, the result has to include the key of {name}: {}.",
                        key.join(", ")
                    ),
                    None => format!(
                        "Rows can't be changed because {name} has no primary key or other \
                         unique column to find them by."
                    ),
                });
            }
        };
        Ok(Self::new(details, locator))
    }

    fn type_name(&self, column: &str) -> &str {
        let column = self.columns.iter().find(|other| other.name == column);
        column.map_or("", |column| &column.type_name)
    }

    fn is_null(&self, column: &str, dialect: &dyn Dialect) -> String {
        let name = self.column(column, dialect);
        let known = self.columns.iter().find(|other| other.name == column);
        match known {
            Some(known) => dialect.is_null(&name, known.category),
            None => format!("{name} is null"),
        }
    }

    fn literal(&self, column: &str, value: &Stored, dialect: &dyn Dialect) -> String {
        let type_name = self.type_name(column);
        match value.storage {
            Some(storage) => dialect.stored_literal(type_name, &value.text, storage),
            None => dialect.literal(type_name, &value.text),
        }
    }

    fn table(&self, dialect: &dyn Dialect) -> String {
        dialect.qualified_name(&self.name.schema, &self.name.name)
    }

    /// The names of address columns stay as they are.
    fn column(&self, name: &str, dialect: &dyn Dialect) -> String {
        match &self.locator {
            Locator::Address(address) if address.iter().any(|other| other == name) => name.into(),
            _ => dialect.quote_identifier(name),
        }
    }

    /// A condition for a row with this value, comparing exactly what the user
    /// saw.
    fn unchanged(&self, column: &str, value: Option<&Stored>, dialect: &dyn Dialect) -> String {
        let name = self.column(column, dialect);
        let type_name = self.type_name(column);
        match value {
            None => self.is_null(column, dialect),
            Some(Stored {
                text,
                storage: Some(storage),
            }) => dialect.holds(&name, type_name, text, *storage),
            Some(text) if dialect.compares_exactly(type_name) => {
                format!("{name} = {}", dialect.literal(type_name, text))
            }
            Some(text) => dialect.prints(&name, type_name, text),
        }
    }

    /// The condition that finds a row by what `values` say about the columns of
    /// the locator.
    pub fn locate(&self, values: &[(String, Option<Stored>)], dialect: &dyn Dialect) -> String {
        let conditions = values.iter().map(|(column, value)| {
            let name = self.column(column, dialect);
            match value {
                None => self.is_null(column, dialect),
                Some(value) => format!("{name} = {}", self.literal(column, value, dialect)),
            }
        });
        conditions.collect::<Vec<_>>().join(" and ")
    }

    /// The statement for a change, exactly as [`save`](super::save) runs it.
    pub fn statement(&self, change: &Change, dialect: &dyn Dialect) -> String {
        let table = self.table(dialect);
        let value = |(column, value): &(String, NewValue)| match value {
            NewValue::Text(text) => dialect.literal(self.type_name(column), text),
            NewValue::Stored(value) => self.literal(column, value, dialect),
            NewValue::Null => "null".to_owned(),
            NewValue::Default if dialect.has_default_keyword() => "default".to_owned(),
            NewValue::Default => match self.defaults.get(column) {
                Some(default) => format!("({default})"),
                None => "null".to_owned(),
            },
        };
        let condition = |change: &Change| {
            let mut conditions = vec![self.locate(change.locator(), dialect)];
            let known = |column: &str| {
                (dialect.has_exact_keys() || dialect.compares_exactly(self.type_name(column)))
                    && change.locator().iter().any(|(key, _)| key == column)
            };
            let compared = change
                .compared()
                .iter()
                .filter(|(column, _)| !known(column));
            conditions.extend(
                compared.map(|(column, value)| self.unchanged(column, value.as_ref(), dialect)),
            );
            conditions.join(" and ")
        };
        let sql = match change {
            // To leave a column out means the same.
            Change::Insert { values }
                if !dialect.has_default_keyword()
                    && values.iter().any(|(_, value)| *value == NewValue::Default) =>
            {
                let mut values = values.clone();
                values.retain(|(_, value)| *value != NewValue::Default);
                return self.statement(&Change::Insert { values }, dialect);
            }
            Change::Insert { values } if values.is_empty() => {
                format!("insert into {table} {}", dialect.insert_defaults())
            }
            Change::Insert { values } => {
                let columns = values
                    .iter()
                    .map(|(name, _)| dialect.quote_identifier(name));
                format!(
                    "insert into {table} ({})\nvalues ({})",
                    columns.collect::<Vec<_>>().join(", "),
                    values.iter().map(value).collect::<Vec<_>>().join(", ")
                )
            }
            Change::Update { set, .. } => {
                let set = set.iter().map(|entry| {
                    format!("{} = {}", dialect.quote_identifier(&entry.0), value(entry))
                });
                format!(
                    "update {table}\nset {}\nwhere {}",
                    set.collect::<Vec<_>>().join(", "),
                    condition(change)
                )
            }
            Change::Delete { .. } => {
                return format!("delete from {table}\nwhere {}", condition(change));
            }
        };
        if !self.returns(dialect) {
            return sql;
        }
        let returned = self.locator.columns().iter();
        let returned: Vec<_> = returned
            .map(|column| self.column(column, dialect))
            .collect();
        format!("{sql}\nreturning {}", returned.join(", "))
    }

    /// Whether a statement gives back the locator of its row.
    pub(super) fn returns(&self, dialect: &dyn Dialect) -> bool {
        dialect.has_returning() && !self.no_returning
    }

    /// Without `returning`: a query for the locator of the row that a change has
    /// just written, right after it. `None` if there is no telling which it is.
    pub(super) fn find_written(&self, change: &Change, dialect: &dyn Dialect) -> Option<String> {
        let set = match change {
            Change::Insert { values } => values,
            Change::Update { set, .. } => set,
            Change::Delete { .. } => return None,
        };
        let conditions = self.locator.columns().iter().map(|column| {
            let name = self.column(column, dialect);
            let is_numbered = self.numbered.as_ref() == Some(column);
            let old = change.locator().iter().find(|(old, _)| old == column);
            let new = set.iter().find(|(new, _)| new == column);
            let literal = match (new, old) {
                (Some((_, value)), _) => match value {
                    NewValue::Text(text) => Some(dialect.literal(self.type_name(column), text)),
                    NewValue::Stored(value) => Some(self.literal(column, value, dialect)),
                    NewValue::Null | NewValue::Default => None,
                },
                (None, Some((_, value))) => value
                    .as_ref()
                    .map(|value| self.literal(column, value, dialect)),
                (None, None) => None,
            };
            let is_insert = matches!(change, Change::Insert { .. });
            match literal {
                Some(literal) => Some(match is_numbered && is_insert {
                    true => format!("{name} = {}", dialect.numbered(Some(&literal))),
                    false => format!("{name} = {literal}"),
                }),
                None if is_numbered && is_insert => {
                    Some(format!("{name} = {}", dialect.numbered(None)))
                }
                None => None,
            }
        });
        let conditions = conditions.collect::<Option<Vec<_>>>()?;
        let columns = self.locator.columns().iter();
        let columns: Vec<_> = columns.map(|name| self.column(name, dialect)).collect();
        Some(format!(
            "select {}\nfrom {}\nwhere {}",
            columns.join(", "),
            self.table(dialect),
            conditions.join(" and ")
        ))
    }

    /// Every change [`save`](super::save) would run, for the user to read.
    pub fn script(&self, changes: &[Change], dialect: &dyn Dialect) -> String {
        let statements = changes.iter().map(|change| self.statement(change, dialect));
        statements
            .map(|sql| sql + ";\n")
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Reads one row again, as `expressions` show it.
    pub(super) fn read_row(
        &self,
        expressions: &[String],
        row: &[(String, Option<Stored>)],
        dialect: &dyn Dialect,
    ) -> String {
        format!(
            "select {}\nfrom {}\nwhere {}",
            expressions.join(", "),
            self.table(dialect),
            self.locate(row, dialect)
        )
    }
}

/// A value to write.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NewValue {
    /// As the user typed it. The column decides what it is.
    Text(String),
    /// As it was read, to be written as exactly the same.
    Stored(Stored),
    Null,
    /// What the table gives the column by itself.
    Default,
}

impl NewValue {
    /// The text, if there is any.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Stored(value) => Some(&value.text),
            Self::Null | Self::Default => None,
        }
    }
}

impl From<Option<&str>> for NewValue {
    fn from(value: Option<&str>) -> Self {
        value.map_or(Self::Null, |text| Self::Text(text.to_owned()))
    }
}

/// Columns with the values that were read from the server.
pub type Known = Vec<(String, Option<Stored>)>;

/// A change to one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Columns that aren't named get their default.
    Insert {
        values: Vec<(String, NewValue)>,
    },
    Update {
        /// The columns of the [`Locator`].
        row: Known,
        /// Values that must still be the same.
        compared: Known,
        set: Vec<(String, NewValue)>,
    },
    Delete {
        row: Known,
        compared: Known,
    },
}

impl Change {
    pub(super) fn locator(&self) -> &[(String, Option<Stored>)] {
        match self {
            Self::Insert { .. } => &[],
            Self::Update { row, .. } | Self::Delete { row, .. } => row,
        }
    }

    pub(super) fn compared(&self) -> &[(String, Option<Stored>)] {
        match self {
            Self::Insert { .. } => &[],
            Self::Update { compared, .. } | Self::Delete { compared, .. } => compared,
        }
    }
}

/// Whether a query surely reads `table` only once. If it might join the table
/// with itself, values from two different rows can stand side by side, and
/// nobody could tell which of them to change.
pub fn reads_table_once(query: &str, table: &str, dialect: &dyn Dialect) -> bool {
    // The server runs what such a comment says.
    let is_run = |text: &str| text.starts_with("/*!") || text.starts_with("/*M!");
    let mut comments = tokens(query, dialect.lex_rules());
    if comments.any(|token| is_run(&query[token.range])) {
        return false;
    }
    let words: Vec<_> = tokens(query, dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| (token.kind, &query[token.range]))
        .collect();
    let mut names = 0;
    for (ix, (kind, text)) in words.iter().enumerate() {
        let qualifies = words.get(ix + 1).is_some_and(|(_, next)| *next == ".");
        let is_name = match kind {
            TokenKind::Word => {
                if text.eq_ignore_ascii_case("with") {
                    return false;
                }
                text.eq_ignore_ascii_case(table)
            }
            TokenKind::QuotedIdentifier => {
                // Any other way of writing a name is too much to understand.
                let quotes = text.chars().next().zip(text.chars().last());
                match quotes {
                    Some(('"', '"')) if text.len() > 1 => {
                        text[1..text.len() - 1].replace("\"\"", "\"") == table
                    }
                    Some(('`', '`')) if text.len() > 1 => {
                        text[1..text.len() - 1].replace("``", "`") == table
                    }
                    _ => return false,
                }
            }
            _ => false,
        };
        names += usize::from(is_name && !qualifies);
    }
    names == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog::Column, postgres::PostgresDialect};

    fn details() -> TableDetails {
        let column = |name: &str, type_name: &str| Column {
            name: name.into(),
            type_name: type_name.into(),
            category: PostgresDialect.type_category(type_name),
            ..Column::default()
        };
        TableDetails {
            name: ObjectName::new("s", "it\"em"),
            relation: Relation {
                name: "it\"em".into(),
                columns: vec![
                    column("Id", "integer"),
                    column("name", "character varying(10)"),
                    column("doc", "json"),
                    column("seen", "date"),
                ],
                ..Relation::default()
            },
            keys: vec![vec!["Id".into()], vec!["name".into(), "seen".into()]],
            may_insert: true,
            ..TableDetails::default()
        }
    }

    fn find(details: &TableDetails, shown: &[&str], address: bool) -> Result<EditTarget, String> {
        EditTarget::find(details, shown, address, &PostgresDialect)
    }

    #[test]
    fn picks_the_first_key_that_is_shown() {
        let key = |shown: &[&str]| find(&details(), shown, false).map(|target| target.locator);
        let keys = |names: &[&str]| Locator::Key(names.iter().map(|n| (*n).into()).collect());
        assert_eq!(key(&["name", "Id"]), Ok(keys(&["Id"])));
        assert_eq!(key(&["seen", "name"]), Ok(keys(&["name", "seen"])));
        assert!(
            key(&["name"])
                .unwrap_err()
                .ends_with("the key of it\"em: Id.")
        );
    }

    #[test]
    fn says_why_not() {
        let mut details = details();
        details.keys.clear();
        assert!(
            find(&details, &["Id"], false)
                .unwrap_err()
                .contains("no primary key")
        );
        let address = find(&details, &["Id"], true).unwrap().locator;
        assert_eq!(
            address,
            Locator::Address(vec!["tableoid".into(), "ctid".into()])
        );
        details.relation.kind = RelationKind::View;
        assert!(
            find(&details, &["Id"], true)
                .unwrap_err()
                .contains("is a view")
        );
        details.relation.kind = RelationKind::Table;
        details.may_insert = false;
        assert!(
            find(&details, &["Id"], true)
                .unwrap_err()
                .contains("permission")
        );
    }

    fn known(values: &[(&str, Option<&str>)]) -> Known {
        let values = values.iter();
        values
            .map(|(name, value)| ((*name).into(), value.map(Stored::from)))
            .collect()
    }

    #[test]
    fn statements() {
        let target = find(&details(), &["Id"], false).unwrap();
        let sql = |change| target.statement(&change, &PostgresDialect);
        assert_eq!(
            sql(Change::Insert {
                values: vec![
                    ("name".into(), NewValue::Text("it's".into())),
                    ("doc".into(), NewValue::Null),
                    ("seen".into(), NewValue::Default),
                ],
            }),
            "insert into \"s\".\"it\"\"em\" (\"name\", \"doc\", \"seen\")\n\
             values ('it''s', null, default)\nreturning \"Id\""
        );
        assert_eq!(
            sql(Change::Insert { values: Vec::new() }),
            "insert into \"s\".\"it\"\"em\" default values\nreturning \"Id\""
        );
        assert_eq!(
            sql(Change::Update {
                row: known(&[("Id", Some("7"))]),
                compared: known(&[("Id", Some("7")), ("doc", Some("{}")), ("seen", None)]),
                set: vec![("doc".into(), NewValue::Text("[1]".into()))],
            }),
            "update \"s\".\"it\"\"em\"\nset \"doc\" = '[1]'\nwhere \"Id\" = 7 \
             and pg_catalog.format('%s', \"doc\") = '{}' and \"seen\" is null\nreturning \"Id\""
        );
    }

    #[test]
    fn rows_without_a_key_are_found_by_address_and_every_value() {
        let mut details = details();
        details.keys.clear();
        let target = find(&details, &[], true).unwrap();
        let change = Change::Delete {
            row: known(&[("tableoid", Some("12")), ("ctid", Some("(0,1)"))]),
            compared: known(&[("Id", Some("7"))]),
        };
        assert_eq!(
            target.statement(&change, &PostgresDialect),
            "delete from \"s\".\"it\"\"em\"\n\
             where tableoid = '12' and ctid = '(0,1)' and \"Id\" = 7"
        );
    }

    #[test]
    fn notices_tables_read_twice() {
        let once = |sql| reads_table_once(sql, "item", &PostgresDialect);
        assert!(once("select item.id, i.name from s.item where item.id > 1"));
        assert!(once(
            "select * from \"item\" i join kind on i.kind = kind.id"
        ));
        assert!(!once(
            "select a.id, b.name from item a join item b on a.id = b.up"
        ));
        assert!(!once("select a.id, b.name from item a, s.\"item\" b"));
        assert!(!once(
            "with x as (select * from item) select a.id, b.name from x a, x b"
        ));
        assert!(!once("select * from U&\"item\""));
        assert!(!once("select * from v"));
    }
}
