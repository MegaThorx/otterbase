//! Plans, maintenance, settings, and looking for a value.

use std::time::Duration;

use otterbase_core::{Connection, Session, admin::*, catalog::ObjectName};

use crate::{
    File, all,
    common::{block_on, fetch},
    one, run,
};

fn admin(connection: &Connection) -> &'static dyn Administration {
    connection.driver().administration().unwrap()
}

const ESTIMATE: ExplainOptions = ExplainOptions {
    analyze: false,
    generic: false,
};

fn plan(file: &File, session: &Session, sql: &str) -> Plan {
    let admin = admin(&file.connection);
    let explain = admin.explain(session.server(), sql, ESTIMATE).unwrap();
    let lines = all(session, &explain);
    let lines: Vec<_> = lines.iter().map(|row| row.join("\t")).collect();
    admin.read_plan(&lines.join("\n")).unwrap()
}

#[test]
fn shows_plans() {
    let file = File::new(
        "create table customers (id integer primary key, name text);
         create table \"or ders\" (id integer primary key, customer integer, total real);
         create index by_customer on \"or ders\" (customer);
         create table notes (customer integer, text text);
         create virtual table words using fts5(word);",
    );
    let session = file.session();
    let titles = |sql: &str| -> Vec<String> {
        let plan = plan(&file, &session, sql);
        plan.nodes.iter().skip(1).map(PlanNode::title).collect()
    };
    assert_eq!(
        titles(
            "select c.name, sum(total) from customers c join \"or ders\" o on o.customer = c.id \
             group by c.name order by 2"
        ),
        [
            "Read all rows on o",
            "Find by row number on c",
            "Sort for GROUP BY",
            "Sort for ORDER BY"
        ]
    );
    assert_eq!(
        titles("delete from customers where id = 1"),
        ["Find by row number on customers"]
    );
    assert_eq!(
        titles("select * from words where words match 'a'"),
        ["Virtual table on words"]
    );
    // Without anything to look at, there are no steps.
    assert!(titles("insert into notes values (1, 'a')").is_empty());

    let sql = "select * from customers as c join notes n on n.customer = c.id + 0";
    let plan = plan(&file, &session, sql);
    let admin = admin(&file.connection);
    let facts = block_on(admin.plan_facts(&session, sql, &plan)).unwrap();
    let tips = admin.plan_tips(&plan, &facts);
    assert_eq!(tips.len(), 1, "{}", plan.text);
    let create = tips[0].sql.as_ref().unwrap();
    run(&session, create);
    assert_eq!(
        one(
            &session,
            "select name from sqlite_schema where tbl_name = 'notes' and type = 'index'"
        ),
        "notes_customer_idx"
    );
    let measured = ExplainOptions {
        analyze: true,
        ..ESTIMATE
    };
    assert!(admin.explain(session.server(), sql, measured).is_err());
    assert!(admin.explain(session.server(), "vacuum", ESTIMATE).is_err());
}

fn search(file: &File, text: &str, kind: MatchKind, case_sensitive: bool) -> Vec<String> {
    let session = file.session();
    let admin = admin(&file.connection);
    let search = ValueSearch {
        text: text.into(),
        kind,
        case_sensitive,
        types: SearchType::ALL.to_vec(),
        rows_per_table: 10,
        time_per_table: Duration::from_secs(10),
    };
    for setting in admin.search_settings(session.server(), &search) {
        run(&session, &setting);
    }
    let mut found = Vec::new();
    for table in block_on(admin.searchable(&session, &[])).unwrap() {
        let query = admin.search_table(&search, &table).unwrap();
        let rows = fetch(&session, &query.sql).unwrap();
        for row in rows.iter() {
            let hit = query.hit(&table.name, row);
            let place = hit.condition(file.connection.driver().dialect());
            let count = one(
                &session,
                &format!("select count(*) from {} where {}", table.name, place),
            );
            assert_eq!(count, "1", "{place}");
            for (column, text) in &hit.matches {
                found.push(format!("{}.{column}: {text}", table.name.name));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn looks_for_values_of_any_kind() {
    let file = File::new(
        "create table a (id integer primary key, name text, data);
         insert into a values (1, 'Ärger 100%', 5), (2, 'ärger 100', '5'), (3, 'x', x'c384');
         create table b (k text primary key, v integer) without rowid;
         insert into b values ('it''s', 5), ('n', 'not a number');
         create table c (word text);
         insert into c values ('five 5'), ('Five');
         create virtual table f using fts5(body);
         insert into f values ('a five here');",
    );
    let find = |text, kind, case| search(&file, text, kind, case);
    assert_eq!(
        find("5", MatchKind::Equals, false),
        ["a.data: 5", "a.data: 5", "b.v: 5"]
    );
    assert_eq!(
        find("five", MatchKind::Contains, false),
        ["c.word: Five", "c.word: five 5", "f.body: a five here"]
    );
    assert_eq!(
        find("five", MatchKind::StartsWith, true),
        ["c.word: five 5"]
    );
    assert_eq!(
        find("ÄRGER", MatchKind::StartsWith, false),
        ["a.name: Ärger 100%", "a.name: ärger 100"]
    );
    assert_eq!(
        find("0%", MatchKind::Contains, false),
        ["a.name: Ärger 100%"]
    );
    assert_eq!(
        find("not", MatchKind::StartsWith, false),
        ["b.v: not a number"]
    );
    assert_eq!(find("it's", MatchKind::Equals, true), ["b.k: it's"]);
    assert_eq!(find("^.ive$", MatchKind::Pattern, false), ["c.word: Five"]);
}

#[test]
fn looks_after_tables() {
    let file = File::new(
        "create table parents (id integer primary key, name text);
         create index one on parents (name);
         create index two on parents (name);
         create unique index three on parents (name desc);
         create table children (id integer primary key, parent integer references parents (id));
         create table plain (a text primary key) without rowid;
         with recursive n (i) as (select 1 union all select i + 1 from n where i < 2000)
         insert into parents select i, 'n' || i from n;
         pragma foreign_keys = off;
         insert into children values (1, 1), (2, 9999);",
    );
    let session = file.session();
    let admin = admin(&file.connection);
    let tables = block_on(admin.table_health(&session)).unwrap();
    let parents = tables.iter().find(|it| it.name.name == "parents").unwrap();
    assert_eq!(parents.live_rows, 2000.);
    assert!(parents.needs_analyze());
    assert!(parents.bytes.unwrap() > 0. && parents.index_bytes.unwrap() > 0.);

    let report = block_on(admin.index_health(&session)).unwrap();
    let same: Vec<_> = report
        .indexes
        .iter()
        .map(|it| (it.name.name.as_str(), it.same_as.as_deref(), it.is_unused()))
        .collect();
    assert!(same.contains(&("two", Some("one"), false)), "{same:?}");
    assert!(same.contains(&("one", None, false)), "{same:?}");
    assert!(same.contains(&("three", None, false)), "{same:?}");
    let two = report.indexes.iter().find(|it| it.name.name == "two");
    run(&session, &admin.drop_index(two.unwrap()).unwrap());

    let table = MaintenanceTarget::Table(ObjectName::new("main", "parents"));
    let sql = |task: &MaintenanceTask, target| admin.maintenance(session.server(), task, target);
    let vacuum = MaintenanceTask::Vacuum {
        full: false,
        analyze: true,
        freeze: false,
    };
    assert_eq!(sql(&vacuum, Some(&table)), None);
    for task in [
        vacuum,
        MaintenanceTask::Analyze,
        MaintenanceTask::Reindex {
            concurrently: false,
        },
    ] {
        run(&session, &sql(&task, None).unwrap());
    }
    for task in [
        MaintenanceTask::Analyze,
        MaintenanceTask::Reindex { concurrently: true },
    ] {
        run(&session, &sql(&task, Some(&table)).unwrap());
    }
    let tables = block_on(admin.table_health(&session)).unwrap();
    assert!(tables.iter().all(|table| !table.needs_analyze()));

    for extended in [false, true] {
        let check = MaintenanceTask::Check { extended };
        for (target, expected) in [(Some(&table), 0), (None, 1)] {
            let sql = sql(&check, target).unwrap();
            let mut problems = Vec::new();
            for statement in sql.split("; ") {
                let rows = fetch(&session, statement).unwrap();
                problems.extend(admin.maintenance_report(&rows).problems);
            }
            assert_eq!(problems.len(), expected, "{problems:?}");
            if expected > 0 {
                assert_eq!(
                    problems[0],
                    "Row 2 of children refers to a row of parents that isn't there."
                );
            }
        }
    }
}

#[test]
fn every_setting_can_be_changed() {
    let file = File::new("create table a (b); insert into a values (1), (2);");
    let admin = admin(&file.connection);
    let read = |session: &Session| block_on(admin.settings(session)).unwrap();
    let value = |name: &str| {
        let session = file.session();
        let settings = read(&session);
        let setting = settings.into_iter().find(|it| it.name == name);
        setting.unwrap().value
    };
    let first = {
        let session = file.session();
        read(&session)
    };
    // Others that only look don't stand in the way.
    let idle = file.session();
    assert_eq!(one(&idle, "select count(*) from a"), "2");
    // The journal last, as pages can't change their size after it.
    for name in ["auto_vacuum", "page_size", "journal_mode"] {
        let setting = first.iter().find(|it| it.name == name).unwrap();
        assert!(!setting.choices.is_empty(), "{name}");
        for choice in &setting.choices {
            run(&file.session(), &choice.sql);
            assert_eq!(value(name), choice.label, "{}", choice.sql);
        }
    }
    let session = file.session();
    let settings = read(&session);
    for name in ["journal_mode", "page_size"] {
        let setting = settings.iter().find(|it| it.name == name).unwrap();
        assert!(setting.choices.is_empty(), "{name}");
    }
    assert_eq!(one(&session, "select count(*) from a"), "2");
}
