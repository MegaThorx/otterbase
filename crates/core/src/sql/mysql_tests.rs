//! What is different about the SQL of MySQL and MariaDB.

use std::sync::Arc;

use super::{
    analysis::{Analysis, ReferenceKind, Resolver, analyze},
    complete::{Completions, Request, complete},
    format::{FormatOptions, KeywordCase, format, same_meaning},
    params::parameters,
};
use crate::{
    Dialect,
    catalog::{Catalog, Column, ForeignKey, ObjectName, Relation, Routine, Schema},
    dialect::tokens,
    mysql::MySqlDialect,
};

fn read(sql: &str) -> Analysis {
    analyze(sql, 0..sql.len(), &MySqlDialect)
}

#[track_caller]
fn check_names(sql: &str, expected: &str) {
    let analysis = read(sql);
    let names = analysis.references.iter().map(|name| {
        let kind = match name.kind {
            ReferenceKind::Table => "t",
            ReferenceKind::Column => "c",
            ReferenceKind::TargetColumn => "s",
            ReferenceKind::Function => "f",
            ReferenceKind::Type => "y",
        };
        format!("{kind}:{}", &sql[name.range.clone()])
    });
    assert_eq!(names.collect::<Vec<_>>().join(" "), expected, "{sql}");
}

#[test]
fn names_in_queries() {
    check_names(
        "select sql_no_cache `a b`, t.`c``d`, \"text\", @x, @@session.sql_mode, _utf8mb4'x' from `t` # c\n where a",
        "c:`a b` c:t.`c``d` t:`t` c:a",
    );
    check_names(
        "select date_add(a, interval 1 day), if(b, 1, 2), left(c, 2), cast(d as char(3)), CAST(e AS json), f->>'$.x' from t",
        "f:date_add c:a c:b c:c f:cast c:d f:CAST c:e y:json c:f t:t",
    );
    check_names(
        "select a from t partition (p0) x use index (i, j) join u force index for join (k) on x.a = u.a straight_join v on b = c where d",
        "c:a t:t t:u c:x.a c:u.a t:v c:b c:c c:d",
    );
    check_names(
        "select a, count(*) from t group by a with rollup having b order by c limit 1, 2 for update",
        "c:a f:count t:t c:a c:b c:c",
    );
    check_names(
        "select a from t where match (b) against ('x' in boolean mode) collate utf8mb4_bin lock in share mode",
        "c:a t:t c:b f:against",
    );
    check_names(
        "select group_concat(distinct a order by b separator ', '), @n := @n + c from t",
        "f:group_concat c:a c:b c:c t:t",
    );
}

#[test]
fn names_in_changes() {
    check_names(
        "insert ignore into t (a, b) values (1, 2) as new on duplicate key update a = values(a) + 1, b = new.b",
        "t:t s:a s:b s:a c:a s:b c:new.b",
    );
    check_names("replace into t set a = 1, b = c", "t:t s:a s:b c:c");
    check_names("replace into t (a) select b from u", "t:t s:a c:b t:u");
    check_names(
        "update t a join u b on a.id = b.id set a.x = b.y where b.z order by c limit 3",
        "t:t t:u c:a.id c:b.id c:a.x c:b.y c:b.z c:c",
    );
    check_names(
        "delete a, b.* from t a join u b on a.x = b.x where c",
        "t:a t:b t:t t:u c:a.x c:b.x c:c",
    );
    check_names("delete quick from t where a", "t:t c:a");
    check_names("describe t", "t:t");
    check_names("describe select a from t", "c:a t:t");
    check_names("show index from t", "t:t");
    check_names("lock tables t read", "t:t");
    check_names(
        "create procedure p() begin select a from t; if x then update t set b = 1; end if; end",
        "c:a t:t t:t s:b",
    );
}

fn catalog() -> Catalog {
    let column = |name: &str| Column {
        name: name.into(),
        type_name: "int".into(),
        ..Column::default()
    };
    let table = |name: &str, columns: &[&str]| Relation {
        name: name.into(),
        columns: columns.iter().map(|name| column(name)).collect(),
        ..Relation::default()
    };
    let mut orders = table("Orders", &["id", "customerId", "order"]);
    orders.foreign_keys.push(ForeignKey {
        name: "buyer".into(),
        columns: vec!["customerId".into()],
        references: ObjectName::new("shop", "customers"),
        referenced_columns: vec!["id".into()],
        ..ForeignKey::default()
    });
    let schema = |name: &str, relations: Vec<Relation>| Schema {
        name: name.into(),
        loaded: true,
        relations,
        ..Schema::default()
    };
    let mut shop = schema("shop", vec![orders, table("customers", &["id", "name"])]);
    shop.routines.push(Routine {
        name: "addTax".into(),
        arguments: "price int".into(),
        returns: Some("int".into()),
        ..Routine::default()
    });
    Catalog {
        schemas: vec![
            Arc::new(schema("My Data", vec![table("t", &["a"])])),
            Arc::new(shop),
        ],
        server: None,
    }
}

#[test]
fn names_are_found_in_any_case() {
    let catalog = catalog();
    let sql = "select O.CUSTOMERID, addtax(1), count(*) from ORDERS o";
    let analysis = read(sql);
    let resolver = Resolver {
        analysis: &analysis,
        catalog: &catalog,
        search_path: &["shop".into()],
    };
    let name = &analysis.references[0];
    let (_, column) = resolver.column(name.scope, &name.path).unwrap();
    assert_eq!(column.name, "customerId");
    assert_eq!(resolver.routines(&analysis.references[1].path).len(), 1);
    let output = resolver.output(crate::sql::analysis::ScopeId(0)).unwrap();
    assert_eq!(output[2].name, "count(*)");
}

/// The cursor stands at `|`.
fn at_cursor(sql: &str) -> Completions {
    let offset = sql.find('|').unwrap();
    complete(&Request {
        sql: &sql.replacen('|', "", 1),
        offset,
        dialect: &MySqlDialect,
        catalog: &catalog(),
        search_path: &["shop".into()],
        keywords: KeywordCase::Keep,
        aliases: true,
    })
}

#[track_caller]
fn check_items(sql: &str, expected: &[&str], missing: &[&str]) {
    let found: Vec<String> = at_cursor(sql)
        .items
        .into_iter()
        .map(|item| item.insert)
        .collect();
    let has = |name: &&&str| found.iter().any(|other| other == **name);
    let lost: Vec<_> = expected.iter().filter(|name| !has(name)).collect();
    let extra: Vec<_> = missing.iter().filter(has).collect();
    assert!(
        lost.is_empty() && extra.is_empty(),
        "{sql}: no {lost:?}, but {extra:?} in {found:?}"
    );
}

#[test]
fn completions() {
    check_items("repl|", &["replace into"], &[]);
    check_items("|", &["show tables"], &["vacuum", "listen"]);
    check_items("select 1; # c\nsel|", &["select"], &[]);
    check_items("delimiter //\nselect 1; select 2//\nsel|", &["select"], &[]);
    check_items(
        "select * from |",
        &["Orders o", "customers c", "`My Data`."],
        &["only"],
    );
    check_items("select * from `Or|", &["`Orders` o"], &[]);
    check_items("select * from `My Data`.|", &["t t"], &["Orders o"]);
    check_items(
        "select | from orders",
        &["customerId", "`order`"],
        &["\"order\""],
    );
    check_items("select O.| from orders o", &["customerId"], &[]);
    check_items("select no|", &["now()"], &["nullif"]);
    check_items("select ad|", &["addTax()"], &[]);
    check_items("select group_|", &["group_concat()"], &["array_agg()"]);
    check_items("select cast(1 as da|", &["datetime"], &["timestamptz"]);
    check_items(
        "select * from Orders o join |",
        &["customers c on c.id = o.customerId"],
        &[],
    );
    check_items(
        "select * from customers c |",
        &["left join"],
        &["full join"],
    );
    check_items(
        "insert into customers (id) values (1) |",
        &["on duplicate key update"],
        &["on conflict"],
    );
    check_items(
        "insert into customers (id) values (1) on duplicate key update |",
        &["id", "name"],
        &["customerId"],
    );
    check_items("update Orders o join cust|", &["customers c"], &[]);
    check_items(
        "update Orders o join customers c on true set |",
        &["o.id", "name"],
        &[],
    );
    check_items("use |", &["shop", "`My Data`"], &["shop.", "Orders"]);
    check_items(
        "create table t (a int check (case when a then sel|",
        &[],
        &["show tables"],
    );
    check_items("create procedure p() begin sel|", &["select"], &[]);
    check_items(
        "create procedure p() begin select 1; select na| from customers; end",
        &["name"],
        &[],
    );
    for nothing in [
        "select 1 # sel|",
        "select 1 -- sel|",
        "select @a|",
        "select 'a|",
    ] {
        assert_eq!(at_cursor(nothing).items, [], "{nothing}");
    }
}

fn pretty(sql: &str) -> String {
    format(sql, &MySqlDialect, &FormatOptions::default())
        .unwrap_or_else(|| panic!("refused: {sql}"))
}

#[track_caller]
fn check_format(sql: &str, expected: &str) {
    let out = pretty(sql);
    assert_eq!(out, expected, "\n{out}\n");
    assert_eq!(pretty(&out), out, "formatting twice changes it again");
}

#[test]
fn formats() {
    check_format(
        "select `a`,if(b,1,2),@x:=@x+1,c->>'$.d' from t where a=@y and b<=>-1 # end\nlimit 1,2",
        "select `a`, if(b, 1, 2), @x := @x + 1, c ->> '$.d'\nfrom t\nwhere a = @y\n    and b <=> -1 # end\nlimit 1, 2",
    );
    check_format(
        "insert into t(a,b) values(1,2) on duplicate key update a=values(a),b=b+1",
        "insert into t(a, b)\nvalues (1, 2)\non duplicate key update a = values(a), b = b + 1",
    );
    check_format("replace into t(a) select 1", "replace into t(a)\nselect 1");
    check_format(
        "select straight_join a from t straight_join u on t.a=u.a lock in share mode",
        "select straight_join a\nfrom t\nstraight_join u on t.a = u.a\nlock in share mode",
    );
    check_format(
        "select /*! straight_join */ a--1, @@global.x from t",
        "select /*! straight_join */ a - -1, @@global.x\nfrom t",
    );
    check_format(
        "create table t (a int(11) unsigned not null, b varchar(20) comment 'x') engine=innodb",
        "create table t (\n    a int(11) unsigned not null,\n    b varchar(20) comment 'x'\n) engine = innodb",
    );
    // Whatever stands between other delimiters stays as it is.
    let script = "delimiter //\ncreate procedure p()\nbegin\n  select  1;\nend//\nselect  2 //\ndelimiter ;\n";
    check_format(&format!("{script}select  3"), &format!("{script}select 3"));
    let routine = "create trigger x before insert on t for each row begin set new.a  = 1; end;";
    check_format(routine, routine);
    let upper = FormatOptions {
        keywords: KeywordCase::Upper,
        ..FormatOptions::default()
    };
    assert_eq!(
        format("select `from`, @select from t", &MySqlDialect, &upper).unwrap(),
        "SELECT `from`, @select\nFROM t"
    );
}

#[test]
fn finds_parameters() {
    let names = |sql: &str| {
        let found = parameters(sql, &MySqlDialect).into_iter();
        found.map(|parameter| parameter.name).collect::<Vec<_>>()
    };
    assert_eq!(
        names("select :a, @b := :c, \":d\", `:e`, ${f} # :g"),
        ["a", "c", "f"]
    );
    assert_eq!(
        names("select '\\':a', x->':b', @c:=1 -- :d\n/*! :e */"),
        [""; 0]
    );
    assert_eq!(
        names("create procedure p() begin l:loop leave l; end loop; end"),
        [""; 0]
    );
}

#[test]
fn every_cut_of_a_text_is_handled() {
    let sql = "delete a, b.* from t a use index (i) join `é🦦` b on @x := 1 where match (a) against \
               ('x' in boolean mode); # c\ninsert ignore into t values (1) as n on duplicate key update a = \
               values(a); /*! x */ delimiter //\ncreate procedure p() begin select _utf8'x' collate c; end//";
    for (start, _) in sql.char_indices() {
        for (len, _) in sql[start..].char_indices() {
            let part = &sql[start..start + len];
            for name in read(part).references {
                assert!(part.get(name.range).is_some(), "{part}");
            }
            parameters(part, &MySqlDialect);
            match format(part, &MySqlDialect, &FormatOptions::default()) {
                Some(out) => assert!(same_meaning(part, &out, &MySqlDialect)),
                None => assert!(
                    tokens(part, MySqlDialect.lex_rules()).any(|token| !token.finished),
                    "refused: {part}"
                ),
            }
            if start % 7 == 0 {
                at_cursor(&format!("{part}|"));
            }
        }
    }
}

#[test]
fn a_variable_without_its_name_is_read() {
    for sql in ["select @", "select @@", "select @@session.", "select @a."] {
        read(sql);
    }
    // The parenthesis is no name.
    check_names("select (select @) from t", "t:t");
}
