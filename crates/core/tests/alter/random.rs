//! Pairs of definitions that nobody thought of.

use std::fmt::Write as _;

use otterbase_core::{catalog::*, ddl::Renames};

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

const NAMES: [&str; 16] = [
    "a",
    "b",
    "id",
    "Order",
    "sel ect",
    "a\"b",
    "it's",
    "ü.x",
    "$1",
    "x;--",
    "user",
    "/* y",
    "from",
    "a name of sixty-three bytes that is as long as any of them can be",
    "value",
    "new",
];

const TYPES: [(&str, &str); 12] = [
    ("int", "7"),
    ("bigint", "8"),
    ("text", "'9'"),
    ("varchar(20)", "'10'"),
    ("numeric(10,2)", "11.5"),
    ("date", "'2024-01-02'"),
    ("timestamptz", "'2024-01-02 03:04:05+00'"),
    ("boolean", "true"),
    ("jsonb", "'{\"a\": 1}'"),
    ("int[]", "'{1,2}'"),
    ("s.mood", "'good'"),
    ("s.price", "3"),
];

#[derive(Clone)]
struct Column {
    uid: u64,
    name: String,
    type_ix: usize,
    not_null: bool,
    default: bool,
    /// Computed from the column with this number, which is a number.
    computed: Option<u64>,
    comment: bool,
}

#[derive(Clone)]
struct Table {
    uid: u64,
    name: String,
    columns: Vec<Column>,
    key: Option<u64>,
    unique: Option<(u64, u64)>,
    indexes: Vec<(u64, u8)>,
    checks: Vec<u64>,
    policy: Option<u64>,
    trigger: Option<u64>,
    /// The column that refers to the key of the table with this number.
    foreign: Option<(u64, u64)>,
    view: Option<Vec<u64>>,
    second_view: bool,
    serial: u8,
}

#[derive(Clone)]
pub struct Model {
    tables: Vec<Table>,
    labels: Vec<&'static str>,
    price: &'static str,
}

fn quote(name: &str) -> String {
    let short: String = name.chars().take(63).collect();
    format!("\"{}\"", short.replace('"', "\"\""))
}

fn is_number(column: &Column) -> bool {
    column.type_ix < 2 && column.computed.is_none()
}

impl Table {
    fn free_name(&self, dice: &mut Dice) -> Option<String> {
        let name = (*dice.pick(&NAMES)).chars().take(63).collect::<String>();
        let taken = self.columns.iter().any(|column| column.name == name);
        (!taken).then_some(name)
    }

    fn column(&self, uid: u64) -> Option<&Column> {
        self.columns.iter().find(|column| column.uid == uid)
    }

    fn add(&mut self, dice: &mut Dice) {
        let Some(name) = self.free_name(dice) else {
            return;
        };
        let numbers: Vec<u64> = self
            .columns
            .iter()
            .filter(|column| is_number(column))
            .map(|column| column.uid)
            .collect();
        let computed = !numbers.is_empty() && dice.one_in(6);
        let column = Column {
            uid: dice.next(),
            name,
            type_ix: if computed { 1 } else { dice.below(TYPES.len()) },
            not_null: dice.one_in(3),
            default: dice.one_in(3),
            computed: computed.then(|| *dice.pick(&numbers)),
            comment: dice.one_in(4),
        };
        self.columns.push(column);
    }

    /// Lets go of what refers to something that isn't there anymore.
    fn tidy(&mut self) {
        let numbers: Vec<u64> = self
            .columns
            .iter()
            .filter(|column| is_number(column))
            .map(|column| column.uid)
            .collect();
        self.columns
            .retain(|column| column.computed.is_none_or(|uid| numbers.contains(&uid)));
        let known: Vec<(u64, bool, bool)> = self
            .columns
            .iter()
            .map(|c| (c.uid, is_number(c), c.type_ix == 8))
            .collect();
        let there = |uid: &u64| known.iter().any(|(known, ..)| known == uid);
        let number = |uid: &u64| {
            known
                .iter()
                .any(|(known, number, _)| known == uid && *number)
        };
        // jsonb has no order.
        let sorts = |uid: &u64| known.iter().any(|(known, _, json)| known == uid && !json);
        self.key = self.key.filter(number);
        self.unique = self.unique.filter(|(a, b)| a != b && sorts(a) && sorts(b));
        self.indexes.retain(|(column, _)| sorts(column));
        self.checks.retain(number);
        self.policy = self.policy.filter(number);
        self.trigger = self.trigger.filter(there);
        self.foreign = self.foreign.filter(|(column, _)| number(column));
        if let Some(columns) = &mut self.view {
            columns.retain(there);
            if columns.is_empty() {
                self.view = None;
            }
        }
    }
}

impl Model {
    pub fn new(dice: &mut Dice) -> Self {
        let mut model = Self {
            tables: Vec::new(),
            labels: vec!["good", "bad"],
            price: "numeric(10,2)",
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
        let name: String = dice.pick(&NAMES).chars().take(58).collect();
        if self.tables.iter().any(|table| table.name == name) {
            return;
        }
        let mut table = Table {
            uid: dice.next(),
            name,
            columns: Vec::new(),
            key: None,
            unique: None,
            indexes: Vec::new(),
            checks: Vec::new(),
            policy: None,
            trigger: None,
            foreign: None,
            view: None,
            second_view: dice.one_in(2),
            serial: dice.below(4) as u8,
        };
        for _ in 0..2 + dice.below(5) {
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
        if table.columns.is_empty() {
            table.add(dice);
            return;
        }
        let uid = dice.pick(&table.columns).uid;
        let place = table.columns.iter().position(|c| c.uid == uid).unwrap();
        match dice.below(22) {
            0 | 1 => table.add(dice),
            2 => _ = table.columns.remove(place),
            3 | 4 if table.columns[place].computed.is_none() => {
                table.columns[place].type_ix = dice.below(TYPES.len());
            }
            // Between two integer types.
            3 | 4 => table.columns[place].type_ix ^= 1,
            5 => table.columns[place].not_null ^= true,
            6 if table.columns[place].computed.is_none() => table.columns[place].default ^= true,
            7 => table.key = if table.key.is_some() { None } else { Some(uid) },
            8 => table.unique = Some((uid, dice.pick(&table.columns).uid)),
            9 | 10 => table.indexes.push((uid, dice.below(5) as u8)),
            11 => _ = table.indexes.pop(),
            12 => table.checks = vec![uid],
            13 => table.policy = Some(uid),
            14 => table.trigger = Some(uid),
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
                let name: String = dice.pick(&NAMES).chars().take(58).collect();
                if !names.contains(&name) {
                    table.name = name;
                }
            }
            21 => {
                self.labels = dice
                    .pick(&[
                        vec!["good", "bad"],
                        vec!["bad", "good"],
                        vec!["best", "good", "bad"],
                        vec!["good", "so-so", "bad", "it's"],
                    ])
                    .clone();
                self.price = dice.pick(&["numeric(10,2)", "numeric(12,2)", "bigint"]);
            }
            _ => table.serial = dice.below(4) as u8,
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
            table.foreign = table
                .foreign
                .filter(|(_, target)| keys.iter().any(|(uid, _)| uid == target));
        }
    }

    /// With some rows if `rows` is set.
    pub fn sql(&self, rows: bool) -> String {
        let mut sql = String::from("create schema s;\n");
        let labels: Vec<_> = self
            .labels
            .iter()
            .map(|label| format!("'{}'", label.replace('\'', "''")))
            .collect();
        let _ = writeln!(sql, "create type s.mood as enum ({});", labels.join(", "));
        let price = self.price;
        let _ = writeln!(sql, "create domain s.price as {price} check (value > 0);");
        sql += "create function s.touch() returns trigger language plpgsql as \
                'begin return new; end';\n\
                create function s.twice(n bigint) returns bigint language sql immutable as \
                'select n * 2';\n";
        for table in &self.tables {
            let name = format!("s.{}", quote(&table.name));
            let column = |uid: u64| quote(&table.column(uid).unwrap().name);
            let mut lines = Vec::new();
            match table.serial {
                1 => lines.push("no_ serial".to_owned()),
                2 => lines.push("no_ int generated always as identity".to_owned()),
                3 => lines.push("no_ bigint generated by default as identity".to_owned()),
                _ => {}
            }
            for column_ in &table.columns {
                let mut line = format!("{} {}", quote(&column_.name), TYPES[column_.type_ix].0);
                if let Some(source) = column_.computed {
                    let _ = write!(line, " generated always as ({} + 1) stored", column(source));
                } else if column_.default {
                    let _ = write!(line, " default {}", TYPES[column_.type_ix].1);
                }
                if column_.not_null {
                    line += " not null";
                }
                lines.push(line);
            }
            if let Some(key) = table.key {
                lines.push(format!("primary key ({})", column(key)));
            }
            if let Some((a, b)) = table.unique {
                lines.push(format!("unique ({}, {})", column(a), column(b)));
            }
            for check in &table.checks {
                lines.push(format!("check ({} > 0)", column(*check)));
            }
            let _ = writeln!(sql, "create table {name} ({});", lines.join(", "));
            for (at, kind) in &table.indexes {
                let at_ = column(*at);
                let is_int = is_number(table.column(*at).unwrap());
                let _ = match kind {
                    0 => writeln!(sql, "create index on {name} ({at_});"),
                    1 => writeln!(sql, "create index on {name} ({at_} desc nulls last);"),
                    2 => writeln!(
                        sql,
                        "create index on {name} ({at_}) where {at_} is not null;"
                    ),
                    3 if is_int => writeln!(sql, "create index on {name} (s.twice({at_}));"),
                    _ => {
                        writeln!(sql, "create index on {name} ((({at_})::text));").and_then(|()| {
                            // Only for types whose text never changes.
                            let bad =
                                matches!(table.column(*at).unwrap().type_ix, 5 | 6 | 9 | 10 | 11);
                            if bad {
                                let start = sql.trim_end().rfind('\n').unwrap() + 1;
                                sql.truncate(start);
                            }
                            Ok(())
                        })
                    }
                };
            }
            if let Some(policy) = table.policy {
                let _ = writeln!(
                    sql,
                    "alter table {name} enable row level security; \
                     create policy \"p;\" on {name} using ({} > 5);",
                    column(policy)
                );
            }
            if let Some(trigger) = table.trigger {
                let _ = writeln!(
                    sql,
                    "create trigger \"t'\" before update of {} on {name} \
                     for each row execute function s.touch();",
                    column(trigger)
                );
            }
            for column_ in table.columns.iter().filter(|column| column.comment) {
                let at = quote(&column_.name);
                let _ = writeln!(
                    sql,
                    "comment on column {name}.{at} is 'It''s; \"{}\"';",
                    column_.uid % 9
                );
            }
            if let Some(columns) = &table.view {
                let columns: Vec<_> = columns.iter().map(|uid| column(*uid)).collect();
                let view = quote(&format!("v {}", table.uid % 1_000_000));
                let columns: Vec<_> = columns
                    .iter()
                    .enumerate()
                    .map(|(ix, name)| format!("x.{name} as c{ix}"))
                    .collect();
                let _ = writeln!(
                    sql,
                    "create view s.{view} as select {} from {name} x;",
                    columns.join(", ")
                );
                if table.second_view {
                    let second = quote(&format!("w {}", table.uid % 1_000_000));
                    let _ = writeln!(
                        sql,
                        "create view s.{second} as select count(c0) as n from s.{view};"
                    );
                }
            }
        }
        for table in &self.tables {
            let Some((from, target)) = table.foreign else {
                continue;
            };
            let target = self
                .tables
                .iter()
                .find(|table| table.uid == target)
                .unwrap();
            let _ = writeln!(
                sql,
                "alter table s.{} add foreign key ({}) references s.{};",
                quote(&table.name),
                quote(&table.column(from).unwrap().name),
                quote(&target.name)
            );
        }
        if rows {
            // Those that others refer to need theirs first, so checks wait.
            sql += "set session_replication_role = replica;\n";
            for table in &self.tables {
                let columns: Vec<_> = table
                    .columns
                    .iter()
                    .filter(|column| column.computed.is_none())
                    .collect();
                if columns.is_empty() {
                    continue;
                }
                let names: Vec<_> = columns.iter().map(|c| quote(&c.name)).collect();
                let values: Vec<_> = columns
                    .iter()
                    .map(|c| {
                        if c.type_ix < 2 {
                            "7"
                        } else {
                            TYPES[c.type_ix].1
                        }
                    })
                    .collect();
                let _ = writeln!(
                    sql,
                    "insert into s.{} ({}) values ({});",
                    quote(&table.name),
                    names.join(", "),
                    values.join(", ")
                );
            }
            sql += "reset session_replication_role;\n";
        }
        sql
    }

    /// What has another name in `to`.
    pub fn renames(&self, to: &Self) -> Renames {
        let mut renames = Renames::default();
        for table in &self.tables {
            let Some(new) = to.tables.iter().find(|other| other.uid == table.uid) else {
                continue;
            };
            let old_name = ObjectName::new("s", table.name.clone());
            if table.name != new.name {
                let object =
                    ObjectRef::new(ObjectKind::Relation(RelationKind::Table), old_name.clone());
                renames
                    .objects
                    .push((object, ObjectName::new("s", new.name.clone())));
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

    /// Tables that are in both, by their old and new names.
    pub fn kept(&self, to: &Self) -> Vec<(String, String)> {
        let kept = self.tables.iter().filter_map(|table| {
            let new = to.tables.iter().find(|other| other.uid == table.uid)?;
            let name = |table: &Table| format!("s.{}", quote(&table.name));
            Some((name(table), name(new)))
        });
        kept.collect()
    }
}
