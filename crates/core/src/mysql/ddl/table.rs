//! Turns one table into another, with as few statements as the server lets it.
//!
//! What a clause costs was measured on MySQL 8.4 and MariaDB 11.8 with
//! `ALGORITHM` and `LOCK`; `tests/mysql/alter.rs` checks that nothing is
//! promised that the server doesn't keep.

use std::collections::HashSet;

use super::{
    VERSIONED, column, constraint_name, is_inline, key, literal, parts, period,
    project::{Names, row_columns},
    quoted,
};
use crate::{Dialect as _, catalog::*, ddl::Warning, mysql::dialect::MySqlDialect};

/// What a part of `ALTER TABLE` means for the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// All rows are written again.
    pub copies: bool,
    /// Nobody can change rows meanwhile.
    pub blocks: bool,
}

const FREE: Cost = Cost {
    copies: false,
    blocks: false,
};
const REBUILD: Cost = Cost {
    copies: true,
    blocks: false,
};
const BLOCK: Cost = Cost {
    copies: false,
    blocks: true,
};
const BOTH: Cost = Cost {
    copies: true,
    blocks: true,
};

/// Where a clause stands within its statement, so that each finds what it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    DropKey,
    DropCheck,
    DropIndex,
    DropColumn,
    Column,
    Index,
    Check,
    Key,
    Table,
}

#[derive(Debug, Clone)]
pub struct Clause {
    rank: Rank,
    pub sql: String,
    pub cost: Cost,
    pub warnings: Vec<Warning>,
}

impl Clause {
    fn new(rank: Rank, sql: String, cost: Cost) -> Self {
        Self {
            rank,
            sql,
            cost,
            warnings: Vec::new(),
        }
    }

    fn warn(mut self, warning: Warning) -> Self {
        self.warnings.push(warning);
        self
    }
}

/// The statements for one table, each a list of clauses.
#[derive(Debug, Default)]
pub struct Changes {
    /// Before any table changes.
    pub first: Vec<Clause>,
    /// Renames of columns that can't stand together with the rest.
    pub renames: Vec<Clause>,
    pub main: Vec<Clause>,
    /// Stands behind the others without a comma.
    pub partitions: Option<Clause>,
    /// Can't stand together with anything.
    pub partitions_alone: Option<Clause>,
    /// After all tables have changed.
    pub last: Vec<Clause>,
    /// The server has to open the table anew first.
    pub reopens: bool,
    /// The table gets its new name along with `main`.
    pub renamed_from: Option<ObjectName>,
}

/// What others have to know about a table before anything is written.
#[derive(Debug, Default, Clone)]
pub struct Touched {
    /// It is new, or anything about it changes.
    pub any: bool,
    /// Columns with another type, which no foreign key may hold on to.
    pub retyped: HashSet<String>,
}

pub struct Pair<'a> {
    pub names: &'a Names,
    /// As it was called, for the names of its columns.
    pub was: ObjectName,
    /// The old state under the new names, as the server has it then.
    pub old: &'a Relation,
    /// As the server had it.
    pub raw: &'a Relation,
    pub new: &'a Relation,
    pub is_maria: bool,
    /// Copying doesn't stop others from changing rows.
    pub copies_online: bool,
    pub comments: bool,
}

/// The primary key is a constraint and an index. Only the constraint is sure
/// to be up to date.
pub fn settled(table: &Relation) -> Relation {
    let mut table = table.clone();
    if table.kind == RelationKind::View {
        return table;
    }
    let same = |index: &Index, key: &Constraint| {
        let columns: Vec<_> = index.columns.iter().flatten().collect();
        columns == key.columns.iter().collect::<Vec<_>>()
    };
    match table.primary_key().cloned() {
        None => table.indexes.retain(|index| !index.primary),
        Some(key) => {
            let known = table.indexes.iter().position(|index| index.primary);
            if known.is_none_or(|ix| !same(&table.indexes[ix], &key)) {
                table.indexes.retain(|index| !index.primary);
                table.indexes.push(Index {
                    name: "PRIMARY".into(),
                    method: "btree".into(),
                    unique: true,
                    primary: true,
                    valid: true,
                    columns: key.columns.iter().cloned().map(Some).collect(),
                    definition: parts::constraint(&key),
                    ..Index::default()
                });
            }
        }
    }
    table
}

fn is_same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn find<'a>(table: &'a Relation, name: &str) -> Option<&'a Column> {
    let mut columns = table.columns.iter();
    columns.find(|column| is_same_name(&column.name, name))
}

fn option<'a>(table: &'a Relation, name: &str) -> Option<&'a str> {
    let mut options = table.options.iter();
    options.find_map(|option| option.strip_prefix(name)?.strip_prefix('='))
}

/// The words before the parentheses or the first space, and the numbers in
/// the parentheses.
fn numbers(type_name: &str) -> (&str, Vec<u64>) {
    let end = type_name.find(['(', ' ']).unwrap_or(type_name.len());
    let (base, rest) = type_name.split_at(end);
    let inside = rest.strip_prefix('(').and_then(|r| r.split_once(')'));
    let inside = inside.map_or("", |(inside, _)| inside);
    let numbers = inside.split(',').filter_map(|n| n.trim().parse().ok());
    (base, numbers.collect())
}

fn is_text(type_name: &str) -> bool {
    let (base, _) = numbers(type_name);
    matches!(
        base,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
    )
}

/// The digits a type keeps behind the point, or of a second. A date has less
/// than none.
fn digits(type_name: &str) -> Option<i64> {
    let (base, numbers) = numbers(type_name);
    let number = |ix: usize| numbers.get(ix).map_or(0, |number| *number as i64);
    Some(match base {
        "decimal" => number(1),
        "float" | "double" => i64::MAX,
        "datetime" | "timestamp" | "time" => number(0),
        "date" => -1,
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => 0,
        _ => return None,
    })
}

/// The labels of an enum or set.
fn labels(type_name: &str) -> Option<(&str, Vec<&str>)> {
    let (base, _) = numbers(type_name);
    if !matches!(base, "enum" | "set") {
        return None;
    }
    let tokens = crate::dialect::tokens(type_name, crate::mysql::dialect::MySqlDialect.lex_rules());
    let labels = tokens
        .filter(|token| token.kind == crate::dialect::TokenKind::String)
        .map(|token| &type_name[token.range])
        .collect();
    Some((base, labels))
}

/// Whether every value of one type is also one of the other.
fn widens(old: &str, new: &str) -> bool {
    let (a, b) = (numbers(old), numbers(new));
    let ints = ["tinyint", "smallint", "mediumint", "int", "bigint"];
    let place = |base: &str| ints.iter().position(|int| *int == base);
    let texts = ["tinytext", "text", "mediumtext", "longtext"];
    let text = |base: &str| texts.iter().position(|text| *text == base);
    let unsigned = |name: &str| name.contains(" unsigned");
    if let (Some(x), Some(y)) = (place(a.0), place(b.0)) {
        return match (unsigned(old), unsigned(new)) {
            (true, false) => y > x,
            (false, true) => false,
            _ => y >= x,
        };
    }
    if let (Some(x), Some(y)) = (labels(old), labels(new)) {
        return x.0 == y.0 && y.1.starts_with(&x.1);
    }
    match (a.0, b.0) {
        ("varchar" | "char", "varchar") | ("varbinary" | "binary", "varbinary") => a.1 <= b.1,
        ("char", "char") => a.1 <= b.1,
        (_, "text" | "mediumtext" | "longtext") if text(a.0) <= text(b.0) => is_text(old),
        ("decimal", "decimal") => {
            let whole = |n: &[u64]| n.first().zip(n.get(1)).map(|(all, behind)| all - behind);
            whole(&a.1) <= whole(&b.1) && a.1.get(1) <= b.1.get(1)
        }
        ("datetime" | "timestamp" | "time", _) if a.0 == b.0 => true,
        ("date", "datetime") => true,
        _ => false,
    }
}

/// How many bytes a character takes at most, as far as it is known.
fn bytes_each(collation: &str) -> Option<u64> {
    match collation.split('_').next().unwrap_or_default() {
        "utf8mb4" | "uca1400" => Some(4),
        "utf8mb3" | "utf8" => Some(3),
        "latin1" | "ascii" | "binary" => Some(1),
        _ => None,
    }
}

/// The places that can stay so that as few as possible have to move.
pub fn longest_run(places: &[usize]) -> HashSet<usize> {
    // The best length of a run that ends here, and what comes before.
    let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(places.len());
    for (ix, place) in places.iter().enumerate() {
        let before = (0..ix)
            .filter(|before| places[*before] < *place)
            .max_by_key(|before| best[*before].0);
        best.push((before.map_or(0, |before| best[before].0) + 1, before));
    }
    let mut at = (0..places.len()).max_by_key(|ix| best[*ix].0);
    let mut run = HashSet::new();
    while let Some(ix) = at {
        run.insert(places[ix]);
        at = best[ix].1;
    }
    run
}

/// What is left of an index without its name.
fn body(table: &Relation, index: &Index, comments: bool) -> (String, bool) {
    let nameless = Index {
        name: String::new(),
        ..index.clone()
    };
    let mut sql = key(table, &nameless, comments);
    for word in [" INVISIBLE", " IGNORED"] {
        if !index.valid {
            sql = sql.replacen(word, "", 1);
        }
    }
    (sql, index.valid)
}

impl Pair<'_> {
    fn is_innodb(&self) -> bool {
        [self.old, self.new].iter().all(|table| {
            option(table, "engine").is_none_or(|name| name.eq_ignore_ascii_case("innodb"))
        })
    }

    /// Copying the table, whoever is allowed to write meanwhile.
    fn copy(&self) -> Cost {
        // MariaDB can't follow what a foreign key does to the rows.
        let mut keys = self.old.foreign_keys.iter().chain(&self.new.foreign_keys);
        let is_followed = keys.all(|key| {
            let sql = parts::foreign_key(key);
            !["CASCADE", "SET NULL", "SET DEFAULT"]
                .iter()
                .any(|action| sql.ends_with(action) || sql.contains(&format!("{action} ON")))
        });
        match self.copies_online && is_followed {
            true => REBUILD,
            false => BOTH,
        }
    }

    /// Of a change that InnoDB can do without copying anything.
    fn cheap(&self, cost: Cost) -> Cost {
        match self.is_innodb() {
            true => cost,
            false => self.copy(),
        }
    }

    /// The name a column had.
    fn raw_name(&self, new: &str) -> String {
        let mut columns = self.raw.columns.iter();
        let found = columns.find(|column| self.names.column(&self.was, &column.name) == new);
        found.map_or_else(|| new.to_owned(), |column| column.name.clone())
    }

    /// Old names of columns with another one now.
    fn renamed(&self) -> Vec<(String, String)> {
        let columns = self.raw.columns.iter();
        columns
            .map(|column| {
                let new = self.names.column(&self.was, &column.name);
                (column.name.clone(), new)
            })
            .filter(|(old, new)| old != new && find(self.new, new).is_some())
            .collect()
    }

    fn inline_check<'b>(&self, table: &'b Relation, name: &str) -> Option<&'b Constraint> {
        let mut checks = table.constraints.iter();
        checks.find(|check| is_inline(check) && is_same_name(&check.name, name))
    }

    /// A column in words that are the same if the column is.
    fn words(&self, table: &Relation, own: &Column) -> String {
        let mut own = own.clone();
        own.type_name = parts::canonical_type(&own.type_name, self.is_maria);
        if is_text(&own.type_name) && own.collation.is_none() {
            own.collation = option(table, "collate").map(str::to_owned);
        }
        column(&own, self.inline_check(table, &own.name), self.comments)
    }

    fn kind(own: &Column) -> u8 {
        match own.generated {
            Generated::Stored(_) => 1,
            Generated::Virtual(_) => 2,
            _ => 0,
        }
    }

    /// No server turns a column into a virtual one, or back.
    fn has_to_go(&self, name: &str) -> bool {
        match (find(self.old, name), find(self.new, name)) {
            (Some(old), Some(new)) => {
                let (a, b) = (Self::kind(old), Self::kind(new));
                a != b && (a == 2 || b == 2 || self.is_maria)
            }
            _ => false,
        }
    }

    pub fn touched(&self) -> Touched {
        let mut touched = Touched::default();
        for old in &self.old.columns {
            let Some(new) = find(self.new, &old.name) else {
                continue;
            };
            let kind = |table: &Relation, column: &Column| {
                let type_name = parts::canonical_type(&column.type_name, self.is_maria);
                let collation = column.collation.clone();
                let collation = collation.or(option(table, "collate").map(str::to_owned));
                let collation = collation.filter(|_| is_text(&type_name));
                (type_name, collation)
            };
            if kind(self.old, old) != kind(self.new, new) || self.has_to_go(&old.name) {
                touched.retyped.insert(old.name.to_lowercase());
            }
        }
        let bare = |table: &Relation| {
            let columns: Vec<_> = table.columns.iter().map(|c| self.words(table, c)).collect();
            let keys: Vec<_> = table
                .indexes
                .iter()
                .map(|index| (index.name.clone(), body(table, index, self.comments)))
                .collect();
            let checks: Vec<_> = table
                .constraints
                .iter()
                .filter(|check| check.kind == ConstraintKind::Check)
                .map(|check| (check.name.clone(), check.definition.clone()))
                .collect();
            (
                columns,
                keys,
                checks,
                table.options.clone(),
                table.partitions.clone(),
            )
        };
        touched.any = !self.renamed().is_empty() || bare(self.old) != bare(self.new);
        touched
    }

    /// `about` knows what else changes, by the new name of a table.
    /// `is_taken` says whether another table gives this name of a constraint
    /// away or wants it.
    pub fn changes(
        &self,
        own_name: &ObjectName,
        about: &dyn Fn(&ObjectName) -> Option<Touched>,
        referring: &[&ForeignKey],
        is_taken: &dyn Fn(&str) -> bool,
    ) -> Changes {
        let mut changes = Changes::default();
        let renamed = self.renamed();

        // A renamed column of a foreign key forbids to copy the table in the
        // same statement.
        let holds = |columns: &[String]| {
            let mut all = renamed.iter();
            all.any(|(_, new)| columns.iter().any(|column| is_same_name(column, new)))
        };
        let in_keys = self.old.foreign_keys.iter().any(|key| holds(&key.columns))
            || referring.iter().any(|key| holds(&key.referenced_columns));
        // MySQL doesn't rename a column in these, but takes them again.
        let touches = |sql: &str| !self.is_maria && self.names.touches(&self.was, sql);
        let raw_checks = self.raw.constraints.iter();
        let mut raw_checks = raw_checks.filter(|check| check.kind == ConstraintKind::Check);
        let raw_texts = self.raw.columns.iter().any(|column| {
            matches!(&column.generated,
                Generated::Stored(sql) | Generated::Virtual(sql) if touches(sql))
                || column
                    .default
                    .as_deref()
                    .is_some_and(|sql| sql.starts_with('(') && touches(sql))
        }) || self.raw.partitions.as_deref().is_some_and(touches);
        let raw_check = raw_checks.any(|check| touches(&check.definition));
        // A new index on a column would mean the one that had its name.
        let is_reused = renamed.iter().any(|(old, _)| {
            find(self.new, old).is_some() && !renamed.iter().any(|(_, new)| new == old)
        });
        let is_split = (in_keys || is_reused) && !raw_texts && !raw_check;
        changes.reopens = self.is_maria && self.renames_what_is_used(&renamed);
        let gives_up_keys = in_keys && !is_split;

        self.keys_of_others(&mut changes, own_name, about, is_taken, gives_up_keys);
        self.checks(&mut changes, is_taken);
        self.columns(&mut changes, is_split);
        self.indexes(&mut changes);
        self.options(&mut changes);
        self.partitions(&mut changes, &renamed);

        for clauses in [&mut changes.first, &mut changes.main, &mut changes.last] {
            clauses.sort_by_key(|clause| clause.rank);
        }
        // Alone, a rename needs no statement of its own.
        if changes.main.is_empty() && changes.partitions.is_none() {
            changes.main.append(&mut changes.renames);
        }
        if self.shifts_virtual_columns(&changes.main) || self.loses_hidden_key() {
            let copy = self.copy();
            for clause in &mut changes.main {
                clause.cost.copies |= copy.copies;
                clause.cost.blocks |= copy.blocks;
            }
        }
        changes
    }

    /// Whether something in the table is about a column with a new name. If a view
    /// has shown such a column, MariaDB can't find it anymore when the table is
    /// changed.
    fn renames_what_is_used(&self, renamed: &[(String, String)]) -> bool {
        let is_used = |sql: &str| self.names.touches(&self.was, sql);
        let is_json = renamed.iter().any(|(old, _)| {
            let column = self.raw.column(old);
            column.is_some_and(|column| column.type_name == "json")
        });
        let in_column = |column: &Column| match &column.generated {
            Generated::Stored(sql) | Generated::Virtual(sql) => is_used(sql),
            _ => column.default.as_deref().is_some_and(is_used),
        };
        let mut checks = self.raw.constraints.iter();
        is_json
            || self.raw.columns.iter().any(in_column)
            || checks.any(|check| check.kind == ConstraintKind::Check && is_used(&check.definition))
    }

    /// Without a primary key, InnoDB sorts the rows by a unique one that has a
    /// value in every row. If that goes, it has to write all of them again.
    fn loses_hidden_key(&self) -> bool {
        let keys = |table: &Relation| -> Vec<String> {
            let fits = |index: &&Index| {
                let mut columns = index.columns.iter();
                let is_whole = !index.keys.iter().any(|key| key.expression.ends_with(')'));
                index.unique
                    && is_whole
                    && columns.all(|name| {
                        let column = name.as_deref().and_then(|name| find(table, name));
                        column.is_some_and(|column| !column.nullable)
                    })
            };
            let all = table.indexes.iter().filter(fits);
            all.map(|index| index.name.to_lowercase()).collect()
        };
        if [self.old, self.new]
            .iter()
            .any(|t| t.primary_key().is_some())
        {
            return false;
        }
        let (old, new) = (keys(self.old), keys(self.new));
        let is_lost = old.iter().any(|name| !new.contains(name));
        is_lost
            && match self.is_maria {
                true => new.is_empty(),
                false => new.iter().all(|name| old.contains(name)),
            }
    }

    /// InnoDB copies the table if a virtual column comes or goes and anything
    /// else happens in the same statement. In MariaDB, it also does if one gets
    /// another place.
    fn shifts_virtual_columns(&self, clauses: &[Clause]) -> bool {
        let place = |table: &Relation, name: &str| {
            let mut columns = table.columns.iter();
            columns.position(|column| is_same_name(&column.name, name))
        };
        if !self.is_maria {
            let is_virtual = |column: &&Column| Self::kind(column) == 2;
            let comes_or_goes = |other: &Relation, column: &Column| {
                find(other, &column.name).is_none() || self.has_to_go(&column.name)
            };
            let gone = self.old.columns.iter().filter(is_virtual);
            let gone = gone.filter(|column| comes_or_goes(self.new, column));
            let added = self.new.columns.iter().filter(is_virtual);
            let added = added.filter(|column| comes_or_goes(self.old, column));
            let added = added.count();
            let count = gone.count() + added;
            let others = clauses.iter().filter(|clause| match clause.rank {
                Rank::DropIndex => clause.sql.starts_with("DROP PRIMARY"),
                Rank::Index => !clause.sql.starts_with("ADD") || clause.cost.copies,
                _ => true,
            });
            // A new one that makes others move over counts as more, too.
            let moves = |column: &Column| {
                let new = place(self.new, &column.name);
                new.is_some() && new != place(self.old, &column.name)
            };
            let mut olds = self.old.columns.iter().filter(is_virtual);
            return count > 0 && (others.count() > count || (added > 0 && olds.any(moves)));
        }
        let is_virtual = |column: &&Column| Self::kind(column) == 2;
        let mut virtuals = self.old.columns.iter().chain(&self.new.columns);
        let shifts = virtuals
            .any(|c| is_virtual(&c) && place(self.old, &c.name) != place(self.new, &c.name));
        let is_simple = clauses.iter().all(|clause| match clause.rank {
            Rank::DropColumn | Rank::DropIndex => true,
            Rank::Column => clause.sql.starts_with("ADD COLUMN"),
            _ => false,
        });
        let mut added = self.new.columns.iter();
        let adds_others = added.any(|c| !is_virtual(&c) && find(self.old, &c.name).is_none());
        shifts && (!is_simple || adds_others)
    }

    fn keys_of_others(
        &self,
        changes: &mut Changes,
        own_name: &ObjectName,
        about: &dyn Fn(&ObjectName) -> Option<Touched>,
        is_taken: &dyn Fn(&str) -> bool,
        gives_up_keys: bool,
    ) {
        let own = about(own_name).unwrap_or_default();
        let is_retyped = |key: &ForeignKey| {
            let target = about(&key.references).unwrap_or_default();
            let any = |columns: &[String], touched: &Touched| {
                columns
                    .iter()
                    .any(|column| touched.retyped.contains(&column.to_lowercase()))
            };
            any(&key.columns, &own) || any(&key.referenced_columns, &target)
        };
        let add = |key: &ForeignKey| {
            let name = constraint_name(&key.name);
            Clause::new(
                Rank::Key,
                format!("ADD {name}{}", parts::foreign_key(key)),
                self.copy(),
            )
            .warn(Warning::MayFail(format!(
                "Fails if there are rows whose {} isn't in {}.",
                key.columns.join(", "),
                key.references
            )))
        };
        let mut dropped = Vec::new();
        for old in &self.old.foreign_keys {
            let new = self
                .new
                .foreign_keys
                .iter()
                .find(|key| key.name == old.name);
            let stays = new.is_some_and(|new| {
                parts::foreign_key(new) == parts::foreign_key(old)
                    && !is_retyped(old)
                    && !gives_up_keys
            });
            if stays {
                continue;
            }
            dropped.push(old.name.clone());
            let drop = Clause::new(
                Rank::DropKey,
                format!("DROP FOREIGN KEY {}", quoted(&old.name)),
                self.cheap(FREE),
            );
            let target_changes =
                old.references != *own_name && about(&old.references).is_none_or(|t| t.any);
            match new.is_some() || target_changes || gives_up_keys || is_taken(&old.name) {
                true => changes.first.push(drop),
                false => changes.main.push(drop),
            }
        }
        for new in &self.new.foreign_keys {
            let is_there = self.old.foreign_keys.iter().any(|old| old.name == new.name);
            if is_there && !dropped.contains(&new.name) {
                continue;
            }
            let waits = dropped.contains(&new.name)
                || about(&new.references).is_none_or(|target| target.any)
                || is_taken(&new.name);
            match waits {
                true => changes.last.push(add(new)),
                false => changes.main.push(add(new)),
            }
        }
    }

    fn checks(&self, changes: &mut Changes, is_taken: &dyn Fn(&str) -> bool) {
        let list = |table: &Relation| -> Vec<Constraint> {
            let checks = table.constraints.iter();
            let checks = checks.filter(|c| c.kind == ConstraintKind::Check && !is_inline(c));
            checks.cloned().collect()
        };
        let (old, new) = (list(self.old), list(self.new));
        let bare = |check: &Constraint| {
            let text = check.definition.trim_end();
            text.strip_suffix(" NOT ENFORCED")
                .unwrap_or(text)
                .to_owned()
        };
        // In the raw text, as the new one has the new names already.
        let is_renamed = |check: &Constraint| {
            let mut raw = self.old.constraints.iter().zip(&self.raw.constraints);
            !self.is_maria
                && raw.any(|(old, raw)| {
                    old.name == check.name && self.names.touches(&self.was, &raw.definition)
                })
        };
        let goes = |check: &Constraint| {
            let table = &self.old.columns;
            let mut gone = table.iter().filter(|column| self.has_to_go(&column.name));
            gone.any(|column| check.definition.contains(&quoted(&column.name)))
        };
        let mut added = Vec::new();
        for check in &new {
            let known = old.iter().find(|other| other.name == check.name);
            if let Some(known) = known.filter(|k| bare(k) == bare(check))
                && !is_renamed(known)
                && !goes(known)
            {
                if known.validated != check.validated {
                    let (word, cost) = match check.validated {
                        true => ("ENFORCED", BOTH),
                        false => ("NOT ENFORCED", self.cheap(FREE)),
                    };
                    let name = quoted(&check.name);
                    let mut clause =
                        Clause::new(Rank::Check, format!("ALTER CHECK {name} {word}"), cost);
                    if check.validated {
                        clause = clause.warn(broken_rule());
                    }
                    added.push(clause);
                }
                continue;
            }
            let name = constraint_name(&check.name);
            let mut clause = Clause::new(
                Rank::Check,
                format!("ADD {name}{}", check.definition),
                self.copy(),
            );
            let same = known.is_some_and(|known| bare(known) == bare(check));
            if check.validated && !same {
                clause = clause.warn(broken_rule());
            }
            added.push(clause);
        }
        for check in &old {
            let same = new.iter().find(|other| other.name == check.name);
            let stays = same.is_some_and(|new| bare(new) == bare(check));
            if stays && !is_renamed(check) && !goes(check) {
                continue;
            }
            let cost = match self.is_maria {
                true => FREE,
                false => self.cheap(FREE),
            };
            let sql = format!("DROP CONSTRAINT {}", quoted(&check.name));
            match same.is_none() && is_taken(&check.name) {
                true => changes.first.push(Clause::new(Rank::DropCheck, sql, cost)),
                false => changes.main.push(Clause::new(Rank::DropCheck, sql, cost)),
            }
        }
        changes.main.append(&mut added);
    }

    fn columns(&self, changes: &mut Changes, is_split: bool) {
        let gone = |name: &str| find(self.new, name).is_none() || self.has_to_go(name);
        for old in self.old.columns.iter().filter(|column| gone(&column.name)) {
            let raw = self.raw_name(&old.name);
            // Under the new name if it was renamed before, be it only to make
            // room.
            let name = match is_split {
                true => old.name.clone(),
                false => raw.clone(),
            };
            if is_split && raw != name && find(self.new, &name).is_none() {
                let sql = format!("RENAME COLUMN {} TO {}", quoted(&raw), quoted(&name));
                changes.renames.push(Clause::new(Rank::Column, sql, FREE));
            }
            let sql = format!("DROP COLUMN {}", quoted(&name));
            let mut clause = Clause::new(Rank::DropColumn, sql, self.cheap(FREE));
            if Self::kind(old) == 0 {
                let text = format!("The values of {raw} are lost.");
                clause = clause.warn(Warning::LosesData(text));
            }
            // The server doesn't look. Every write that sets it off would fail.
            if find(self.new, &old.name).is_none() {
                let column = old.name.to_lowercase();
                for trigger in &self.new.triggers {
                    let names = row_columns(&trigger.definition);
                    if names.iter().any(|(_, name)| *name == column) {
                        clause = clause.warn(Warning::MayFail(format!(
                            "The trigger {} still uses {raw}, so changing rows will fail.",
                            trigger.name
                        )));
                    }
                }
            }
            changes.main.push(clause);
        }

        let kept: Vec<&Column> = self
            .old
            .columns
            .iter()
            .filter(|column| !gone(&column.name))
            .collect();
        let place = |name: &str| kept.iter().position(|old| is_same_name(&old.name, name));
        let places: Vec<usize> = self
            .new
            .columns
            .iter()
            .filter_map(|column| place(&column.name))
            .collect();
        let stays = longest_run(&places);
        // New ones at the end get there by themselves.
        let last_kept =
            self.new.columns.iter().rposition(|column| {
                place(&column.name).is_some_and(|place| stays.contains(&place))
            });
        for (ix, new) in self.new.columns.iter().enumerate() {
            let position = match ix.checked_sub(1) {
                None => " FIRST".to_owned(),
                Some(before) => {
                    format!(" AFTER {}", quoted(&self.new.columns[before].name))
                }
            };
            let check = self.inline_check(self.new, &new.name);
            let words = column(new, check, self.comments);
            let Some(old_place) = place(&new.name) else {
                let at_end = last_kept.is_none_or(|last| ix > last);
                let position = if at_end { "" } else { &position };
                changes.main.push(self.added(new, &words, position));
                continue;
            };
            let old = kept[old_place];
            let raw = self.raw_name(&old.name);
            let is_renamed = raw != new.name;
            let moves = !stays.contains(&old_place);
            // Only the server's own words count here.
            let has_old_name = |raw: &Column| match &raw.generated {
                Generated::Stored(sql) | Generated::Virtual(sql) => {
                    self.names.touches(&self.was, sql)
                }
                _ => {
                    let default = raw.default.as_deref().unwrap_or_default();
                    default.starts_with('(') && self.names.touches(&self.was, default)
                }
            };
            let is_stale = !self.is_maria && self.raw.column(&raw).is_some_and(has_old_name);
            let differs = self.words(self.old, old) != self.words(self.new, new);
            if !differs && !moves && !is_stale {
                if is_renamed {
                    let sql = format!("RENAME COLUMN {} TO {}", quoted(&raw), quoted(&new.name));
                    let clause = Clause::new(Rank::Column, sql, FREE);
                    match is_split {
                        true => changes.renames.push(clause),
                        false => changes.main.push(clause),
                    }
                }
                continue;
            }
            if is_split && is_renamed {
                let sql = format!("RENAME COLUMN {} TO {}", quoted(&raw), quoted(&new.name));
                changes.renames.push(Clause::new(Rank::Column, sql, FREE));
            }
            let position = if moves { &position } else { "" };
            let sql = match is_renamed && !is_split {
                true => format!("CHANGE COLUMN {} {words}{position}", quoted(&raw)),
                false => format!("MODIFY COLUMN {words}{position}"),
            };
            let mut clause = Clause::new(Rank::Column, sql, FREE);
            if moves {
                clause.cost = match self.is_maria {
                    true if Self::kind(new) == 1 => self.copy(),
                    true => self.cheap(FREE),
                    false => self.cheap(REBUILD),
                };
            }
            if differs || is_stale {
                self.judge(&mut clause, old, new, is_stale);
            }
            changes.main.push(clause);
        }

        let versioning = |table: &Relation| table.options.iter().any(|o| o == VERSIONED);
        let (was, is) = (versioning(self.old), versioning(self.new));
        if was && !is {
            let clause = Clause::new(Rank::Column, "DROP SYSTEM VERSIONING".into(), BOTH);
            changes.main.push(clause.warn(Warning::LosesData(
                "The history of the rows is lost.".into(),
            )));
        }
        match (period(self.old), period(self.new)) {
            (None, Some((start, end))) => {
                let sql = format!(
                    "ADD PERIOD FOR SYSTEM_TIME ({}, {})",
                    quoted(start),
                    quoted(end)
                );
                changes
                    .main
                    .push(Clause::new(Rank::Column, sql, self.copy()));
            }
            (Some(_), None) => {
                let sql = "DROP PERIOD FOR SYSTEM_TIME".to_owned();
                changes
                    .main
                    .push(Clause::new(Rank::Column, sql, self.copy()));
            }
            _ => {}
        }
        if is && !was {
            let clause = Clause::new(Rank::Column, "ADD SYSTEM VERSIONING".into(), self.copy());
            changes.main.push(clause);
        }
    }

    fn added(&self, new: &Column, words: &str, position: &str) -> Clause {
        let sql = format!("ADD COLUMN {words}{position}");
        let counts = matches!(
            new.generated,
            Generated::IdentityByDefault | Generated::IdentityAlways
        );
        let cost = match &new.generated {
            _ if counts => BOTH,
            Generated::Stored(_) => self.copy(),
            _ if self.inline_check(self.new, &new.name).is_some() => self.copy(),
            // A value of its own for every row.
            _ if new.default.as_deref().is_some_and(is_computed) => self.copy(),
            _ if self.is_maria && !position.is_empty() => self.cheap(REBUILD),
            _ => self.cheap(FREE),
        };
        let mut clause = Clause::new(Rank::Column, sql, cost);
        if !new.nullable && new.default.is_none() && !counts && Self::kind(new) == 0 {
            let is_time = matches!(
                MySqlDialect.type_category(&new.type_name),
                crate::TypeCategory::DateTime | crate::TypeCategory::Geometry
            );
            clause = clause.warn(match is_time {
                true => Warning::MayFail(format!(
                    "Fails if the table has rows, since {} would be empty in them.",
                    new.name
                )),
                false => Warning::Note(format!(
                    "Rows that are there get 0 or an empty text in {}.",
                    new.name
                )),
            });
        }
        clause
    }

    /// What it takes to change a column.
    fn judge(&self, clause: &mut Clause, old: &Column, new: &Column, is_stale: bool) {
        let mut add = |cost: Cost| {
            clause.cost.copies |= cost.copies;
            clause.cost.blocks |= cost.blocks;
        };
        let expression = |column: &Column| match &column.generated {
            Generated::Stored(sql) | Generated::Virtual(sql) => Some(sql.clone()),
            _ => None,
        };
        let is_computed_now = expression(new).is_some();
        // It works out all values again, whatever changes.
        if self.is_maria && Self::kind(new) == 1 {
            add(self.copy());
        }
        if is_stale || expression(old) != expression(new) {
            let in_index = self.new.indexes.iter().any(|index| {
                let mut columns = index.columns.iter().flatten();
                columns.any(|column| is_same_name(column, &new.name))
            });
            let is_virtual = Self::kind(old) == 2 && Self::kind(new) == 2;
            if !(self.is_maria && is_virtual && !in_index) {
                add(self.copy());
            }
        }
        let counts = |column: &Column| {
            matches!(
                column.generated,
                Generated::IdentityByDefault | Generated::IdentityAlways
            )
        };
        if counts(new) && !counts(old) {
            add(BOTH);
        } else if counts(old) && !counts(new) && !self.is_maria {
            add(self.copy());
        }
        let check = |table: &Relation, name: &str| {
            self.inline_check(table, name).map(|c| c.definition.clone())
        };
        let new_check = check(self.new, &new.name);
        if new_check.is_some() && new_check != check(self.old, &old.name) {
            add(self.copy());
            clause.warnings.push(broken_rule());
        }
        let mut add = |cost: Cost| {
            clause.cost.copies |= cost.copies;
            clause.cost.blocks |= cost.blocks;
        };
        if old.nullable != new.nullable && !is_computed_now {
            add(match self.is_maria && !new.nullable {
                true => self.copy(),
                false => self.cheap(REBUILD),
            });
            if !new.nullable {
                clause.warnings.push(Warning::MayFail(format!(
                    "Fails if {} is empty in any row.",
                    new.name
                )));
            }
        }
        if old.options != new.options {
            let bare = |column: &Column| {
                let mut options = column.options.clone();
                options.retain(|option| option != "INVISIBLE");
                options
            };
            if bare(old) != bare(new) {
                clause.cost = self.copy();
            }
        }
        let canonical = |column: &Column| parts::canonical_type(&column.type_name, self.is_maria);
        let (was, is) = (canonical(old), canonical(new));
        let collation = |table: &Relation, column: &Column| {
            let own = column.collation.clone();
            own.or(option(table, "collate").map(str::to_owned))
                .unwrap_or_default()
        };
        let sets = (collation(self.old, old), collation(self.new, new));
        let other_set = is_text(&is) && is_text(&was) && sets.0 != sets.1;
        if was == is && !other_set {
            return;
        }
        let is_free = !other_set && widens(&was, &is) && {
            let ((a, from), (b, to)) = (numbers(&was), numbers(&is));
            match (a, b) {
                // How long a text is takes one byte or two.
                ("varchar", "varchar") | ("varbinary", "varbinary") => {
                    let each = match a {
                        "varchar" => bytes_each(&sets.1),
                        _ => Some(1),
                    };
                    let is_long = |length: &[u64]| Some(length.first()? * each? > 255);
                    self.is_maria && self.is_innodb()
                        || is_long(&from).is_some() && is_long(&from) == is_long(&to)
                }
                ("enum", "enum") | ("set", "set") => {
                    let count = |name: &str| labels(name).map_or(0, |(_, all)| all.len());
                    let size = |count: usize| match a {
                        "enum" => usize::from(count > 255),
                        _ => count.div_ceil(8),
                    };
                    size(count(&was)) == size(count(&is))
                }
                _ => false,
            }
        };
        let is_label = labels(&is).is_some();
        let cost = match is_free {
            true if is_label => FREE,
            true => self.cheap(FREE),
            false => self.copy(),
        };
        clause.cost.copies |= cost.copies;
        clause.cost.blocks |= cost.blocks;
        if is_computed_now {
            return;
        }
        if let Some((a, b)) = digits(&was).zip(digits(&is))
            && a > b
        {
            clause.warnings.push(Warning::LosesData(match b < 0 {
                true => format!("The times in {} are lost.", new.name),
                false => format!("The values of {} are rounded.", new.name),
            }));
        }
        if !widens(&was, &is) || other_set && !sets.1.starts_with("utf8mb4") {
            clause.warnings.push(Warning::MayFail(format!(
                "Fails if {} has values that don't fit into {}.",
                new.name, new.type_name
            )));
        }
    }

    fn indexes(&self, changes: &mut Changes) {
        let recreated: Vec<&str> = self
            .old
            .columns
            .iter()
            .filter(|column| self.has_to_go(&column.name))
            .map(|column| column.name.as_str())
            .collect();
        let goes = |index: &Index| {
            index
                .columns
                .iter()
                .flatten()
                .any(|column| recreated.iter().any(|gone| is_same_name(gone, column)))
                || recreated.iter().any(|gone| {
                    index.columns.contains(&None) && index.definition.contains(&quoted(gone))
                })
        };
        let describe = |table: &Relation, index: &Index| body(table, index, self.comments);
        let mut free: Vec<&Index> = Vec::new();
        let mut wanted: Vec<&Index> = Vec::new();
        let mut switched = Vec::new();
        for new in &self.new.indexes {
            let same = |old: &&Index| is_same_name(&old.name, &new.name);
            match self.old.indexes.iter().find(same) {
                Some(old)
                    if describe(self.old, old).0 == describe(self.new, new).0 && !goes(old) =>
                {
                    if old.valid != new.valid {
                        switched.push(new);
                    }
                }
                _ => wanted.push(new),
            }
        }
        for old in &self.old.indexes {
            let mut all = self.new.indexes.iter();
            let same = all.find(|new| is_same_name(&old.name, &new.name));
            if same.is_none_or(|new| wanted.iter().any(|other| std::ptr::eq(*other, new))) {
                free.push(old);
            }
        }
        // The same index under another name.
        let mut renamed = Vec::new();
        wanted.retain(|new| {
            if new.name.is_empty() || new.primary {
                return true;
            }
            let found = free.iter().position(|old| {
                !old.primary && !goes(old) && describe(self.old, old).0 == describe(self.new, new).0
            });
            let Some(found) = found else {
                return true;
            };
            let old = free.remove(found);
            let sql = format!(
                "RENAME INDEX {} TO {}",
                quoted(&old.name),
                quoted(&new.name)
            );
            renamed.push(Clause::new(Rank::Index, sql, FREE));
            if old.valid != new.valid {
                switched.push(new);
            }
            false
        });
        let new_primary = wanted.iter().any(|index| index.primary);
        let mut drops = Vec::new();
        for old in free {
            drops.push(match old.primary {
                true => {
                    let cost = match new_primary {
                        true => self.cheap(REBUILD),
                        false => self.copy(),
                    };
                    Clause::new(Rank::DropIndex, "DROP PRIMARY KEY".into(), cost)
                }
                false => {
                    let sql = format!("DROP INDEX {}", quoted(&old.name));
                    Clause::new(Rank::DropIndex, sql, self.cheap(FREE))
                }
            });
        }
        changes.main.extend(drops);
        changes.main.extend(renamed);
        for new in wanted {
            let sql = key(self.new, new, self.comments);
            let cost = match new.method.as_str() {
                _ if new.primary => self.cheap(REBUILD),
                "fulltext" | "spatial" => self.cheap(BLOCK),
                "vector" => BOTH,
                // Its bytes aren't in the table, so they are worked out.
                _ if new.columns.contains(&None) => self.copy(),
                _ => self.cheap(FREE),
            };
            let mut clause = Clause::new(Rank::Index, format!("ADD {sql}"), cost);
            if new.unique {
                let columns: Vec<_> = new.columns.iter().flatten().cloned().collect();
                clause = clause.warn(Warning::MayFail(match columns.is_empty() {
                    true => "Fails if rows have the same values.".into(),
                    false => format!("Fails if rows have the same {}.", columns.join(", ")),
                }));
            }
            changes.main.push(clause);
        }
        for new in switched {
            let word = match (self.is_maria, new.valid) {
                (true, true) => "NOT IGNORED",
                (true, false) => "IGNORED",
                (false, true) => "VISIBLE",
                (false, false) => "INVISIBLE",
            };
            let sql = format!("ALTER INDEX {} {word}", quoted(&new.name));
            changes.main.push(Clause::new(Rank::Index, sql, FREE));
        }
    }

    fn options(&self, changes: &mut Changes) {
        let split = |option: &str| match option.split_once('=') {
            Some((name, value)) => (name.to_lowercase(), value.to_owned()),
            None => (option.to_lowercase(), String::new()),
        };
        let list = |table: &Relation| -> Vec<(String, String)> {
            let options = table.options.iter();
            let options = options.filter(|option| *option != VERSIONED);
            options.map(|option| split(option)).collect()
        };
        let (old, new) = (list(self.old), list(self.new));
        let cost = |name: &str| match name {
            "collate" => self.cheap(FREE),
            name if name.starts_with("stats_") => self.cheap(FREE),
            "row_format" | "key_block_size" => self.cheap(REBUILD),
            _ => self.copy(),
        };
        for (name, value) in &new {
            if !old.contains(&(name.clone(), value.clone())) {
                let sql = format!("{}={value}", name.to_uppercase());
                changes.main.push(Clause::new(Rank::Table, sql, cost(name)));
            }
        }
        for (name, _) in &old {
            if new.iter().any(|(other, _)| other == name) {
                continue;
            }
            let usual = match name.as_str() {
                // Every table has these, so they weren't written.
                "engine" | "collate" => continue,
                "max_rows" | "min_rows" | "avg_row_length" | "checksum" | "delay_key_write"
                | "key_block_size" => "0",
                "compression" | "encryption" | "secondary_engine" | "connection" => "''",
                _ => "DEFAULT",
            };
            let sql = format!("{}={usual}", name.to_uppercase());
            changes.main.push(Clause::new(Rank::Table, sql, cost(name)));
        }
        if self.comments && self.old.comment != self.new.comment {
            let text = self.new.comment.as_deref().unwrap_or_default();
            let sql = format!("COMMENT={}", literal(text));
            changes.main.push(Clause::new(Rank::Table, sql, FREE));
        }
    }

    fn partitions(&self, changes: &mut Changes, renamed: &[(String, String)]) {
        let (old, new) = (&self.old.partitions, &self.new.partitions);
        let is_renamed = !renamed.is_empty()
            && !self.is_maria
            && (self.raw.partitions.as_deref())
                .is_some_and(|sql| self.names.touches(&self.was, sql));
        if old == new && !is_renamed {
            return;
        }
        let Some(new) = new else {
            // Some can't be read, and those stay.
            if self.new.kind != RelationKind::PartitionedTable {
                let sql = "REMOVE PARTITIONING".to_owned();
                changes.partitions = Some(Clause::new(Rank::Table, sql, BOTH));
            }
            return;
        };
        if let Some(added) = old.as_deref().and_then(|old| added_partitions(old, new)) {
            let sql = format!("ADD PARTITION (\n  {}\n)", added.join(",\n  "));
            changes.partitions_alone = Some(Clause::new(Rank::Table, sql, FREE));
            return;
        }
        let mut clause = Clause::new(Rank::Table, new.clone(), BOTH);
        if !is_renamed {
            clause = clause.warn(Warning::MayFail(
                "Fails if the table has rows that fit into no partition.".into(),
            ));
        }
        if !self.new.foreign_keys.is_empty() {
            clause = clause.warn(Warning::MayFail(
                "Fails, as a table with partitions can't have foreign keys. Remove them first."
                    .into(),
            ));
        }
        changes.partitions = Some(clause);
    }
}

fn broken_rule() -> Warning {
    Warning::MayFail("Fails if there are rows that break the rule.".into())
}

/// A default that isn't the same for all rows.
fn is_computed(default: &str) -> bool {
    let default = default.to_ascii_lowercase();
    default.contains('(') && !default.starts_with('\'') && !default.starts_with("current_timestamp")
}

/// The partitions that only the new clause has, if they stand behind all of
/// the old ones and nothing else is different.
fn added_partitions(old: &str, new: &str) -> Option<Vec<String>> {
    let start = "\n(\n  ";
    let list = |sql: &str| {
        let (head, rest) = sql.split_once(start)?;
        let list = rest.strip_suffix("\n)")?;
        let parts = list.split(",\n  ").map(str::to_owned).collect::<Vec<_>>();
        Some((head.to_owned(), parts))
    };
    let ((head, old), (new_head, new)) = (list(old)?, list(new)?);
    let starts = new.starts_with(&old) && new.len() > old.len();
    // Only these hold no rows that would have to move.
    let is_open = head.starts_with("PARTITION BY RANGE") || head.starts_with("PARTITION BY LIST");
    let has_rest = old.last().is_some_and(|last| {
        last.contains(" MAXVALUE") || last.contains("(MAXVALUE") || last.ends_with(" DEFAULT")
    });
    (head == new_head && starts && is_open && !has_rest).then(|| new[old.len()..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_columns_move() {
        let run = |places: &[usize]| {
            let mut run: Vec<_> = longest_run(places).into_iter().collect();
            run.sort_unstable();
            run
        };
        assert_eq!(run(&[0, 1, 2]), [0, 1, 2]);
        assert_eq!(run(&[2, 0, 1]), [0, 1]);
        assert_eq!(run(&[0, 3, 1, 2]), [0, 1, 2]);
        assert!(run(&[]).is_empty());
    }

    #[test]
    fn types_that_hold_all_the_old_values() {
        for (old, new, is) in [
            ("int", "bigint", true),
            ("int unsigned", "int", false),
            ("int unsigned", "bigint", true),
            ("int", "bigint unsigned", false),
            ("varchar(20)", "varchar(30)", true),
            ("varchar(20)", "varchar(10)", false),
            ("varchar(20)", "text", true),
            ("text", "varchar(20)", false),
            ("mediumtext", "text", false),
            ("enum('a','b')", "enum('a','b','c')", true),
            ("enum('a','b')", "enum('b','a')", false),
            ("decimal(10,2)", "decimal(12,4)", true),
            ("decimal(10,2)", "decimal(10,4)", false),
            ("date", "datetime", true),
            ("json", "int", false),
        ] {
            assert_eq!(widens(old, new), is, "{old} {new}");
        }
    }

    #[test]
    fn partitions_at_the_end() {
        let clause = |parts: &str| format!("PARTITION BY RANGE (`a`)\n(\n  {parts}\n)");
        let one = "PARTITION `p0` VALUES LESS THAN (1)";
        let two = "PARTITION `p1` VALUES LESS THAN (2)";
        let old = clause(one);
        let new = clause(&format!("{one},\n  {two}"));
        assert_eq!(added_partitions(&old, &new), Some(vec![two.to_owned()]));
        assert_eq!(added_partitions(&new, &old), None);
        assert_eq!(added_partitions(&old, &old), None);
        let full = clause("PARTITION `p0` VALUES LESS THAN MAXVALUE");
        assert_eq!(added_partitions(&full, &format!("{full},\n  {two}")), None);
    }
}
