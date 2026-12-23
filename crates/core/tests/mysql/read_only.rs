use std::{
    io::{Read, Write},
    net::TcpListener,
};

use otterbase_core::{ConnectErrorKind, Session, StatementLog, parse_url};

use crate::{
    Server, cell,
    common::{fetch, run},
    each,
};

fn read_only(server: &Server) -> Session {
    let connection = server.open(|profile| profile.params.read_only = true);
    connection.open_session().recv_blocking().unwrap().unwrap()
}

#[test]
fn read_only_connections_never_write() {
    each("read_only", |server| {
        run(
            &server.session,
            "create table t (a int) engine=InnoDB;
             create table m (a int) engine=MyISAM;
             insert into t values (1); insert into m values (1);
             delimiter //
             create function keep(x int) returns int modifies sql data
             begin insert into t values (x); return x; end//
             create function keep_m(x int) returns int modifies sql data
             begin insert into m values (x); return x; end//
             create function unlock_session(x int) returns int modifies sql data
             begin set session transaction read write; return x; end//
             create function unlock_next(x int) returns int modifies sql data
             begin set transaction read write; return x; end//
             create procedure p() insert into t values (2)//
             delimiter ;
             create view w as select keep(a) from t;
             create view u as select unlock_next(a) from t",
        );
        if server.is_maria {
            run(&server.session, "create sequence s");
        }
        let session = read_only(server);
        assert_eq!(cell(&session, "select count(*) from t"), "1");
        // Refused here, before anything is sent.
        for sql in [
            "insert into t values (2)",
            "select 1; delete from t",
            "with a as (select 1) update t set a = 2",
            "/*!50000 insert into t values (2) */",
            "select 1 /*!50000 into outfile '/tmp/otter' */",
            "create temporary table x (a int)",
            "call p()",
            "prepare q from 'insert into t values (2)'",
            "set session transaction read write",
            "set session transaction_read_only = 0",
            "set @a = 1, `transaction_read_only` = 0",
            "start transaction read write",
            "do keep(2)",
        ] {
            let error = fetch(&session, sql).unwrap_err();
            assert!(error.message.contains("read-only"), "{sql}: {error}");
        }
        // Refused by the server, whatever was tried before to unlock it.
        for sql in ["select keep(2)", "select * from w", "select keep_m(2)"] {
            for unlock in [
                "select 1",
                "select unlock_session(1)",
                "select unlock_next(1)",
                "select a, unlock_next(a) from t",
                "select * from u",
                "set @a = unlock_session(1)",
                "begin; select unlock_session(1); commit",
                "begin; select unlock_session(1); commit and chain; select 1",
                "set autocommit = 0; select unlock_next(1); commit",
            ] {
                let _ = fetch(&session, unlock);
                let error = fetch(&session, sql).unwrap_err();
                let code = error.code.as_deref();
                assert_eq!(code, Some("1792"), "{unlock}; {sql}: {error}");
                run(&session, "rollback; set autocommit = 1");
            }
            let both = format!("begin; select unlock_session(1); {sql}");
            assert!(fetch(&session, &both).is_err());
            run(&session, "rollback");
        }
        let _ = fetch(&session, "select unlock_session(1), keep(2)");
        let _ = fetch(&session, "select unlock_next(1), keep(2)");
        if server.is_maria {
            assert!(fetch(&session, "select next value for s").is_err());
            assert!(fetch(&session, "select nextval(s)").is_err());
        }
        for table in ["t", "m"] {
            let sql = format!("select group_concat(a) from {table}");
            assert_eq!(cell(&server.session, &sql), "1", "{table}");
        }
    });
}

#[test]
fn login_methods() {
    each("login", |server| {
        let methods: &[&str] = match server.is_maria {
            true => &[
                "identified by 'p@ss'",
                "identified via ed25519 using password('p@ss')",
            ],
            false => &[
                "identified with caching_sha2_password by 'p@ss'",
                "identified with sha256_password by 'p@ss'",
            ],
        };
        if server.is_maria {
            // Not loaded by default. It stays, which does no harm.
            let _ = fetch(&server.session, "install soname 'auth_ed25519'");
        }
        let (params, _) = parse_url(&server.url).unwrap();
        for method in methods {
            run(
                &server.session,
                &format!(
                    "drop user if exists otter_login; create user otter_login {method}; \
                     grant all on otter_login.* to otter_login"
                ),
            );
            let url = |password: &str| {
                format!(
                    "mysql://otter_login:{password}@{}:{}/otter_login",
                    params.host, params.port
                )
            };
            // The second time the server may remember the password.
            for _ in 0..2 {
                let session = server.core.connect(&url("p%40ss")).recv_blocking().unwrap();
                let session = session.unwrap_or_else(|error| panic!("{method}: {error}"));
                assert_eq!(cell(&session, "select database()"), "otter_login");
            }
            for wrong in ["hunter2", ""] {
                let refused = server.core.connect(&url(wrong)).recv_blocking().unwrap();
                let error = refused.err().unwrap();
                assert_eq!(error.kind, ConnectErrorKind::Authentication, "{error}");
                assert!(!error.message.contains("hunter2"), "{error}");
            }
        }
        run(&server.session, "drop user otter_login");
    });
}

#[test]
fn connection_errors_are_told_apart() {
    each("errors", |server| {
        let (params, _) = parse_url(&server.url).unwrap();
        let address = format!("{}:{}", params.host, params.port);
        for (url, kind) in [
            (
                format!("mysql://root@{address}/missing_db"),
                ConnectErrorKind::Server,
            ),
            (
                "mysql://root@127.0.0.1:1/x".into(),
                ConnectErrorKind::Unreachable,
            ),
            (
                format!("mysql://root@{address}/?ssl-mode=required"),
                ConnectErrorKind::Unsupported,
            ),
        ] {
            let error = server
                .core
                .connect(&url)
                .recv_blocking()
                .unwrap()
                .err()
                .unwrap();
            assert_eq!(error.kind, kind, "{url}: {error}");
        }
    });
}

#[test]
fn statements_are_logged_without_passwords() {
    each("log", |server| {
        let log: &StatementLog = server.core.log();
        let entries = log.subscribe();
        run(
            &server.session,
            "drop user if exists otter_log; create user otter_log identified by 'hunter2'; \
             drop user otter_log",
        );
        let logged: Vec<_> = std::iter::from_fn(|| entries.try_recv().ok()).collect();
        assert_eq!(logged.len(), 3);
        assert!(logged.iter().all(|entry| !entry.sql.contains("hunter2")));
    });
}

/// A server that asks for the password itself doesn't get it unencrypted.
#[test]
fn never_sends_the_password_in_plain_text() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let packet = |sequence: u8, body: &[u8]| {
            let length = u8::try_from(body.len()).unwrap();
            [&[length, 0, 0, sequence], body].concat()
        };
        let mut greeting = b"\x0a8.4.0\0\x01\0\0\x0012345678\0".to_vec();
        // Every capability except encryption and compression.
        greeting.extend(0xf7df_u16.to_le_bytes());
        greeting.extend([45, 2, 0]);
        greeting.extend(0x01ff_u16.to_le_bytes());
        greeting.extend([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        greeting.extend(b"123456789012\0mysql_native_password\0");
        stream.write_all(&packet(0, &greeting)).unwrap();
        let mut said = vec![0; 4096];
        let length = stream.read(&mut said).unwrap();
        said.truncate(length);
        let switch = packet(2, b"\xfemysql_clear_password\0\0");
        stream.write_all(&switch).unwrap();
        stream.read_to_end(&mut said).unwrap();
        said
    });
    let core = otterbase_core::Core::new().unwrap();
    let url = format!("mysql://root:hunter2@127.0.0.1:{port}/");
    let refused = core.connect(&url).recv_blocking().unwrap();
    let error = refused.err().unwrap();
    assert_eq!(error.kind, ConnectErrorKind::Unsupported, "{error}");
    let said = server.join().unwrap();
    assert!(said.windows(4).any(|part| part == b"root"));
    assert!(!said.windows(7).any(|part| part == b"hunter2"));
}
