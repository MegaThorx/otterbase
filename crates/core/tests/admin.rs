//! Looking after a server. These tests end sessions, change roles, and reset
//! statistics, so they only run on the servers of `scripts/test-admin up`,
//! one for each supported version.

mod common;

use std::time::Duration;

use common::{block_on, fetch, run};
use otterbase_core::{
    Core, Origin, Password, Request, Session,
    admin::{
        Administration, ExplainOptions, GrantAction, GrantChange, GrantKind, Grantee,
        MaintenanceTarget, MaintenanceTask, MatchKind, Membership, PasswordChange, PasswordState,
        RoleDetails, Scope, SearchType, SessionState, StatementOrder, Statements, StatementsQuery,
        TipKind, ValueSearch, lock_tree,
    },
    catalog::ObjectName,
};

struct Server {
    core: Core,
    url: String,
}

impl Server {
    fn session(&self) -> Session {
        self.session_as("postgres")
    }

    fn session_as(&self, user: &str) -> Session {
        self.try_session_as(user).unwrap()
    }

    fn try_session_as(&self, user: &str) -> Result<Session, otterbase_core::ConnectError> {
        let url = self.url.replace("postgres@", &format!("{user}@"));
        self.core.connect(&url).recv_blocking().unwrap()
    }
}

fn admin(session: &Session) -> &'static dyn Administration {
    assert!(session.server().capabilities.monitoring);
    session.driver().administration().unwrap()
}

/// Runs a test on each server.
fn on_each(test: impl Fn(&Server, &Session)) {
    let Ok(urls) = std::env::var("OTTERBASE_TEST_ADMIN") else {
        eprintln!("SKIPPED: OTTERBASE_TEST_ADMIN is not set");
        return;
    };
    for url in urls.split_whitespace() {
        eprintln!("on {url}");
        let server = Server {
            core: Core::new().unwrap(),
            url: url.to_owned(),
        };
        let session = server.session();
        test(&server, &session);
    }
}

fn pid(session: &Session) -> i64 {
    block_on(admin(session).session_id(session)).unwrap()
}

/// Runs statements that belong together, as the interface does.
fn run_all(session: &Session, statements: &[String]) {
    run(
        session,
        &format!("begin;\n{};\ncommit", statements.join(";\n")),
    );
}

/// A role that may do nothing special, new each time.
fn nobody(session: &Session, name: &str) {
    run(
        session,
        &format!(
            "do $$ begin if exists (select from pg_roles where rolname = '{name}') then \
             execute 'drop owned by {name}'; execute 'drop role {name}'; end if; end $$; \
             create role {name} login"
        ),
    );
}

fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("this never happened");
}

#[test]
fn blocked_sessions_and_ending_them() {
    on_each(|server, session| {
        let admin = admin(session);
        block_on(admin.prepare(session)).unwrap();
        run(
            session,
            "drop table if exists blocked; create table blocked (id int); insert into blocked values (1)",
        );
        let (first, second) = (server.session(), server.session());
        run(&first, "begin; update blocked set id = 2");
        let (first_pid, second_pid) = (pid(&first), pid(&second));
        let waiting = std::thread::spawn(move || {
            fetch(&second, "/* waits */ update blocked set id = 3").map(drop)
        });
        let mut activity = Default::default();
        wait_until(|| {
            activity = block_on(admin.activity(session)).unwrap();
            activity
                .sessions
                .iter()
                .any(|other| other.id == second_pid && !other.blocked_by.is_empty())
        });
        assert_eq!(activity.hidden, None);
        let find = |id| {
            activity
                .sessions
                .iter()
                .find(|other| other.id == id)
                .unwrap()
        };
        let (blocker, blocked) = (find(first_pid), find(second_pid));
        assert_eq!(blocker.state, SessionState::IdleInTransaction);
        assert_eq!(blocked.blocked_by, [first_pid]);
        assert_eq!(blocked.state, SessionState::Active);
        assert!(blocked.statement.as_ref().unwrap().contains("waits"));
        assert_eq!(
            blocked.wanted.as_ref().unwrap().object,
            "the end of a transaction"
        );
        assert!(find(pid(session)).is_own);
        let tree = lock_tree(&activity.sessions);
        let rows: Vec<_> = tree
            .iter()
            .map(|row| (activity.sessions[row.session].id, row.depth))
            .collect();
        assert!(
            rows.windows(2)
                .any(|rows| rows == [(first_pid, 0), (second_pid, 1)]),
            "{rows:?}"
        );

        // Someone else with the same number is safe.
        let mut other = blocker.clone();
        other.started = "2001-01-01 00:00:00+00".into();
        let nothing = fetch(session, &admin.end_session(&other).unwrap()).unwrap();
        assert_eq!(nothing.len(), 0);

        let cancelled = fetch(session, &admin.cancel_statement(blocked).unwrap()).unwrap();
        assert!(cancelled.iter().next().unwrap().bool(0));
        assert!(
            waiting
                .join()
                .unwrap()
                .unwrap_err()
                .message
                .contains("cancel")
        );
        let ended = fetch(session, &admin.end_session(blocker).unwrap()).unwrap();
        assert!(ended.iter().next().unwrap().bool(0));
        wait_until(|| {
            let activity = block_on(admin.activity(session)).unwrap();
            !activity.sessions.iter().any(|other| other.id == first_pid)
        });
        run(session, "drop table blocked");
    });
}

#[test]
fn whoever_has_no_rights_is_told() {
    on_each(|server, session| {
        nobody(session, "watcher");
        let own = server.session_as("watcher");
        let admin = admin(&own);
        let _busy = server.session();
        let activity = block_on(admin.activity(&own)).unwrap();
        assert!(activity.hidden.unwrap().contains("pg_read_all_stats"));
        block_on(admin.sample(&own, Scope::Server)).unwrap();
        block_on(admin.sample(&own, Scope::Database)).unwrap();
        block_on(admin.overview(&own)).unwrap();
        block_on(admin.table_health(&own)).unwrap();
        block_on(admin.index_health(&own)).unwrap();
        let roles = block_on(admin.roles(&own)).unwrap();
        assert_eq!(
            (roles.current.as_str(), roles.can_create),
            ("watcher", false)
        );
        let grantee = Grantee::Role("watcher".into());
        block_on(admin.grants(&own, &grantee)).unwrap();
        for (kind, _) in admin.terms(session.server()).roles.kinds.iter().copied() {
            block_on(admin.grantable(&own, kind)).unwrap();
        }
        run(session, "create extension if not exists pg_stat_statements");
        let query = StatementsQuery {
            order: StatementOrder::TotalTime,
            limit: 50,
            this_database: false,
        };
        let Statements::Ready {
            hidden, can_reset, ..
        } = block_on(admin.statements(&own, &query)).unwrap()
        else {
            panic!("it is there");
        };
        assert!(hidden.is_some() && !can_reset);
        drop(own);
        run(session, "drop role watcher");
    });
}

#[test]
fn numbers_for_the_dashboard() {
    on_each(|_, session| {
        let admin = admin(session);
        for scope in [Scope::Server, Scope::Database] {
            let first = block_on(admin.sample(session, scope)).unwrap();
            run(
                session,
                "create temp table if not exists numbers as select generate_series(1, 9)",
            );
            let second = block_on(admin.sample(session, scope)).unwrap();
            assert!(second.at > first.at);
            assert!(second.active >= 1);
            assert!(second.max_connections >= 100);
            assert!(second.counters.blocks_hit > 0.);
            assert_eq!(second.counters.wal_bytes.is_some(), scope == Scope::Server);
            assert_eq!(
                second.counters.blocks_written.is_some(),
                scope == Scope::Server
            );
            assert_eq!(second.standby_delay, None);
        }
        run(
            session,
            "select pg_create_physical_replication_slot('kept', true)",
        );
        let overview = block_on(admin.overview(session)).unwrap();
        run(session, "select pg_drop_replication_slot('kept')");
        assert!(overview.databases.iter().any(|database| {
            database.name == "postgres" && database.bytes.is_some_and(|bytes| bytes > 1e6)
        }));
        assert!(
            overview
                .slots
                .iter()
                .any(|slot| slot.name == "kept" && !slot.active)
        );
        assert!(!overview.is_standby && overview.uptime > 0.);
        assert_eq!(overview.hidden, None);
    });
}

#[test]
fn statement_statistics() {
    on_each(|server, session| {
        let admin = admin(session);
        // A database of its own, as the extension belongs to one.
        run(session, "drop database if exists plain");
        run(session, "create database plain");
        let url = format!("{}/plain", server.url.rsplit_once('/').unwrap().0);
        let plain = server.core.connect(&url).recv_blocking().unwrap().unwrap();
        let query = |order| StatementsQuery {
            order,
            limit: 500,
            this_database: true,
        };
        let off = block_on(admin.statements(&plain, &query(StatementOrder::Calls))).unwrap();
        let Statements::Off(turn_on) = off else {
            panic!("it isn't there yet");
        };
        assert_eq!(turn_on.steps.len(), 1);
        run(
            &plain,
            "create schema \"Odd one\"; create extension pg_stat_statements schema \"Odd one\"",
        );
        for number in 0..3 {
            run(&plain, &format!("select {number} as something_to_find"));
        }
        for &order in admin.terms(plain.server()).statement_orders {
            let ready = block_on(admin.statements(&plain, &query(order))).unwrap();
            let Statements::Ready {
                statements,
                schema,
                can_reset,
                hidden,
                total_time,
                ..
            } = ready
            else {
                panic!("it is there");
            };
            assert_eq!(schema, "Odd one");
            assert!(can_reset && hidden.is_none() && total_time > 0.);
            let is_ours = |sql: &str| sql.contains("something_to_find") && sql.contains("$1");
            let ours = statements
                .iter()
                .find(|one| one.sql.as_deref().is_some_and(is_ours));
            assert_eq!(ours.unwrap().calls, 3., "{order:?}");
        }
        run(&plain, &admin.reset_statements("Odd one").unwrap());
        drop(plain);
        run(session, "drop database plain with (force)");
    });
}

#[test]
fn maintenance_and_what_needs_it() {
    on_each(|_, session| {
        let admin = admin(session);
        run(
            session,
            "drop schema if exists \"Upkeep\" cascade; create schema \"Upkeep\";
             set search_path = \"Upkeep\";
             create table \"T\" (id int primary key, a int, b text) with (autovacuum_enabled = false);
             insert into \"T\" select i, i, repeat('x', 200) from generate_series(1, 20000) i;
             create index one on \"T\" (a); create index two on \"T\" (a);
             create index partial on \"T\" (a) where a > 5;
             create materialized view m as select * from \"T\";
             create unique index mu on m (id)",
        );
        run(session, "analyze \"T\"");
        run(session, "delete from \"T\" where id > 4000");
        run(session, "vacuum \"T\"");
        run(session, "update \"T\" set a = a where id < 2000");
        run(session, "select pg_stat_force_next_flush()");
        run(session, "analyze \"T\"");
        let table = |tables: &[otterbase_core::admin::TableHealth], name: &str| {
            let name = ObjectName::new("Upkeep", name);
            tables
                .iter()
                .find(|table| table.name == name)
                .cloned()
                .unwrap()
        };
        let tables = block_on(admin.table_health(session)).unwrap();
        let health = table(&tables, "T");
        assert!((3_500. ..4_500.).contains(&health.live_rows), "{health:?}");
        assert!(health.dead_rows >= 1_900., "{health:?}");
        assert!(health.vacuumed.is_some() && health.analyzed.is_some());
        assert!(health.has_unique_index && health.can_maintain);
        assert!(health.index_bytes.unwrap() > 0.);
        assert!(table(&tables, "m").is_materialized_view);

        let report = block_on(admin.index_health(session)).unwrap();
        let index = |name: &str| {
            let name = ObjectName::new("Upkeep", name);
            report
                .indexes
                .iter()
                .find(|index| index.name == name)
                .unwrap()
        };
        assert_eq!(index("two").same_as.as_deref(), Some("one"));
        assert_eq!(index("one").same_as, None);
        assert_eq!(index("partial").same_as, None);
        assert_eq!(index("one").definition, "btree (a)");
        assert!(index("T_pkey").is_needed && !index("T_pkey").is_invalid);

        let target = MaintenanceTarget::Table(ObjectName::new("Upkeep", "T"));
        let view = MaintenanceTarget::Table(ObjectName::new("Upkeep", "m"));
        let one = MaintenanceTarget::Index(ObjectName::new("Upkeep", "one"));
        let vacuum = |full, analyze, freeze| MaintenanceTask::Vacuum {
            full,
            analyze,
            freeze,
        };
        for (task, target) in [
            (vacuum(false, true, true), &target),
            (vacuum(true, false, false), &target),
            (MaintenanceTask::Analyze, &target),
            (MaintenanceTask::Reindex { concurrently: true }, &target),
            (
                MaintenanceTask::Reindex {
                    concurrently: false,
                },
                &one,
            ),
            (
                MaintenanceTask::Cluster {
                    index: Some("T_pkey".into()),
                },
                &target,
            ),
            (MaintenanceTask::Cluster { index: None }, &target),
            (MaintenanceTask::Refresh { concurrently: true }, &view),
            (
                MaintenanceTask::Refresh {
                    concurrently: false,
                },
                &view,
            ),
        ] {
            let sql = admin
                .maintenance(session.server(), &task, Some(target))
                .unwrap();
            run(session, &sql);
        }
        let tables = block_on(admin.table_health(session)).unwrap();
        assert_eq!(table(&tables, "T").clustered_on.as_deref(), Some("T_pkey"));
        run(session, "reset search_path; drop schema \"Upkeep\" cascade");
    });
}

#[test]
fn progress_of_a_vacuum() {
    on_each(|server, session| {
        let admin = admin(session);
        run(
            session,
            "drop table if exists slow; create table slow as
             select i, repeat('x', 500) as x from generate_series(1, 60000) i; delete from slow",
        );
        let worker = server.session();
        let worker_pid = pid(&worker);
        assert_eq!(block_on(admin.progress(session, worker_pid)).unwrap(), None);
        // As slow as it gets, so that there is something to see.
        run(
            &worker,
            "set vacuum_cost_delay = 20; set vacuum_cost_limit = 100",
        );
        let query = worker.run(Request {
            sql: "vacuum slow".into(),
            origin: Origin::App,
            page: 1000,
            begin: None,
        });
        let mut progress = None;
        wait_until(|| {
            progress = block_on(admin.progress(session, worker_pid)).unwrap();
            progress
                .as_ref()
                .is_some_and(|progress| progress.done.is_some_and(|done| done > 0.))
        });
        let progress = progress.unwrap();
        assert!(progress.done.unwrap() <= 1., "{progress:?}");
        drop(query);
        wait_until(|| {
            block_on(admin.progress(session, worker_pid))
                .unwrap()
                .is_none()
        });
        run(session, "drop table slow");
    });
}

/// The servers ask only this role for its password.
#[test]
fn a_new_password_opens_the_door() {
    on_each(|server, session| {
        run(session, "drop role if exists otterbase_scram");
        let role = RoleDetails {
            name: "otterbase_scram".into(),
            ..RoleDetails::default()
        };
        let secret = PasswordChange::Set(Password::new("pässword-1"));
        let admin = admin(session);
        run_all(
            session,
            &admin.change_role(session.server(), None, &role, &secret),
        );
        assert!(server.try_session_as("otterbase_scram:wrong").is_err());
        server.session_as("otterbase_scram:p%C3%A4ssword-1");
        run(session, "drop role otterbase_scram");
    });
}

#[test]
fn roles_from_start_to_end() {
    on_each(|server, session| {
        let admin = admin(session);
        for name in ["Other name", "life", "group_a", "group_b"] {
            let sql = format!("drop owned by \"{name}\"");
            let _ = fetch(session, &sql);
            run(session, &format!("drop role if exists \"{name}\""));
        }
        run(session, "create role group_a; create role group_b");
        let find = |name: &str| {
            let roles = block_on(admin.roles(session)).unwrap();
            roles.roles.into_iter().find(|role| role.name == name)
        };
        let has_options = session.server().major >= 16;
        let own = |yes| has_options.then_some(yes);
        let wanted = RoleDetails {
            name: "life".into(),
            create_databases: true,
            connection_limit: Some(7),
            valid_until: Some("2031-02-03 04:05:06+00".into()),
            comment: Some("a 'test'".into()),
            member_of: vec![Membership {
                role: "group_a".into(),
                admin: true,
                inherit: own(false),
                set: own(true),
                grantors: Vec::new(),
            }],
            ..RoleDetails::default()
        };
        let secret = PasswordChange::Set(Password::new("very secret"));
        run_all(
            session,
            &admin.change_role(session.server(), None, &wanted, &secret),
        );
        let made = find("life").unwrap();
        assert_eq!(made.password, PasswordState::Set);
        assert!(made.create_databases && made.can_login);
        assert_eq!(made.connection_limit, Some(7));
        assert!(made.valid_until.as_ref().unwrap().starts_with("2031-02-03"));
        assert_eq!(made.comment.as_deref(), Some("a 'test'"));
        assert_eq!(made.member_of.len(), 1);
        assert!(made.member_of[0].admin);
        assert_eq!(made.member_of[0].inherit, own(false));
        // The server takes the hash, and it belongs to this password.
        let hash =
            "select rolpassword like 'SCRAM-SHA-256$4096:%' from pg_authid where rolname = 'life'";
        assert!(fetch(session, hash).unwrap().iter().next().unwrap().bool(0));

        let mut changed = made.clone();
        changed.name = "Other name".into();
        changed.connection_limit = None;
        changed.valid_until = None;
        changed.comment = None;
        changed.member_of = vec![Membership {
            role: "group_b".into(),
            ..Membership::default()
        }];
        let change = admin.change_role(
            session.server(),
            Some(&made),
            &changed,
            &PasswordChange::Remove,
        );
        run_all(session, &change);
        let after = find("Other name").unwrap();
        assert!(find("life").is_none());
        assert_eq!(after.password, PasswordState::None);
        assert_eq!(
            (after.connection_limit, after.valid_until.clone()),
            (None, None)
        );
        assert_eq!(after.member_of.len(), 1);
        assert_eq!(after.member_of[0].role, "group_b");

        // It owns something, so it can't go on its own.
        let theirs = server.session_as("Other%20name");
        run(session, "grant create on schema public to \"Other name\"");
        run(&theirs, "create table theirs (id int)");
        let ties = block_on(admin.role_ties(session, "Other name")).unwrap();
        assert_eq!(
            (ties.len(), ties[0].is_here, ties[0].owns),
            (1, true, 1),
            "{ties:?}"
        );
        assert!(ties[0].granted >= 1);
        drop(theirs);
        run_all(session, &admin.drop_role("Other name", Some("postgres")));
        assert!(find("Other name").is_none());
        run(
            session,
            "drop table theirs; drop role group_a; drop role group_b",
        );
    });
}

#[test]
fn grants_of_every_kind() {
    on_each(|_, session| {
        let admin = admin(session);
        let _ = fetch(session, "drop schema \"Grants\" cascade");
        let _ = fetch(session, "drop server if exists granted_server cascade");
        nobody(session, "granted");
        run(
            session,
            "create schema \"Grants\"; set search_path = \"Grants\";
             create table \"T\" (\"A b\" int); create sequence s;
             create function f(a int, b text[]) returns int language sql as 'select 1';
             create procedure p() language sql as 'select 1';
             create type e as enum ('a');
             create extension if not exists postgres_fdw schema public;
             create server granted_server foreign data wrapper postgres_fdw",
        );
        let grantee = Grantee::Role("granted".into());
        for (kind, _) in admin.terms(session.server()).roles.kinds.iter().copied() {
            let objects = block_on(admin.grantable(session, kind)).unwrap();
            let is_wanted = |object: &&otterbase_core::admin::GrantObject| match kind {
                GrantKind::Tablespace => false,
                GrantKind::Database => object.name.name == "postgres",
                GrantKind::Language => object.name.name == "plpgsql",
                GrantKind::ForeignWrapper => object.name.name == "postgres_fdw",
                GrantKind::ForeignServer => object.name.name == "granted_server",
                GrantKind::Schema => object.name.name == "Grants",
                GrantKind::FutureSchemas => object.name.name == "postgres",
                kind if kind.is_future() => {
                    object.name == ObjectName::new("Grants", "postgres")
                        || object.name == ObjectName::new("", "postgres")
                }
                _ => object.name.schema == "Grants",
            };
            let objects: Vec<_> = objects.iter().filter(is_wanted).collect();
            assert!(
                !objects.is_empty() || kind == GrantKind::Tablespace,
                "{kind:?}"
            );
            let privileges = admin.privileges(session.server(), kind);
            let change = |action| -> Vec<_> {
                let each = objects.iter().flat_map(|object| {
                    privileges.iter().map(|privilege| GrantChange {
                        object: (*object).clone(),
                        privilege: (*privilege).to_owned(),
                        action,
                    })
                });
                each.collect()
            };
            if objects.is_empty() {
                continue;
            }
            // What we granted ourselves shows up, and goes away again.
            let found = || {
                let grants = block_on(admin.grants(session, &grantee)).unwrap().grants;
                let ours = grants.into_iter().filter(|grant| grant.object.kind == kind);
                ours.collect::<Vec<_>>()
            };
            assert!(found().is_empty(), "{kind:?}: {:?}", found());
            run_all(
                session,
                &admin.change_grants(&grantee, &change(GrantAction::GrantWithOption)),
            );
            let given = found();
            assert_eq!(given.len(), objects.len(), "{kind:?}: {given:?}");
            for grant in &given {
                assert_eq!(grant.privileges.len(), privileges.len(), "{grant:?}");
                assert!(grant.privileges.iter().all(|(_, grantable)| *grantable));
                assert!(!grant.is_owner);
            }
            run_all(
                session,
                &admin.change_grants(&grantee, &change(GrantAction::RevokeOption)),
            );
            assert!(
                found()
                    .iter()
                    .all(|grant| grant.privileges.iter().all(|(_, yes)| !yes))
            );
            run_all(
                session,
                &admin.change_grants(&grantee, &change(GrantAction::Revoke)),
            );
            assert!(found().is_empty(), "{kind:?}: {:?}", found());
        }
        // Everyone may connect, by default.
        let everyone = block_on(admin.grants(session, &Grantee::Everyone)).unwrap();
        let connect = ("CONNECT".to_owned(), false);
        assert!(everyone.grants.iter().any(|grant| {
            grant.object.kind == GrantKind::Database && grant.privileges.contains(&connect)
        }));
        let own = block_on(admin.grants(session, &Grantee::Role("postgres".into()))).unwrap();
        assert!(own.grants.iter().any(|grant| grant.is_owner));
        run(
            session,
            "reset search_path; drop schema \"Grants\" cascade; drop server granted_server cascade",
        );
        // What other tests made meanwhile has its default privileges, too.
        run(session, "drop owned by granted; drop role granted");
    });
}

#[test]
fn plans_with_tips() {
    on_each(|_, session| {
        let admin = admin(session);
        run(
            session,
            "drop schema if exists plans cascade; create schema plans; set search_path = plans;
             create table big (id int primary key, a int, b text) with (autovacuum_enabled = false);
             insert into big select i, i % 5000, 'text ' || i from generate_series(1, 200000) i",
        );
        run(session, "analyze plans.big");
        let explain = |sql: &str, analyze| {
            let options = ExplainOptions {
                analyze,
                ..ExplainOptions::default()
            };
            let sql = admin.explain(session.server(), sql, options).unwrap();
            let rows = fetch(session, &sql).unwrap();
            let plan = admin
                .read_plan(rows.iter().next().unwrap().text(0))
                .unwrap();
            let facts = block_on(admin.plan_facts(session, &sql, &plan)).unwrap();
            let tips = admin.plan_tips(&plan, &facts);
            (plan, facts, tips)
        };
        for analyze in [false, true] {
            let (plan, facts, tips) = explain("select * from big where a = 5", analyze);
            assert_eq!(plan.analyzed, analyze);
            assert_eq!(facts.tables[0].indexes, [["id"]]);
            assert_eq!(tips.len(), 1, "{tips:?}");
            assert_eq!(tips[0].kind, TipKind::MissingIndex);
            assert_eq!(
                tips[0].sql.as_deref(),
                Some("create index concurrently on \"plans\".\"big\" (\"a\");")
            );
        }
        run(session, "create index on plans.big (a)");
        assert!(explain("select * from big where a = 5", true).2.is_empty());
        assert!(explain("select * from big limit 5", true).2.is_empty());
        assert!(explain("select count(*) from big", true).2.is_empty());
        run(session, "set work_mem = '64kB'");
        let (plan, facts, tips) = explain("select * from big order by b", true);
        assert_eq!(facts.work_memory, Some(65536.));
        assert!(
            tips.iter().any(|tip| tip.kind == TipKind::Spill),
            "{}",
            plan.text
        );
        run(session, "reset work_mem");

        // Wrong after many changes.
        run(session, "update plans.big set a = 7 where id > 100000");
        run(session, "select pg_stat_force_next_flush()");
        let (_, _, tips) = explain("select * from big where a = 7", true);
        let tip = tips
            .iter()
            .find(|tip| tip.kind == TipKind::WrongEstimate)
            .unwrap();
        assert_eq!(
            tip.sql.as_deref(),
            Some("analyze \"plans\".\"big\";"),
            "{tips:#?}"
        );

        let generic = ExplainOptions {
            generic: true,
            ..ExplainOptions::default()
        };
        let sql = admin.explain(session.server(), "select * from big where a = $1", generic);
        match session.server().major {
            ..16 => assert!(sql.unwrap_err().message.contains("from version 16 on")),
            _ => run(session, &sql.unwrap()),
        }
        for sql in [
            "with x as materialized (select a, count(*) from big group by a) select * from x join big using (a) where id < 9",
            "delete from big where id = 1",
            "select * from big where id in (select a from big where b like '%9')",
            "values (1)",
            "create table plans.copied as select 1",
        ] {
            let (plan, ..) = explain(sql, false);
            assert!(!plan.nodes.is_empty() && !plan.text.is_empty(), "{sql}");
        }
        run(session, "reset search_path; drop schema plans cascade");
    });
}

#[test]
fn finds_a_value_in_all_tables() {
    on_each(|server, session| {
        let admin = admin(session);
        run(session, "drop schema if exists \"Seek\" cascade");
        nobody(session, "seeker");
        run(
            session,
            "create schema \"Seek\"; set search_path = \"Seek\";
             create domain short as varchar(20);
             create type mood as enum ('fine', 'otterly');
             create table \"A\" (id int primary key, \"Name\" text, s short, m mood, j jsonb, raw bytea);
             insert into \"A\" values (1, 'An Otter', 'x', 'fine', '{}', 'otter'),
                (2, 'none', 'otter', 'otterly', '{\"a\": \"otter\"}', null);
             create table no_key (t text, u uuid, n numeric);
             insert into no_key values ('100%', '6ecd8c99-4036-403d-bf84-cf8400f67836', 1.50);
             create table parts (id int, t text) partition by list (id);
             create table part_1 partition of parts for values in (1);
             insert into parts values (1, 'otter in a part');
             create table secret (id int, t text); insert into secret values (1, 'otter');
             grant usage on schema \"Seek\" to seeker;
             grant select on \"A\", no_key, part_1 to seeker",
        );
        let find = |session: &Session, search: &ValueSearch| {
            let tables = block_on(admin.searchable(session, &["Seek".to_owned()])).unwrap();
            let mut hits = Vec::new();
            for table in &tables {
                if let Some(query) = admin.search_table(search, table) {
                    let rows = fetch(session, &query.sql).unwrap();
                    hits.extend(rows.iter().map(|row| query.hit(&table.name, row)));
                }
            }
            hits.sort_by(|a, b| (&a.table.name, &a.key).cmp(&(&b.table.name, &b.key)));
            hits
        };
        let search = |text: &str, kind| ValueSearch {
            text: text.into(),
            kind,
            case_sensitive: false,
            types: SearchType::ALL.to_vec(),
            rows_per_table: 10,
            time_per_table: Duration::from_secs(5),
        };
        let seeker = server.session_as("seeker");
        for sql in admin.search_settings(session.server(), &search("otter", MatchKind::Contains)) {
            run(&seeker, &sql);
        }
        assert!(fetch(&seeker, "create table \"Seek\".x ()").is_err());
        let hits = find(&seeker, &search("otter", MatchKind::Contains));
        let found: Vec<_> = hits
            .iter()
            .map(|hit| (hit.table.name.as_str(), hit.matches.len()))
            .collect();
        assert_eq!(found, [("A", 1), ("A", 3), ("part_1", 1)]);
        assert_eq!(hits[0].key, [("\"id\"".to_owned(), "1".to_owned())]);
        assert_eq!(
            find(session, &search("otter", MatchKind::Contains)).len(),
            4
        );

        for (text, kind, count) in [
            ("100%", MatchKind::Equals, 1),
            ("0%", MatchKind::Contains, 1),
            ("1.5", MatchKind::Equals, 1),
            ("6ECD8C99-4036-403d-bf84-cf8400f67836", MatchKind::Equals, 1),
            ("6ecd", MatchKind::StartsWith, 1),
            ("^an o.*r$", MatchKind::Pattern, 1),
            ("nothing like it", MatchKind::Contains, 0),
        ] {
            let hits = find(session, &search(text, kind));
            assert_eq!(hits.len(), count, "{text}: {hits:?}");
            // The row can be found again.
            for hit in hits {
                let condition = hit.condition(session.driver().dialect());
                let sql = format!(
                    "select 1 from \"Seek\".\"{}\" where {condition}",
                    hit.table.name
                );
                assert_eq!(fetch(session, &sql).unwrap().len(), 1, "{sql}");
            }
        }
        drop(seeker);
        run(
            session,
            "reset search_path; drop schema \"Seek\" cascade; drop role seeker",
        );
    });
}
