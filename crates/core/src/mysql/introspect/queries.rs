//! `filter` is a condition behind the name of a schema, such as `= 'shop'`.
//! Each query names its schema and table first.

use super::Version;
use crate::{Dialect as _, Rows, mysql::dialect::MySqlDialect};

/// The databases that belong to the server.
pub(in crate::mysql) const SYSTEM: &str =
    "'information_schema', 'mysql', 'performance_schema', 'sys'";

pub(super) fn schemas(version: Version) -> String {
    let comment = match version.is_maria && version.number >= (10, 5, 0) {
        true => "schema_comment",
        false => "null",
    };
    format!(
        "select schema_name, default_collation_name, {comment} from information_schema.schemata"
    )
}

pub(super) fn tables(filter: &str) -> String {
    format!(
        "select table_schema, table_name, table_type, table_comment, table_rows, \
         table_collation, engine, create_options \
         from information_schema.tables where table_schema {filter}"
    )
}

pub(super) fn views(filter: &str, version: Version) -> String {
    // MySQL only tells in `show create view`.
    let algorithm = match version.is_maria && version.number >= (10, 1, 3) {
        true => "algorithm",
        false => "''",
    };
    format!(
        "select table_schema, table_name, view_definition, definer, security_type, check_option, \
         collation_connection, {algorithm} \
         from information_schema.views where table_schema {filter}"
    )
}

pub(super) fn columns(filter: &str, version: Version) -> String {
    let srid = match !version.is_maria && version.number >= (8, 0, 3) {
        true => "srs_id",
        false => "null",
    };
    format!(
        "select table_schema, table_name, column_name, ordinal_position, column_type, is_nullable, \
         column_default, extra, generation_expression, collation_name, column_comment, data_type, \
         privileges, {srid}, column_key \
         from information_schema.columns where table_schema {filter} \
         order by table_schema, table_name, ordinal_position"
    )
}

pub(super) fn indexes(filter: &str, version: Version) -> String {
    let expression = match !version.is_maria && version.number >= (8, 0, 13) {
        true => "expression",
        false => "null",
    };
    let visible = match (version.is_maria, version.number) {
        (true, number) if number >= (10, 6, 0) => "ignored = 'NO'",
        (false, number) if number >= (8, 0, 0) => "is_visible = 'YES'",
        _ => "1",
    };
    format!(
        "select table_schema, table_name, index_name, non_unique, column_name, sub_part, \
         collation, index_type, {expression}, {visible}, index_comment \
         from information_schema.statistics where table_schema {filter} \
         order by table_schema, table_name, index_name, seq_in_index"
    )
}

pub(super) fn key_columns(filter: &str) -> String {
    format!(
        "select table_schema, table_name, constraint_name, column_name, referenced_table_schema, \
         referenced_table_name, referenced_column_name \
         from information_schema.key_column_usage \
         where table_schema {filter} and referenced_table_name is not null \
         order by table_schema, table_name, constraint_name, ordinal_position"
    )
}

pub(super) fn key_rules(filter: &str) -> String {
    format!(
        "select constraint_schema, table_name, constraint_name, update_rule, delete_rule \
         from information_schema.referential_constraints where constraint_schema {filter}"
    )
}

pub(super) fn checks(filter: &str, version: Version) -> String {
    match version.is_maria {
        true => format!(
            "select constraint_schema, table_name, constraint_name, check_clause, 'YES', {} \
             from information_schema.check_constraints where constraint_schema {filter}",
            // Those of a column are written along with it.
            match version.number >= (10, 5, 10) {
                true => "level = 'Column'",
                false => "0",
            }
        ),
        false => format!(
            "select t.table_schema, t.table_name, t.constraint_name, c.check_clause, t.enforced, 0 \
             from information_schema.table_constraints t \
             join information_schema.check_constraints c \
             on c.constraint_schema = t.constraint_schema \
             and c.constraint_name = t.constraint_name \
             where t.table_schema {filter} and t.constraint_type = 'CHECK'"
        ),
    }
}

pub(super) fn partitions(filter: &str) -> String {
    format!(
        "select table_schema, table_name, partition_method, partition_expression, \
         partition_name, partition_description, partition_comment, \
         subpartition_method, subpartition_expression, subpartition_name \
         from information_schema.partitions \
         where table_schema {filter} and partition_name is not null \
         order by table_schema, table_name, partition_ordinal_position, \
         subpartition_ordinal_position"
    )
}

pub(super) fn triggers(filter: &str) -> String {
    format!(
        "select event_object_schema, event_object_table, trigger_name, action_timing, \
         event_manipulation, action_statement, definer, sql_mode, collation_connection \
         from information_schema.triggers where trigger_schema {filter} \
         order by event_object_schema, event_object_table, action_timing, event_manipulation, \
         action_order"
    )
}

pub(super) fn routines(filter: &str, definitions: bool) -> String {
    let body = if definitions {
        "routine_definition"
    } else {
        "null"
    };
    format!(
        "select routine_schema, routine_name, routine_type, dtd_identifier, definer, \
         routine_comment, is_deterministic, sql_data_access, security_type, {body}, sql_mode, \
         collation_connection, database_collation, character_set_name, collation_name \
         from information_schema.routines \
         where routine_schema {filter} and routine_type in ('FUNCTION', 'PROCEDURE')"
    )
}

pub(super) fn parameters(filter: &str) -> String {
    format!(
        "select specific_schema, specific_name, routine_type, parameter_mode, parameter_name, \
         dtd_identifier, character_set_name, collation_name from information_schema.parameters \
         where specific_schema {filter} and ordinal_position > 0 \
         order by specific_schema, specific_name, routine_type, ordinal_position"
    )
}

/// Who may run or change which routine.
pub(super) fn routine_privileges(filter: &str) -> String {
    format!(
        "select db, routine_name, routine_type, user, host, proc_priv from mysql.procs_priv \
         where db {filter} order by user, host"
    )
}

/// All views with this in their query.
pub(super) fn views_with(condition: &str) -> String {
    format!(
        "select table_schema, table_name, view_definition from information_schema.views \
         where table_schema not in ({SYSTEM}) and ({condition}) order by 1, 2"
    )
}

pub(super) fn events(filter: &str) -> String {
    format!(
        "select event_schema, event_name, definer, event_type, execute_at, interval_value, \
         interval_field, starts, ends, status, on_completion, event_comment, event_definition, \
         sql_mode, collation_connection, time_zone \
         from information_schema.events where event_schema {filter}"
    )
}

pub(super) fn sequences(filter: &str) -> String {
    format!(
        "select sequence_schema, sequence_name, data_type \
         from information_schema.sequences where sequence_schema {filter}"
    )
}

/// What each sequence among these [`tables`] keeps about itself, with a query for each.
pub(super) fn sequence_details(tables: &Rows) -> Vec<String> {
    let sequences = tables.iter().filter(|row| row.text(2) == "SEQUENCE");
    let queries = sequences.map(|row| {
        let (schema, name) = (row.text(0), row.text(1));
        format!(
            "select {}, {}, start_value, minimum_value, maximum_value, increment, cycle_option, \
             cache_size from {}",
            MySqlDialect.quote_literal(schema),
            MySqlDialect.quote_literal(name),
            MySqlDialect.qualified_name(schema, name)
        )
    });
    queries.collect()
}

/// Who may do what with tables, or with the columns of tables.
pub(super) fn privileges(what: Granted, filter: &str) -> String {
    let (table, columns) = match what {
        Granted::Server => ("user_privileges", "'', '', ''"),
        Granted::Schema => ("schema_privileges", "table_schema, '', ''"),
        Granted::Table => ("table_privileges", "table_schema, table_name, ''"),
        Granted::Column => ("column_privileges", "table_schema, table_name, column_name"),
    };
    format!(
        "select {columns}, grantee, privilege_type, is_grantable = 'YES' \
         from information_schema.{table} where {filter} and privilege_type <> 'USAGE' \
         order by grantee, privilege_type"
    )
}

#[derive(Clone, Copy)]
pub(super) enum Granted {
    Server,
    Schema,
    Table,
    Column,
}

/// The foreign keys that point at a table, in the form of [`key_columns`].
pub(super) fn references(schema: &str, table: &str) -> String {
    format!(
        "select table_schema, table_name, constraint_name, column_name, referenced_table_schema, \
         referenced_table_name, referenced_column_name \
         from information_schema.key_column_usage \
         where referenced_table_schema = {schema} and referenced_table_name = {table} \
         order by table_schema, table_name, constraint_name, ordinal_position"
    )
}

/// Engines whose tables take part in transactions.
pub(super) const ENGINES: &str =
    "select engine from information_schema.engines where transactions = 'YES'";

/// Name, whether it can log in, and what it may do everywhere.
pub(super) fn users(version: Version) -> String {
    let can_login = match version.is_maria {
        true => "is_role = 'N'",
        false => "account_locked = 'N'",
    };
    format!(
        "select user, host, {can_login}, super_priv = 'Y', create_priv = 'Y', \
         create_user_priv = 'Y', repl_slave_priv = 'Y', max_user_connections from mysql.user"
    )
}

/// Each user or role with one it belongs to.
pub(super) fn members(version: Version) -> &'static str {
    match version.is_maria {
        true => "select user, host, role, '' from mysql.roles_mapping",
        false => "select to_user, to_host, from_user, from_host from mysql.role_edges",
    }
}
