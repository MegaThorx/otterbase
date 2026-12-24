//! What the checks have to know about MySQL and MariaDB.

use super::functions;
use crate::{
    ServerInfo,
    sql::check::{Grammar, MySqlRules},
};

const AGGREGATES: &[&str] = &[
    "avg",
    "bit_and",
    "bit_or",
    "bit_xor",
    "count",
    "group_concat",
    "json_arrayagg",
    "json_objectagg",
    "max",
    "median",
    "min",
    "percentile_cont",
    "percentile_disc",
    "st_collect",
    "std",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "sum",
    "var_pop",
    "var_samp",
    "variance",
];

const fn grammar(exact_tables: bool, full_grouping: bool) -> Grammar {
    Grammar {
        only_warnings: false,
        // Also those of the `mysql` program, which scripts are written for.
        #[rustfmt::skip]
        statements: &[
            "alter", "analyze", "backup", "begin", "binlog", "cache", "call", "case", "change",
            "check", "checksum", "clone", "close", "commit", "connect", "create", "deallocate",
            "declare", "delete", "delimiter", "desc", "describe", "do", "drop", "end", "exchange",
            "execute", "exit", "explain", "fetch", "flush", "for", "get", "grant", "handler",
            "help", "if", "import", "insert", "install", "kill", "leave", "load", "lock", "loop",
            "notee", "open", "optimize", "pager", "prepare", "print", "purge", "quit", "rehash",
            "release", "rename", "repair", "repeat", "replace", "reset", "resignal", "restart",
            "return", "revoke", "rollback", "savepoint", "select", "set", "show", "shutdown",
            "signal", "slave", "source", "start", "status", "stop", "system", "table", "tee",
            "truncate", "uninstall", "unlock", "update", "use", "values", "warnings", "while",
            "with", "xa",
        ],
        hidden_columns: &["_rowid", "row_end", "row_start", "rownum"],
        bare_functions: &[
            "current_date",
            "current_role",
            "current_time",
            "current_timestamp",
            "current_user",
            "localtime",
            "localtimestamp",
            "utc_date",
            "utc_time",
            "utc_timestamp",
        ],
        special_functions: &[],
        mysql: Some(MySqlRules {
            exact_tables,
            full_grouping,
            is_built_in: functions::is_built_in,
            built_in: functions::all,
            aggregates: AGGREGATES,
        }),
    }
}

/// For each way that names are compared, and each way to group.
static GRAMMARS: [[Grammar; 2]; 2] = [
    [grammar(false, false), grammar(false, true)],
    [grammar(true, false), grammar(true, true)],
];

pub(super) fn of(server: Option<&ServerInfo>) -> &'static Grammar {
    // Without a server, nothing depends on it.
    let exact = server.is_some_and(|server| server.exact_table_names);
    let full = server.is_some_and(|server| server.full_grouping);
    &GRAMMARS[usize::from(exact)][usize::from(full)]
}
