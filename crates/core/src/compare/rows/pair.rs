//! Which columns of two tables belong together, and which find a row.

use serde::{Deserialize, Serialize};

use crate::{
    Dialect,
    catalog::{Column, Generated, ObjectName},
    compare::{
        dialect::RowDialect,
        value::{Meaning, Shape},
    },
    data::TableDetails,
    transfer::JobError,
};

/// Two tables to compare. `now` is the one that can be changed, `wanted` the
/// one that says how it should be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePair {
    pub now: ObjectName,
    pub wanted: ObjectName,
    /// The columns of `now` that find a row. Empty for the primary key or, if
    /// there is none, another unique one.
    #[serde(default)]
    pub key: Vec<String>,
    /// The names in `now` and in `wanted`. Empty for all with the same name.
    #[serde(default)]
    pub columns: Vec<(String, String)>,
    /// Columns of `now` that don't count.
    #[serde(default)]
    pub without: Vec<String>,
}

/// One column on both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedColumn {
    pub now: String,
    pub wanted: String,
    pub now_shape: Shape,
    pub wanted_shape: Shape,
    pub now_type: String,
    pub meaning: Meaning,
    pub is_key: bool,
    pub nullable: bool,
    /// The server fills it in by itself unless it is told not to.
    pub is_identity: bool,
}

/// A pair with everything that is known about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Paired {
    pub now: ObjectName,
    pub wanted: ObjectName,
    /// Those of the key first.
    pub columns: Vec<PairedColumn>,
    pub keys: usize,
    /// What isn't compared, and why.
    pub notes: Vec<String>,
}

impl TablePair {
    pub fn new(now: ObjectName, wanted: ObjectName) -> Self {
        Self {
            now,
            wanted,
            key: Vec::new(),
            columns: Vec::new(),
            without: Vec::new(),
        }
    }

    /// Tables with the same names, for two lists of them.
    pub fn by_name(now: &[ObjectName], wanted: &[ObjectName]) -> Vec<Self> {
        let pairs = now.iter().filter_map(|table| {
            let other = find(wanted, |other| &other.name, &table.name)?;
            Some(Self::new(table.clone(), other.clone()))
        });
        pairs.collect()
    }

    /// Finds the columns of both tables. The error says what is missing.
    pub fn resolve(
        &self,
        now: (&TableDetails, &dyn Dialect),
        wanted: (&TableDetails, &dyn Dialect),
    ) -> Result<Paired, JobError> {
        let table = &self.now;
        let (now_rows, wanted_rows) = (rows(now.1)?, rows(wanted.1)?);
        let (now, wanted) = (now.0, wanted.0);
        let (old, new) = (&now.relation.columns, &wanted.relation.columns);
        let mut notes = Vec::new();
        let mut pairs: Vec<(&Column, &Column)> = Vec::new();
        if self.columns.is_empty() {
            for column in old {
                match find(new, |other| &other.name, &column.name) {
                    _ if self.without.contains(&column.name) => {}
                    Some(other) => pairs.push((column, other)),
                    None => notes.push(format!("The other side has no column {}.", column.name)),
                }
            }
            let is_paired = |column: &&Column| pairs.iter().any(|(_, new)| new.name == column.name);
            let left_out = |name: &str| self.without.iter().any(|w| w.eq_ignore_ascii_case(name));
            let missing: Vec<_> = new.iter().filter(|c| !is_paired(c)).collect();
            for column in missing.into_iter().filter(|column| !left_out(&column.name)) {
                notes.push(format!("{} is only on the other side.", column.name));
            }
        } else {
            for (a, b) in &self.columns {
                let missing = |name: &str, table: &ObjectName| {
                    JobError::invalid(format!("{table} has no column {name}."))
                };
                let a = now.relation.column(a).ok_or_else(|| missing(a, table))?;
                let b = wanted.relation.column(b);
                let b = b.ok_or_else(|| missing(&self.columns[pairs.len()].1, &self.wanted))?;
                pairs.push((a, b));
            }
        }
        let mut columns = Vec::new();
        for (a, b) in pairs {
            // The server works these out from the others.
            if matches!(a.generated, Generated::Stored(_) | Generated::Virtual(_)) {
                notes.push(format!("{} is computed and not compared.", a.name));
                continue;
            }
            let now_shape = now_rows.column_shape(&now.relation, a);
            let wanted_shape = wanted_rows.column_shape(&wanted.relation, b);
            let Some(meaning) = now_shape.meaning(&wanted_shape) else {
                notes.push(format!(
                    "{} is not compared, since {} and {} have nothing in common.",
                    a.name, a.type_name, b.type_name
                ));
                continue;
            };
            if let (Shape::Moment { zone: a_zone, .. }, Shape::Moment { zone: b_zone, .. }) =
                (&now_shape, &wanted_shape)
                && a_zone != b_zone
            {
                notes.push(format!(
                    "Only one side of {} has a time zone. The other is taken for UTC.",
                    a.name
                ));
            }
            columns.push(PairedColumn {
                now: a.name.clone(),
                wanted: b.name.clone(),
                now_shape,
                wanted_shape,
                now_type: a.type_name.clone(),
                meaning,
                is_key: false,
                nullable: a.nullable || b.nullable,
                is_identity: a.generated == Generated::IdentityAlways,
            });
        }
        let key = self.key(now, wanted, &columns)?;
        let keys = key.len();
        // In the order of the key, so that an index helps.
        for (place, name) in key.iter().enumerate() {
            let at = columns.iter().position(|column| column.now == *name);
            let mut column = columns.remove(at.unwrap_or_default());
            column.is_key = true;
            columns.insert(place, column);
        }
        Ok(Paired {
            now: self.now.clone(),
            wanted: self.wanted.clone(),
            columns,
            keys,
            notes,
        })
    }

    fn key(
        &self,
        now: &TableDetails,
        wanted: &TableDetails,
        columns: &[PairedColumn],
    ) -> Result<Vec<String>, JobError> {
        let table = &self.now;
        let usable = |name: &String| {
            let column = columns.iter().find(|column| column.now == *name);
            column.is_some_and(|c| c.now_shape.has_order() && c.wanted_shape.has_order())
        };
        if !self.key.is_empty() {
            return match self.key.iter().find(|name| !usable(name)) {
                Some(name) => Err(JobError::invalid(format!(
                    "Rows of {table} can't be found by {name}, as it can't be compared or sorted."
                ))),
                None => Ok(self.key.clone()),
            };
        }
        let other = |name: &String| {
            let column = columns.iter().find(|column| column.now == *name);
            column.map(|column| column.wanted.clone())
        };
        let on_both = |key: &&Vec<String>| {
            let mut there: Vec<_> = key.iter().filter_map(other).collect();
            there.sort();
            let is_same = |key: &Vec<String>| {
                let mut key = key.clone();
                key.sort();
                key == there
            };
            wanted.keys.iter().any(is_same)
        };
        let mut fine = now.keys.iter().filter(|key| key.iter().all(usable));
        let found = fine.clone().find(on_both).or_else(|| fine.next());
        // SQLite allows NULL in most primary keys, so they aren't among those
        // that surely find a row. Two rows that are the same there are noticed
        // while reading.
        let primary = now.relation.primary_key().map(|key| &key.columns);
        let primary = primary.filter(|key| !key.is_empty() && key.iter().all(usable));
        found.or(primary).cloned().ok_or_else(|| {
            JobError::invalid(format!(
                "{table} has no key that both sides share. Choose the columns that find a row."
            ))
        })
    }
}

pub(in crate::compare) fn rows(dialect: &dyn Dialect) -> Result<&'static dyn RowDialect, JobError> {
    let missing = || JobError::invalid("Rows of this kind of database can't be compared.");
    dialect.rows().ok_or_else(missing)
}

/// The one with this name or, if it is the only one, with this name in upper
/// or lower case.
fn find<'a, T>(all: &'a [T], name: impl Fn(&T) -> &str, wanted: &str) -> Option<&'a T> {
    if let Some(found) = all.iter().find(|one| name(one) == wanted) {
        return Some(found);
    }
    let mut similar = all
        .iter()
        .filter(|one| name(one).to_lowercase() == wanted.to_lowercase());
    similar.next().filter(|_| similar.next().is_none())
}

impl TablePair {
    /// For the rows of a copy, whose columns are all known.
    pub(in crate::compare) fn of_copy(&self, table: &crate::compare::PlannedTable) -> Paired {
        let mut columns: Vec<_> = table
            .columns
            .iter()
            .filter(|column| column.is_copied)
            .map(|column| PairedColumn {
                now: column.to.clone(),
                wanted: column.from.clone(),
                now_shape: column.to_shape.clone(),
                wanted_shape: column.from_shape.clone(),
                now_type: column.to_type.clone(),
                meaning: column
                    .to_shape
                    .meaning(&column.from_shape)
                    .unwrap_or(Meaning::Raw),
                is_key: self.key.contains(&column.to),
                nullable: !self.key.contains(&column.to),
                is_identity: false,
            })
            .collect();
        let place = |column: &PairedColumn| {
            let place = self.key.iter().position(|name| *name == column.now);
            place.unwrap_or(self.key.len())
        };
        columns.sort_by_key(place);
        Paired {
            now: self.now.clone(),
            wanted: self.wanted.clone(),
            columns,
            keys: self.key.len(),
            notes: Vec::new(),
        }
    }
}

impl Paired {
    pub fn key(&self) -> &[PairedColumn] {
        &self.columns[..self.keys]
    }

    /// The most bytes that a value of the key takes up, as far as that is
    /// known.
    pub(super) fn key_bytes(&self) -> u64 {
        let size = |shape: &Shape| match shape {
            Shape::Text { chars, bytes, .. } => {
                bytes.or(chars.map(|chars| chars * 4)).unwrap_or(u64::MAX)
            }
            Shape::Bytes { max, .. } => max.unwrap_or(u64::MAX),
            Shape::Own { .. } => 1024,
            Shape::Loose { .. } => u64::MAX,
            _ => 64,
        };
        let sizes = self
            .key()
            .iter()
            .map(|c| size(&c.now_shape).max(size(&c.wanted_shape)));
        sizes.max().unwrap_or(0)
    }
}
