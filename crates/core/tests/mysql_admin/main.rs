//! Looking after MySQL and MariaDB. These tests end sessions, lock things,
//! change accounts, and reset statistics, so they only run on the servers of
//! `scripts/test-admin up mysql`.

#[path = "../common/mod.rs"]
mod common;
mod roles;

use std::time::Duration;

use common::{block_on, fetch, run};
use otterbase_core::{
    Core, QueryError, Rows, Session,
    admin::{
        Activity, Administration, ExplainOptions, MaintenanceTarget, MaintenanceTask, MatchKind,
        Plan, PlanFacts, Scope, SearchType, ServerSession, SessionState, StatementOrder,
        Statements, StatementsQuery, Tip, TipKind, ValueSearch, lock_tree,
    },
    catalog::ObjectName,
};

struct Server {
    core: Core,
    url: String,
    is_maria: bool,
}

impl Server {
    fn session(&self) -> Session {
        self.session_as("root")
    }

    fn session_as(&self, login: &str) -> Session {
        self.try_session_as(login).unwrap()
    }

    /// `login` can hold a password, as in a URL.
    fn try_session_as(&self, login: &str) -> Result<Session, otterbase_core::ConnectError> {
        // Not everybody may enter the database of the tests.
        let url = self.url.replace("root@", &format!("{login}@"));
        let url = match login {
            "root" => url,
            _ => url.replace("/test", "/"),
        };
        self.core.connect(&url).recv_blocking().unwrap()
    }
}

fn admin(session: &Session) -> &'static dyn Administration {
    session.driver().administration().unwrap()
}

/// Runs a test on each server.
fn on_each(test: impl Fn(&Server, &Session)) {
    let Ok(urls) = std::env::var("OTTERBASE_TEST_ADMIN_MYSQL") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_ADMIN_MYSQL is not set");
        return;
    };
    for url in urls.split_whitespace() {
        eprintln!("on {url}");
        let mut server = Server {
            core: Core::new().unwrap(),
            url: url.to_owned(),
            is_maria: false,
        };
        let session = server.session();
        server.is_maria = session.server().version.contains("MariaDB");
        test(&server, &session);
    }
}

fn id(session: &Session) -> i64 {
    block_on(admin(session).session_id(session)).unwrap()
}

fn activity(session: &Session) -> Activity {
    block_on(admin(session).activity(session)).unwrap()
}

fn find(activity: &Activity, id: i64) -> Option<&ServerSession> {
    activity.sessions.iter().find(|session| session.id == id)
}

/// A database that only one test uses.
fn database(session: &Session, name: &str) {
    run(
        session,
        &format!("drop database if exists {name}; create database {name}; use {name}"),
    );
}

/// A user that may do nothing special, new each time.
fn nobody(session: &Session, name: &str) {
    run(
        session,
        &format!("drop user if exists {name}@'%'; create user {name}@'%'"),
    );
}

fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..80 {
        if done() {
            return;
        }
        // InnoDB never renews its list of transactions for those who ask more
        // than ten times a second.
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("this never happened");
}

/// Tests that look at who waits on the whole server take turns.
static LOCKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

type Waiting = std::thread::JoinHandle<Result<(), QueryError>>;

fn in_background(session: Session, sql: &'static str) -> Waiting {
    std::thread::spawn(move || fetch(&session, sql).map(drop))
}

fn signal(session: &Session, sql: Option<String>) -> Result<Option<bool>, QueryError> {
    admin(session).signalled(fetch(session, &sql.unwrap()))
}

#[test]
fn a_row_that_somebody_has() {
    let _turn = LOCKS.lock().unwrap_or_else(|broken| broken.into_inner());
    on_each(|server, session| {
        let admin = admin(session);
        block_on(admin.prepare(session)).unwrap();
        database(session, "admin_rows");
        run(
            session,
            "create table t (id int primary key, a int); insert into t values (1, 1), (2, 2)",
        );
        let (first, second) = (server.session(), server.session());
        for session in [&first, &second] {
            run(session, "use admin_rows");
        }
        run(&first, "start transaction; update t set a = 5 where id = 1");
        let (first_id, second_id) = (id(&first), id(&second));
        let waiting = in_background(second, "/* waits */ update t set a = 6 where id = 1");
        let mut seen = Activity::default();
        wait_until(|| {
            seen = activity(session);
            find(&seen, second_id).is_some_and(|other| !other.blocked_by.is_empty())
        });
        assert_eq!(seen.hidden, None);
        let blocker = find(&seen, first_id).unwrap();
        let blocked = find(&seen, second_id).unwrap();
        assert_eq!(blocker.state, SessionState::IdleInTransaction);
        assert!(blocker.transaction_age.is_some() && blocker.is_client);
        assert_eq!(blocker.application, "Otterbase");
        assert_eq!(
            (blocked.state, blocked.database.as_str()),
            (SessionState::Active, "admin_rows")
        );
        assert_eq!(blocked.blocked_by, [first_id]);
        assert!(blocked.statement.as_ref().unwrap().contains("waits"));
        let wanted = blocked.wanted.as_ref().unwrap();
        assert_eq!(
            (wanted.mode.as_str(), wanted.object.as_str()),
            ("exclusive lock", "a row of admin_rows.t")
        );
        assert!(find(&seen, id(session)).unwrap().is_own);
        let tree = lock_tree(&seen.sessions);
        let rows: Vec<_> = tree
            .iter()
            .map(|row| (seen.sessions[row.session].id, row.depth))
            .collect();
        assert_eq!(rows, [(first_id, 0), (second_id, 1)]);

        assert_eq!(
            signal(session, admin.cancel_statement(blocked)),
            Ok(Some(true))
        );
        let error = waiting.join().unwrap().unwrap_err();
        assert!(error.message.contains("interrupted"), "{error}");
        assert_eq!(signal(session, admin.end_session(blocker)), Ok(Some(true)));
        wait_until(|| find(&activity(session), first_id).is_none());
        // Nobody has this number any more.
        assert_eq!(signal(session, admin.end_session(blocker)), Ok(None));
        assert_eq!(
            fetch(session, "select a from t where id = 1")
                .unwrap()
                .len(),
            1
        );
        run(session, "drop database admin_rows");
    });
}

#[test]
fn a_queue_for_a_table() {
    let _turn = LOCKS.lock().unwrap_or_else(|broken| broken.into_inner());
    on_each(|server, session| {
        database(session, "admin_tables");
        run(session, "create table t (id int primary key)");
        let instrument = |enabled: &str| {
            run(
                session,
                &format!(
                    "update performance_schema.setup_instruments set enabled = '{enabled}' \
                     where name = 'wait/lock/metadata/sql/mdl'"
                ),
            );
        };
        for is_recorded in [false, true] {
            instrument(if is_recorded { "YES" } else { "NO" });
            let sessions: Vec<_> = (0..3).map(|_| server.session()).collect();
            let ids: Vec<_> = sessions.iter().map(id).collect();
            for session in &sessions {
                run(session, "use admin_tables");
            }
            let mut sessions = sessions.into_iter();
            let (first, second, third) = (
                sessions.next().unwrap(),
                sessions.next().unwrap(),
                sessions.next().unwrap(),
            );
            run(&first, "start transaction; select * from t");
            let changing = in_background(second, "alter table t add column b int");
            wait_until(|| {
                let seen = activity(session);
                let wait = find(&seen, ids[1]).and_then(|it| it.wait.clone());
                wait.is_some_and(|wait| wait.contains("metadata lock"))
            });
            let reading = in_background(third, "select * from t");
            let mut seen = Activity::default();
            wait_until(|| {
                seen = activity(session);
                let wait = find(&seen, ids[2]).and_then(|it| it.wait.clone());
                wait.is_some_and(|wait| wait.contains("metadata lock"))
            });
            match is_recorded {
                true => {
                    assert_eq!(find(&seen, ids[1]).unwrap().blocked_by, [ids[0]]);
                    let last = find(&seen, ids[2]).unwrap();
                    assert_eq!(last.blocked_by, [ids[1]]);
                    let wanted = last.wanted.as_ref().unwrap();
                    assert_eq!(wanted.object, "admin_tables.t");
                    assert_eq!(seen.hidden, None);
                }
                false => {
                    let hidden = seen.hidden.unwrap();
                    assert!(hidden.contains("setup_instruments"), "{hidden}");
                }
            }
            drop(first);
            changing.join().unwrap().unwrap();
            reading.join().unwrap().unwrap();
            run(session, "alter table t drop column b");
        }
        // As it is by default.
        instrument(if server.is_maria { "NO" } else { "YES" });
        run(session, "drop database admin_tables");
    });
}

#[test]
fn whoever_has_no_rights_is_told() {
    on_each(|server, session| {
        nobody(session, "watcher");
        let own = server.session_as("watcher");
        let admin = admin(&own);
        block_on(admin.prepare(&own)).unwrap();
        assert!(activity(&own).hides_locks);
        let hidden = activity(&own).hidden.unwrap();
        assert!(hidden.contains("GRANT PROCESS"), "{hidden}");
        block_on(admin.sample(&own, Scope::Server)).unwrap();
        let overview = block_on(admin.overview(&own)).unwrap();
        assert!(overview.hidden.is_some());
        assert_eq!(block_on(admin.table_health(&own)).unwrap(), []);
        block_on(admin.index_health(&own)).unwrap();
        block_on(admin.searchable(&own, &[])).unwrap();
        let error = block_on(admin.statements(&own, &slowest(StatementOrder::Calls)));
        let error = error.unwrap_err();
        assert!(error.message.contains("GRANT SELECT"), "{error}");
        let other = ServerSession {
            id: id(session),
            ..ServerSession::default()
        };
        let error = signal(&own, admin.end_session(&other)).unwrap_err();
        assert!(error.message.contains("CONNECTION_ADMIN"), "{error}");
        drop(own);
        run(session, "drop user watcher@'%'");
    });
}

#[test]
fn numbers_for_the_dashboard() {
    on_each(|server, session| {
        let admin = admin(session);
        database(session, "admin_numbers");
        run(
            session,
            "create table t (id int primary key auto_increment, a int)",
        );
        let first = block_on(admin.sample(session, Scope::Server)).unwrap();
        run(
            session,
            "insert into t (a) values (1), (2), (3); update t set a = 9 where id < 3; \
             delete from t where id = 1; start transaction; commit; select * from t",
        );
        let second = block_on(admin.sample(session, Scope::Server)).unwrap();
        assert!(second.at > first.at && second.active >= 1 && second.max_connections > 100);
        let (a, b) = (&first.counters, &second.counters);
        assert!(b.statements.unwrap() >= a.statements.unwrap() + 6.);
        assert!(b.commits >= a.commits + 1.);
        assert!(b.rows_inserted >= a.rows_inserted + 3.);
        assert!(b.rows_updated >= a.rows_updated + 2.);
        assert!(b.rows_deleted >= a.rows_deleted + 1.);
        assert!(b.rows_returned > a.rows_returned);
        assert!(b.blocks_hit > a.blocks_hit);
        // These servers write their log once a second.
        wait_until(|| {
            let later = block_on(admin.sample(session, Scope::Server)).unwrap();
            later.counters.wal_bytes > a.wal_bytes
        });

        let other = server.session();
        run(
            &other,
            "start transaction; update admin_numbers.t set a = 1",
        );
        wait_until(|| {
            let third = block_on(admin.sample(session, Scope::Server)).unwrap();
            third.idle_in_transaction >= 1 && third.locks_held >= 2
        });
        drop(other);

        let overview = block_on(admin.overview(session)).unwrap();
        let sizes = &overview.databases;
        let ours = sizes.iter().find(|it| it.name == "admin_numbers").unwrap();
        assert!(ours.bytes.unwrap() > 0. && overview.uptime > 0.);
        assert!(overview.hidden.is_none() && !overview.is_standby);
        assert_eq!(overview.version, session.server().version);
        run(session, "drop database admin_numbers");
    });
}

fn slowest(order: StatementOrder) -> StatementsQuery {
    StatementsQuery {
        order,
        limit: 500,
        this_database: true,
    }
}

#[test]
fn statement_statistics() {
    on_each(|server, session| {
        let admin = admin(session);
        database(session, "admin_statements");
        run(
            session,
            "create table t (id int primary key, a int); insert into t values (1, 2)",
        );
        for number in 0..3 {
            run(
                session,
                &format!("select a as something_to_find from t where a = {number}"),
            );
        }
        for &order in admin.terms(session.server()).statement_orders {
            let ready = block_on(admin.statements(session, &slowest(order))).unwrap();
            let Statements::Ready {
                statements,
                can_reset,
                hidden,
                total_time,
                since,
                ..
            } = ready
            else {
                panic!("it is on");
            };
            assert!(can_reset && hidden.is_none() && total_time > 0. && since.is_some());
            let is_ours = |sql: &str| sql.contains("something_to_find") && sql.contains('?');
            let ours = statements
                .iter()
                .find(|one| one.sql.as_deref().is_some_and(is_ours));
            let ours = ours.unwrap();
            assert_eq!((ours.calls, ours.without_index), (3., 3.), "{order:?}");
            assert_eq!((ours.rows, ours.rows_read), (1., 3.));
            assert!(ours.min_time > 0. && ours.max_time < 60_000.);
            assert_eq!(ours.database, "admin_statements");
            // Only MySQL keeps one.
            assert_eq!(ours.example.is_none(), server.is_maria);
        }
        let consumer = |enabled: &str| {
            run(
                session,
                &format!(
                    "update performance_schema.setup_consumers set enabled = '{enabled}' \
                     where name = 'statements_digest'"
                ),
            );
        };
        consumer("NO");
        let off = block_on(admin.statements(session, &slowest(StatementOrder::Calls))).unwrap();
        let Statements::Off(turn_on) = off else {
            panic!("it is off");
        };
        run(session, turn_on.steps[0].code.as_ref().unwrap());
        assert!(matches!(
            block_on(admin.statements(session, &slowest(StatementOrder::Calls))).unwrap(),
            Statements::Ready { .. }
        ));
        run(session, &admin.reset_statements("").unwrap());
        run(session, "drop database admin_statements");
    });
}

fn report(session: &Session, task: &MaintenanceTask, target: &MaintenanceTarget) -> Rows {
    let sql = admin(session).maintenance(session.server(), task, Some(target));
    fetch(session, &sql.unwrap()).unwrap()
}

#[test]
fn maintenance_and_what_needs_it() {
    on_each(|_, session| {
        let admin = admin(session);
        database(session, "`admin Upkeep`");
        run(
            session,
            "create table parent (id int primary key);
             create table `T` (id int primary key, a int, b varchar(200), p int,
                 key one (a), key two (a), key three (a, b), unique key four (b, a),
                 key of_parent (p), constraint c foreign key (p) references parent (id));
             insert into parent values (1); insert into `T` values (1, 1, 'x', 1);
             create table old (id int primary key) engine = MyISAM",
        );
        let health = block_on(admin.table_health(session)).unwrap();
        let table = |name: &str| {
            let all = &mut health.iter();
            let ours = all.find(|it| it.name.schema == "admin Upkeep" && it.name.name == name);
            ours.unwrap().clone()
        };
        assert_eq!(
            (table("T").engine.as_str(), table("T").can_repair),
            ("InnoDB", false)
        );
        // Only InnoDB notes when that was.
        assert!(table("old").hides_analyze && !table("old").needs_analyze());
        assert!(table("old").can_repair && table("T").bytes.unwrap() > 0.);

        run(session, "select * from `T` where a = 1");
        let indexes = block_on(admin.index_health(session)).unwrap();
        assert!(indexes.since.is_some());
        let index = |name: &str| {
            let all = &mut indexes.indexes.iter();
            let ours = all.find(|it| {
                (it.name.schema.as_str(), it.table.as_str()) == ("admin Upkeep", "T")
                    && it.name.name == name
            });
            ours.unwrap().clone()
        };
        assert_eq!(index("one").definition, "btree (`a`)");
        assert!(index("one").same_as.is_some() && index("two").same_as.is_some());
        assert_eq!(
            (index("three").same_as, index("four").same_as),
            (None, None)
        );
        assert!(index("of_parent").is_needed && index("four").is_needed);
        assert!(index("PRIMARY").is_needed && !index("two").is_needed);
        assert_eq!(admin.drop_index(&index("PRIMARY")), None);
        let counted: f64 = ["one", "two", "three"]
            .map(|it| index(it).scans.unwrap())
            .iter()
            .sum();
        assert!(counted >= 1.);
        run(session, &admin.drop_index(&index("two")).unwrap());

        let both = MaintenanceTarget::Tables(vec![
            ObjectName::new("admin Upkeep", "T"),
            ObjectName::new("admin Upkeep", "old"),
        ]);
        for task in [
            MaintenanceTask::Analyze,
            MaintenanceTask::Optimize,
            MaintenanceTask::Check { extended: false },
            MaintenanceTask::Check { extended: true },
        ] {
            let found = admin.maintenance_report(&report(session, &task, &both));
            assert_eq!(found, Default::default(), "{task:?}");
        }
        let old = MaintenanceTarget::Table(ObjectName::new("admin Upkeep", "old"));
        let found = admin.maintenance_report(&report(session, &MaintenanceTask::Repair, &old));
        assert_eq!(found, Default::default());
        let gone = MaintenanceTarget::Table(ObjectName::new("admin Upkeep", "gone"));
        let found = admin.maintenance_report(&report(session, &MaintenanceTask::Analyze, &gone));
        assert_eq!(found.problems.len(), 1, "{found:?}");
        assert!(found.problems[0].contains("doesn't exist"));
        // What was analyzed has a time now, which may arrive a little later.
        wait_until(|| {
            let health = block_on(admin.table_health(session)).unwrap();
            let ours = |it: &&otterbase_core::admin::TableHealth| {
                it.name == ObjectName::new("admin Upkeep", "T")
            };
            health.iter().find(ours).unwrap().analyzed.is_some()
        });
        run(session, "drop database `admin Upkeep`");
    });
}

#[test]
fn finds_values() {
    on_each(|server, session| {
        let admin = admin(session);
        database(session, "admin_find");
        run(
            session,
            "create table a (id int primary key, note varchar(50), day date, price decimal(8,2),
                 ratio float, raw blob, kind enum('Otter', 'Beaver'), extra json);
             insert into a values (1, 'An otter', '2026-01-02', 1.5, 0.1, x'00ff', 'Beaver', '{}'),
                 (2, '50%', '2026-02-02', 42, 0.5, null, 'Otter', '{\"a\": \"OTTER\"}');
             create table b (raw binary(2), n int, note text, primary key (raw, n));
             insert into b values (x'00ff', 7, 'otter');
             create table c (note varchar(20) collate utf8mb4_bin, n int);
             insert into c values ('OTTER', 1), ('Ötter', 2), ('otter ', 3)",
        );
        let search = |text: &str, kind, case_sensitive| ValueSearch {
            text: text.into(),
            kind,
            case_sensitive,
            types: SearchType::ALL.to_vec(),
            rows_per_table: 10,
            time_per_table: Duration::from_secs(5),
        };
        let tables = block_on(admin.searchable(session, &["admin_find".into()])).unwrap();
        assert_eq!(tables.len(), 3);
        let own = server.session();
        run(&own, "use admin_find");
        for sql in admin.search_settings(own.server(), &search("x", MatchKind::Contains, false)) {
            run(&own, &sql);
        }
        assert!(fetch(&own, "delete from a").is_err());
        let find = |search: &ValueSearch| {
            let mut found = Vec::new();
            for table in &tables {
                let Some(query) = admin.search_table(search, table) else {
                    continue;
                };
                let rows = fetch(&own, &query.sql).unwrap_or_else(|e| panic!("{e}\n{}", query.sql));
                for row in rows.iter() {
                    let hit = query.hit(&table.name, row);
                    let sql = format!(
                        "select * from {} where {}",
                        table.name.name,
                        hit.condition(own.driver().dialect())
                    );
                    let count = fetch(&own, &sql).unwrap().len();
                    assert!(count >= 1, "{sql}");
                    if !hit.key.is_empty() {
                        assert_eq!(count, 1, "{sql}");
                    }
                    let columns: Vec<_> =
                        hit.matches.iter().map(|(name, _)| name.as_str()).collect();
                    found.push(format!("{}.{}", table.name.name, columns.join("+")));
                }
            }
            found.sort();
            found
        };
        use MatchKind::*;
        for (text, kind, is_exact, expected) in [
            (
                "otter",
                Contains,
                false,
                &["a.kind+extra", "a.note", "b.note", "c.note", "c.note"][..],
            ),
            ("otter", Contains, true, &["a.note", "b.note", "c.note"]),
            ("otter", Equals, true, &["b.note"]),
            ("otter", Equals, false, &["a.kind", "b.note", "c.note"]),
            ("50%", StartsWith, false, &["a.note"]),
            ("42", Equals, false, &["a.price"]),
            ("0.1", Equals, false, &["a.ratio"]),
            ("2026-01", StartsWith, false, &["a.day"]),
            ("^o.*r$", Pattern, false, &["a.kind", "b.note", "c.note"]),
            ("^O.*R$", Pattern, true, &["c.note"]),
            ("it's \\ nothing", Contains, false, &[]),
        ] {
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            let found = find(&search(text, kind, is_exact));
            assert_eq!(found, expected, "{text} {kind:?} {is_exact}");
        }
        run(session, "drop database admin_find");
    });
}

fn try_explain(session: &Session, sql: &str, analyze: bool) -> Result<Plan, QueryError> {
    let admin = admin(session);
    let options = ExplainOptions {
        analyze,
        ..ExplainOptions::default()
    };
    let explain = admin.explain(session.server(), sql, options)?;
    let settings = admin.explain_settings(session.server(), &explain);
    if let Some([before, _]) = settings {
        run(session, before);
    }
    let rows = fetch(session, &explain);
    if let Some([_, after]) = settings {
        run(session, after);
    }
    let plan = admin.read_plan(rows?.iter().next().unwrap().text(0))?;
    // A plan that was kept is read again without the server.
    assert_eq!(admin.read_plan(&plan.raw).unwrap(), plan);
    Ok(plan)
}

fn explain(session: &Session, sql: &str, analyze: bool) -> (Plan, PlanFacts, Vec<Tip>) {
    let admin = admin(session);
    let plan = try_explain(session, sql, analyze).unwrap_or_else(|error| panic!("{sql}: {error}"));
    assert_eq!(plan.analyzed, analyze, "{sql}");
    let facts = block_on(admin.plan_facts(session, sql, &plan)).unwrap();
    let tips = admin.plan_tips(&plan, &facts);
    (plan, facts, tips)
}

#[test]
fn plans_with_tips() {
    on_each(|server, session| {
        database(session, "admin_plans");
        run(
            session,
            "create table big (id int primary key auto_increment, a int, b varchar(50), c text);
             insert into big (a, b, c) values (1, 'x', 'y'), (2, 'x', 'y');
             create table small (id int primary key, a int); insert into small values (1, 5)",
        );
        for _ in 0..16 {
            run(
                session,
                "insert into big (a, b, c) select id, b, c from big",
            );
        }
        run(
            session,
            "update big set a = id % 3000, b = concat('text ', id % 20000)",
        );
        run(session, "analyze table big, small");
        for analyze in [false, true] {
            // MariaDB has no guess about a column without statistics.
            if server.is_maria && !analyze {
                continue;
            }
            for sql in [
                "select * from big where a = 5",
                "select o.id from admin_plans.big as o where o.a = 5 and c = 'z'",
            ] {
                let (plan, facts, tips) = explain(session, sql, analyze);
                assert_eq!(facts.tables[0].indexes, [["id"]]);
                assert!(!facts.tables[0].columns.contains(&"c".to_owned()));
                let index = tips.iter().find(|tip| tip.kind == TipKind::MissingIndex);
                let index = index.unwrap_or_else(|| panic!("{}", plan.text));
                assert_eq!(
                    index.sql.as_deref(),
                    Some("create index `a` on `admin_plans`.`big` (`a`);")
                );
            }
        }
        let (plan, _, tips) = explain(session, "select * from big where a = 5", true);
        assert!(plan.execution_time.unwrap() > 0.);
        let shares: f64 = (0..plan.nodes.len()).map(|ix| plan.share(ix)).sum();
        assert!((shares - 1.).abs() < 0.001);
        assert!(plan.nodes.iter().any(|node| node.misjudged().is_some()));
        // One that guesses 10% and one that guesses everything.
        let wrong = tips.iter().find(|tip| tip.kind == TipKind::WrongEstimate);
        let sql = wrong.unwrap().sql.as_ref().unwrap();
        run(session, sql);
        let (_, facts, tips) = explain(session, "select * from big where a = 5", true);
        assert!(facts.tables[0].is_analyzed);
        assert!(tips.iter().all(|tip| tip.kind != TipKind::WrongEstimate));
        run(session, "create index `a` on `admin_plans`.`big` (`a`)");
        for quiet in [
            "select * from big where a = 5",
            "select * from big limit 5",
            "select count(*) from big",
        ] {
            assert_eq!(explain(session, quiet, true).2, [], "{quiet}");
        }
        let (_, _, tips) = explain(session, "select * from big where upper(b) = 'X'", true);
        assert_eq!(tips[0].kind, TipKind::WastedRows);
        if server.is_maria {
            run(session, "set sort_buffer_size = 32768");
            let (_, _, tips) = explain(session, "select * from big order by b, id", true);
            let spill = tips.iter().find(|tip| tip.kind == TipKind::Spill).unwrap();
            run(session, spill.sql.as_ref().unwrap());
            let (_, _, tips) = explain(session, "select * from big order by b, id", true);
            assert!(tips.iter().all(|tip| tip.kind != TipKind::Spill));
        }

        // Everything a statement can be made of has to be readable.
        for sql in [
            "with x as (select a, count(*) n from big group by a order by n desc limit 5)
             select s.id, x.n, (select max(id) from big b where b.a = s.a) from x
             left join small s on s.a = x.a where s.id not in (select a from small where a > 7)
             union all select 1, 2, 3 union select id, a, 4 from small",
            "select a, row_number() over (partition by a order by b) from big where id < 50",
            "select distinct b from big b1 where exists (select 1 from small s where s.id = b1.a)",
            "select * from small s join big b on b.b = s.a having s.a > 1 order by b.c",
            "select b, count(*) from big group by b with rollup",
            "select * from small where id = 1",
            "select * from small where 1 = 0",
            "select 1",
            "values (1), (2)",
            "select 'it''s -> a (cost=1 rows=2)\n-> x' from small where a <> '\n-> y  (cost=3)'",
        ] {
            let sql = match sql.starts_with("values") && !server.is_maria {
                true => "values row(1), row(2)",
                false => sql,
            };
            for analyze in [false, true] {
                let (plan, ..) = explain(session, sql, analyze);
                assert!(!plan.text.is_empty() && !plan.nodes.is_empty());
                assert!(plan.nodes.iter().all(|node| !node.kind.is_empty()));
                if analyze {
                    let is_measured =
                        |node: &otterbase_core::admin::PlanNode| node.actual.is_some();
                    assert!(plan.nodes.iter().all(is_measured), "{}", plan.text);
                }
            }
        }
        run(session, "drop database admin_plans");
    });
}

#[test]
fn measuring_changes() {
    on_each(|server, session| {
        let admin = admin(session);
        database(session, "admin_measure");
        run(
            session,
            "create table a (id int primary key auto_increment, n int); insert into a values (1, 1), (2, 2);
             create table b (id int primary key, n int); insert into b values (1, 5);
             create table old (id int primary key, n int) engine = MyISAM; insert into old values (1, 1)",
        );
        let content = || {
            let rows = fetch(session, "select sum(n), count(*) from a").unwrap();
            let row = rows.iter().next().unwrap();
            format!("{} {}", row.text(0), row.text(1))
        };
        let single = ["update a set n = 9", "delete from a where id = 1"];
        for sql in [
            single[0],
            single[1],
            "insert into a (n) select n from b",
            "update a join b on a.id = b.id set a.n = 7",
            "delete a from a join b on a.id = b.id",
            "replace into a values (1, 100)",
            "insert into a (n) values (4)",
        ] {
            let (plan, ..) = explain(session, sql, false);
            assert!(!plan.nodes.is_empty());
            assert_eq!(content(), "3 2", "{sql}");
            let measuring = block_on(admin.measuring(session, sql));
            if !server.is_maria && single.contains(&sql) {
                assert!(measuring.unwrap_err().message.contains("single table"));
                assert!(try_explain(session, sql, true).is_err());
                continue;
            }
            let measuring = measuring.unwrap();
            assert!(measuring.can_roll_back);
            assert_eq!(measuring.changes_rows, server.is_maria);
            run(session, "begin");
            try_explain(session, sql, true).unwrap();
            assert_eq!(content() != "3 2", measuring.changes_rows, "{sql}");
            run(session, "rollback");
            assert_eq!(content(), "3 2");
        }
        let into_old = "insert into old select id + 5, n from a";
        let measuring = block_on(admin.measuring(session, into_old)).unwrap();
        assert_eq!(measuring.can_roll_back, !server.is_maria);
        if server.is_maria {
            let about = measuring.about;
            assert!(about.contains("admin_measure.old uses MyISAM"), "{about}");
        }
        for sql in [
            "create table x (a int)",
            "alter table a add b int",
            "analyze table a",
        ] {
            let error = try_explain(session, sql, true).unwrap_err();
            assert!(error.message.contains("has no plan"), "{error}");
        }
        run(session, "drop database admin_measure");
    });
}
