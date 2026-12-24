//! Pairs of definitions that nobody thought of.

use std::fmt::Write as _;

use otterbase_core::{catalog::*, ddl::Renames};

use crate::{
    alter::{Bench, reversed, try_pair},
    each,
};

/// The database these are in.
const OWN: &str = "otter_random";

/// Numbers that are the same again for the same seed (SplitMix64).
pub struct Dice(pub u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, count: usize) -> usize {
        (self.next() % count.max(1) as u64) as usize
    }

    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const NAMES: [&str; 17] = [
    "a",
    "b",
    "id",
    "Order",
    "sel ect",
    "a`b",
    "it's",
    "say \"x\"",
    "ü.x",
    "$1",
    "x;-- ",
    "user",
    "/* y",
    "from",
    "a name of sixty-four characters that is as long as any one can be",
    "new",
    "back\\slash",
];

const TYPES: [(&str, &str); 14] = [
    ("int", "7"),
    ("bigint", "8"),
    ("smallint unsigned", "7"),
    ("varchar(20)", "'10'"),
    ("varchar(90)", "'it''s'"),
    ("char(8) collate utf8mb4_bin", "'x'"),
    ("decimal(10,2)", "11.5"),
    ("date", "'2024-01-02'"),
    ("datetime(3)", "'2024-01-02 03:04:05'"),
    ("enum('good','it''s')", "'good'"),
    ("double", "1.5"),
    ("varbinary(30)", "'b'"),
    ("text", "'9'"),
    ("json", "'{\"a\": 1}'"),
];
/// From here on, a key needs a length or isn't possible, and a default has to
/// be an expression.
const LONG: usize = 12;

#[derive(Clone)]
struct Column {
    uid: u64,
    name: String,
    type_ix: usize,
    not_null: bool,
    default: bool,
    /// Computed from the column with this number, which is a number.
    computed: Option<(u64, bool)>,
    comment: bool,
    hidden: bool,
}

#[derive(Clone)]
struct Table {
    uid: u64,
    name: String,
    columns: Vec<Column>,
    key: Option<u64>,
    counts: bool,
    unique: Option<(u64, u64)>,
    indexes: Vec<(u64, u8, u64)>,
    checks: Vec<u64>,
    /// With the order in which they were made.
    triggers: Vec<(u64, u8)>,
    /// The column that refers to the key of the table with this number.
    foreign: Option<(u64, u64)>,
    view: Option<Vec<u64>>,
    second_view: bool,
    engine: u8,
}

#[derive(Clone)]
pub struct Model {
    tables: Vec<Table>,
    routine: u8,
}

fn quote(name: &str) -> String {
    let short: String = name.chars().take(64).collect();
    format!("`{}`", short.trim_end().replace('`', "``"))
}

fn is_number(column: &Column) -> bool {
    column.type_ix < 2 && column.computed.is_none()
}

impl Table {
    fn free_name(&self, dice: &mut Dice) -> Option<String> {
        let name = *dice.pick(&NAMES);
        let name = name.chars().take(64).collect::<String>();
        let name = name.trim_end().to_owned();
        let taken = self.columns.iter().any(|column| column.name == name);
        (!taken).then_some(name)
    }

    fn column(&self, uid: u64) -> Option<&Column> {
        self.columns.iter().find(|column| column.uid == uid)
    }

    fn numbers(&self) -> Vec<u64> {
        let columns = self.columns.iter().filter(|column| is_number(column));
        columns.map(|column| column.uid).collect()
    }

    fn add(&mut self, dice: &mut Dice) {
        let Some(name) = self.free_name(dice) else {
            return;
        };
        let numbers = self.numbers();
        let computed = !numbers.is_empty() && dice.one_in(5);
        let column = Column {
            uid: dice.next(),
            name,
            type_ix: if computed { 1 } else { dice.below(TYPES.len()) },
            not_null: dice.one_in(3),
            default: dice.one_in(3),
            computed: computed.then(|| (*dice.pick(&numbers), dice.one_in(2))),
            comment: dice.one_in(4),
            hidden: dice.one_in(9),
        };
        let at = dice.below(self.columns.len() + 1);
        self.columns.insert(at, column);
    }

    /// Lets go of what refers to something that isn't there anymore.
    fn tidy(&mut self) {
        let numbers = self.numbers();
        self.columns.retain(|column| {
            column
                .computed
                .is_none_or(|(uid, _)| numbers.contains(&uid))
        });
        let known: Vec<(u64, bool)> = self
            .columns
            .iter()
            .map(|c| (c.uid, c.type_ix < LONG && c.computed.is_none()))
            .collect();
        let there = |uid: &u64| known.iter().any(|(known, _)| known == uid);
        let number = |uid: &u64| numbers.contains(uid);
        let sorts = |uid: &u64| known.iter().any(|(known, sorts)| known == uid && *sorts);
        self.key = self.key.filter(number);
        self.unique = self.unique.filter(|(a, b)| a != b && sorts(a) && sorts(b));
        self.indexes.retain(|(column, ..)| sorts(column));
        self.checks.retain(number);
        self.triggers.retain(|(column, _)| {
            there(column)
                && self
                    .columns
                    .iter()
                    .any(|c| c.uid == *column && c.computed.is_none())
        });
        self.foreign = self.foreign.filter(|(column, _)| number(column));
        // Neither may count up and refer to something at once, nor be checked.
        let key = self.key;
        if self.foreign.is_some_and(|(column, _)| Some(column) == key) {
            self.foreign = None;
        }
        // A key that changes with another table can't be computed from or
        // checked on every server.
        if let Some(columns) = &mut self.view {
            columns.retain(there);
            if columns.is_empty() {
                self.view = None;
            }
        }
        if !self.columns.iter().any(|column| !column.hidden) {
            self.columns.iter_mut().for_each(|c| c.hidden = false);
        }
    }

    fn counts(&self) -> Option<u64> {
        let key = self.key.filter(|_| self.counts)?;
        let is_used = self.checks.contains(&key)
            || self
                .columns
                .iter()
                .any(|c| c.computed.is_some_and(|(uid, _)| uid == key));
        (!is_used).then_some(key)
    }
}

impl Model {
    pub fn new(dice: &mut Dice) -> Self {
        let mut model = Self {
            tables: Vec::new(),
            routine: 0,
        };
        for _ in 0..1 + dice.below(3) {
            model.add_table(dice);
        }
        for _ in 0..12 {
            model.change(dice, false);
        }
        model.tidy();
        model
    }

    fn add_table(&mut self, dice: &mut Dice) {
        let name: String = dice.pick(&NAMES).chars().take(54).collect();
        let name = name.trim_end().to_owned();
        if self.tables.iter().any(|table| table.name == name) {
            return;
        }
        let mut table = Table {
            uid: dice.next(),
            name,
            columns: Vec::new(),
            key: None,
            counts: dice.one_in(2),
            unique: None,
            indexes: Vec::new(),
            checks: Vec::new(),
            triggers: Vec::new(),
            foreign: None,
            view: None,
            second_view: dice.one_in(2),
            engine: 0,
        };
        while table.columns.len() < 2 {
            table.add(dice);
        }
        for _ in 0..dice.below(4) {
            table.add(dice);
        }
        self.tables.push(table);
    }

    pub fn change(&mut self, dice: &mut Dice, rename: bool) {
        if self.tables.is_empty() || dice.one_in(25) {
            self.add_table(dice);
            return;
        }
        let keys: Vec<u64> = self
            .tables
            .iter()
            .filter(|table| table.key.is_some())
            .map(|table| table.uid)
            .collect();
        let names: Vec<String> = self.tables.iter().map(|table| table.name.clone()).collect();
        let ix = dice.below(self.tables.len());
        let table = &mut self.tables[ix];
        let place = dice.below(table.columns.len());
        let uid = table.columns[place].uid;
        match dice.below(25) {
            0 | 1 => table.add(dice),
            // A table can't be without columns.
            2 if table.columns.len() > 2 => _ = table.columns.remove(place),
            3 | 4 if table.columns[place].computed.is_none() => {
                table.columns[place].type_ix = dice.below(TYPES.len());
            }
            3 | 4 => table.columns[place].type_ix ^= 1,
            5 => table.columns[place].not_null ^= true,
            6 if table.columns[place].computed.is_none() => table.columns[place].default ^= true,
            7 => table.key = if table.key.is_some() { None } else { Some(uid) },
            8 => table.unique = Some((uid, dice.pick(&table.columns).uid)),
            9 | 10 => table
                .indexes
                .push((uid, dice.below(5) as u8, dice.next() % 1000)),
            11 => _ = table.indexes.pop(),
            12 => table.checks = vec![uid],
            13 => table.triggers.push((uid, dice.below(3) as u8)),
            14 => _ = table.triggers.pop(),
            15 | 16 if !keys.is_empty() => table.foreign = Some((uid, *dice.pick(&keys))),
            17 => {
                let some = table.columns.iter().filter(|_| dice.one_in(2));
                table.view = Some(some.map(|column| column.uid).collect());
            }
            18 | 19 if rename => {
                if let Some(name) = table.free_name(dice) {
                    table.columns[place].name = name;
                }
            }
            20 if rename => {
                let name: String = dice.pick(&NAMES).chars().take(54).collect();
                let name = name.trim_end().to_owned();
                if !names.contains(&name) {
                    table.name = name;
                }
            }
            21 => {
                let to = dice.below(table.columns.len());
                let column = table.columns.remove(place);
                table.columns.insert(to, column);
            }
            22 => table.columns[place].hidden ^= true,
            23 => self.routine = dice.below(4) as u8,
            _ => table.engine = dice.below(4) as u8,
        }
        self.tidy();
    }

    fn tidy(&mut self) {
        self.tables.iter_mut().for_each(Table::tidy);
        let keys: Vec<(u64, usize)> = self
            .tables
            .iter()
            .filter_map(|table| Some((table.uid, table.column(table.key?)?.type_ix)))
            .collect();
        for table in &mut self.tables {
            // Both ends need the same type here.
            let own = table
                .foreign
                .and_then(|(from, _)| Some(table.column(from)?.type_ix));
            table.foreign = table.foreign.filter(|(_, target)| {
                keys.iter()
                    .any(|(uid, type_ix)| uid == target && Some(*type_ix) == own)
            });
        }
    }

    pub fn sql(&self, is_maria: bool) -> String {
        let mut sql = String::new();
        match self.routine {
            1 => sql += "create function f(n int) returns int deterministic return n * 2;\n",
            2 => sql += "create function f(n bigint) returns bigint deterministic return n;\n",
            3 => {
                sql += "create procedure f(out n int) begin set n = 1; set n = n + 1; end;\n";
            }
            _ => {}
        }
        for table in &self.tables {
            self.table(&mut sql, table, is_maria);
        }
        for table in &self.tables {
            let Some((from, target)) = table.foreign else {
                continue;
            };
            let mut all = self.tables.iter();
            let target = all.find(|table| table.uid == target).unwrap();
            let _ = writeln!(
                sql,
                "alter table {} add constraint `fk {}` foreign key ({}) references {} ({});",
                quote(&table.name),
                table.uid % 1_000_000,
                quote(&table.column(from).unwrap().name),
                quote(&target.name),
                quote(&target.column(target.key.unwrap()).unwrap().name),
            );
        }
        sql
    }

    fn table(&self, sql: &mut String, table: &Table, is_maria: bool) {
        let name = quote(&table.name);
        let column = |uid: u64| quote(&table.column(uid).unwrap().name);
        let number = table.uid % 1_000_000;
        let counts = table.counts();
        let mut lines = Vec::new();
        for c in &table.columns {
            let mut line = format!("{} {}", quote(&c.name), TYPES[c.type_ix].0);
            let (key, value) = (Some(c.uid) == table.key, TYPES[c.type_ix].1);
            let mut has_default = false;
            if let Some((source, stored)) = c.computed {
                let kind = if stored { "stored" } else { "virtual" };
                let _ = write!(line, " generated always as ({} + 1) {kind}", column(source));
            } else {
                if c.not_null || key {
                    line += " not null";
                }
                if Some(c.uid) == counts {
                    line += " auto_increment";
                } else if c.default || c.hidden {
                    has_default = true;
                    let _ = match c.type_ix < LONG {
                        true => write!(line, " default {value}"),
                        false => write!(line, " default ({value})"),
                    };
                }
            }
            // MariaDB wants something to put there.
            if c.hidden && (has_default || c.computed.is_some()) {
                line += " invisible";
            }
            if c.comment {
                let _ = write!(line, " comment 'It''s; \"{}\"'", c.uid % 9);
            }
            lines.push(line);
        }
        if let Some(key) = table.key {
            lines.push(format!("primary key ({})", column(key)));
        }
        if let Some((a, b)) = table.unique {
            lines.push(format!("unique key `u;` ({}, {})", column(a), column(b)));
        }
        for (at, kind, id) in &table.indexes {
            if table.column(*at).is_none() {
                continue;
            }
            let (at_, type_ix) = (column(*at), table.column(*at).unwrap().type_ix);
            lines.push(match kind {
                1 => format!("key `k {id}` ({at_} desc)"),
                2 if matches!(type_ix, 3 | 4) => format!("key `k {id}` ({at_}(5))"),
                3 => format!("key `k {id}` ({at_}) comment 'It''s'"),
                4 => {
                    let word = if is_maria { "ignored" } else { "invisible" };
                    format!("key `k {id}` ({at_}) {word}")
                }
                _ => format!("key `k {id}` ({at_})"),
            });
        }
        for (ix, check) in table.checks.iter().enumerate() {
            let at = column(*check);
            lines.push(format!("constraint `c{ix} {number}` check ({at} > 0)"));
        }
        let end = match table.engine {
            1 => " comment 'It''s \\\\ one'",
            2 => " row_format = compact",
            3 => " default collate utf8mb4_unicode_ci",
            _ => "",
        };
        let _ = writeln!(sql, "create table {name} ({}){end};", lines.join(", "));
        for (ix, (column_, kind)) in table.triggers.iter().enumerate() {
            let when = ["before insert", "before update", "after delete"][usize::from(*kind)];
            let at = column(*column_);
            let body = match kind {
                2 => format!("set @seen = old.{at}"),
                _ => format!("begin set @seen = new.{at}; set @x = ';'; end"),
            };
            let _ = writeln!(
                sql,
                "create trigger `t{} {number}` {when} on {name} for each row {body};",
                column_ % 1000 + ix as u64 * 1000,
            );
        }
        if let Some(columns) = &table.view {
            let columns = columns.iter().enumerate();
            let columns: Vec<_> = columns
                .map(|(ix, uid)| format!("x.{} as c{ix}", column(*uid)))
                .collect();
            let columns = columns.join(", ");
            let _ = writeln!(
                sql,
                "create view `v {number}` as select {columns} from {name} x;"
            );
            if table.second_view {
                let _ = writeln!(
                    sql,
                    "create view `w {number}` as select count(c0) as n from `v {number}`;"
                );
            }
        }
    }

    /// What has another name in `to`, in this database.
    pub fn renames(&self, to: &Self, own: &str) -> Renames {
        let mut renames = Renames::default();
        for table in &self.tables {
            let Some(new) = to.tables.iter().find(|other| other.uid == table.uid) else {
                continue;
            };
            let old_name = ObjectName::new(own, table.name.clone());
            if table.name != new.name {
                let kind = ObjectKind::Relation(RelationKind::Table);
                let object = ObjectRef::new(kind, old_name.clone());
                let name = ObjectName::new(own, new.name.clone());
                renames.objects.push((object, name));
            }
            for column in &table.columns {
                if let Some(other) = new.column(column.uid)
                    && other.name != column.name
                {
                    renames.columns.push((
                        old_name.clone(),
                        column.name.clone(),
                        other.name.clone(),
                    ));
                }
            }
        }
        renames
    }
}

/// `OTTERBASE_ALTER_SEED` runs only that one, and `OTTERBASE_ALTER_PAIRS` more
/// or fewer of them.
#[test]
fn random_definitions_become_others() {
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let only: Option<u64> = number("OTTERBASE_ALTER_SEED");
    let count = number("OTTERBASE_ALTER_PAIRS").unwrap_or(40);
    each("alter_random", |server| {
        let bench = Bench::new(server, OWN);
        let mut failures = Vec::new();
        let seeds = only.map_or(0..count, |seed| seed..seed + 1);
        for seed in seeds {
            let mut dice = Dice(seed);
            let from = Model::new(&mut dice);
            let mut to = from.clone();
            for _ in 0..1 + dice.below(12) {
                to.change(&mut dice, true);
            }
            let renames = from.renames(&to, OWN);
            let back = reversed(&renames);
            let maria = server.is_maria;
            let ways = [("there", &from, &to, &renames), ("back", &to, &from, &back)];
            for (way, from, to, renames) in ways {
                let pair = (from.sql(maria), to.sql(maria));
                if let Err(error) = try_pair(&bench, &pair.0, &pair.1, renames, None) {
                    failures.push(format!(
                        "=== seed {seed}, {way}\n{error}\n--- from\n{}\n--- to\n{}\n{renames:?}",
                        pair.0, pair.1
                    ));
                }
            }
        }
        let failed = failures.len();
        assert!(
            failures.is_empty(),
            "{}\n{failed} failed",
            failures.join("\n\n")
        );
    });
}
