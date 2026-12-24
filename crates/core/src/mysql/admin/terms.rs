use super::super::introspect::Version;
use crate::{
    admin::{
        CONNECTIONS, GrantKind, LOGIN, MembershipOption, Panel, ROWS_CHANGED, RoleTerms,
        StatementOrder, Terms, cache_hits,
    },
    chart::Unit,
};

pub const MYSQL: Terms = Terms {
    panels: &PANELS,
    throughput: ("Statements", |rates| rates.statements.unwrap_or_default()),
    // The server counts all of this for itself as a whole.
    has_database_scope: false,
    no_replicas: "No replicas.",
    statement_orders: &[
        StatementOrder::TotalTime,
        StatementOrder::MeanTime,
        StatementOrder::MaxTime,
        StatementOrder::Calls,
        StatementOrder::Rows,
        StatementOrder::RowsRead,
        StatementOrder::WithoutIndex,
        StatementOrder::DiskTables,
    ],
    explains_without_values: false,
    has_dead_rows: false,
    indexes_note: "Each row that is read through an index is a use. ",
    tables_note: "Rows are an estimate. Wasted is what the file of a table holds for later, \
                  without the few MB that InnoDB always keeps. It is unknown if the server is \
                  set to keep all tables in one file.",
    not_maintainable: "",
    roles: ROLES,
};

const ROLES: RoleTerms = RoleTerms {
    // Anything else is granted like any other privilege.
    attributes: &[LOGIN],
    kinds: &[
        (GrantKind::Schema, "Database"),
        (GrantKind::Table, "Table or view"),
        (GrantKind::Column, "Column"),
        (GrantKind::Routine, "Function"),
        (GrantKind::Procedure, "Procedure"),
    ],
    has_everyone: false,
    name_hint: "name@host, or only the name for any host",
    has_comment: true,
    has_expiry: false,
    membership_options: &[MembershipOption {
        label: "active from login",
        field: |member| &mut member.inherit,
        is_exclusive: false,
        is_only_for_logins: true,
    }],
    has_grant_options: false,
    no_password: "no password, so whoever knows the name can log in",
    remove_password: "No password: whoever knows the name can log in",
    weak_password: "password is kept in the old way, which is easy to break: set it again",
    has_owners: false,
    only_members: false,
};

/// It keeps no example of a statement, and its roles are something else than
/// its users.
pub fn mariadb(version: Version) -> Terms {
    Terms {
        roles: RoleTerms {
            has_everyone: version.number >= (10, 11, 0),
            has_comment: false,
            membership_options: &[MembershipOption {
                label: "active from login",
                field: |member| &mut member.inherit,
                is_exclusive: true,
                is_only_for_logins: true,
            }],
            only_members: true,
            ..ROLES
        },
        ..MYSQL
    }
}

const PANELS: [Panel; 9] = [
    CONNECTIONS,
    Panel::new(
        "Statements per second",
        "Statements that clients sent, and transactions that they ended themselves",
        &[
            ("statements", |_, rates| rates?.statements),
            ("commits", |_, rates| Some(rates?.commits)),
            ("rollbacks", |_, rates| Some(rates?.rollbacks)),
        ],
    ),
    cache_hits("Reads that InnoDB answered from its buffer pool. Others came from the disk"),
    Panel::new(
        "Rows read per second",
        "Rows that scans of whole tables went through, and rows that were found by an index",
        &[
            ("scanned", |_, rates| Some(rates?.rows_returned)),
            ("by index", |_, rates| Some(rates?.rows_fetched)),
        ],
    ),
    ROWS_CHANGED,
    Panel::new(
        "Pages per second",
        "Pages that weren't in the buffer pool, and those written back",
        &[
            ("read", |_, rates| Some(rates?.blocks_read)),
            ("written", |_, rates| rates?.blocks_written),
        ],
    ),
    Panel::new(
        "Locks",
        "Rows that open transactions have locked, and sessions that wait for a lock",
        &[
            ("locked rows", |sample, _| Some(sample.locks_held as f64)),
            ("waiting", |sample, _| Some(sample.locks_waiting as f64)),
        ],
    ),
    Panel::new(
        "Temporary tables on the disk per second",
        "Made for sorting and grouping because they didn't fit into memory",
        &[("created", |_, rates| Some(rates?.temp_files))],
    ),
    Panel::new(
        "Redo log",
        "The log of changes that InnoDB needs after a crash",
        &[("written", |_, rates| rates?.wal_bytes)],
    )
    .unit(Unit::BytesPerSecond),
];
