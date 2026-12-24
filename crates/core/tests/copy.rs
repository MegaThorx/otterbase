//! Rows in bulk, and that the session is as good as new afterwards.

mod common;

use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{block_on, connect, events, open, run};
use otterbase_core::{Session, TransactionState};

/// Types and tags come from counting the server's messages, which copying
/// would upset if it were left at that.
async fn assert_as_good_as_new(session: &Session, state: TransactionState) {
    assert!(!session.is_closed());
    assert_eq!(session.transaction(), state);
    if state == TransactionState::Failed {
        session.fetch("rollback").await.unwrap();
    }
    let rows = session.fetch("select 1::int8 as a, 'x'::text as b").await;
    let rows = rows.unwrap();
    let types: Vec<_> = rows
        .columns()
        .iter()
        .map(|c| c.type_name.as_str())
        .collect();
    assert_eq!(types, ["int8", "text"]);
    let query = session.execute("set local a.b = 1; show search_path", 1);
    let events = events(&query);
    let tags: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            otterbase_core::QueryEvent::StatementDone(done) => done.tag.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(tags, ["SET", "SHOW"]);
}

const HOSTILE: &[Option<&str>] = &[
    None,
    Some(""),
    Some("\\N"),
    Some("\\."),
    Some("NULL"),
    Some("tab\there"),
    Some("line\nbreak\r\nand \\ more \\n"),
    Some("\"quoted\", 'twice' $$ 🦦"),
    Some(" padded "),
    Some("\u{b}\u{8}\u{c}\u{1}"),
];

#[test]
fn copies_hostile_values_both_ways() {
    let Some((_core, session)) = connect() else {
        return;
    };
    block_on(async move {
        run(&session, "create temp table t (id int, v text)");
        let dialect = session.driver().dialect();
        let columns = ["\"id\"".to_owned(), "\"v\"".to_owned()];
        let copy = session.copy_in(&dialect.bulk_load("t", &columns).unwrap());
        for (ix, value) in HOSTILE.iter().enumerate() {
            let mut row = Vec::new();
            dialect.bulk_row(&[Some(&ix.to_string()), *value], &mut row);
            assert!(copy.send(row.into()).await);
        }
        assert_eq!(copy.finish().await, Ok(HOSTILE.len() as u64));
        assert_as_good_as_new(&session, TransactionState::None).await;

        let rows = session.fetch("select v from t order by id").await.unwrap();
        let read: Vec<_> = rows
            .iter()
            .map(|row| row.get(0).map(str::to_owned))
            .collect();
        let wanted: Vec<_> = HOSTILE.iter().map(|v| v.map(str::to_owned)).collect();
        assert_eq!(read, wanted);

        let copy = session.copy_out("copy (select v from t order by id) to stdout");
        let (mut data, mut count) = (Vec::new(), 0);
        while let Some(chunk) = copy.next().await {
            data.extend_from_slice(&chunk.data);
            count += chunk.rows;
        }
        assert_eq!(copy.finish().await, Ok(HOSTILE.len() as u64));
        assert_eq!(count, HOSTILE.len() as u64);
        assert!(data.starts_with(b"\\N\n\n\\\\N\n\\\\.\n"));
        assert_as_good_as_new(&session, TransactionState::None).await;
    });
}

#[test]
fn a_refused_row_is_named_and_sending_stops() {
    let Some((_core, session)) = connect() else {
        return;
    };
    block_on(async move {
        run(&session, "create temp table t (id int)");
        run(&session, "begin");
        let copy = session.copy_in("copy t (id) from stdin");
        assert!(copy.send(Bytes::from_static(b"1\n2\nthree\n")).await);
        let more = Bytes::from("4\n".repeat(50_000));
        let mut sent = 0;
        while copy.send(more.clone()).await {
            sent += 1;
            assert!(sent < 5000, "kept sending to a server that gave up");
        }
        let error = copy.finish().await.unwrap_err();
        assert_eq!(error.row, Some(3));
        assert_eq!(error.column.as_deref(), Some("id"));
        assert_eq!(error.error.code.as_deref(), Some("22P02"));
        assert_as_good_as_new(&session, TransactionState::Failed).await;

        // Refused before the first row.
        let copy = session.copy_in("copy missing from stdin");
        assert!(
            copy.finish()
                .await
                .unwrap_err()
                .error
                .message
                .contains("missing")
        );
        assert_as_good_as_new(&session, TransactionState::None).await;

        // Refused by a trigger, after the server asked for rows.
        run(
            &session,
            "create function pg_temp.no() returns trigger language plpgsql \
             as $$ begin raise 'not today'; end $$; \
             create trigger no before insert on t for each statement \
             execute function pg_temp.no()",
        );
        let copy = session.copy_in("copy t (id) from stdin");
        while copy.send(more.clone()).await {}
        let error = copy.finish().await.unwrap_err();
        assert!(error.error.message.contains("not today"), "{error:?}");
        assert_as_good_as_new(&session, TransactionState::None).await;
    });
}

#[test]
fn dropping_takes_back_the_rows() {
    let Some((_core, session)) = connect() else {
        return;
    };
    block_on(async move {
        run(&session, "create temp table t (id int)");
        let copy = session.copy_in("copy t (id) from stdin");
        for _ in 0..20 {
            assert!(copy.send(Bytes::from("4\n".repeat(50_000))).await);
        }
        drop(copy);
        let rows = session.fetch("select count(*) from t").await.unwrap();
        assert_eq!(rows.iter().next().unwrap().get(0), Some("0"));
        assert_as_good_as_new(&session, TransactionState::None).await;

        let copy = session.copy_out("copy (select generate_series(1, 1000000000)) to stdout");
        assert!(copy.next().await.is_some());
        let started = Instant::now();
        drop(copy);
        assert_as_good_as_new(&session, TransactionState::None).await;
        assert!(started.elapsed() < Duration::from_secs(10));

        // While it waits for the server, not for us. Some are told to stop
        // before the server has begun.
        for wait in 0..40 {
            let copy = session.copy_out("copy (select pg_sleep(60)) to stdout");
            let started = Instant::now();
            std::thread::sleep(Duration::from_micros(wait * 25));
            drop(copy);
            assert_as_good_as_new(&session, TransactionState::None).await;
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    });
}

#[test]
fn read_only_connections_only_copy_out() {
    let Some((_core, connection)) = open(|profile| profile.params.read_only = true) else {
        return;
    };
    block_on(async move {
        let session = connection.open_session().recv().await.unwrap().unwrap();
        let error = session
            .copy_in("copy t from stdin")
            .finish()
            .await
            .unwrap_err();
        assert!(error.error.message.contains("read-only"), "{error:?}");
        let copy = session.copy_out("copy (select 1) to stdout");
        assert_eq!(copy.next().await.unwrap().data, "1\n");
        assert_eq!(copy.finish().await, Ok(1));
        let two = session.copy_out("copy (select 1) to stdout; select 2");
        assert!(two.finish().await.is_err());
        let file = session.copy_out("copy (select 1) to '/tmp/x'");
        assert!(file.finish().await.is_err());
        assert_as_good_as_new(&session, TransactionState::None).await;
    });
}
