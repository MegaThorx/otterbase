//! The shared servers run without the performance schema, as MariaDB does by
//! default. What is missing has to be explained.

use otterbase_core::admin::{Scope, StatementOrder, Statements, StatementsQuery};

use crate::common::block_on;
use crate::server::{cell, each};

#[test]
fn without_the_performance_schema() {
    each("watching", |server| {
        let session = &server.session;
        let admin = session.driver().administration().unwrap();
        let query = StatementsQuery {
            order: StatementOrder::TotalTime,
            limit: 10,
            this_database: false,
        };
        let Statements::Off(guide) = block_on(admin.statements(session, &query)).unwrap() else {
            panic!("it is off");
        };
        let steps = format!("{guide:?}");
        assert!(steps.contains("performance_schema"), "{steps}");

        let activity = block_on(admin.activity(session)).unwrap();
        assert!(activity.sessions.iter().any(|session| session.is_own));
        let first = block_on(admin.sample(session, Scope::Server)).unwrap();
        let second = block_on(admin.sample(session, Scope::Server)).unwrap();
        assert!(second.counters.statements.unwrap() > first.counters.statements.unwrap());
        block_on(admin.overview(session)).unwrap();
        // If all tables are in one file, what is free in it isn't theirs.
        let own_files = cell(session, "select @@global.innodb_file_per_table") == "1";
        let tables = block_on(admin.table_health(session)).unwrap();
        let mut inno = tables.iter().filter(|table| table.engine == "InnoDB");
        assert!(inno.all(|table| own_files || table.bloat_bytes.is_none()));
        let indexes = block_on(admin.index_health(session)).unwrap();
        assert_eq!(indexes.since, None);
        // Nothing counts how often they are used.
        assert!(indexes.indexes.iter().all(|index| index.scans.is_none()));
    });
}
