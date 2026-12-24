use std::sync::Arc;

use super::*;
use crate::{
    catalog::{Column, Routine, Schema},
    driver,
};

fn catalog() -> Catalog {
    let table = |name: &str, columns: &[&str]| Relation {
        name: name.into(),
        comment: Some(format!("About {name}")),
        columns: columns
            .iter()
            .map(|name| Column {
                name: (*name).into(),
                type_name: "integer".into(),
                ..Column::default()
            })
            .collect(),
        ..Relation::default()
    };
    let feed = Routine {
        name: "feed".into(),
        arguments: "amount integer".into(),
        returns: Some("integer".into()),
        ..Routine::default()
    };
    Catalog {
        schemas: vec![Arc::new(Schema {
            name: "public".into(),
            loaded: true,
            relations: vec![
                table("otters", &["id", "name", "river_id", "Weight"]),
                table("rivers", &["id", "name"]),
            ],
            routines: vec![feed],
            ..Schema::default()
        })],
        server: None,
    }
}

/// `|` marks the cursor.
fn at<T>(marked: &str, act: impl FnOnce(&Script, usize) -> T) -> T {
    let offset = marked.find('|').expect("a cursor");
    let sql = marked.replacen('|', "", 1);
    let dialect = driver::by_id("postgres").unwrap().dialect();
    let script = Script {
        sql: &sql,
        statements: &dialect.split(&sql),
        dialect,
        catalog: &catalog(),
        search_path: &["public".into()],
    };
    act(&script, offset)
}

/// The text with `[…]` around each use.
fn uses(marked: &str) -> String {
    at(marked, |script, offset| {
        let uses = script.uses(offset).into_iter();
        let edits = uses.map(|one| {
            let text = format!("[{}]", &script.sql[one.range.clone()]);
            (one.range, text)
        });
        apply(script.sql, &edits.collect::<Vec<_>>())
    })
}

fn rename(marked: &str, new: &str) -> Result<String, String> {
    at(marked, |script, offset| {
        let edits = script.rename(offset, new)?;
        Ok(apply(script.sql, &edits))
    })
}

/// The text of the place, or the name of the object.
fn definition(marked: &str) -> Option<String> {
    at(marked, |script, offset| {
        let (_, target) = script.definition(offset)?;
        Some(match target {
            Target::Place(range) => format!("{}: {}", range.start, &script.sql[range.clone()]),
            Target::Object(object) => format!(
                "{} {}{}",
                object.kind.label(),
                object.name,
                match (object.kind, object.detail) {
                    (_, None) => String::new(),
                    (ObjectKind::Routine(_), Some(signature)) => format!("({signature})"),
                    (_, Some(part)) => format!(".{part}"),
                }
            ),
        })
    })
}

#[test]
fn finds_every_use() {
    for (marked, expected) in [
        (
            "select o|.id, o.name from otters o where o.id = 1; select o.id from otters o",
            "select [o].id, [o].name from otters [o] where [o].id = 1; select o.id from otters o",
        ),
        (
            "with a as (select id from otters) select a.id from |a join a b on a.id = b.id",
            "with [a] as (select id from otters) select [a].id from [a] join [a] b on [a].id = b.id",
        ),
        (
            "with a as (select 1 as |x) select x, a.x from a order by x",
            "with a as (select 1 as [x]) select [x], a.[x] from a order by [x]",
        ),
        (
            "with a (x) as (select 1) select |x from (select x from a) b",
            "with a ([x]) as (select 1) select [x] from (select [x] from a) b",
        ),
        (
            "select name as n from otters order by |n",
            "select name as [n] from otters order by [n]",
        ),
        (
            "select |name from otters; select o.name, r.name from otters o, rivers r; \
             update otters set name = 'x'; insert into otters (name) values ('name')",
            "select [name] from otters; select o.[name], r.name from otters o, rivers r; \
             update otters set [name] = 'x'; insert into otters ([name]) values ('name')",
        ),
        (
            "select * from |otters; delete from public.otters; select otters.id from otters",
            "select * from [otters]; delete from public.[otters]; \
             select [otters].id from [otters]",
        ),
        (
            "select |feed(1), feed(id) from otters",
            "select [feed](1), [feed](id) from otters",
        ),
        (
            "select |:a, :b, ${a}, ':a'",
            "select [:a], :b, [${a}], ':a'",
        ),
        (
            "create table t (a int); select * from |t; insert into t values (1)",
            "create table [t] (a int); select * from [t]; insert into [t] values (1)",
        ),
        (
            "select (select max(o.id) from rivers o) from otters o where |o.id = 1",
            "select (select max(o.id) from rivers o) from otters [o] where [o].id = 1",
        ),
        ("select '|name'", "select 'name'"),
    ] {
        assert_eq!(uses(marked), expected);
    }
}

#[test]
fn finds_definitions() {
    for (marked, expected) in [
        ("select |o.id from otters o", Some("24: o")),
        (
            "select o.|id from otters o",
            Some("column public.otters.id"),
        ),
        (
            "select o.id| from otters o",
            Some("column public.otters.id"),
        ),
        ("select * from |otters", Some("table public.otters")),
        ("select |feed(1)", Some("function public.feed()")),
        ("with a as (select 1) select * from |a", Some("5: a")),
        (
            "select x| from (select id as x from otters) o",
            Some("28: x"),
        ),
        (
            "select |id from (select id from otters) o",
            Some("column public.otters.id"),
        ),
        ("select :a, |:a", Some("7: :a")),
        (
            "create temp table if not exists t (); select * from |t",
            Some("32: t"),
        ),
        ("select * from |nothing", None),
        ("select |1", None),
        ("|", None),
    ] {
        assert_eq!(definition(marked).as_deref(), expected, "{marked}");
    }
}

#[test]
fn describes_names() {
    let describe = |marked: &str| at(marked, |script, offset| script.describe(offset));
    let table = describe("select * from |otters").unwrap();
    assert_eq!(table.title, "table public.otters");
    assert!(table.code.starts_with("id integer not null\nname integer"));
    assert_eq!(table.comment.as_deref(), Some("About otters"));
    let column = describe("select |river_id from otters").unwrap();
    assert_eq!(column.title, "column of public.otters");
    assert_eq!(column.code, "river_id integer not null");
    let alias = describe("select o|.id from otters o").unwrap();
    assert_eq!(alias.title, "alias of table public.otters");
    let feed = describe("select |feed(1)").unwrap();
    assert_eq!(feed.code, "feed(amount integer) returns integer");
    let query = describe("with a as (select 1) select * from |a").unwrap();
    assert_eq!(query.code, "a as (select 1)");
    assert_eq!(describe("select |1"), None);
}

#[test]
fn renames_within_a_statement() {
    for (marked, new, expected) in [
        (
            "select o|.id from otters o where exists (select from rivers r where r.id = o.id)",
            "x",
            Ok("select x.id from otters x where exists (select from rivers r where r.id = x.id)"),
        ),
        (
            "with a| as (select 1 as b) select a.b from a",
            "New One",
            Ok("with \"New One\" as (select 1 as b) select \"New One\".b from \"New One\""),
        ),
        (
            "select count(*) as |c from otters group by name order by c desc",
            "total",
            Ok("select count(*) as total from otters group by name order by total desc"),
        ),
        ("select |:a, ${a}", "b", Ok("select :b, ${b}")),
        // The column of `r` would be meant then.
        (
            "select |o.id, r.id from otters o, rivers r",
            "r",
            Err("Another name in this statement is the same already."),
        ),
        (
            "select * from |otters",
            "x",
            Err("This name belongs to the database."),
        ),
        (
            "select |:a, :b",
            "b",
            Err("There is a parameter “b” already."),
        ),
        (
            "select |:a",
            "b c",
            Err("A parameter can only have letters, digits, and underscores."),
        ),
        ("select 1 as |a", "", Err("A name can't be empty.")),
    ] {
        let expected = expected.map(str::to_owned).map_err(str::to_owned);
        assert_eq!(rename(marked, new), expected, "{marked}");
    }
}

#[test]
fn offers_changes() {
    let act = |marked: &str| {
        at(marked, |script, offset| {
            let actions = script.actions(offset).into_iter();
            let done = actions.map(|action| apply(script.sql, &action.edits));
            done.collect::<Vec<_>>()
        })
    };
    assert_eq!(
        act("select *| from otters"),
        ["select id, name, river_id, \"Weight\" from otters"]
    );
    assert_eq!(
        act("select r.|* from otters o, rivers r"),
        ["select r.id, r.name from otters o, rivers r"]
    );
    assert!(act("select *| from otters join rivers using (id)").is_empty());
    assert_eq!(
        act("select river|_id, name from otters o order by id"),
        [
            "select o.river_id, name from otters o order by id",
            "select o.river_id, o.name from otters o order by o.id",
        ]
    );
    assert_eq!(
        act("select 1 from otters|"),
        ["select 1 from public.otters"]
    );
    assert!(act("with otters as (select 1) select 1 from otters|").is_empty());
    assert!(act("select 1|").is_empty());
}
