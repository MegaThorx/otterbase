//! Changes random tables into other random tables. Rows are what matters:
//! whatever a plan makes of them is compared with what SQLite does when they
//! are inserted into the table as it should be.

use std::fmt::Write as _;

use otterbase_core::{
    Connection,
    catalog::*,
    ddl::{ApplyError, Baseline, ChangeOptions, Plan, Renames, TableDesign, apply},
};

use crate::{File, common::block_on};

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

    pub fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const NAMES: [&str; 14] = [
    "a",
    "b",
    "id",
    "Order",
    "sel ect",
    "a`b",
    "it's",
    "say \"x\"",
    "ü.x",
    "x;-- ",
    "/* y",
    "rowid",
    "[c]",
    "from",
];
const TYPES: [&str; 13] = [
    "integer",
    "INT",
    "text",
    "TEXT",
    "varchar(20)",
    "real",
    "blob",
    "",
    "numeric",
    "decimal(10, 2)",
    "boolean",
    "date",
    "double precision",
];
const STRICT_TYPES: [&str; 6] = ["integer", "INT", "text", "real", "blob", "any"];

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn any_quote(dice: &mut Dice, name: &str) -> String {
    match dice.below(4) {
        0 if !name.contains('`') => format!("`{name}`"),
        1 if !name.contains(']') => format!("[{name}]"),
        _ => quote(name),
    }
}

fn conflict(dice: &mut Dice) -> &'static str {
    match dice.below(8) {
        0 => " on conflict replace",
        1 => " on conflict ignore",
        _ => "",
    }
}

fn space(dice: &mut Dice) -> &'static str {
    *dice.pick(&[
        " ",
        "\n  ",
        "\n\t",
        " /* a, (b */ ",
        "\n  -- it's, (a\n  ",
        "  ",
    ])
}

struct Made {
    /// The table, then the rest.
    sql: Vec<String>,
    /// Everything but computed columns.
    columns: Vec<String>,
}

/// One table with whatever can belong to it.
fn table(dice: &mut Dice, name: &str, others: &[&str]) -> Made {
    let strict = dice.one_in(5);
    let without_rowid = dice.one_in(5);
    let mut names: Vec<&str> = Vec::new();
    for _ in 0..1 + dice.below(5) {
        let name = *dice.pick(&NAMES);
        if !names.contains(&name) && !(without_rowid && name == "rowid") {
            names.push(name);
        }
    }
    if names.is_empty() {
        names.push("a");
    }
    let mut items: Vec<String> = Vec::new();
    let mut columns = Vec::new();
    let mut has_key = false;
    for (ix, column) in names.iter().enumerate() {
        let types: &[&str] = if strict { &STRICT_TYPES } else { &TYPES };
        let kind = *dice.pick(types);
        let own = any_quote(dice, column);
        let mut item = format!("{own} {kind}");
        let is_computed = ix > 0 && dice.one_in(6);
        if is_computed {
            let other = quote(names[0]);
            let stored = if dice.one_in(2) { "stored" } else { "virtual" };
            // Fits any type, as nothing does otherwise.
            if strict {
                item = format!("{own} any");
            }
            write!(item, " as ({other} || 'x') {stored}").unwrap();
        } else {
            columns.push((*column).to_owned());
            if !has_key && dice.one_in(4) {
                has_key = true;
                if dice.one_in(2) {
                    let extra = if without_rowid || dice.one_in(2) {
                        ""
                    } else {
                        " autoincrement"
                    };
                    item = format!("{own} integer primary key{extra}");
                } else {
                    if dice.one_in(3) {
                        item.push_str(" constraint \"the key\"");
                    }
                    item.push_str(" primary key");
                    item.push_str(conflict(dice));
                }
            }
            if dice.one_in(5) {
                if dice.one_in(3) {
                    write!(item, " constraint filled_{ix}").unwrap();
                }
                write!(item, " not null{}", conflict(dice)).unwrap();
            }
            if dice.one_in(4) {
                let default = match strict {
                    true => "null",
                    false => {
                        *dice.pick(&["7", "'it''s'", "(1 + 2)", "-1.5", "x'0102'", "null", "true"])
                    }
                };
                write!(item, " default {default}").unwrap();
            }
            if dice.one_in(6) {
                write!(item, " unique{}", conflict(dice)).unwrap();
            }
            if dice.one_in(8) {
                write!(item, " references {} (id)", quote(dice.pick(others))).unwrap();
            }
        }
        if dice.one_in(6) {
            write!(item, " collate {}", dice.pick(&["nocase", "RTRIM"])).unwrap();
        }
        if dice.one_in(6) {
            if dice.one_in(2) {
                write!(item, " constraint short_{ix}").unwrap();
            }
            let qualified = match dice.one_in(3) {
                true => format!("{}.{}", quote(name), quote(column)),
                false => own,
            };
            write!(
                item,
                " check (length({qualified}) < {})",
                5 + dice.below(10)
            )
            .unwrap();
        }
        items.push(item);
    }
    let key_columns = |dice: &mut Dice| {
        let mut list: Vec<String> = Vec::new();
        for _ in 0..1 + dice.below(2) {
            let own = quote(&columns[dice.below(columns.len())]);
            if !list.contains(&own) {
                list.push(own);
            }
        }
        list.join(", ")
    };
    if !has_key && (without_rowid || dice.one_in(3)) {
        let list = key_columns(dice);
        items.push(format!("primary key ({list}){}", conflict(dice)));
    }
    if dice.one_in(5) {
        let list = key_columns(dice);
        items.push(format!(
            "constraint only_once unique ({list}){}",
            conflict(dice)
        ));
    }
    if dice.one_in(5) {
        let own = quote(&columns[0]);
        items.push(format!(
            "constraint \"a check\" check ({own} is not 'never, )')"
        ));
    }
    if dice.one_in(4) {
        let own = quote(&columns[dice.below(columns.len())]);
        let extra = *dice.pick(&[
            "",
            " on delete cascade",
            " on update set null on delete restrict",
            " deferrable initially deferred",
        ]);
        let other = quote(dice.pick(others));
        items.push(format!(
            "foreign key ({own}) references {other} (id){extra}"
        ));
    }
    let mut text = format!("create table {} (", any_quote(dice, name));
    for (ix, item) in items.iter().enumerate() {
        text.push_str(space(dice));
        text.push_str(item);
        text.push_str(*dice.pick(&["", " /* , */", " "]));
        text.push_str(if ix + 1 < items.len() { "," } else { "\n" });
    }
    text.push(')');
    let mut options = Vec::new();
    if without_rowid {
        options.push("without rowid");
    }
    if strict {
        options.push("strict");
    }
    text.push_str(&options.join(", "));
    let mut sql = vec![text];
    let bare = name.replace(' ', "_");
    if dice.one_in(3) {
        let own = quote(&columns[dice.below(columns.len())]);
        let unique = if dice.one_in(3) { "unique " } else { "" };
        let end = *dice.pick(&["", " desc", " collate nocase"]);
        sql.push(format!(
            "create {unique}index  by_{bare}  on {}({own}{end})",
            quote(name)
        ));
    }
    if dice.one_in(4) {
        let own = quote(&columns[0]);
        sql.push(format!(
            "create index some_{bare} on {} (lower({own})) where {own} is not null -- few",
            quote(name)
        ));
    }
    if dice.one_in(3) {
        let own = quote(&columns[0]);
        sql.push(format!(
            "create trigger on_{bare} after update of {own} on {} begin\n  select 1; -- ;\n  \
             delete from log where old.{own} = 'x'; end",
            quote(name)
        ));
    }
    if dice.one_in(4) {
        let own = quote(&columns[0]);
        sql.push(format!(
            "create view see_{bare} as select {own} as x from {}",
            quote(name)
        ));
    }
    Made { sql, columns }
}

const TABLES: [&str; 3] = ["one", "Two 2", "three"];

fn schema(dice: &mut Dice) -> Vec<Made> {
    let mut all = vec![Made {
        sql: vec!["create table log (id integer primary key, what)".into()],
        columns: vec!["id".into(), "what".into()],
    }];
    for name in TABLES {
        if !dice.one_in(8) {
            all.push(table(dice, name, &["log", "one", "Two 2"]));
        }
    }
    all
}

const VALUES: [&str; 20] = [
    "null",
    "1",
    "2",
    "'1'",
    "'007'",
    "'a'",
    "'A'",
    "'a '",
    "1.0",
    "1.5",
    "'1.50'",
    "x'00ff'",
    "x'31'",
    "9007199254740993",
    "'9007199254740993'",
    "''",
    "-0.0",
    "9223372036854775807",
    "'ü'",
    "1e300",
];

/// Puts in what the table takes.
fn fill(dice: &mut Dice, db: &rusqlite::Connection) {
    db.execute_batch("pragma foreign_keys = off").unwrap();
    for name in tables(db) {
        let columns = columns(db, &name);
        let names: Vec<_> = columns.iter().map(|name| quote(name)).collect();
        for _ in 0..dice.below(12) {
            let values: Vec<_> = names.iter().map(|_| *dice.pick(&VALUES)).collect();
            let _ = db.execute_batch(&format!(
                "insert into {} ({}) values ({})",
                quote(&name),
                names.join(", "),
                values.join(", ")
            ));
        }
        if dice.one_in(3) {
            // Leaves a gap in the rowids.
            let _ = db.execute_batch(&format!("delete from {} where random() < 0", quote(&name)));
        }
    }
}

fn strings(db: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut statement = db.prepare(sql).unwrap_or_else(|e| panic!("{e}\n{sql}"));
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap();
    rows.map(Result::unwrap).collect()
}

fn tables(db: &rusqlite::Connection) -> Vec<String> {
    let sql = "select name from sqlite_schema where type = 'table' and name not like 'sqlite_%' \
               order by name";
    strings(db, sql)
}

/// Without the computed ones.
fn columns(db: &rusqlite::Connection, table: &str) -> Vec<String> {
    let name = table.replace('\'', "''");
    strings(
        db,
        &format!("select name from pragma_table_xinfo('{name}') where hidden = 0"),
    )
}

fn all_columns(db: &rusqlite::Connection, table: &str) -> Vec<String> {
    let name = table.replace('\'', "''");
    strings(
        db,
        &format!("select name from pragma_table_xinfo('{name}')"),
    )
}

/// A name of the rowid that no column takes.
fn rowid(db: &rusqlite::Connection, table: &str) -> Option<&'static str> {
    let taken = all_columns(db, table);
    let name = table.replace('\'', "''");
    let without = strings(
        db,
        &format!(
            "select cast(wr as text) from pragma_table_list where schema = 'main' and name = '{name}'"
        ),
    );
    let free = |name: &&str| !taken.iter().any(|column| column.eq_ignore_ascii_case(name));
    ["_rowid_", "oid", "rowid"]
        .into_iter()
        .find(free)
        .filter(|_| without == ["0"])
}

/// Everything in a table, with the kind of each value.
fn rows(db: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut parts: Vec<String> = all_columns(db, table)
        .iter()
        .map(|name| quote(name))
        .collect();
    parts.extend(rowid(db, table).map(str::to_owned));
    let parts: Vec<_> = parts
        .iter()
        .map(|own| format!("typeof({own}) || quote({own})"))
        .collect();
    let mut rows = strings(
        db,
        &format!(
            "select {} from {}",
            parts.join(" || ' | ' || "),
            quote(table)
        ),
    );
    rows.sort();
    rows
}

fn definitions(db: &rusqlite::Connection) -> Vec<String> {
    let sql = "select type || ' ' || name || ' ' || tbl_name || ': ' || coalesce(sql, '') \
               from sqlite_schema where name not like 'sqlite_stat%' order by 1";
    strings(db, sql)
}

fn sequences(db: &rusqlite::Connection) -> Vec<String> {
    match strings(
        db,
        "select name from sqlite_schema where name = 'sqlite_sequence'",
    )
    .is_empty()
    {
        true => Vec::new(),
        false => strings(
            db,
            "select name || ' ' || seq from sqlite_sequence order by 1",
        ),
    }
}

fn state(db: &rusqlite::Connection) -> Vec<String> {
    let mut all = definitions(db);
    for table in tables(db) {
        all.push(table.clone());
        all.extend(rows(db, &table));
    }
    all.extend(sequences(db));
    all
}

/// References that lead nowhere, by table. `None` if SQLite can't tell.
fn violations(db: &rusqlite::Connection, table: &str) -> Option<i64> {
    let name = table.replace('\'', "''");
    let sql = format!("select count(*) from pragma_foreign_key_check('{name}')");
    db.query_row(&sql, [], |row| row.get(0)).ok()
}

pub fn read(connection: &Connection) -> Catalog {
    let what = Introspect {
        schemas: Schemas::User,
        definitions: true,
        ..Introspect::default()
    };
    connection
        .introspect(what)
        .recv_blocking()
        .unwrap()
        .unwrap()
}

fn play(connection: &Connection, plan: Plan) -> Result<(), ApplyError> {
    block_on(apply(connection, plan, None).finish()).map(|_| ())
}

fn plan(connection: &Connection, from: &Catalog, to: &Catalog) -> Plan {
    let change = otterbase_core::ddl::Change {
        from,
        to,
        renames: &Renames::default(),
        options: &ChangeOptions::default(),
    };
    connection.ddl().unwrap().alter(change).unwrap()
}

/// Lets SQLite put the rows of `from` into the tables of `to`, which are
/// empty. `Err` says why it refuses.
fn expected(from: &str, to: &rusqlite::Connection) -> Result<(), String> {
    let path = from.replace('\'', "''");
    to.execute_batch(&format!(
        "pragma foreign_keys = off; attach '{path}' as old"
    ))
    .unwrap();
    let source = rusqlite::Connection::open(from).unwrap();
    let old = tables(&source);
    // They aren't to run for this.
    let triggers = strings(
        to,
        "select sql from main.sqlite_schema where type = 'trigger'",
    );
    for name in strings(
        to,
        "select name from main.sqlite_schema where type = 'trigger'",
    ) {
        to.execute_batch(&format!("drop trigger main.{}", quote(&name)))
            .unwrap();
    }
    let mut result = Ok(());
    for table in tables(to) {
        if !old.contains(&table) {
            continue;
        }
        let there = all_columns(&source, &table);
        let mut both: Vec<(String, String)> = columns(to, &table)
            .into_iter()
            .filter(|name| there.contains(name))
            .map(|name| (quote(&name), quote(&name)))
            .collect();
        if let (Some(new), Some(own)) = (rowid(to, &table), rowid(&source, &table)) {
            let name = table.replace('\'', "''");
            // The key may be the rowid under another name.
            let count = format!(
                "select count(*) from pragma_table_xinfo('{name}') where pk > 0 and lower(type) = 'integer'"
            );
            let keys = format!("select count(*) from pragma_table_xinfo('{name}') where pk > 0");
            let number = |sql: &str| to.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
            let alias = (number(&count) == 1 && number(&keys) == 1)
                .then(|| {
                    strings(
                        to,
                        &format!("select name from pragma_table_xinfo('{name}') where pk > 0"),
                    )
                })
                .map(|names| quote(&names[0]));
            if !alias.is_some_and(|alias| both.iter().any(|(name, _)| *name == alias)) {
                both.push((new.into(), own.into()));
            }
        }
        if both.is_empty() {
            continue;
        }
        let into: Vec<_> = both.iter().map(|(name, _)| name.as_str()).collect();
        let from: Vec<_> = both.iter().map(|(_, name)| name.as_str()).collect();
        let text = table.replace('\'', "''");
        let keys = strings(
            &source,
            &format!("select name from pragma_table_xinfo('{text}') where pk > 0 order by pk"),
        );
        let keys: Vec<_> = keys.iter().map(|name| quote(name)).collect();
        let order = match rowid(&source, &table) {
            Some(rowid) => format!("order by {rowid}"),
            None if keys.is_empty() => String::new(),
            None => format!("order by {}", keys.join(", ")),
        };
        let sql = format!(
            "insert or abort into main.{name} ({}) select {} from old.{name} {order}",
            into.join(", "),
            from.join(", "),
            name = quote(&table)
        );
        if let Err(error) = to.execute_batch(&sql) {
            result = Err(format!("{error}\n{sql}"));
            break;
        }
    }
    for sql in triggers {
        to.execute_batch(&sql).unwrap();
    }
    to.execute_batch("detach old").unwrap();
    result
}

fn statements(made: &[Made]) -> String {
    let all = made.iter().flat_map(|made| &made.sql);
    // The last line can be a comment.
    all.fold(String::new(), |text, sql| text + sql + "\n;\n")
}

/// Whether SQLite takes it.
fn works(sql: &str) -> bool {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(sql).is_ok()
}

/// Returns whether the rows went along.
fn try_pair(seed: u64) -> Option<bool> {
    let mut dice = Dice(seed);
    let (a, b) = (
        statements(&schema(&mut dice)),
        statements(&schema(&mut dice)),
    );
    if !works(&a) || !works(&b) {
        return None;
    }
    let mut went = false;
    for (from, to) in [(&a, &b), (&b, &a)] {
        let (source, target) = (File::new(from), File::new(to));
        fill(&mut dice, &source.other());
        let (now, wanted) = (read(&source.connection), read(&target.connection));
        let plan = plan(&source.connection, &now, &wanted);
        let script = plan.to_string();
        let say =
            |what: &str| format!("seed {seed}: {what}\n\nfrom\n{from}\nto\n{to}\nby\n{script}");

        let before = state(&source.other());
        let counts: Vec<_> = tables(&source.other())
            .into_iter()
            .map(|table| (violations(&source.other(), &table), table))
            .collect();
        let expected = expected(&source.path, &target.other());
        let steps = plan.steps.clone();
        let result = play(&source.connection, plan);
        let (source_db, target_db) = (source.other(), target.other());
        match result {
            Ok(()) => {
                if let Err(error) = expected {
                    // A default of a new column has rows of its own to fit.
                    panic!("{}", say(&format!("should have failed: {error}")));
                }
                went = true;
                let (now, wanted) = (read(&source.connection), read(&target.connection));
                let left = self::plan(&source.connection, &now, &wanted);
                assert!(
                    left.steps.is_empty(),
                    "{}",
                    say(&format!("still to do:\n{left}"))
                );
                assert_eq!(tables(&source_db), tables(&target_db), "{}", say("tables"));
                for table in tables(&target_db) {
                    let (is, should) = (rows(&source_db, &table), rows(&target_db, &table));
                    let new = !counts.iter().any(|(_, name)| *name == table);
                    if !new {
                        assert_eq!(is, should, "{}", say(&format!("rows of {table}")));
                    }
                    let now = violations(&source_db, &table);
                    let was = counts.iter().find(|(_, name)| *name == table);
                    if let (Some(now), Some((Some(was), _))) = (now, was) {
                        assert!(now <= *was, "{}", say(&format!("references of {table}")));
                    }
                }
                let check: String = source_db
                    .query_row("pragma integrity_check", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(check, "ok", "{}", say("integrity"));
            }
            Err(error) => {
                assert_eq!(
                    state(&source_db),
                    before,
                    "{}",
                    say("changed though it failed")
                );
                let mut text = error.to_string();
                if let ApplyError::Failed { step: Some(ix), .. } = error {
                    write!(text, "\nat {}", steps[ix].step.sql).unwrap();
                }
                let is_reference =
                    text.contains("would refer to rows") || text.contains("foreign key mismatch");
                assert!(
                    expected.is_err() || is_reference,
                    "{}",
                    say(&format!("failed: {text}"))
                );
            }
        }
    }
    Some(went)
}

#[test]
fn random_tables_become_others() {
    let seeds = match std::env::var("OTTERBASE_TEST_SEEDS") {
        Ok(text) => {
            let (from, to) = text.split_once("..").unwrap();
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => 0..150_u64,
    };
    let (mut tried, mut went) = (0, 0);
    for seed in seeds.clone() {
        if let Some(moved) = try_pair(seed) {
            tried += 1;
            went += usize::from(moved);
        }
    }
    println!("{tried} pairs, {went} with rows");
    let count = seeds.count();
    assert!(
        count < 50 || tried > count / 4 && went > tried / 4,
        "{tried} {went}"
    );
}

/// What the designer does: other names, other types, columns that go or come.
fn try_design(seed: u64) -> Option<bool> {
    let mut dice = Dice(seed ^ 0xdead_beef);
    let made = schema(&mut dice);
    let sql = statements(&made);
    if made.len() < 2 || !works(&sql) {
        return None;
    }
    let file = File::new(&sql);
    fill(&mut dice, &file.other());
    let all = tables(&file.other());
    let table = all[dice.below(all.len())].clone();
    let what = Introspect {
        schemas: Schemas::Named(vec!["main".into()]),
        definitions: true,
        only: Some(ObjectRef::new(
            ObjectKind::Relation(RelationKind::Table),
            ObjectName::new("main", table.clone()),
        )),
        dependents: true,
        ..Introspect::default()
    };
    let read = || {
        let read = file.connection.introspect(what.clone()).recv_blocking();
        std::sync::Arc::new(read.unwrap().unwrap())
    };
    let ddl = file.connection.ddl().unwrap();
    let baseline = read();
    let mut design = TableDesign::open(baseline.clone(), &ObjectName::new("main", table.clone()))?;
    assert!(!design.is_changed(), "seed {seed}\n{sql}");
    let none = design.plan(ddl, &ChangeOptions::default()).unwrap();
    assert!(
        none.steps.is_empty(),
        "seed {seed}: something to do\n{none}\n{sql}"
    );
    let old_names = design.names.clone();
    let count = old_names.len();
    let (first, second) = (dice.below(count), dice.below(count));
    let mut is_moved = false;
    match dice.below(4) {
        0 => design.names[first] = "new \"name\"".into(),
        1 => design.names.swap(first, second),
        2 => is_moved = design.move_column(ddl, first, second),
        _ => {}
    }
    if dice.one_in(3) {
        design.name.name = "the new one".into();
    }
    if dice.one_in(3) {
        design.add_column(count);
        let ix = design.names.len() - 1;
        design.names[ix] = "added".into();
        design.table.columns[ix].type_name = "text".into();
    }
    if dice.one_in(4) && !design.table.constraints.is_empty() {
        design.table.constraints.pop();
    }
    let _ = is_moved;
    if !design.problems(ddl).is_empty() {
        return None;
    }
    let plan = design.plan(ddl, &ChangeOptions::default())?;
    let script = plan.to_string();
    let say = |what: &str| format!("seed {seed}: {what}\n\nin\n{sql}\nby\n{script}");
    let is_same_names = design
        .table
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    let before = state(&file.other());
    // By key, in the order that they have afterwards.
    let values = |db: &rusqlite::Connection, table: &str, names: &[String]| {
        let parts: Vec<_> = names
            .iter()
            .map(|own| format!("typeof({0}) || quote({0})", quote(own)))
            .collect();
        let mut rows = strings(
            db,
            &format!(
                "select {} from {}",
                parts.join(" || ' | ' || "),
                quote(table)
            ),
        );
        rows.sort();
        rows
    };
    let kept: Vec<(String, String)> = is_same_names
        .iter()
        .zip(&design.names)
        .filter(|(key, _)| old_names.contains(key))
        .map(|(key, name)| (key.clone(), name.clone()))
        .collect();
    let (old, new): (Vec<_>, Vec<_>) = kept.into_iter().unzip();
    let was = values(&file.other(), &table, &old);
    let baseline = Baseline {
        what: what.clone(),
        catalog: baseline,
    };
    match block_on(apply(&file.connection, plan, Some(baseline)).finish()) {
        Ok(_) => {
            let db = file.other();
            let is = values(&db, &design.name.name, &new);
            assert_eq!(was, is, "{}", say("rows"));
            // Views and triggers still work.
            db.execute_batch("create table zz (a); alter table zz rename to zzz; drop table zzz")
                .unwrap_or_else(|e| panic!("{}", say(&e.to_string())));
            let mut again = what.clone();
            again.only.as_mut().unwrap().name = design.name.clone();
            let now = file
                .connection
                .introspect(again)
                .recv_blocking()
                .unwrap()
                .unwrap();
            let wanted = design.changed(ddl).to;
            let left = self::plan(&file.connection, &now, &wanted);
            assert!(
                left.steps.is_empty(),
                "{}",
                say(&format!("still to do:\n{left}"))
            );
            Some(true)
        }
        Err(error) => {
            assert_eq!(
                state(&file.other()),
                before,
                "{}",
                say("changed though it failed")
            );
            Some(match error {
                ApplyError::Failed { ref error, .. }
                    if error.message.contains("would refer to rows")
                        || error.message.contains("foreign key mismatch")
                        // Only if a column is called that.
                        || error.message.contains("cannot rename from rowid alias")
                        // SQLite's own check of what it wrote.
                        || error.message.contains("after rename") =>
                {
                    false
                }
                error => panic!("{}", say(&format!("{error:?}"))),
            })
        }
    }
}

#[test]
fn random_tables_are_designed() {
    let seeds = match std::env::var("OTTERBASE_TEST_SEEDS") {
        Ok(text) => {
            let (from, to) = text.split_once("..").unwrap();
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => 0..150_u64,
    };
    let results: Vec<_> = seeds.filter_map(try_design).collect();
    let went = results.iter().filter(|went| **went).count();
    println!("{} designs, {went} applied", results.len());
}
