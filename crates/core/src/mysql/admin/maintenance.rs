use std::collections::HashMap;

use super::{if_allowed, qualified};
use crate::{
    QueryError, Rows, Session,
    admin::{
        IndexHealth, IndexReport, MaintenanceReport, MaintenanceTarget, MaintenanceTask,
        TableHealth,
    },
    catalog::ObjectName,
    mysql::introspect::SYSTEM,
};

/// Engines that can put a damaged table back together. MariaDB says `OK` for
/// others as well, without doing anything.
const REPAIRABLE: [&str; 4] = ["myisam", "aria", "archive", "csv"];

/// When statistics were made. Not everybody may read it.
const STATISTICS: &str = "
select database_name, substring_index(lower(table_name), '#p#', 1),
    timestampdiff(second, max(last_update), now())
from mysql.innodb_table_stats group by 1, 2";

pub async fn tables(session: &Session) -> Result<Vec<TableHealth>, QueryError> {
    let statistics = if_allowed(session, STATISTICS).await?.unwrap_or_default();
    let mut analyzed: HashMap<(String, String), f64> = HashMap::new();
    for row in statistics.iter() {
        let name = (row.text(0).to_owned(), row.text(1).to_owned());
        analyzed.extend(row.parse(2).map(|seconds| (name, seconds)));
    }
    // Tables that share one file all show what is free in it, which says nothing
    // about any of them.
    //
    // MySQL otherwise shows what it knew a day ago.
    let fresh = super::fresh_sizes(session).await?;
    let rows = session
        .fetch(&format!(
            "select table_schema, table_name, coalesce(engine, ''), data_length, index_length, \
             table_rows, if(engine = 'InnoDB' and not @@innodb_file_per_table, null, data_free) \
             from information_schema.tables \
             where table_type in ('BASE TABLE', 'SYSTEM VERSIONED') \
             and table_schema not in ({SYSTEM}) order by 1, 2"
        ))
        .await;
    fresh.end(session).await?;
    let rows = rows?;
    // Only InnoDB notes when that was, where not everybody may read it.
    let tables = rows.iter().map(|row| {
        let name = ObjectName::new(row.text(0), row.text(1));
        let engine = row.text(2).to_owned();
        let bytes: Option<f64> = row.parse(3);
        let analyzed = analyzed.get(&(name.schema.clone(), name.name.to_lowercase()));
        TableHealth {
            analyzed: analyzed.copied(),
            hides_analyze: analyzed.is_none(),
            can_repair: REPAIRABLE.contains(&engine.to_lowercase().as_str()),
            bytes,
            index_bytes: row.parse(4),
            live_rows: row.parse(5).unwrap_or_default(),
            bloat_bytes: row.parse(6).map(|free| wasted(&engine, bytes, free)),
            can_maintain: true,
            engine,
            name,
            ..TableHealth::default()
        }
    });
    Ok(tables.collect())
}

/// Free space in the file of a table that is worth getting back. InnoDB always
/// keeps some, so that it doesn't have to grow the file for every row.
fn wasted(engine: &str, bytes: Option<f64>, free: f64) -> f64 {
    const KEPT: f64 = 6. * 1024. * 1024.;
    let is_kept = engine.eq_ignore_ascii_case("InnoDB")
        && free <= f64::max(KEPT, bytes.unwrap_or_default() * 0.02);
    if is_kept { 0. } else { free }
}

fn indexes_query() -> String {
    format!(
        "select table_schema, table_name, index_name, index_type, min(non_unique), \
         group_concat(coalesce(concat('`', replace(column_name, '`', '``'), '`', \
             if(sub_part is null, '', concat('(', sub_part, ')'))), '(expression)') \
             order by seq_in_index separator ', ') \
         from information_schema.statistics where table_schema not in ({SYSTEM}) \
         group by table_schema, table_name, index_name, index_type order by 1, 2, 3"
    )
}

const USES: &str = "
select object_schema, object_name, index_name, count_star
from performance_schema.table_io_waits_summary_by_index_usage where index_name is not null";

const SIZES: &str = "
select database_name, substring_index(lower(table_name), '#p#', 1), index_name,
    sum(stat_value) * @@innodb_page_size
from mysql.innodb_index_stats where stat_name = 'size' group by 1, 2, 3";

/// Those a foreign key relies on.
const FOREIGN_KEYS: &str = "
select table_schema, table_name, column_name from information_schema.key_column_usage
where referenced_table_name is not null and ordinal_position = 1";

pub async fn indexes(session: &Session) -> Result<IndexReport, QueryError> {
    let since = "
select @@performance_schema, date_format(from_unixtime(unix_timestamp() - variable_value),
    '%Y-%m-%d %H:%i') from ";
    // The table with the counters has another home on MariaDB.
    let place = match super::is_maria(session.server()) {
        true => "information_schema.global_status",
        false => "performance_schema.global_status",
    };
    let since = format!("{since}{place} where variable_name = 'Uptime'");
    let since = if_allowed(session, &since).await?.unwrap_or_default();
    let counts = since.iter().next().is_some_and(|row| row.bool(0));
    type Key = (String, String, String);
    let numbers = |rows: &Rows| -> HashMap<Key, f64> {
        let rows = rows.iter();
        rows.filter_map(|row| {
            let table = row.text(1).to_lowercase();
            let key = (row.text(0).to_owned(), table, row.text(2).to_owned());
            Some((key, row.parse(3)?))
        })
        .collect()
    };
    let uses = match counts {
        true => if_allowed(session, USES).await?,
        false => None,
    };
    let uses = uses.as_ref().map(numbers);
    let sizes = if_allowed(session, SIZES).await?.unwrap_or_default();
    let sizes = numbers(&sizes);
    let foreign = session.fetch(FOREIGN_KEYS).await?;
    let foreign: Vec<_> = foreign
        .iter()
        .map(|row| {
            (
                row.text(0).to_owned(),
                row.text(1).to_owned(),
                row.text(2).to_owned(),
            )
        })
        .collect();
    let rows = session.fetch(&indexes_query()).await?;
    let mut indexes = Vec::new();
    // The columns of each, to find those that others can replace.
    let mut columns = Vec::new();
    for row in rows.iter() {
        let (schema, table, name) = (row.text(0), row.text(1), row.text(2));
        let key = (schema.to_owned(), table.to_lowercase(), name.to_owned());
        let parts = row.text(5).to_owned();
        let kind = row.text(3);
        let supports_key = foreign.iter().any(|(of, on, column)| {
            (of.as_str(), on.as_str()) == (schema, table)
                && parts.starts_with(&format!("`{}`", column.replace('`', "``")))
        });
        indexes.push(IndexHealth {
            name: ObjectName::new(schema, name),
            table: table.to_owned(),
            definition: format!("{} ({parts})", kind.to_lowercase()),
            bytes: sizes.get(&key).copied(),
            scans: uses.as_ref().and_then(|uses| uses.get(&key)).copied(),
            is_needed: name == "PRIMARY" || !row.bool(4) || supports_key,
            can_maintain: true,
            ..IndexHealth::default()
        });
        columns.push((kind.to_owned(), parts, row.bool(4)));
    }
    let same_as: Vec<_> = (0..indexes.len())
        .map(|ix| {
            let (kind, parts, may_repeat) = &columns[ix];
            let index: &IndexHealth = &indexes[ix];
            if kind != "BTREE" || !may_repeat {
                return None;
            }
            let other = (0..indexes.len()).find(|&other| {
                let (other_kind, other_parts, other_repeats) = &columns[other];
                let candidate = &indexes[other];
                other != ix
                    && kind == other_kind
                    && candidate.name.schema == index.name.schema
                    && candidate.table == index.table
                    && match other_parts == parts {
                        // Of two equal ones only one can go.
                        true => !other_repeats || other < ix,
                        false => other_parts.starts_with(&format!("{parts}, ")),
                    }
            });
            other.map(|other| indexes[other].name.name.clone())
        })
        .collect();
    for (index, other) in indexes.iter_mut().zip(same_as) {
        index.same_as = other;
    }
    Ok(IndexReport {
        indexes,
        since: since
            .iter()
            .next()
            .and_then(|row| row.string(1))
            .filter(|_| counts),
        is_standby: false,
    })
}

pub fn statement(task: &MaintenanceTask, target: &MaintenanceTarget) -> Option<String> {
    let names = match target {
        MaintenanceTarget::Table(name) => qualified(&name.schema, &name.name),
        MaintenanceTarget::Tables(names) if !names.is_empty() => {
            let names = names.iter().map(|name| qualified(&name.schema, &name.name));
            names.collect::<Vec<_>>().join(",\n    ")
        }
        MaintenanceTarget::Tables(_) | MaintenanceTarget::Index(_) => return None,
    };
    Some(match task {
        MaintenanceTask::Analyze => format!("analyze table {names}"),
        MaintenanceTask::Optimize => format!("optimize table {names}"),
        MaintenanceTask::Check { extended: false } => format!("check table {names}"),
        MaintenanceTask::Check { extended: true } => format!("check table {names} extended"),
        MaintenanceTask::Repair => format!("repair table {names}"),
        MaintenanceTask::Vacuum { .. }
        | MaintenanceTask::Reindex { .. }
        | MaintenanceTask::Cluster { .. }
        | MaintenanceTask::Refresh { .. } => return None,
    })
}

/// These statements always work and list what happened to each table.
pub fn report(rows: &Rows) -> MaintenanceReport {
    let names: Vec<_> = rows
        .columns()
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    let mut report = MaintenanceReport::default();
    if names != ["Table", "Op", "Msg_type", "Msg_text"] {
        return report;
    }
    for row in rows.iter() {
        let (table, text) = (row.text(0), row.text(3));
        let line = format!("{table}: {text}");
        match row.text(2).to_lowercase().as_str() {
            // InnoDB says so each time, and it is what everybody wants.
            "note" if text.contains("doing recreate + analyze") => {}
            "status" if matches!(text, "OK" | "Table is already up to date") => {}
            "error" | "warning" => report.problems.push(line),
            // The reason came before.
            "status" if text == "Operation failed" && !report.problems.is_empty() => {}
            "status" => report.problems.push(line),
            _ => report.notes.push(line),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_statements() {
        let one = MaintenanceTarget::Table(ObjectName::new("a b", "c`d"));
        let two =
            MaintenanceTarget::Tables(vec![ObjectName::new("a", "b"), ObjectName::new("a", "c")]);
        let index = MaintenanceTarget::Index(ObjectName::new("a", "i"));
        for (task, target, sql) in [
            (
                MaintenanceTask::Analyze,
                &one,
                Some("analyze table `a b`.`c``d`"),
            ),
            (
                MaintenanceTask::Analyze,
                &two,
                Some("analyze table `a`.`b`,\n    `a`.`c`"),
            ),
            (MaintenanceTask::Analyze, &index, None),
            (
                MaintenanceTask::Check { extended: true },
                &one,
                Some("check table `a b`.`c``d` extended"),
            ),
            (MaintenanceTask::Reindex { concurrently: true }, &one, None),
        ] {
            assert_eq!(statement(&task, target).as_deref(), sql, "{task:?}");
        }
    }
}
