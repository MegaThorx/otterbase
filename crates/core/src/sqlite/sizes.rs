//! How much space tables take up, by the table `dbstat`, which looks at every
//! page.

use std::collections::HashMap;

use super::dialect::SqliteDialect;
use crate::{Dialect as _, QueryError, Session, catalog::*};

pub(super) async fn sizes(
    session: &Session,
    schema: &str,
    table: Option<&str>,
) -> Result<Vec<RelationSize>, QueryError> {
    let literal = |text: &str| SqliteDialect.quote_literal(text);
    let from = SqliteDialect.quote_identifier(schema);
    // The table, whether it is virtual, whether it lacks a rowid, and the table
    // or index whose pages they are.
    let sql = format!(
        "select l.name, l.type = 'virtual', l.wr, m.name, m.type = 'index' \
         from pragma_table_list l join {from}.sqlite_schema m on m.tbl_name = l.name \
         or l.type = 'virtual' and substr(m.tbl_name, 1, length(l.name) + 1) = l.name || '_' \
         and exists (select from_shadow.name from pragma_table_list from_shadow \
         where from_shadow.schema = {schema} and from_shadow.name = m.tbl_name \
         and from_shadow.type = 'shadow') \
         where l.schema = {schema} and l.type in ('table', 'virtual') \
         and m.type in ('table', 'index') and l.name not like 'sqlite\\_%' escape '\\'{only} \
         order by l.name, m.name",
        schema = literal(schema),
        only = table.map_or_else(String::new, |table| format!(
            " and l.name = {}",
            literal(table)
        ))
    );
    let parts = session.fetch(&sql).await?;
    // Only the pages of one table are read if one is asked for.
    let names: Vec<_> = parts.iter().map(|row| literal(row.text(3))).collect();
    let only = match table {
        Some(_) => format!(" and name in ({})", names.join(", ")),
        None => String::new(),
    };
    let pages = session
        .fetch(&format!(
            "select name, sum(pgsize), sum(ncell), \
             sum(case pagetype when 'leaf' then ncell else 0 end) \
             from dbstat where schema = {}{only} group by name",
            literal(schema)
        ))
        .await?;
    let pages: HashMap<&str, (u64, u64, u64)> = pages
        .iter()
        .map(|row| {
            let number = |ix| row.parse(ix).unwrap_or_default();
            (row.text(0), (number(1), number(2), number(3)))
        })
        .collect();
    let mut sizes: Vec<RelationSize> = Vec::new();
    for row in parts.iter() {
        let (name, part) = (row.text(0), row.text(3));
        if sizes.last().is_none_or(|size| size.name != name) {
            sizes.push(RelationSize {
                name: name.to_owned(),
                kind: RelationKind::Table,
                estimated_rows: None,
                table: 0,
                toast: None,
                indexes: 0,
                index_sizes: Vec::new(),
            });
        }
        let Some(size) = sizes.last_mut() else {
            continue;
        };
        let (bytes, cells, on_leaves) = pages.get(part).copied().unwrap_or_default();
        let is_virtual = row.bool(1);
        if row.bool(4) && !is_virtual {
            size.indexes += bytes;
            size.index_sizes.push(IndexSize {
                name: part.to_owned(),
                bytes,
            });
        } else {
            size.table += bytes;
            // Each row has one cell, but keys also stand further up the tree.
            size.estimated_rows = match row.bool(2) {
                _ if is_virtual => None,
                true => Some(cells),
                false => Some(on_leaves),
            };
        }
    }
    Ok(sizes)
}
