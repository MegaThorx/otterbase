use otterbase_core::{TypeCategory, catalog::ObjectName};

use crate::{
    common::{block_on, events, fetch, run},
    each,
};
use otterbase_core::QueryEvent;

const TABLE: &str = "create table v (
    big bigint unsigned primary key, exact decimal(65, 30), bits bit(10), flag tinyint(1),
    doc json, fixed binary(4), bytes blob, note text, kind enum('x', 'y'), some set('p', 'q'),
    day date, moment datetime(6), stamp timestamp null, span time(2), yr year,
    dbl double, place point, latin varchar(20) character set latin1, zero int(8) zerofill)";

#[test]
fn values_lose_nothing() {
    each("values", |server| {
        let session = &server.session;
        run(session, TABLE);
        run(
            session,
            r#"set sql_mode = '';
            insert into v values (18446744073709551615,
                12345678901234567890123456789012345.123456789012345678901234567890, b'101', 2,
                '{"a": 18446744073709551615}', 'ab', x'00ff5c27', 'ž🦦\\\'\0\n', 'y', 'p,q',
                '0000-00-00', '9999-12-31 23:59:59.999999', null, '-838:59:59', 1901,
                0.1, point(1, 2), 'é', 7);
            insert into v (big) values (0)"#,
        );
        let rows = fetch(session, "select * from v order by big desc").unwrap();
        let row = rows.iter().next().unwrap();
        let cells: Vec<_> = (0..19).map(|column| row.get(column)).collect();
        assert_eq!(
            cells,
            [
                Some("18446744073709551615"),
                Some("12345678901234567890123456789012345.123456789012345678901234567890"),
                Some("0000000101"),
                Some("2"),
                Some("{\"a\": 18446744073709551615}"),
                Some("0x61620000"),
                Some("0x00FF5C27"),
                Some("ž🦦\\'\0\n"),
                Some("y"),
                Some("p,q"),
                Some("0000-00-00"),
                Some("9999-12-31 23:59:59.999999"),
                None,
                Some("-838:59:59.00"),
                Some("1901"),
                Some("0.1"),
                Some("0x000000000101000000000000000000F03F0000000000000040"),
                Some("é"),
                Some("00000007"),
            ]
        );
        let empty = rows.iter().nth(1).unwrap();
        assert!((1..19).all(|column| empty.get(column).is_none()));

        // What is shown can be written back as it is.
        run(session, "create table back like v");
        let quote = |text: &str| session.driver().dialect().quote_literal(text);
        let values: Vec<_> = cells
            .iter()
            .enumerate()
            .map(|(column, cell)| match (column, cell) {
                (_, None) => "null".to_owned(),
                (2, Some(bits)) => format!("b'{bits}'"),
                (5 | 6 | 16, Some(hex)) => (*hex).to_owned(),
                (_, Some(text)) => quote(text),
            })
            .collect();
        run(
            session,
            &format!("insert into back values ({})", values.join(",")),
        );
        let again = fetch(session, "select * from back").unwrap();
        let again = again.iter().next().unwrap();
        assert_eq!(
            (0..19).map(|column| again.get(column)).collect::<Vec<_>>(),
            cells
        );
    });
}

#[test]
fn large_values_arrive_whole() {
    each("large", |server| {
        let session = &server.session;
        run(session, "set global max_allowed_packet = 67108864");
        let connection = server.open(|_| {});
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        // Longer than what fits one packet, in both directions.
        let length = (1 << 24) + 10;
        let sql = format!("select '{}' a, 7 b", "é".repeat(length / 2));
        let rows = fetch(&session, &sql).unwrap();
        let row = rows.iter().next().unwrap();
        assert_eq!((row.text(0).len(), row.text(1)), (length, "7"));
        assert!(row.text(0).chars().all(|c| c == 'é'));
        for length in [(1 << 24) - 5, (1 << 24) - 6, 250, 251, 65535, 65536] {
            let rows = fetch(&session, &format!("select repeat('a', {length})")).unwrap();
            assert_eq!(rows.iter().next().unwrap().text(0).len(), length);
        }
    });
}

#[test]
fn columns_know_their_types_and_where_they_come_from() {
    each("columns", |server| {
        let session = &server.session;
        run(session, TABLE);
        run(
            session,
            "create view w as select big, note as remark from v",
        );
        let connection = server.open(|_| {});
        let sql = "select x.big as id, v.*, 1 + 1 from v x join v on v.big = x.big";
        let events = events(&session.execute(sql, 10));
        let Some(QueryEvent::Columns(columns)) = events.into_iter().next() else {
            panic!();
        };
        let table = ObjectName::new("otter_columns", "v");
        let columns = connection.resolve_columns(columns);
        let columns = columns.recv_blocking().unwrap().unwrap();
        let source = columns[0].source.as_ref().unwrap();
        assert_eq!(columns[0].name, "id");
        assert_eq!(source.table.as_ref(), Some(&table));
        assert_eq!(source.column.as_deref(), Some("big"));
        assert_eq!(source.column_number, 1);
        assert!(columns[0].type_name.starts_with("bigint"));
        assert!(columns[0].type_name.ends_with(" unsigned"));
        assert_eq!(columns[5].source.as_ref().unwrap().column_number, 5);
        assert_eq!(columns.last().unwrap().source, None);
        let categories: Vec<_> = columns[1..].iter().map(|column| column.category).collect();
        use TypeCategory::*;
        assert_eq!(
            categories,
            [
                Number, Number, Binary, Number, Json, Binary, Binary, Text, Enum, Text, DateTime,
                DateTime, DateTime, DateTime, Number, Number, Geometry, Text, Number, Number
            ]
        );
        assert_eq!(columns[9].type_name, "enum('x','y')");

        let rows = block_on(session.fetch("select remark from w")).unwrap();
        let source = rows.columns()[0].source.as_ref().unwrap();
        assert_eq!(source.table, Some(ObjectName::new("otter_columns", "w")));
        assert_eq!(source.column.as_deref(), Some("remark"));
    });
}

#[test]
fn unusual_settings_do_not_change_how_sql_is_read() {
    each("modes", |server| {
        run(
            &server.session,
            "set @before = @@global.sql_mode; set global sql_mode = 'ANSI,NO_BACKSLASH_ESCAPES'",
        );
        let connection = server.open(|_| {});
        let session = connection.open_session().recv_blocking().unwrap().unwrap();
        run(&server.session, "set global sql_mode = @before");
        let rows = fetch(&session, r#"select "a;\"b", 'c\'d', 'x' || 'y'"#).unwrap();
        let row = rows.iter().next().unwrap();
        assert_eq!(row.text(0), "a;\"b");
        assert_eq!(row.text(1), "c'd");
        // The harmless parts of the mode stay.
        assert_eq!(row.text(2), "xy");
    });
}
