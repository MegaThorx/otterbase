use std::sync::Arc;

use super::*;
use crate::{
    catalog::{Catalog, Column, Relation, Routine, Schema},
    postgres::PostgresDialect,
};

fn read(sql: &str) -> Analysis {
    analyze(sql, 0..sql.len(), &PostgresDialect)
}

/// Every reference as `kind:text`, in the order of the text.
fn references(sql: &str) -> Vec<String> {
    let kind = |kind| match kind {
        ReferenceKind::Table => "t",
        ReferenceKind::Column => "c",
        ReferenceKind::TargetColumn => "s",
        ReferenceKind::Function => "f",
        ReferenceKind::Type => "y",
    };
    let analysis = read(sql);
    let names = analysis.references.iter();
    names
        .map(|name| format!("{}:{}", kind(name.kind), &sql[name.range.clone()]))
        .collect()
}

#[track_caller]
fn check(sql: &str, expected: &str) {
    assert_eq!(references(sql).join(" "), expected, "{sql}");
}

#[test]
fn queries() {
    check("select 1", "");
    check(
        "select a, t.b, s.t.c, \"D e\" from s.t as x (y) where a = b and not c order by d desc nulls last limit 1",
        "c:a c:t.b c:s.t.c c:\"D e\" t:s.t c:a c:b c:c c:d",
    );
    check(
        "select count(*), sum(a) filter (where b), rank() over (partition by c order by d rows between unbounded preceding and current row) r from t",
        "f:count f:sum c:a c:b f:rank c:c c:d t:t",
    );
    check(
        "select case when a then b else c end x, d::numeric(10,2) y, cast(e as int[]), extract(year from f), g is distinct from h, date '2020-01-01', i at time zone 'x' from t",
        "c:a c:b c:c c:d y:numeric c:e y:int f:extract c:year c:f c:g c:h c:i t:t",
    );
    check(
        "select a[1:n], b->>'x', :name, $1, ${c}, x between y and z, left(a, 1) from t",
        "c:a c:n c:b c:x c:y c:z c:a t:t",
    );
}

#[test]
fn joins() {
    check(
        "select * from a join b on a.x = b.x left join c using (y) cross join d, lateral (select a.z) e natural join f where g",
        "t:a t:b c:a.x c:b.x t:c c:y t:d c:a.z t:f c:g",
    );
    let sql = "select * from (a join b on true) join generate_series(1, n) with ordinality s (i, o) on i = 1";
    check(sql, "t:a t:b f:generate_series c:n c:i");
    let analysis = read(sql);
    let sources = &analysis.scopes[0].sources;
    assert_eq!(sources.len(), 3);
    assert_eq!(sources[2].name(), Some("s"));
    assert_eq!(sources[2].columns.len(), 2);
}

#[test]
fn changes_of_rows() {
    check(
        "insert into s.t (a, b) values (c, lower(d)) on conflict (a) do update set b = excluded.b where t.a > 1 returning id",
        "t:s.t s:a s:b c:c f:lower c:d c:a s:b c:excluded.b c:t.a c:id",
    );
    check(
        "insert into t (a) select b from u where c",
        "t:t s:a c:b t:u c:c",
    );
    check("insert into t values (1)", "t:t");
    check(
        "update t x set a = b, (c, d) = (select 1, e from u) from v where x.f = v.f",
        "t:t s:a c:b s:c s:d c:e t:u t:v c:x.f c:v.f",
    );
    check(
        "delete from only t using u where t.a = u.a returning *",
        "t:t t:u c:t.a c:u.a",
    );
    check(
        "merge into t using u on t.a = u.a when matched and u.b then update set c = u.c when not matched then insert (a, c) values (u.a, 1)",
        "t:t t:u c:t.a c:u.a c:u.b s:c c:u.c s:a s:c c:u.a",
    );
}

#[test]
fn definitions() {
    check("create view v as select a from t", "c:a t:t");
    check(
        "create table n as with x as (select 1) select * from x",
        "t:x",
    );
    check("alter table s.t add column a int", "t:s.t");
    check("drop table if exists t", "t:t");
    check("create index i on t (a, lower(b))", "t:t c:a f:lower c:b");
    check("truncate t", "t:t");
    check("explain (analyze, buffers) select a from t", "c:a t:t");
    check("grant select on t to somebody", "t:t");
}

#[test]
fn scopes() {
    let sql = "with a as (select x from t), b (y) as (select 1 from a) \
               select (select z from c where c.i = d.i) from b d union select 2 from e";
    let analysis = read(sql);
    let at = |text: &str| analysis.scope_at(sql.find(text).unwrap());
    let inner = at("z from c");
    let names = |from| -> Vec<_> {
        let sources = analysis.sources(from);
        sources.filter_map(|(_, source)| source.name()).collect()
    };
    assert_eq!(names(inner), ["c", "d"]);
    assert_eq!(names(at("2 from e")), ["e"]);
    assert_eq!(names(at("1 from a")), ["a"]);
    let ctes = |from| -> Vec<_> {
        analysis
            .ctes(from)
            .map(|cte| cte.name.text.as_str())
            .collect()
    };
    assert_eq!(ctes(inner), ["b", "a"]);
    assert_eq!(ctes(at("2 from e")), ["b", "a"]);
    assert_eq!(ctes(at("1 from a")), ["a"]);
    assert_eq!(ctes(at("x from t")), [""; 0]);

    // A subquery in `from` doesn't see its neighbours, but what is outside.
    let sql = "select (select 1 from a, (select q) s, lateral (select r) l) from o";
    let analysis = read(sql);
    let names = |text: &str| -> Vec<_> {
        let sources = analysis.sources(analysis.scope_at(sql.find(text).unwrap()));
        sources.filter_map(|(_, source)| source.name()).collect()
    };
    assert_eq!(names("q)"), ["o"]);
    assert_eq!(names("r)"), ["a", "s", "l", "o"]);
}

#[test]
fn clauses() {
    let sql = "select a from t join u on x where y group by z order by w limit 1";
    let analysis = read(sql);
    let clause = |text: &str| {
        let at = sql.find(text).unwrap();
        analysis.scopes[0].clause_at(at).map(|span| span.clause)
    };
    assert_eq!(clause("a from"), Some(Clause::Select));
    assert_eq!(clause("t join"), Some(Clause::From));
    assert_eq!(clause("u on"), Some(Clause::From));
    assert_eq!(clause("x where"), Some(Clause::On));
    assert_eq!(clause("y group"), Some(Clause::Where));
    assert_eq!(clause("z order"), Some(Clause::GroupBy));
    assert_eq!(clause("w limit"), Some(Clause::OrderBy));
}

#[test]
fn half_typed() {
    check("select u. from users u", "c:u t:users");
    check("select from t", "t:t");
    check("select a, from t where", "c:a t:t");
    check("select * from", "");
    check("select * from a join", "t:a");
    check("select * from a join b on a. where c", "t:a t:b c:a c:c");
    check("select sum(a from t where b", "f:sum c:a t:t c:b");
    check("select * from (select a from t", "c:a t:t");
    check("select a from t select b from u", "c:a t:t c:b t:u");
    check("insert into t (a,", "t:t s:a");
    check("insert into t (", "t:t");
    check("update t set", "t:t");
    check("with a as (select b from c", "c:b t:c");
    check("select a.\"b from t", "c:a.\"b from t");
}

#[test]
fn names_are_read_as_the_database_does() {
    let analysis = read("select Abc, \"Abc\", \"a\"\"b\" from t");
    let names: Vec<_> = analysis.references[..3]
        .iter()
        .map(|name| name.path[0].text.as_str())
        .collect();
    assert_eq!(names, ["abc", "Abc", "a\"b"]);
}

#[test]
fn every_cut_of_a_text_is_handled() {
    let sql = "with recursive a (x) as not materialized (select 1 union all select x + 1 from a) \
               insert into é.t (b) select case when f(x, (select 1)) then y::int[] end \"🦦\" from a \
               left join (b join c on true) on a.x in (1, 2) where exists (select) group by 1; merge \
               into t using u on x when matched then update set (a, b) = (1, 2) returning t.*";
    for (start, _) in sql.char_indices() {
        for (len, _) in sql[start..].char_indices() {
            let part = &sql[start..start + len];
            let analysis = read(part);
            for (ix, scope) in analysis.scopes.iter().enumerate() {
                assert!(scope.parent.is_none_or(|parent| parent.0 < ix), "{part}");
                assert!(scope.range.start <= scope.range.end, "{part}");
                assert!(part.get(scope.range.clone()).is_some(), "{part}");
                for clause in &scope.clauses {
                    assert!(clause.range.start <= clause.range.end, "{part}");
                }
            }
            for name in &analysis.references {
                assert!(part.get(name.range.clone()).is_some(), "{part}");
            }
        }
    }
}

#[test]
fn deep_nesting_is_no_problem() {
    for piece in ["(", "(select ", "a(", "case ", "with a as (", "from ("] {
        read(&format!("select {}", piece.repeat(5_000)));
    }
}

fn catalog() -> Catalog {
    let relation = |name: &str, columns: &[(&str, &str)]| Relation {
        name: name.into(),
        columns: columns
            .iter()
            .map(|(name, type_name)| Column {
                name: (*name).into(),
                type_name: (*type_name).into(),
                ..Column::default()
            })
            .collect(),
        ..Relation::default()
    };
    let routine = |name: &str, returns: &str| Routine {
        name: name.into(),
        returns: Some(returns.into()),
        ..Routine::default()
    };
    let schema = |name: &str, relations, routines| {
        Arc::new(Schema {
            name: name.into(),
            loaded: true,
            relations,
            routines,
            ..Schema::default()
        })
    };
    Catalog {
        schemas: vec![
            schema("other", vec![relation("orders", &[("x", "text")])], vec![]),
            schema(
                "public",
                vec![
                    relation("orders", &[("id", "integer"), ("customer", "integer")]),
                    relation("users", &[("id", "integer"), ("name", "text")]),
                ],
                vec![
                    routine("one", "SETOF text"),
                    routine("pair", "TABLE(a integer, b numeric(10,2))"),
                ],
            ),
        ],
        server: None,
    }
}

/// The columns the whole statement returns, as `name type`.
fn output(sql: &str) -> Option<String> {
    let (analysis, catalog) = (read(sql), catalog());
    let resolver = Resolver {
        analysis: &analysis,
        catalog: &catalog,
        search_path: &["public".into()],
    };
    let query = analysis
        .scopes
        .iter()
        .position(|scope| scope.kind == ScopeKind::Select && scope.range.end == sql.len())?;
    let columns = resolver.output(ScopeId(query))?;
    let columns = columns
        .iter()
        .map(|column| format!("{} {}", column.name, column.type_name));
    Some(columns.collect::<Vec<_>>().join(", "))
}

#[test]
fn columns_are_followed_through_queries() {
    for (sql, expected) in [
        ("select * from orders", "id integer, customer integer"),
        ("select * from other.orders", "x text"),
        (
            "select o.*, name as n from orders o, users",
            "id integer, customer integer, n text",
        ),
        (
            "select * from (select id as a, 1 as b from users) s",
            "a integer, b ",
        ),
        (
            "select * from (select id, name from users) s (x)",
            "x integer, name text",
        ),
        (
            "with c as (select name from users) select * from c",
            "name text",
        ),
        (
            "with c (z) as (select name from users) select c.z from c",
            "z text",
        ),
        (
            "with recursive c (n) as (select 1 union select n + 1 from c) select * from c",
            "n ",
        ),
        ("select * from pair(1) f", "a integer, b numeric(10,2)"),
        ("select * from one()", "one text"),
        (
            "select count(*), id::text, lower(name) from users",
            "count , id text, lower ",
        ),
        ("select (select u.name) from users u", "?column? "),
    ] {
        assert_eq!(output(sql).as_deref(), Some(expected), "{sql}");
    }
    assert_eq!(output("select * from missing"), None);
}

#[test]
fn queries_that_grow_without_an_end_are_given_up() {
    let mut sql = "with a0 as (select 1 as x, 2 as y)".to_owned();
    for ix in 1..40 {
        let before = ix - 1;
        sql += &format!(", a{ix} as (select * from a{before} b, a{before} c)");
    }
    sql += " select * from a39";
    assert_eq!(output(&sql), None);
}

#[test]
fn what_is_nested_too_deeply_is_left_unread() {
    // Each of these took a piece of the stack for every level.
    for open in [
        "select 1 union (",
        "explain (",
        "insert into t (",
        "with a as (",
    ] {
        read(&open.repeat(100_000));
    }
    // And this one was walked along once for each parenthesis.
    read(&"(".repeat(100_000));
    let sql = format!("{}select a from t", "select 1 union (".repeat(50));
    assert_eq!(references(&sql), ["c:a", "t:t"]);
}
