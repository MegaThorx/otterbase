use super::{identifier, json_list, literal};
use crate::{
    QueryError, Session,
    admin::{StatementOrder, StatementStats, Statements, StatementsQuery, TurnOn, TurnOnStep},
};

/// The extension can be older than the server, so its columns count and not
/// the version. A loaded library shows by its settings, which all may see.
const PROBE: &str = "
select n.nspname, exists (select from pg_settings where name = 'pg_stat_statements.max'),
    (select json_agg(attname) from pg_attribute
     where attrelid = c.oid and attnum > 0 and not attisdropped),
    has_table_privilege(c.oid, 'select'), pg_has_role('pg_read_all_stats', 'usage'),
    (select setting from pg_settings where name = 'shared_preload_libraries'),
    exists (select from pg_available_extensions where name = 'pg_stat_statements'),
    (select rolsuper from pg_roles where rolname = current_user),
    has_schema_privilege(n.oid, 'usage')
from (select) one
left join pg_extension e on e.extname = 'pg_stat_statements'
left join pg_namespace n on n.oid = e.extnamespace
left join pg_class c on c.relnamespace = n.oid and c.relname = 'pg_stat_statements'";

pub async fn read(session: &Session, query: &StatementsQuery) -> Result<Statements, QueryError> {
    let rows = session.fetch(PROBE).await?;
    let row = rows.iter().next();
    let row = row.ok_or_else(|| QueryError::new("The server didn't answer."))?;
    let is_loaded = row.bool(1);
    if !is_loaded || row.get(0).is_none() {
        let is_available = row.bool(6);
        return Ok(Statements::Off(turn_on(
            is_loaded,
            row.get(0).is_some(),
            is_available,
            row.bool(7),
            row.get(5),
        )));
    }
    let schema = row.text(0).to_owned();
    if !row.bool(3) || !row.bool(8) {
        return Err(QueryError::new(format!(
            "You may not read the statistics. Ask an administrator for: GRANT USAGE ON SCHEMA {} \
             TO your role, and GRANT SELECT ON {}.pg_stat_statements TO your role.",
            identifier(&schema),
            identifier(&schema)
        )));
    }
    let columns = json_list(row.get(2));
    let (list, totals) = queries(&schema, &columns, query);
    let list = session.fetch(&list).await?;
    let mut is_hidden = false;
    let statements = list.iter().map(|row| {
        let number = |column| row.parse(column).unwrap_or_default();
        // The number is missing if the text is hidden.
        let sql = row.string(1).filter(|_| row.get(0).is_some());
        is_hidden |= sql.is_none();
        StatementStats {
            id: row.text(0).to_owned(),
            sql,
            user: row.text(2).to_owned(),
            database: row.text(3).to_owned(),
            calls: number(4),
            total_time: number(5),
            mean_time: number(6),
            min_time: number(7),
            max_time: number(8),
            deviation: row.parse(9),
            rows: number(10),
            blocks_hit: number(11),
            blocks_read: number(12),
            temp_blocks: number(13),
            io_time: number(14),
            ..StatementStats::default()
        }
    });
    let statements = statements.collect();
    let totals = session.fetch(&totals).await?;
    let totals = totals.iter().next();
    Ok(Statements::Ready {
        statements,
        schema,
        total_time: totals.and_then(|row| row.parse(0)).unwrap_or_default(),
        since: totals.and_then(|row| row.string(1)),
        can_reset: totals.is_some_and(|row| row.bool(2)),
        hidden: is_hidden.then(|| {
            "The text of statements of other users is hidden. To see it, ask an administrator \
             for: GRANT pg_read_all_stats TO your role."
                .to_owned()
        }),
    })
}

/// The list, and the totals.
fn queries(schema: &str, columns: &[String], query: &StatementsQuery) -> (String, String) {
    let has = |name: &str| columns.iter().any(|column| column == name);
    // Renamed in version 1.11.
    let io = match has("shared_blk_read_time") {
        true => "s.shared_blk_read_time + s.shared_blk_write_time",
        false => "s.blk_read_time + s.blk_write_time",
    };
    let order = match query.order {
        StatementOrder::TotalTime => "s.total_exec_time",
        StatementOrder::MeanTime => "s.mean_exec_time",
        StatementOrder::MaxTime => "s.max_exec_time",
        StatementOrder::Calls => "s.calls",
        StatementOrder::Rows => "s.rows",
        StatementOrder::BlocksRead => "s.shared_blks_read",
        StatementOrder::TempBlocks => "s.temp_blks_written",
        // It doesn't count these.
        StatementOrder::RowsRead | StatementOrder::WithoutIndex | StatementOrder::DiskTables => {
            "s.total_exec_time"
        }
    };
    let schema_name = identifier(schema);
    let only = match query.this_database {
        true => "where s.dbid = (select oid from pg_database where datname = current_database())",
        false => "",
    };
    let list = format!(
        "select s.queryid, s.query, r.rolname, d.datname, s.calls, s.total_exec_time,
    s.mean_exec_time, s.min_exec_time, s.max_exec_time, s.stddev_exec_time, s.rows,
    s.shared_blks_hit, s.shared_blks_read, s.temp_blks_read + s.temp_blks_written, {io}
from {schema_name}.pg_stat_statements s
left join pg_roles r on r.oid = s.userid
left join pg_database d on d.oid = s.dbid
{only}
order by {order} desc nulls last, s.queryid
limit {}",
        query.limit
    );
    let function = literal(&format!("{schema_name}.pg_stat_statements_reset"));
    let totals = format!(
        "select (select sum(s.total_exec_time) from {schema_name}.pg_stat_statements(false) s
        {only}),
    (select stats_reset::timestamptz(0) from {schema_name}.pg_stat_statements_info),
    (select bool_or(has_function_privilege(oid, 'execute')) from pg_proc
     where oid::regproc = {function}::regproc)"
    );
    (list, totals)
}

fn turn_on(
    is_loaded: bool,
    is_created: bool,
    is_available: bool,
    is_superuser: bool,
    libraries: Option<&str>,
) -> TurnOn {
    let step = |text: &str, code: Option<String>, is_sql: bool| TurnOnStep {
        text: text.to_owned(),
        code,
        is_sql,
    };
    let mut steps = Vec::new();
    if !is_available {
        steps.push(step(
            "Install the extension on the server. It is part of PostgreSQL's “contrib” package, \
             such as postgresql-contrib.",
            None,
            false,
        ));
    }
    if !is_loaded {
        let mut names: Vec<_> = libraries
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        names.push("pg_stat_statements");
        // `ALTER SYSTEM` takes a list, each item with its own quotes.
        let quoted: Vec<_> = names.iter().map(|name| literal(name)).collect();
        steps.push(step(
            match (is_superuser, libraries) {
                (true, _) => "Let the server load it at its next start:",
                (false, Some(_)) => "As a superuser, let the server load it at its next start:",
                (false, None) => {
                    "As a superuser, let the server load it at its next start. Add whatever \
                     SHOW shared_preload_libraries lists already. A hosted server has this among \
                     its settings instead, or loads it anyway:"
                }
            },
            Some(format!(
                "alter system set shared_preload_libraries = {};",
                quoted.join(", ")
            )),
            is_superuser,
        ));
        steps.push(step(
            "Restart the server. Reloading its settings isn't enough.",
            None,
            false,
        ));
    }
    if !is_created {
        steps.push(step(
            match is_loaded {
                true => "Create the extension in this database:",
                false => "Then create the extension in this database:",
            },
            Some("create extension pg_stat_statements;".to_owned()),
            is_loaded,
        ));
    }
    let why = match (is_loaded, is_created) {
        (true, _) => {
            "The server collects statistics about statements, but this database doesn't have the \
             extension pg_stat_statements to read them."
        }
        (false, true) => {
            "This database has the extension pg_stat_statements, but the server didn't load it \
             when it started."
        }
        (false, false) => {
            "The server doesn't collect statistics about statements. The extension \
             pg_stat_statements does that, at a cost that is hardly noticeable."
        }
    };
    TurnOn {
        why: why.to_owned(),
        steps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_exactly_what_is_missing() {
        let codes = |turn_on: TurnOn| -> Vec<_> {
            let codes = turn_on.steps.into_iter().map(|step| step.code);
            codes.collect()
        };
        assert_eq!(
            codes(turn_on(true, false, true, false, None)),
            [Some("create extension pg_stat_statements;".to_owned())]
        );
        let all = codes(turn_on(false, false, true, true, Some("a, b")));
        assert_eq!(all.len(), 3);
        assert_eq!(
            all[0].as_deref(),
            Some("alter system set shared_preload_libraries = 'a', 'b', 'pg_stat_statements';")
        );
        assert_eq!(codes(turn_on(false, true, true, true, None)).len(), 2);
        assert_eq!(codes(turn_on(false, false, false, false, None)).len(), 4);
    }

    #[test]
    fn columns_decide_and_not_the_version() {
        let query = StatementsQuery {
            order: StatementOrder::Calls,
            limit: 5,
            this_database: true,
        };
        let new = queries("a b", &["shared_blk_read_time".to_owned()], &query).0;
        assert!(new.contains("shared_blk_read_time"));
        assert!(new.contains("from \"a b\".pg_stat_statements s"));
        assert!(new.contains("order by s.calls desc"));
        assert!(queries("a", &[], &query).0.contains("s.blk_read_time"));
    }
}
