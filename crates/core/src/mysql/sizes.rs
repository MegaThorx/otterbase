//! How much space tables take up, which is no part of the catalog.

use std::collections::HashMap;

use super::{dialect::MySqlDialect, introspect::Version};
use crate::{Dialect as _, QueryError, Session, catalog::*};

pub(super) async fn sizes(
    session: &Session,
    schema: &str,
    table: Option<&str>,
) -> Result<Vec<RelationSize>, QueryError> {
    let version = Version::of(session.server());
    let mut only = format!("= {}", MySqlDialect.quote_literal(schema));
    if let Some(table) = table {
        only += &format!(" and table_name = {}", MySqlDialect.quote_literal(table));
    }
    // MySQL shows what it knew a day ago unless it is told not to. Looking at
    // every table takes a while, so only sizes do that.
    let has_cache = !version.is_maria && version.number.0 >= 8;
    if has_cache {
        let sql = "set information_schema_stats_expiry = 0";
        session.fetch(sql).await?;
    }
    let tables = session
        .fetch(&format!(
            "select table_name, coalesce(create_options, '') like '%partitioned%', table_rows, \
             data_length, index_length from information_schema.tables \
             where table_schema {only} and table_type in ('BASE TABLE', 'SYSTEM VERSIONED')"
        ))
        .await;
    if has_cache {
        let sql = "set information_schema_stats_expiry = default";
        session.fetch(sql).await?;
    }
    let tables = tables?;
    let mut by_table = index_sizes(session, schema).await;
    let mut sizes: Vec<_> = tables
        .iter()
        .map(|row| {
            let mut index_sizes = by_table.remove(row.text(0)).unwrap_or_default();
            index_sizes.sort_by(|a, b| a.name.cmp(&b.name));
            RelationSize {
                name: row.text(0).to_owned(),
                kind: match row.bool(1) {
                    true => RelationKind::PartitionedTable,
                    false => RelationKind::Table,
                },
                estimated_rows: row.parse(2),
                table: row.parse(3).unwrap_or_default(),
                // Part of the rows for this server.
                toast: None,
                indexes: row.parse(4).unwrap_or_default(),
                index_sizes,
            }
        })
        .collect();
    sizes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(sizes)
}

/// By table. The primary key isn't among them, because it holds the rows
/// themselves. Not everybody may read this, and only InnoDB writes it.
async fn index_sizes(session: &Session, schema: &str) -> HashMap<String, Vec<IndexSize>> {
    let sql = format!(
        "select table_name, index_name, stat_value * @@innodb_page_size \
         from mysql.innodb_index_stats where database_name = {} and stat_name = 'size' \
         and index_name not in ('PRIMARY', 'GEN_CLUST_INDEX', 'FTS_DOC_ID_INDEX')",
        MySqlDialect.quote_literal(schema)
    );
    let mut by_table = HashMap::<String, Vec<IndexSize>>::new();
    let Ok(rows) = session.fetch(&sql).await else {
        return by_table;
    };
    for row in rows.iter() {
        let (table, name) = (row.text(0), row.text(1));
        let bytes: u64 = row.parse(2).unwrap_or_default();
        // Each partition stands for itself, as in `orders#P#p0`.
        let end = table.find("#p#").or_else(|| table.find("#P#"));
        let sizes = by_table
            .entry(table[..end.unwrap_or(table.len())].to_owned())
            .or_default();
        match sizes.iter_mut().find(|size| size.name == name) {
            Some(size) => size.bytes += bytes,
            None => sizes.push(IndexSize {
                name: name.to_owned(),
                bytes,
            }),
        }
    }
    by_table
}
