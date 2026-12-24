use std::time::Duration;

use crate::{Row, TypeCategory, catalog::ObjectName};

/// Looking for a value in every table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueSearch {
    pub text: String,
    pub kind: MatchKind,
    pub case_sensitive: bool,
    pub types: Vec<SearchType>,
    /// Rows to return from each table.
    pub rows_per_table: usize,
    /// Tables that take longer are given up on.
    pub time_per_table: Duration,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MatchKind {
    #[default]
    Contains,
    Equals,
    StartsWith,
    /// A regular expression, as the server understands it.
    Pattern,
}

impl MatchKind {
    pub const ALL: [Self; 4] = [
        Self::Contains,
        Self::Equals,
        Self::StartsWith,
        Self::Pattern,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Contains => "Contains",
            Self::Equals => "Equals",
            Self::StartsWith => "Starts with",
            Self::Pattern => "Matches pattern",
        }
    }
}

/// Which columns to look into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchType {
    Text,
    Number,
    DateTime,
    Uuid,
    Json,
    /// Arrays, enums, addresses, and whatever else can be shown as text.
    Other,
}

impl SearchType {
    pub const ALL: [Self; 6] = [
        Self::Text,
        Self::Number,
        Self::DateTime,
        Self::Uuid,
        Self::Json,
        Self::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Numbers",
            Self::DateTime => "Dates and times",
            Self::Uuid => "UUIDs",
            Self::Json => "JSON",
            Self::Other => "Others",
        }
    }

    /// `None` for what can't be searched, such as pictures.
    pub fn of(category: TypeCategory) -> Option<Self> {
        Some(match category {
            TypeCategory::Text => Self::Text,
            TypeCategory::Number => Self::Number,
            TypeCategory::DateTime | TypeCategory::Interval => Self::DateTime,
            TypeCategory::Uuid => Self::Uuid,
            TypeCategory::Json | TypeCategory::Xml => Self::Json,
            TypeCategory::Binary | TypeCategory::Geometry => return None,
            _ => Self::Other,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchTable {
    pub name: ObjectName,
    /// The server's guess.
    pub rows: Option<f64>,
    pub bytes: Option<f64>,
    /// Those we may read.
    pub columns: Vec<SearchColumn>,
    /// The columns that tell rows apart. Empty if there are none.
    pub key: Vec<String>,
    /// It has columns we may not read, or none that we may.
    pub is_restricted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchColumn {
    pub name: String,
    pub type_name: String,
    pub category: TypeCategory,
}

/// The query for one table, and how to read its rows: first the values that
/// identify the row, then one for each searched column, which is NULL if that
/// one doesn't match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSearch {
    pub sql: String,
    /// Each as it has to be written in SQL.
    pub key: Vec<String>,
    /// The type of each, if a value has to be written differently for some.
    pub key_types: Vec<String>,
    pub columns: Vec<String>,
    /// Finds all rows that match, for a table where nothing tells them apart.
    pub any: Option<String>,
}

/// A row that has the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub table: ObjectName,
    /// How to write what identifies the row, and its value.
    pub key: Vec<(String, String)>,
    pub key_types: Vec<String>,
    /// Finds this row among others, if there is no key.
    pub any: Option<String>,
    /// The columns that match, with the start of what is in them.
    pub matches: Vec<(String, String)>,
}

impl TableSearch {
    pub fn hit(&self, table: &ObjectName, row: Row<'_>) -> SearchHit {
        let key = self.key.iter().enumerate();
        let key = key.map(|(ix, name)| (name.clone(), row.text(ix).to_owned()));
        let columns = self.columns.iter().enumerate();
        let matches = columns.filter_map(|(ix, name)| {
            Some((name.clone(), row.get(self.key.len() + ix)?.to_owned()))
        });
        SearchHit {
            table: table.clone(),
            key: key.collect(),
            key_types: self.key_types.clone(),
            any: self.any.clone(),
            matches: matches.collect(),
        }
    }
}

impl SearchHit {
    /// The condition that finds this row again.
    pub fn condition(&self, dialect: &dyn crate::Dialect) -> String {
        if let Some(any) = &self.any {
            return any.clone();
        }
        let parts = self.key.iter().enumerate().map(|(ix, (name, value))| {
            let type_name = self.key_types.get(ix).map_or("", String::as_str);
            format!("{name} = {}", dialect.literal(type_name, value))
        });
        parts.collect::<Vec<_>>().join(" and ")
    }
}
