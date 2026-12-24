//! Works out what the new tables look like.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::{CopyTable, CopyTables, IfThere};
use crate::{
    Connection, Dialect, ServerInfo,
    catalog::*,
    compare::{
        dialect::{KnownDefault, Role, RowDialect},
        rows::{describe, rows},
        schema::respell::qualifiers,
        value::{Shape, fit},
    },
    data::TableDetails,
    ddl::{Options, Step},
    transfer::{Control, JobError, closed},
};

/// One column on its way.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedColumn {
    pub from: String,
    pub to: String,
    pub from_type: String,
    pub to_type: String,
    pub from_shape: Shape,
    pub to_shape: Shape,
    /// Its values are copied. The server computes the others.
    pub is_copied: bool,
    /// Whether the new type can't hold all that the old one can.
    pub is_narrower: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedTable {
    pub from: ObjectName,
    pub to: ObjectName,
    pub columns: Vec<PlannedColumn>,
    /// It is there and gets more rows, or others.
    pub keeps_table: bool,
    /// It is there and will be dropped.
    pub drops_table: bool,
    pub empties_table: bool,
    /// The server's guess.
    pub estimated_rows: Option<u64>,
    /// What isn't carried over, or could be a surprise.
    pub notes: Vec<String>,
    /// The new table.
    pub relation: Relation,
    /// Columns of the new table that count up by themselves.
    pub numbered: Vec<String>,
    pub(super) is_final: bool,
    pub(super) details: Option<TableDetails>,
}

/// Everything a copy will do.
#[derive(Debug, Clone)]
pub struct CopyPlan {
    pub job: CopyTables,
    pub tables: Vec<PlannedTable>,
    pub(super) sequences: Vec<(String, Sequence)>,
    /// Whether an error takes back the new tables as well.
    pub(super) is_one_transaction: bool,
    /// The one with the new tables.
    server: ServerInfo,
}

struct Planner<'a> {
    job: &'a CopyTables,
    from: (&'a dyn Dialect, &'static dyn RowDialect),
    to: (&'a dyn Dialect, &'static dyn RowDialect),
    /// Of the same kind, so that definitions can go over as they are.
    is_same: bool,
    /// Even the same program.
    is_same_product: bool,
    source: Catalog,
    /// What is there, by name only.
    target: Catalog,
    collations: Option<HashSet<String>>,
}

impl CopyTables {
    pub fn plan(
        &self,
        from: &Connection,
        to: &Connection,
        control: &Control,
    ) -> Result<CopyPlan, JobError> {
        if let Some(problem) = self.problem() {
            return Err(JobError::invalid(problem));
        }
        control.progress(|progress| progress.step = "Reading definitions".into());
        let introspect = |connection: &Connection, what: Introspect| {
            let read = control.wait(connection.introspect(what).recv())?;
            Ok::<_, JobError>(read.map_err(|_| closed())??)
        };
        let named = |names: Vec<&String>| {
            let mut names: Vec<_> = names.into_iter().cloned().collect();
            names.sort();
            names.dedup();
            Schemas::Named(names)
        };
        let source = introspect(
            from,
            Introspect {
                // Types can be in any of them.
                schemas: match from.capabilities().schemas_are_databases {
                    true => named(self.tables.iter().map(|table| &table.from.schema).collect()),
                    false => Schemas::User,
                },
                definitions: true,
                ..Introspect::default()
            },
        )?;
        let target = introspect(
            to,
            Introspect {
                schemas: match to.capabilities().schemas_are_databases {
                    true => named(self.tables.iter().map(|table| &table.to.schema).collect()),
                    false => Schemas::User,
                },
                ..Introspect::default()
            },
        )?;
        let is_same = from.driver().id() == to.driver().id();
        let to_rows = rows(to.dialect())?;
        let is_same_product = is_same
            && to_rows.product(&from.server().version) == to_rows.product(&to.server().version);
        let collations = match is_same {
            true => {
                let found = control.wait(to.metadata().fetch(to_rows.collations()))??;
                Some(found.iter().filter_map(|row| row.string(0)).collect())
            }
            false => None,
        };
        let planner = Planner {
            job: self,
            from: (from.dialect(), rows(from.dialect())?),
            to: (to.dialect(), to_rows),
            is_same,
            is_same_product,
            source,
            target,
            collations,
        };
        let mut plan = CopyPlan {
            job: self.clone(),
            tables: Vec::new(),
            sequences: Vec::new(),
            is_one_transaction: to.capabilities().transactional_ddl,
            server: to.server().clone(),
        };
        for table in &self.tables {
            let schema = &table.from.schema;
            let here = to.same_file(from, schema);
            let here = here.or_else(|| from.is(to).then(|| schema.clone()));
            let is_itself = here.is_some_and(|schema| {
                planner.folded(&schema, &table.from.name)
                    == planner.folded(&table.to.schema, &table.to.name)
            });
            if is_itself {
                return Err(JobError::invalid(format!(
                    "{} can't be copied onto itself.",
                    table.from
                )));
            }
            let planned = planner.table(table, to, control);
            let (planned, sequences) = planned.map_err(|error| error.during(&table.from))?;
            let schema = &planned.to.schema;
            plan.sequences
                .extend(sequences.into_iter().map(|s| (schema.clone(), s)));
            plan.tables.push(planned);
        }
        planner.names(&mut plan.tables);
        plan.sort();
        Ok(plan)
    }
}

/// Everything but the names and types, which is the same everywhere.
fn list(columns: &[String], dialect: &dyn Dialect) -> String {
    let columns = columns.iter().map(|name| dialect.quote_identifier(name));
    columns.collect::<Vec<_>>().join(", ")
}

fn action(action: ForeignKeyAction) -> Option<&'static str> {
    Some(match action {
        ForeignKeyAction::NoAction => return None,
        ForeignKeyAction::Restrict => "RESTRICT",
        ForeignKeyAction::Cascade => "CASCADE",
        ForeignKeyAction::SetNull => "SET NULL",
        ForeignKeyAction::SetDefault => "SET DEFAULT",
    })
}

impl Planner<'_> {
    fn table(
        &self,
        table: &CopyTable,
        to: &Connection,
        control: &Control,
    ) -> Result<(PlannedTable, Vec<Sequence>), JobError> {
        let relation = self.source.relation(&table.from);
        let relation = relation.ok_or_else(|| JobError::invalid("There is no such table."))?;
        if self.target.schema(&table.to.schema).is_none() {
            return Err(JobError::invalid(format!(
                "There is no schema {} to copy to.",
                table.to.schema
            )));
        }
        let names = relation.columns.iter().map(|column| &column.name);
        let wrong = names
            .chain([&table.to.name])
            .find(|name| !self.to.1.fits_name(name));
        if let Some(name) = wrong {
            return Err(JobError::invalid(format!(
                "The name {name} is too long for the other database."
            )));
        }
        let is_there = self.target.relation(&table.to).is_some();
        match self.job.if_there {
            IfThere::Fail if is_there => {
                return Err(JobError::invalid(format!("{} is there already.", table.to)));
            }
            IfThere::Append | IfThere::Empty if is_there => {
                let details = describe(to, &table.to, control)?;
                if self.job.if_there == IfThere::Empty {
                    self.check_references(table, &details, "emptied")?;
                }
                return Ok((self.existing(table, relation, details)?, Vec::new()));
            }
            _ => {}
        }
        let mut planned = self.new_table(table, relation)?;
        if is_there {
            planned.0.drops_table = true;
            let details = describe(to, &table.to, control)?;
            self.check_references(table, &details, "replaced")?;
        }
        Ok(planned)
    }

    /// Rows of other tables could go along.
    fn check_references(
        &self,
        table: &CopyTable,
        details: &TableDetails,
        what: &str,
    ) -> Result<(), JobError> {
        let is_copied = |name: &ObjectName| self.job.tables.iter().any(|t| t.to == *name);
        let mut others = details
            .referenced_by
            .iter()
            .map(|reference| &reference.table);
        match others.find(|name| !is_copied(name)) {
            Some(other) => Err(JobError::invalid(format!(
                "{} can't be {what}, as {other} refers to it.",
                table.to
            ))),
            None => Ok(()),
        }
    }

    fn pair(
        &self,
        (table, from): (&Relation, &Column),
        (new, to): (&Relation, &Column),
    ) -> Option<PlannedColumn> {
        let from_shape = self.shape(table, from);
        let to_shape = self.to.1.column_shape(new, to);
        // Whatever the other side can't even compare can't be right.
        to_shape.meaning(&from_shape)?;
        Some(PlannedColumn {
            from: from.name.clone(),
            to: to.name.clone(),
            from_type: from.type_name.clone(),
            to_type: to.type_name.clone(),
            is_narrower: is_narrower(&from_shape, &to_shape),
            from_shape,
            to_shape,
            is_copied: true,
        })
    }

    /// Types that somebody made count as what they are made of.
    fn shape(&self, table: &Relation, column: &Column) -> Shape {
        match self.data_type(column) {
            Some(DataType {
                domain: Some(domain),
                ..
            }) => self.from.1.shape(&domain.base_type, column.category),
            _ => self.from.1.column_shape(table, column),
        }
    }

    fn data_type(&self, column: &Column) -> Option<&DataType> {
        let name = self.from.0.ddl()?.read_name(&column.type_name)?;
        self.source.schema(&name.schema)?.data_type(&name.name)
    }

    fn labels(&self, column: &Column) -> Vec<String> {
        if let Some(found) = self.data_type(column) {
            return found.labels.clone();
        }
        let list = column
            .type_name
            .strip_prefix("enum(")
            .and_then(|rest| rest.strip_suffix(')'));
        let mut labels = Vec::new();
        let mut rest = list.unwrap_or_default();
        while let Some(start) = rest.strip_prefix('\'') {
            let mut end = 0;
            while let Some(at) = start[end..].find('\'') {
                match start[end + at + 1..].starts_with('\'') {
                    true => end += at + 2,
                    false => {
                        end += at;
                        break;
                    }
                }
            }
            labels.push(start[..end].replace("''", "'"));
            rest = start[end + 1..].trim_start_matches(',');
        }
        labels
    }

    /// The columns of a table that stays as it is.
    fn existing(
        &self,
        table: &CopyTable,
        relation: &Relation,
        details: TableDetails,
    ) -> Result<PlannedTable, JobError> {
        let mut notes = Vec::new();
        let mut columns = Vec::new();
        for column in &relation.columns {
            if table.without.contains(&column.name) {
                continue;
            }
            let there = details.relation.columns.iter().find(|there| {
                there.name == column.name || there.name.to_lowercase() == column.name.to_lowercase()
            });
            let Some(there) = there else {
                notes.push(format!(
                    "{} isn't copied, as {} has no such column.",
                    column.name, table.to
                ));
                continue;
            };
            if matches!(
                there.generated,
                Generated::Stored(_) | Generated::Virtual(_)
            ) {
                notes.push(format!(
                    "{} isn't copied, as the database computes it.",
                    there.name
                ));
                continue;
            }
            match self.pair((relation, column), (&details.relation, there)) {
                Some(pair) => columns.push(pair),
                None => {
                    return Err(JobError::invalid(format!(
                        "{} is {}, which can't be written into {}. Leave the column out.",
                        column.name, column.type_name, there.type_name
                    )));
                }
            }
        }
        let is_filled = |column: &&Column| {
            !column.nullable
                && column.default.is_none()
                && column.generated == Generated::No
                && !columns.iter().any(|pair| pair.to == column.name)
        };
        for column in details.relation.columns.iter().filter(is_filled) {
            notes.push(format!("{} needs a value, but there is none.", column.name));
        }
        for column in columns.iter().filter(|column| column.is_narrower) {
            notes.push(narrower(column));
        }
        if columns.is_empty() {
            return Err(JobError::invalid("The tables have no column in common."));
        }
        let numbered = numbered(&details.relation);
        Ok(PlannedTable {
            from: table.from.clone(),
            to: table.to.clone(),
            columns,
            keeps_table: true,
            drops_table: false,
            empties_table: self.job.if_there == IfThere::Empty,
            estimated_rows: relation.estimated_rows,
            notes,
            relation: details.relation.clone(),
            numbered,
            is_final: details.is_final,
            details: Some(details),
        })
    }

    fn role(&self, table: &CopyTable, relation: &Relation, name: &str) -> Role {
        let has = |columns: &[String]| columns.iter().any(|column| column == name);
        let is_index = |index: &Index| {
            (index.unique || self.job.indexes)
                && index.columns.iter().flatten().any(|column| column == name)
        };
        let mut referred = self
            .source
            .schemas
            .iter()
            .flat_map(|schema| &schema.relations);
        Role {
            is_key: relation.indexes.iter().any(is_index)
                || relation.constraints.iter().any(|constraint| {
                    matches!(
                        constraint.kind,
                        ConstraintKind::PrimaryKey | ConstraintKind::Unique
                    ) && has(&constraint.columns)
                }),
            is_reference: self.job.foreign_keys
                && (relation.foreign_keys.iter().any(|key| has(&key.columns))
                    || referred.any(|other| {
                        other
                            .foreign_keys
                            .iter()
                            .any(|key| key.references == table.from && has(&key.referenced_columns))
                    })),
            is_numbered: self.counts(relation, name, &mut Vec::new()),
        }
    }

    /// Whether a column counts up, or refers to one that does and so needs the
    /// same type.
    fn counts(&self, relation: &Relation, name: &str, seen: &mut Vec<ObjectName>) -> bool {
        if relation
            .column(name)
            .is_some_and(|c| self.is_numbered(relation, c))
        {
            return true;
        }
        let keys = relation.foreign_keys.iter();
        keys.filter(|_| self.job.foreign_keys).any(|key| {
            let pairs = key.columns.iter().zip(&key.referenced_columns);
            pairs.filter(|(own, _)| *own == name).any(|(_, other)| {
                let place = ObjectName::new(key.references.to_string(), other);
                if seen.contains(&place) {
                    return false;
                }
                seen.push(place);
                let there = self.source.relation(&key.references);
                there.is_some_and(|there| self.counts(there, other, seen))
            })
        })
    }

    fn is_numbered(&self, table: &Relation, column: &Column) -> bool {
        let is_serial = |text: &str| text.starts_with("nextval(") && !self.is_same;
        matches!(
            column.generated,
            Generated::IdentityAlways | Generated::IdentityByDefault
        ) || column.default.as_deref().is_some_and(is_serial)
            || !self.is_same && self.from.1.is_numbered(table, column)
    }

    /// The type of a new column, and what to know about it.
    fn new_type(
        &self,
        table: &CopyTable,
        relation: &Relation,
        column: &Column,
        role: Role,
    ) -> (String, Option<String>, Option<String>) {
        if let Some((_, chosen)) = table.types.iter().find(|(name, _)| *name == column.name) {
            return (chosen.clone(), None, None);
        }
        let own = self.data_type(column).filter(|_| self.is_same);
        let known = own.and_then(|own| {
            let ddl = self.to.0.ddl()?;
            let name = ddl.read_name(&column.type_name)?;
            let mut places = [name.schema.as_str(), table.to.schema.as_str()].into_iter();
            let is_there = |schema: &&str| {
                let schema = self.target.schema(schema);
                schema.is_some_and(|schema| schema.data_type(&own.name).is_some())
            };
            let schema = places.find(is_there)?;
            Some(ddl.name(&ObjectName::new(schema, &own.name)))
        });
        match own {
            Some(own) => {
                let label = &column.type_name;
                match (known, &own.domain) {
                    (Some(name), _) => (name, None, None),
                    (None, Some(domain)) => (
                        domain.base_type.clone(),
                        domain.collation.clone(),
                        Some(format!("is {label}, which isn't there, without its checks")),
                    ),
                    (None, None) => {
                        let note = format!("is {label}, which isn't there, stored as text");
                        let shape = Shape::Text {
                            chars: None,
                            bytes: None,
                            padded: false,
                            nul: false,
                        };
                        (self.to.1.type_for(&shape, &[], role).name, None, Some(note))
                    }
                }
            }
            None if self.is_same_product
                || self.is_same
                    && !matches!(
                        self.shape(relation, column),
                        Shape::Uuid | Shape::Own { .. }
                    ) =>
            {
                (column.type_name.clone(), column.collation.clone(), None)
            }
            None => {
                let labels = self.labels(column);
                let shape = self.shape(relation, column);
                let mapped = self.to.1.type_for(&shape, &labels, role);
                let note = match shape {
                    Shape::Loose { meant: None, .. } => {
                        Some(format!("can hold anything, and becomes {}", mapped.name))
                    }
                    _ => mapped.note,
                };
                (mapped.name, mapped.collation, note)
            }
        }
    }

    fn new_table(
        &self,
        table: &CopyTable,
        relation: &Relation,
    ) -> Result<(PlannedTable, Vec<Sequence>), JobError> {
        let (dialect, rows) = self.to;
        let mut notes = Vec::new();
        let mut columns = Vec::new();
        let mut new = Relation {
            name: table.to.name.clone(),
            comment: relation.comment.clone().filter(|_| self.job.comments),
            options: match self.is_same_product {
                true => relation.options.clone(),
                false => rows.table_options(),
            },
            unlogged: relation.unlogged && self.is_same,
            // What only the text of a table says goes along.
            source: relation.source.clone().filter(|_| {
                self.is_same_product
                    && relation.kind == RelationKind::Table
                    && relation.access_method.is_none()
            }),
            ..Relation::default()
        };
        self.check_options(&mut new, &mut notes);
        let mut sequences = Vec::new();
        for column in &relation.columns {
            if table.without.contains(&column.name) {
                continue;
            }
            let role = self.role(table, relation, &column.name);
            let (type_name, collation, note) = self.new_type(table, relation, column, role);
            let category = match self.is_same && type_name == column.type_name {
                true => column.category,
                false => dialect.type_category(&type_name),
            };
            if let Some(note) = note {
                notes.push(format!("{} {note}.", column.name));
            }
            let there = Column {
                name: column.name.clone(),
                type_name: type_name.clone(),
                category,
                ..Column::default()
            };
            let Some(mut pair) = self.pair((relation, column), (&new, &there)) else {
                return Err(JobError::invalid(format!(
                    "{} is {}, which can't be written into {type_name}.",
                    column.name, column.type_name
                )));
            };
            if pair.is_narrower
                && !notes
                    .iter()
                    .any(|n| n.starts_with(&format!("{} ", column.name)))
            {
                notes.push(narrower(&pair));
            }
            let mut made = Column {
                name: column.name.clone(),
                number: new.columns.len() as i16 + 1,
                category,
                nullable: column.nullable,
                collation: self.collation(collation, &column.name, &mut notes),
                comment: column.comment.clone().filter(|_| self.job.comments),
                type_name,
                ..Column::default()
            };
            // A key could take more, or less, than it did.
            let is_loose = matches!(pair.from_shape, Shape::Loose { .. });
            if let Some(name) = column
                .collation
                .as_ref()
                .filter(|_| is_loose && !self.is_same)
                && !name.eq_ignore_ascii_case("binary")
            {
                notes.push(format!(
                    "{} is no longer compared by {name}, which only SQLite knows.",
                    column.name
                ));
            }
            match &column.generated {
                Generated::Stored(_) | Generated::Virtual(_) if self.is_same_product => {
                    made.generated = column.generated.clone();
                    pair.is_copied = false;
                }
                Generated::Stored(_) | Generated::Virtual(_) => notes.push(format!(
                    "{} is computed. The copy gets its values, but no longer computes them.",
                    column.name
                )),
                _ if self.is_numbered(relation, column) => {
                    let is_whole = matches!(pair.to_shape.meant(), Shape::Whole { .. });
                    let leads = relation.indexes.iter().any(|index| {
                        index.unique
                            && index
                                .columns
                                .first()
                                .is_some_and(|c| c.as_ref() == Some(&column.name))
                    });
                    let has_other = new.columns.iter().any(|c| c.generated != Generated::No);
                    // Those that only have one of them also want it in a key.
                    let is_key = relation
                        .primary_key()
                        .is_some_and(|key| key.columns == [column.name.clone()]);
                    let can_count = match rows.only_numbers_key() {
                        true => is_key,
                        false => !rows.has_own_index_names() || leads && !has_other,
                    };
                    match is_whole && can_count {
                        true => {
                            made.generated = match column.generated == Generated::IdentityAlways
                                && !rows.has_own_index_names()
                                && !rows.only_numbers_key()
                            {
                                true => Generated::IdentityAlways,
                                false => Generated::IdentityByDefault,
                            };
                            made.nullable = false;
                        }
                        false => notes.push(format!(
                            "{} no longer counts up by itself, as the other database only does \
                             that for {}.",
                            column.name,
                            match rows.only_numbers_key() {
                                true => "a whole number that is the primary key",
                                false => "one whole number that leads a key",
                            }
                        )),
                    }
                }
                _ => {}
            }
            if let Some(default) = &column.default
                && made.generated == Generated::No
            {
                made.default =
                    self.default(table, relation, column, &pair, default, &mut sequences);
                let is_serial = made.default.is_none() && self.is_numbered(relation, column);
                if made.default.is_none() && !is_serial {
                    notes.push(format!("{} loses its default {default}.", column.name));
                }
            }
            if self.is_same_product {
                made.options.clone_from(&column.options);
                made.storage.clone_from(&column.storage);
                made.compression.clone_from(&column.compression);
            }
            new.columns.push(made);
            columns.push(pair);
        }
        if columns.iter().all(|column| !column.is_copied) {
            return Err(JobError::invalid("Choose at least one column."));
        }
        self.keys(table, relation, &mut new, &mut notes);
        if !self.is_same {
            // Not every database takes that for granted.
            let key = new.primary_key().map(|key| key.columns.clone());
            for name in key.unwrap_or_default() {
                let mut own = new.columns.iter_mut();
                if let Some(column) = own.find(|column| column.name == name) {
                    column.nullable = false;
                }
            }
        }
        self.foreign_keys(table, relation, &mut new, &mut notes);
        self.left_out(relation, &mut notes);
        let table_kind = ObjectKind::Relation(RelationKind::Table);
        let keeps_comments = self
            .to
            .0
            .ddl()
            .is_none_or(|ddl| ddl.has_comment(table_kind));
        let is_commented =
            relation.comment.is_some() || relation.columns.iter().any(|c| c.comment.is_some());
        if self.job.comments && is_commented && !keeps_comments {
            notes.push("Comments aren't copied, as the other database has none.".into());
        }
        let engine = new
            .options
            .iter()
            .find_map(|option| option.strip_prefix("engine="));
        let is_final = engine.is_some_and(|engine| !engine.eq_ignore_ascii_case("innodb"));
        let mut numbered = numbered(&new);
        numbered.extend(
            sequences
                .iter()
                .filter_map(|s: &Sequence| Some(s.owned_by.clone()?.1)),
        );
        Ok((
            PlannedTable {
                from: table.from.clone(),
                to: table.to.clone(),
                columns,
                keeps_table: false,
                drops_table: false,
                empties_table: false,
                estimated_rows: relation.estimated_rows,
                notes,
                relation: new,
                numbered,
                is_final,
                details: None,
            },
            sequences,
        ))
    }

    fn check_options(&self, new: &mut Relation, notes: &mut Vec<String>) {
        for option in &mut new.options {
            if let Some(name) = option.strip_prefix("collate=").map(str::to_owned) {
                let name = self.collation(Some(name), "The table", notes);
                *option = format!("collate={}", name.unwrap_or_default());
            }
        }
        new.options.retain(|option| option != "collate=");
    }

    fn has(&self, known: &HashSet<String>, name: &str) -> bool {
        known.contains(name)
            || self.to.0.ignores_case() && known.iter().any(|one| one.eq_ignore_ascii_case(name))
    }

    /// The collation, or the closest one that the other server knows.
    fn collation(
        &self,
        name: Option<String>,
        what: &str,
        notes: &mut Vec<String>,
    ) -> Option<String> {
        let name = name?;
        // As SQL, with a schema or quotes.
        let plain = match self.to.0.ddl().and_then(|ddl| ddl.read_name(&name)) {
            Some(read) => read.name,
            None => name.clone(),
        };
        match &self.collations {
            Some(known) if !self.has(known, &plain) => {
                let other = self.to.1.common_collation(&plain);
                notes.push(match &other {
                    Some(other) => format!(
                        "{what} is sorted by {other}, as the other database doesn't know {plain}."
                    ),
                    None => format!(
                        "{what} is sorted in the usual way, as the other database doesn't know {plain}."
                    ),
                });
                other
            }
            _ => Some(name),
        }
    }

    fn default(
        &self,
        table: &CopyTable,
        relation: &Relation,
        column: &Column,
        pair: &PlannedColumn,
        default: &str,
        sequences: &mut Vec<Sequence>,
    ) -> Option<String> {
        if self.is_same && default.starts_with("nextval(") {
            // Its own sequence goes along. Others stay where they are.
            let schema = self.source.schema(&table.from.schema)?;
            let sequence = schema.sequences.iter().find(|sequence| {
                let owner = sequence.owned_by.as_ref();
                owner.is_some_and(|(of, name)| *of == table.from && *name == column.name)
            })?;
            let mut name = format!("{}_{}_seq", table.to.name, column.name);
            if !self.to.1.fits_name(&name) {
                name = format!("seq_{:x}", fingerprint(&name));
            }
            let place = ObjectName::new(table.to.schema.clone(), name.clone());
            let quoted = self.to.0.qualified_name(&place.schema, &place.name);
            sequences.push(Sequence {
                name,
                owned_by: Some((table.to.clone(), column.name.clone())),
                owner: String::new(),
                privileges: Privileges::default(),
                unlogged: relation.unlogged,
                extension: None,
                ..sequence.clone()
            });
            return Some(format!(
                "nextval({}::regclass)",
                self.to.0.quote_literal(&quoted)
            ));
        }
        let known = self.from.1.read_default(default);
        if self.is_same_product && pair.from_type == pair.to_type {
            // A function that somebody wrote may not be there.
            let is_plain = known.is_some() || qualifiers(default, self.from.0).is_empty();
            return is_plain.then(|| default.to_owned());
        }
        let mut known = known?;
        if let KnownDefault::Value(text) = &mut known {
            *text = fit(text.as_str(), &pair.from_shape, &pair.to_shape)
                .ok()?
                .text
                .into_owned();
        }
        self.to
            .1
            .write_default(&known, &pair.to_type, &pair.to_shape)
    }

    fn keys(
        &self,
        table: &CopyTable,
        relation: &Relation,
        new: &mut Relation,
        notes: &mut Vec<String>,
    ) {
        let (dialect, rows) = self.to;
        let is_there = |columns: &[String]| columns.iter().all(|name| new.column(name).is_some());
        let target = rows.index_table(&table.to);
        let mut constraints = Vec::new();
        let mut indexes = Vec::new();
        for constraint in &relation.constraints {
            let is_key = matches!(
                constraint.kind,
                ConstraintKind::PrimaryKey | ConstraintKind::Unique
            );
            if is_key {
                let has_long = |name: &String| {
                    new.column(name).is_some_and(|column| {
                        self.to.1.has_own_index_names()
                            && ["text", "blob", "json"]
                                .iter()
                                .any(|t| column.type_name.ends_with(t))
                    })
                };
                if !is_there(&constraint.columns) || constraint.columns.is_empty() {
                    notes.push(format!(
                        "The key {} isn't copied, as it needs other columns.",
                        constraint.name
                    ));
                    continue;
                }
                if constraint.columns.iter().any(has_long) && !self.is_same {
                    notes.push(format!(
                        "The key {} isn't copied, as its values are too long.",
                        constraint.name
                    ));
                    continue;
                }
                let columns = list(&constraint.columns, dialect);
                let is_primary = constraint.kind == ConstraintKind::PrimaryKey;
                let word = if is_primary { "PRIMARY KEY" } else { "UNIQUE" };
                let name = match is_primary && !self.is_same {
                    true if rows.has_own_index_names() => "PRIMARY".to_owned(),
                    true => format!("{}_pkey", table.to.name),
                    false if constraint.unnamed && !self.is_same => {
                        format!("{}_{}_key", table.to.name, constraint.columns.join("_"))
                    }
                    false => constraint.name.clone(),
                };
                let copied = self.is_same_product.then(|| constraint.clone());
                constraints.push(Constraint {
                    name: name.clone(),
                    definition: match self.is_same {
                        true => constraint.definition.clone(),
                        false => format!("{word} ({columns})"),
                    },
                    inherited: false,
                    validated: true,
                    ..copied.unwrap_or(Constraint {
                        kind: constraint.kind,
                        columns: constraint.columns.clone(),
                        comment: constraint.comment.clone().filter(|_| self.job.comments),
                        ..Constraint::default()
                    })
                });
                // Where keys are written as indexes.
                let own = relation
                    .indexes
                    .iter()
                    .find(|index| index.name == constraint.name);
                indexes.push(Index {
                    name,
                    unique: true,
                    primary: is_primary,
                    valid: true,
                    constraint: true,
                    method: "btree".into(),
                    columns: constraint.columns.iter().cloned().map(Some).collect(),
                    definition: match (self.is_same, own) {
                        (true, Some(own)) => self.respell(&own.definition, table),
                        _ => format!("CREATE UNIQUE INDEX k ON {target} ({columns})"),
                    },
                    ..Index::default()
                });
            } else if self.is_same_product
                && qualifiers(&constraint.definition, self.from.0).is_empty()
            {
                constraints.push(Constraint {
                    inherited: false,
                    ..constraint.clone()
                });
            } else {
                notes.push(format!(
                    "The rule {} isn't copied: {}",
                    constraint.name, constraint.definition
                ));
            }
        }
        for index in &relation.indexes {
            let is_key = constraints
                .iter()
                .any(|constraint| constraint.name == index.name || index.primary);
            let is_wanted = index.unique || self.job.indexes;
            if index.constraint || is_key || !is_wanted {
                continue;
            }
            let named: Option<Vec<String>> = index.columns.iter().cloned().collect();
            let sorted = index
                .keys
                .iter()
                .all(|key| key.collation.is_none() && key.operator_class.is_none());
            let has_length = self.is_same_columns(index);
            let plain = named.clone().filter(|columns| {
                is_there(columns)
                    && index.predicate.is_none()
                    && index.included.is_empty()
                    && sorted
                    && !has_length
                    && index.method == "btree"
                    && !index.nulls_not_distinct
            });
            let can_stay = self.is_same_product && named.is_none_or(|columns| is_there(&columns));
            let definition = match plain {
                _ if can_stay => self.respell(&index.definition, table),
                Some(columns) => {
                    let unique = if index.unique { "UNIQUE " } else { "" };
                    let parts = columns.iter().enumerate().map(|(ix, name)| {
                        // Some servers only say it in the definition.
                        let written = self.from.0.quote_identifier(name) + " DESC";
                        let descending = index.keys.get(ix).is_some_and(|key| key.descending)
                            || index.definition.contains(&written);
                        dialect.quote_identifier(name) + if descending { " DESC" } else { "" }
                    });
                    format!(
                        "CREATE {unique}INDEX {} ON {target} ({})",
                        dialect.quote_identifier(&index.name),
                        parts.collect::<Vec<_>>().join(", ")
                    )
                }
                None => {
                    notes.push(format!(
                        "The index {} isn't copied: {}",
                        index.name, index.definition
                    ));
                    continue;
                }
            };
            indexes.push(Index {
                id: 0,
                inherited: false,
                definition,
                comment: index.comment.clone().filter(|_| self.job.comments),
                ..match self.is_same_product {
                    true => index.clone(),
                    false => Index {
                        name: index.name.clone(),
                        method: "btree".into(),
                        unique: index.unique,
                        valid: true,
                        columns: index.columns.clone(),
                        ..Index::default()
                    },
                }
            });
        }
        new.constraints = constraints;
        new.indexes = indexes;
    }

    /// The definition of an index for the new table.
    fn respell(&self, definition: &str, table: &CopyTable) -> String {
        if let Some(definition) = self.to.1.index_for(definition, &table.to) {
            return definition;
        }
        let (from, to) = (self.from.0, self.to.0);
        let new = to.qualified_name(&table.to.schema, &table.to.name);
        let written = self.from.0.ddl().map(|ddl| ddl.name(&table.from));
        let quoted = from.qualified_name(&table.from.schema, &table.from.name);
        for old in written.into_iter().chain([quoted]) {
            for only in ["", "ONLY "] {
                let old = format!(" ON {only}{old} ");
                if definition.contains(&old) {
                    return definition.replacen(&old, &format!(" ON {new} "), 1);
                }
            }
        }
        definition.to_owned()
    }

    /// Whether an index only looks at the start of a column.
    fn is_same_columns(&self, index: &Index) -> bool {
        let start = index.definition.find('(').unwrap_or_default();
        let body = &index.definition[start..];
        // `(a(10))`, where no name has a parenthesis.
        index.columns.iter().all(Option::is_some) && body[1.min(body.len())..].contains('(')
    }

    fn foreign_keys(
        &self,
        table: &CopyTable,
        relation: &Relation,
        new: &mut Relation,
        notes: &mut Vec<String>,
    ) {
        let dialect = self.to.0;
        if !self.job.foreign_keys {
            return;
        }
        for key in &relation.foreign_keys {
            let copied = self
                .job
                .tables
                .iter()
                .find(|other| other.from == key.references);
            let same_place = ObjectName::new(table.to.schema.clone(), key.references.name.clone());
            let references = match copied {
                Some(other) => other.to.clone(),
                None if self.target.relation(&same_place).is_some() => same_place,
                None => {
                    notes.push(format!(
                        "The foreign key {} isn't copied, as {} isn't there.",
                        key.name, key.references
                    ));
                    continue;
                }
            };
            let why = match () {
                () if references.schema != table.to.schema && !self.to.1.adds_foreign_keys() => {
                    Some("in another file")
                }
                () if key.referenced_columns.is_empty() => Some("without a key"),
                () => None,
            };
            if let Some(why) = why {
                notes.push(format!(
                    "The foreign key {} isn't copied, as {references} is {why}.",
                    key.name
                ));
                continue;
            }
            if key.columns.iter().any(|name| new.column(name).is_none()) {
                notes.push(format!(
                    "The foreign key {} isn't copied, as it needs other columns.",
                    key.name
                ));
                continue;
            }
            let mut definition = format!(
                "FOREIGN KEY ({}) REFERENCES {} ({})",
                list(&key.columns, dialect),
                dialect.qualified_name(&references.schema, &references.name),
                list(&key.referenced_columns, dialect)
            );
            if key.definition.contains(" MATCH ") {
                match self.is_same_product {
                    true => definition += " MATCH FULL",
                    false => notes.push(format!(
                        "The foreign key {} also allows some of its columns to be empty.",
                        key.name
                    )),
                }
            }
            for (event, does) in [("DELETE", key.on_delete), ("UPDATE", key.on_update)] {
                if let Some(does) = action(does) {
                    definition += &format!(" ON {event} {does}");
                }
            }
            if key.deferrable && self.is_same_product {
                definition += if key.initially_deferred {
                    " DEFERRABLE INITIALLY DEFERRED"
                } else {
                    " DEFERRABLE"
                };
            }
            let name = match key.unnamed && !self.is_same {
                true => format!("{}_{}_fkey", table.to.name, key.columns.join("_")),
                false => key.name.clone(),
            };
            new.foreign_keys.push(ForeignKey {
                name,
                unnamed: key.unnamed && self.is_same,
                references,
                definition,
                validated: true,
                inherited: false,
                comment: None,
                ..key.clone()
            });
        }
    }

    /// Whatever belongs to the table and stays behind.
    fn left_out(&self, relation: &Relation, notes: &mut Vec<String>) {
        let mut names = |what: &str, names: Vec<&String>| {
            if !names.is_empty() {
                let names = names
                    .into_iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                notes.push(format!("{what} aren't copied: {names}."));
            }
        };
        names(
            "Triggers",
            relation.triggers.iter().map(|it| &it.name).collect(),
        );
        names(
            "Policies",
            relation.policies.iter().map(|it| &it.name).collect(),
        );
        names("Rules", relation.rules.iter().map(|it| &it.name).collect());
        names(
            "Statistics",
            relation.statistics.iter().map(|it| &it.name.name).collect(),
        );
        if relation.partition_key.is_some() || relation.partitions.is_some() {
            notes.push("The copy isn't divided into partitions, but has all their rows.".into());
        }
        if !relation.inherits.is_empty() {
            notes.push("The copy doesn't inherit from another table.".into());
        }
        if self.from.1.product("") == "SQLite" && relation.access_method.is_some() {
            notes.push("The copy is an ordinary table, not a virtual one.".into());
        }
        if relation.kind == RelationKind::ForeignTable {
            notes.push("The copy is an ordinary table, not a foreign one.".into());
        }
        if matches!(
            relation.kind,
            RelationKind::View | RelationKind::MaterializedView
        ) {
            notes.push("The copy is a table with the rows that the view has now.".into());
        }
    }

    /// Some databases want names to be different in the whole schema.
    fn names(&self, tables: &mut [PlannedTable]) {
        let rows = self.to.1;
        if self.is_same && !rows.has_own_index_names() {
            // They were different before, but others can be there.
            let taken = self.taken(tables);
            self.rename(tables, taken, false);
        } else if !rows.has_own_index_names() {
            let taken = self.taken(tables);
            self.rename(tables, taken, true);
        } else {
            self.name_keys(tables);
        }
    }

    fn taken(&self, tables: &[PlannedTable]) -> HashSet<ObjectName> {
        let mut taken = HashSet::new();
        for schema in &self.target.schemas {
            for relation in &schema.relations {
                let name = ObjectName::new(schema.name.clone(), relation.name.clone());
                let goes = tables
                    .iter()
                    .any(|table| table.drops_table && table.to == name);
                if !goes {
                    let indexes = relation.indexes.iter().map(|index| &index.name);
                    taken.extend(
                        indexes.map(|name| ObjectName::new(schema.name.clone(), name.clone())),
                    );
                    taken.insert(name);
                }
            }
        }
        taken.extend(tables.iter().map(|table| table.to.clone()));
        let taken = taken.into_iter();
        taken
            .map(|name| self.folded(&name.schema, &name.name))
            .collect()
    }

    /// Names that are the same there are the same.
    fn folded(&self, schema: &str, name: &str) -> ObjectName {
        match self.to.0.ignores_case() {
            true => ObjectName::new(schema, name.to_lowercase()),
            false => ObjectName::new(schema, name),
        }
    }

    fn rename(&self, tables: &mut [PlannedTable], mut taken: HashSet<ObjectName>, by_table: bool) {
        for table in tables.iter_mut().filter(|table| !table.keeps_table) {
            let (schema, own) = (table.to.schema.clone(), table.to.name.clone());
            let mut new_names: HashMap<String, String> = HashMap::new();
            for index in &mut table.relation.indexes {
                let was = index.name.clone();
                let is_free = |name: &str, taken: &HashSet<ObjectName>| {
                    self.to.1.fits_name(name) && !taken.contains(&self.folded(&schema, name))
                };
                let mut name = was.clone();
                if by_table && !name.starts_with(&own) || !is_free(&name, &taken) {
                    name = format!("{own}_{was}");
                }
                if !is_free(&name, &taken) {
                    name = format!("k_{:x}", fingerprint(&format!("{schema}.{own}.{was}")));
                }
                taken.insert(self.folded(&schema, &name));
                if name != was {
                    let quote = |name: &str| self.to.0.quote_identifier(name);
                    let id = |name: &str| self.to.0.identifier(name);
                    for (from, to) in [(quote(&was), quote(&name)), (id(&was), id(&name))] {
                        let from = format!("INDEX {from} ON");
                        index.definition =
                            index
                                .definition
                                .replacen(&from, &format!("INDEX {to} ON"), 1);
                    }
                    new_names.insert(was, name.clone());
                    index.name = name;
                }
            }
            for constraint in &mut table.relation.constraints {
                if let Some(name) = new_names.get(&constraint.name) {
                    constraint.name.clone_from(name);
                }
            }
        }
    }

    /// Where the names of indexes belong to their tables, those of foreign
    /// keys and rules don't.
    fn name_keys(&self, tables: &mut [PlannedTable]) {
        let mut taken: HashSet<(String, String)> = HashSet::new();
        for schema in &self.target.schemas {
            for relation in &schema.relations {
                let goes = tables.iter().any(|table| {
                    table.drops_table
                        && table.to.schema == schema.name
                        && table.to.name == relation.name
                });
                if !goes {
                    let keys = relation.foreign_keys.iter().map(|key| &key.name);
                    let checks = relation.constraints.iter().map(|check| &check.name);
                    let names = keys.chain(checks);
                    taken.extend(names.map(|name| (schema.name.clone(), name.to_lowercase())));
                }
            }
        }
        for table in tables.iter_mut().filter(|table| !table.keeps_table) {
            let (schema, own) = (table.to.schema.clone(), table.to.name.clone());
            let mut free = |name: &mut String| {
                let is_free = taken.insert((schema.clone(), name.to_lowercase()));
                if !is_free || !self.to.1.fits_name(name) {
                    *name = format!("{own}_{name}");
                    if !self.to.1.fits_name(name)
                        || !taken.insert((schema.clone(), name.to_lowercase()))
                    {
                        *name = format!("k_{:x}", fingerprint(&format!("{schema}.{own}.{name}")));
                    }
                }
            };
            table
                .relation
                .foreign_keys
                .iter_mut()
                .for_each(|key| free(&mut key.name));
            for check in &mut table.relation.constraints {
                // Those written with a column have its name.
                if check.kind == ConstraintKind::Check && check.columns.is_empty() {
                    free(&mut check.name);
                }
            }
        }
    }
}

/// Always the same for the same text.
fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn numbered(relation: &Relation) -> Vec<String> {
    let columns = relation.columns.iter().filter(|column| {
        matches!(
            column.generated,
            Generated::IdentityAlways | Generated::IdentityByDefault
        ) || column
            .default
            .as_deref()
            .is_some_and(|text| text.contains("nextval("))
    });
    columns.map(|column| column.name.clone()).collect()
}

fn narrower(column: &PlannedColumn) -> String {
    format!(
        "{} is {} and becomes {}, which holds less. Rows that don't fit are reported.",
        column.to, column.from_type, column.to_type
    )
}

/// Whether some values of one type don't fit into the other. It is about the
/// types, so that nobody has to look at the rows.
fn is_narrower(from: &Shape, to: &Shape) -> bool {
    use Shape::*;
    let less = |from: &Option<u64>, to: &Option<u64>| match (from, to) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(from), Some(to)) => to < from,
    };
    match (from, to) {
        (Boolean, Whole { min, max }) => *min > 0 || *max < 1,
        // Rather too few warnings than one for every column.
        (Loose { .. }, to) => is_narrower(from.meant(), to),
        (from, Loose { affinity, .. }) => match from {
            Decimal { size, .. } => affinity.is_number() && size.is_none_or(|(a, b)| a + b > 15),
            Whole { max, .. } => affinity.is_number() && *max > i128::from(i64::MAX),
            _ => false,
        },
        (Boolean, _) | (_, Own { .. }) => false,
        (Whole { .. }, Boolean) => true,
        (Whole { min, max }, Whole { min: a, max: b }) => a > min || b < max,
        (Whole { min, max }, Decimal { size, .. }) => size.is_some_and(|(before, _)| {
            let largest = min.unsigned_abs().max(max.unsigned_abs());
            largest.to_string().len() > before as usize
        }),
        (
            Decimal { size, specials },
            Decimal {
                size: other,
                specials: takes,
            },
        ) => {
            let is_less = match (size, other) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some((a, b)), Some((c, d))) => c < a || d < b,
            };
            // Hardly anybody uses `NaN` where the digits are given.
            is_less || *specials && !takes && size.is_none()
        }
        (Decimal { .. }, Whole { .. } | Float { .. } | Boolean) => true,
        (Float { single: a, .. }, Float { single: b, .. }) => !a && *b,
        (Float { .. }, Whole { .. } | Boolean | Decimal { size: Some(_), .. }) => true,
        (Whole { max, .. }, Float { single, .. }) => *max > if *single { 1 << 24 } else { 1 << 53 },
        (
            Text {
                chars,
                bytes,
                padded: a,
                ..
            },
            Text {
                chars: c,
                bytes: b,
                padded,
                ..
            },
        ) => {
            let known = chars.map(|chars| chars * 4).or(*bytes);
            less(&chars.or(*bytes), c)
                || less(&known, b) && b.is_some_and(|b| b < u64::from(u32::MAX)) && known.is_some()
                || known.is_none() && b.is_some_and(|b| b < u64::from(u32::MAX))
                || *padded && !a
        }
        (Text { .. }, _) => true,
        // They all have the same length.
        (Uuid, Text { chars, bytes, .. }) => [chars, bytes].into_iter().flatten().any(|n| *n < 36),
        (_, Text { chars, bytes, .. }) => {
            chars.is_some_and(|chars| chars < 64) || bytes.is_some_and(|bytes| bytes < 256)
        }
        (
            Bytes { max, .. },
            Bytes {
                max: other, fixed, ..
            },
        ) => {
            let is_long = other.is_some_and(|other| other >= u64::from(u32::MAX));
            less(max, other) && !is_long || *fixed && max != other
        }
        (Bits { length, .. }, Bits { length: other, .. }) => less(length, other),
        (
            Time { places, long },
            Time {
                places: other,
                long: takes,
            },
        ) => other < places || *long && !takes,
        (Moment { .. }, Date { .. }) => true,
        (Moment { places, .. }, Moment { places: other, .. }) => other < places,
        _ => false,
    }
}

impl CopyPlan {
    /// Those that others refer to come first.
    fn sort(&mut self) {
        let mut left = std::mem::take(&mut self.tables);
        while !left.is_empty() {
            let is_free = |table: &PlannedTable| {
                !table.relation.foreign_keys.iter().any(|key| {
                    key.references != table.to
                        && left.iter().any(|other| other.to == key.references)
                })
            };
            let next = left.iter().position(is_free).unwrap_or(0);
            self.tables.push(left.remove(next));
        }
    }

    /// The new tables, without what comes after the rows.
    pub(super) fn create(&self, dialect: &dyn Dialect) -> (Vec<Step>, Vec<Step>) {
        let Some(ddl) = dialect.ddl_for(&self.server) else {
            return (Vec::new(), Vec::new());
        };
        let adds_keys = dialect.rows().is_none_or(RowDialect::adds_foreign_keys);
        let mut before = Vec::new();
        let mut after = Vec::new();
        for table in self.tables.iter().filter(|table| !table.keeps_table) {
            let mut relation = table.relation.clone();
            let keys = match adds_keys {
                true => std::mem::take(&mut relation.foreign_keys),
                false => Vec::new(),
            };
            // Those rules have names that must be free in the whole schema.
            let mut late = Vec::new();
            if !self.is_one_transaction {
                let is_late = |check: &Constraint| {
                    check.kind == ConstraintKind::Check && check.columns.is_empty()
                };
                late = relation
                    .constraints
                    .iter()
                    .filter(|c| is_late(c))
                    .cloned()
                    .collect();
                relation.constraints.retain(|check| !is_late(check));
            }
            let own = |sequence: &&(String, Sequence)| {
                sequence
                    .1
                    .owned_by
                    .as_ref()
                    .is_some_and(|(of, _)| *of == table.to)
            };
            let catalog = Catalog {
                schemas: vec![Arc::new(Schema {
                    name: table.to.schema.clone(),
                    loaded: true,
                    relations: vec![relation],
                    sequences: self
                        .sequences
                        .iter()
                        .filter(own)
                        .map(|(_, s)| s.clone())
                        .collect(),
                    ..Schema::default()
                })],
                server: None,
            };
            let options = Options {
                owners: false,
                privileges: false,
                comments: self.job.comments,
            };
            for step in ddl.create_all(&catalog, options).steps {
                match step.object.kind {
                    ObjectKind::Schema => {}
                    ObjectKind::Index => after.push(step),
                    _ => before.push(step),
                }
            }
            let name = dialect.qualified_name(&table.to.schema, &table.to.name);
            let add = |kind: ObjectKind, constraint: &str, definition: &str| Step {
                object: ObjectRef::new(kind, table.to.clone()).with_detail(constraint),
                sql: format!(
                    "ALTER TABLE {name} ADD CONSTRAINT {} {definition}",
                    dialect.quote_identifier(constraint)
                ),
            };
            after.extend(
                late.iter()
                    .map(|c| add(ObjectKind::Constraint, &c.name, &c.definition)),
            );
            after.extend(
                keys.iter()
                    .map(|key| add(ObjectKind::ForeignKey, &key.name, &key.definition)),
            );
        }
        // Foreign keys want the indexes of all tables.
        after.sort_by_key(|step| step.object.kind == ObjectKind::ForeignKey);
        (before, after)
    }

    /// What will change the database, for asking whether it may.
    pub fn statements(&self, dialect: &dyn Dialect) -> Vec<String> {
        let name = |table: &PlannedTable| dialect.qualified_name(&table.to.schema, &table.to.name);
        let mut statements = Vec::new();
        for table in self.tables.iter().rev() {
            if table.drops_table {
                statements.push(format!("DROP TABLE {}", name(table)));
            }
            if table.empties_table {
                statements.push(dialect.clear_table(&name(table)));
            }
        }
        let (before, after) = self.create(dialect);
        statements.extend(before.into_iter().map(|step| step.sql));
        for table in &self.tables {
            let columns = table.columns.iter().filter(|column| column.is_copied);
            let columns: Vec<_> = columns.map(|c| dialect.quote_identifier(&c.to)).collect();
            statements.push(format!(
                "INSERT INTO {} ({}) VALUES (…)",
                name(table),
                columns.join(", ")
            ));
        }
        statements.extend(after.into_iter().map(|step| step.sql));
        statements
    }
}
