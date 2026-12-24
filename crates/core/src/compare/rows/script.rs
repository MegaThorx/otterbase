//! The chosen differences as SQL, for running somewhere else.

use std::path::Path;

use super::{
    Paired, Sync, TableSync,
    pair::rows,
    read::{Side, describe},
    spool::RowState,
};
use crate::{
    Connection, Dialect, Stored,
    compare::{dialect::RowDialect, value::fit},
    data::TableDetails,
    dialect::Isolation,
    transfer::{Compression, Control, IfExists, JobError, Output, Target},
};

struct Writer<'a> {
    pair: &'a Paired,
    table: String,
    dialect: &'a dyn Dialect,
    rows: &'a dyn RowDialect,
}

impl Writer<'_> {
    fn literal(&self, ix: usize, cell: Option<&Stored>, is_new: bool) -> Result<String, JobError> {
        let column = &self.pair.columns[ix];
        let Some(text) = cell else {
            return Ok("NULL".into());
        };
        let from = if is_new {
            &column.wanted_shape
        } else {
            &column.now_shape
        };
        match fit(text, from, &column.now_shape) {
            Ok(value) => Ok(match value.storage {
                Some(storage) => {
                    let text = &value.text;
                    self.dialect.stored_literal(&column.now_type, text, storage)
                }
                None => self.dialect.literal(&column.now_type, &value.text),
            }),
            Err(why) => Err(JobError::data(format!("{} {why}", column.now))),
        }
    }

    fn find(&self, now: &[Option<Stored>]) -> Result<String, JobError> {
        let mut parts = Vec::new();
        for (ix, column) in self.pair.key().iter().enumerate() {
            let name = self.dialect.quote_identifier(&column.now);
            parts.push(match now[ix].as_ref() {
                None => format!("{name} IS NULL"),
                text => {
                    let value = self.literal(ix, text, false)?;
                    self.rows.same(&name, &value, &column.now_shape, false)
                }
            });
        }
        Ok(parts.join(" and "))
    }
}

impl Sync {
    /// Writes a script to a file that does the same as [`Sync::run`], but takes
    /// the rows as they were when they were compared. `connection` is the side
    /// that it is for.
    pub fn export(
        &self,
        connection: &Connection,
        path: &Path,
        if_exists: IfExists,
        control: &Control,
    ) -> Result<(), JobError> {
        let mut details = Vec::new();
        for table in &self.tables {
            details.push(super::describe(connection, &table.diff.pair.now, control)?);
        }
        let target = Target::File(path.to_owned());
        let mut output = Output::create(&target, if_exists, Compression::of(path))?;
        self.write(&details, connection.dialect(), &mut output, control)?;
        output.commit()?;
        Ok(())
    }

    fn write(
        &self,
        details: &[TableDetails],
        dialect: &dyn Dialect,
        output: &mut Output,
        control: &Control,
    ) -> Result<(), JobError> {
        let rows = rows(dialect)?;
        for setting in rows.script_settings() {
            output.write(format!("{setting};\n").as_bytes())?;
        }
        let begin = dialect.begin(Isolation::Default);
        output.write(format!("\n{begin};\n").as_bytes())?;
        let sorted = self.sorted(details);
        let deletes = sorted
            .iter()
            .rev()
            .map(|(table, _)| (*table, RowState::Extra));
        let inserts = sorted.iter().map(|(table, _)| (*table, RowState::Missing));
        let updates = sorted
            .iter()
            .map(|(table, _)| (*table, RowState::Different));
        for (table, state) in deletes.chain(inserts).chain(updates) {
            self.write_table(table, state, dialect, rows, output, control)
                .map_err(|error| error.during(&table.diff.pair.now))?;
        }
        output.write(b"\ncommit;\n")?;
        Ok(())
    }

    fn write_table(
        &self,
        table: &TableSync,
        state: RowState,
        dialect: &dyn Dialect,
        rows: &dyn RowDialect,
        output: &mut Output,
        control: &Control,
    ) -> Result<(), JobError> {
        const ROWS_AT_ONCE: usize = 100;
        let pair = &table.diff.pair;
        let writer = Writer {
            pair,
            table: dialect.qualified_name(&pair.now.schema, &pair.now.name),
            dialect,
            rows,
        };
        let names: Vec<_> = pair
            .columns
            .iter()
            .map(|c| dialect.quote_identifier(&c.now))
            .collect();
        let has_identity = pair.columns.iter().any(|column| column.is_identity);
        let insert = format!(
            "\nINSERT INTO {} ({}){} VALUES\n  ",
            writer.table,
            names.join(", "),
            if has_identity { rows.overriding() } else { "" },
        );
        let mut pending: Vec<String> = Vec::new();
        table.each(state, |row| {
            control.check()?;
            let key = if row.now.is_empty() {
                &row.wanted
            } else {
                &row.now
            };
            let failed =
                |error: JobError| error.during(describe(pair, Side::Now, &key[..pair.keys]));
            let sql = match state {
                RowState::Missing => {
                    let values = row.wanted.iter().enumerate();
                    let values = values.map(|(ix, cell)| writer.literal(ix, cell.as_ref(), true));
                    let values = values.collect::<Result<Vec<_>, _>>().map_err(failed)?;
                    pending.push(format!("({})", values.join(", ")));
                    if pending.len() < ROWS_AT_ONCE {
                        return Ok(());
                    }
                    let values = std::mem::take(&mut pending).join(",\n  ");
                    format!("{insert}{values};\n")
                }
                RowState::Different => {
                    let mut set = Vec::new();
                    for ix in pair.keys..pair.columns.len() {
                        if row.changed[ix] {
                            let value = writer.literal(ix, row.wanted[ix].as_ref(), true);
                            set.push(format!("{} = {}", names[ix], value.map_err(failed)?));
                        }
                    }
                    let found = writer.find(&row.now).map_err(failed)?;
                    format!(
                        "\nUPDATE {} SET {} WHERE {found};\n",
                        writer.table,
                        set.join(", ")
                    )
                }
                RowState::Extra => {
                    let found = writer.find(&row.now).map_err(failed)?;
                    format!("\nDELETE FROM {} WHERE {found};\n", writer.table)
                }
            };
            output.write(sql.as_bytes())
        })?;
        if !pending.is_empty() {
            output.write(format!("{insert}{};\n", pending.join(",\n  ")).as_bytes())?;
        }
        Ok(())
    }
}
