//! What can be set on each page of the table designer.

use std::{collections::BTreeSet, sync::Arc};

use gpui_kit::{App, SharedString, assets::IconName};
use otterbase_core::{
    Dialect,
    catalog::*,
    ddl::{DdlWriter, Features, TableDesign},
};
use uuid::Uuid;

use crate::features::{
    design::{form::Field, known},
    query::completion::Scope,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Columns,
    Keys,
    ForeignKeys,
    Indexes,
    Checks,
    Policies,
    Table,
}

impl Page {
    pub fn all(has: &Features) -> Vec<Self> {
        let mut all = vec![
            Self::Columns,
            Self::Keys,
            Self::ForeignKeys,
            Self::Indexes,
            Self::Checks,
            Self::Policies,
            Self::Table,
        ];
        all.retain(|page| match page {
            Self::Policies => has.policies,
            // The primary key is all there would be, and columns show it.
            Self::Keys => has.unique_constraints,
            _ => true,
        });
        all
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Columns => "Columns",
            Self::Keys => "Keys",
            Self::ForeignKeys => "Foreign keys",
            Self::Indexes => "Indexes",
            Self::Checks => "Checks",
            Self::Policies => "Policies",
            Self::Table => "Table",
        }
    }

    /// What one more of them is called.
    pub fn one(self) -> &'static str {
        match self {
            Self::Columns => "column",
            Self::Keys => "key",
            Self::ForeignKeys => "foreign key",
            Self::Indexes => "index",
            Self::Checks => "check",
            Self::Policies => "policy",
            Self::Table => "",
        }
    }
}

pub struct Model {
    /// None for a table that is only planned.
    pub connection: Option<Uuid>,
    pub dialect: Option<&'static dyn Dialect>,
    pub design: TableDesign,
    pub ddl: &'static dyn DdlWriter,
    /// What else the connection has, for suggestions.
    pub known: Arc<Catalog>,
    /// The first number of the server's version.
    pub major: u32,
    pub page: Page,
    /// The row that is selected on the page.
    pub selected: usize,
}

impl Model {
    pub fn has(&self) -> Features {
        self.ddl.features()
    }

    /// Where the rows of the page are in the table.
    pub fn rows(&self, page: Page) -> Vec<usize> {
        let table = &self.design.table;
        let constraints = |wanted: fn(ConstraintKind) -> bool| {
            let all = table.constraints.iter().enumerate();
            all.filter(|(_, constraint)| wanted(constraint.kind))
                .map(|(ix, _)| ix)
                .collect()
        };
        match page {
            Page::Columns => (0..table.columns.len()).collect(),
            Page::Keys => constraints(is_key),
            Page::ForeignKeys => (0..table.foreign_keys.len()).collect(),
            Page::Indexes => {
                let all = table.indexes.iter().enumerate();
                let own = self.has().unique_constraints;
                all.filter(|(_, index)| !index.primary && !(own && index.constraint))
                    .map(|(ix, _)| ix)
                    .collect()
            }
            Page::Checks => constraints(|kind| !is_key(kind)),
            Page::Policies => (0..table.policies.len()).collect(),
            Page::Table => Vec::new(),
        }
    }

    pub fn at(&self) -> Option<usize> {
        self.rows(self.page).get(self.selected).copied()
    }

    /// Whether the server has the table already.
    pub fn exists(&self) -> bool {
        self.design.baseline.is_some()
    }

    fn shown(&self, sql: &str) -> String {
        self.design.shown(self.ddl, sql)
    }

    fn names(&self, keys: &[String]) -> Vec<String> {
        let names = keys.iter().map(|key| self.design.name_of(key).to_owned());
        names.collect()
    }

    fn keys(&self, names: &[String]) -> Vec<String> {
        let keys = names.iter().map(|name| {
            let key = self.design.key_of(name);
            key.unwrap_or(name).to_owned()
        });
        keys.collect()
    }

    pub fn title(&self, page: Page, ix: usize) -> (String, String) {
        let table = &self.design.table;
        let list = |keys: &[String]| self.names(keys).join(", ");
        match page {
            Page::Columns | Page::Table => Default::default(),
            Page::Keys => {
                let key = &table.constraints[ix];
                let word = match key.kind {
                    ConstraintKind::PrimaryKey => "Primary key",
                    _ => "Unique",
                };
                let name = own_name(&key.name, key.unnamed);
                (name, format!("{word} ({})", list(&key.columns)))
            }
            Page::ForeignKeys => {
                let key = &table.foreign_keys[ix];
                let to = match key.references.name.is_empty() {
                    true => "…".into(),
                    false => key.references.to_string(),
                };
                let name = own_name(&key.name, key.unnamed);
                (name, format!("{} → {to}", list(&key.columns)))
            }
            Page::Indexes => {
                let index = &table.indexes[ix];
                let unique = if index.unique { "unique, " } else { "" };
                let keys = index_text(self, index);
                let text = match self.ddl.index_methods().is_empty() {
                    true if index.unique => format!("{keys} (unique)"),
                    true => keys,
                    false => format!("{keys} ({unique}{})", method(index)),
                };
                (index.name.clone(), text)
            }
            Page::Checks => {
                let check = &table.constraints[ix];
                let text = condition(&check.definition).unwrap_or(&check.definition);
                (own_name(&check.name, check.unnamed), self.shown(text))
            }
            Page::Policies => {
                let policy = &table.policies[ix];
                let text = format!("{} for {}", command(policy), policy.roles.join(", "));
                (policy.name.clone(), text)
            }
        }
    }

    /// Puts another one on the page, and selects it.
    pub fn add(&mut self, page: Page) {
        let anywhere = self.has().column_order;
        let table = &mut self.design.table;
        match page {
            Page::Columns => {
                let ix = match table.columns.is_empty() {
                    true => 0,
                    // Only at the end of a table that exists.
                    false if self.design.baseline.is_some() && !anywhere => table.columns.len(),
                    false => self.selected + 1,
                };
                self.design.add_column(ix);
                self.selected = ix.min(self.design.names.len() - 1);
                return;
            }
            Page::Keys => {
                let kind = match table.primary_key() {
                    None => ConstraintKind::PrimaryKey,
                    Some(_) => ConstraintKind::Unique,
                };
                table.constraints.push(Constraint {
                    kind,
                    validated: true,
                    ..Constraint::default()
                });
            }
            Page::ForeignKeys => table.foreign_keys.push(ForeignKey {
                columns: vec![String::new()],
                referenced_columns: vec![String::new()],
                validated: true,
                ..ForeignKey::default()
            }),
            Page::Indexes => table.indexes.push(Index {
                valid: true,
                method: self.ddl.index_methods().first().map_or("", |m| m).into(),
                ..Index::default()
            }),
            Page::Checks => table.constraints.push(Constraint {
                kind: ConstraintKind::Check,
                validated: true,
                ..Constraint::default()
            }),
            Page::Policies => table.policies.push(Policy {
                command: "ALL".into(),
                permissive: true,
                roles: vec!["public".into()],
                ..Policy::default()
            }),
            Page::Table => {}
        }
        self.selected = self.rows(page).len().saturating_sub(1);
    }

    pub fn remove(&mut self) {
        let Some(ix) = self.at() else {
            return;
        };
        let table = &mut self.design.table;
        match self.page {
            Page::Columns => self.design.remove_column(ix),
            Page::Keys | Page::Checks => drop(table.constraints.remove(ix)),
            Page::ForeignKeys => drop(table.foreign_keys.remove(ix)),
            Page::Indexes => {
                let index = table.indexes.remove(ix);
                // Where a unique key is nothing more than that.
                table
                    .constraints
                    .retain(|key| key.kind != ConstraintKind::Unique || key.name != index.name);
            }
            Page::Policies => drop(table.policies.remove(ix)),
            Page::Table => {}
        }
        let left = self.rows(self.page).len();
        self.selected = self.selected.min(left.saturating_sub(1));
    }

    pub fn shift(&mut self, up: bool) {
        let from = self.selected;
        let to = match up {
            true => from.checked_sub(1),
            false => Some(from + 1),
        };
        if let Some(to) = to
            && self.design.move_column(self.ddl, from, to)
        {
            self.selected = to;
        }
    }

    pub fn is_primary(&self, key: &str) -> bool {
        let primary = self.design.table.primary_key();
        primary.is_some_and(|primary| primary.columns.iter().any(|column| column == key))
    }

    fn set_primary(&mut self, key: &str, primary: bool) {
        let all = &mut self.design.table.constraints;
        let at = all
            .iter()
            .position(|c| c.kind == ConstraintKind::PrimaryKey);
        let at = match at {
            Some(at) => at,
            None => {
                all.insert(
                    0,
                    Constraint {
                        kind: ConstraintKind::PrimaryKey,
                        validated: true,
                        ..Constraint::default()
                    },
                );
                0
            }
        };
        let columns = &mut all[at].columns;
        columns.retain(|column| column != key);
        if primary {
            columns.push(key.to_owned());
        }
        match columns.is_empty() {
            true => drop(all.remove(at)),
            false => self.design.define_constraint(self.ddl, at),
        }
    }

    /// The columns of the table that a foreign key refers to.
    fn referenced(&self, key: &ForeignKey) -> Vec<String> {
        if self.is_itself(&key.references) {
            return self.design.names.clone();
        }
        let table = self.known.relation(&key.references);
        let columns = table.into_iter().flat_map(|table| &table.columns);
        columns.map(|column| column.name.clone()).collect()
    }

    fn is_itself(&self, name: &ObjectName) -> bool {
        match self.exists() {
            true => *name == self.design.original,
            false => *name == self.design.name,
        }
    }

    /// For completion in a condition on the rows of this table.
    fn scope(&self, _: &App) -> Scope {
        let mut catalog = (*self.known).clone();
        let name = &self.design.name;
        let mut table = self.design.table.clone();
        table.name.clone_from(&name.name);
        for (column, name) in table.columns.iter_mut().zip(&self.design.names) {
            column.name.clone_from(name);
        }
        {
            let known = catalog.schema(&name.schema);
            let schema = Schema {
                name: name.schema.clone(),
                loaded: true,
                relations: vec![table],
                routines: known.map(|s| s.routines.clone()).unwrap_or_default(),
                types: known.map(|s| s.types.clone()).unwrap_or_default(),
                ..Schema::default()
            };
            catalog.schemas.retain(|schema| schema.name != name.schema);
            catalog.schemas.push(schema.into());
        }
        // Whatever comes next can use the columns of the table.
        let table = self.ddl.name(name);
        Scope {
            connection: self.connection,
            dialect: self.dialect,
            before: format!("SELECT * FROM {table} WHERE "),
            catalog: Some(Arc::new(catalog)),
            ..Scope::default()
        }
    }
}

pub fn is_key(kind: ConstraintKind) -> bool {
    matches!(kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique)
}

/// Nothing for one that the database only finds by what it is.
fn own_name(name: &str, unnamed: bool) -> String {
    match unnamed {
        true => String::new(),
        false => name.to_owned(),
    }
}

/// What stands in the field of a name that is empty.
fn no_name(model: &Model) -> &'static str {
    match model.has().unnamed_constraints {
        true => "None",
        false => "Chosen by the server",
    }
}

fn method(index: &Index) -> &str {
    match index.method.is_empty() {
        true => "btree",
        false => &index.method,
    }
}

fn index_text(model: &Model, index: &Index) -> String {
    let keys = index.keys.iter().map(|key| model.ddl.index_key(key));
    model.shown(&keys.collect::<Vec<_>>().join(", "))
}

fn command(policy: &Policy) -> &str {
    match policy.command.is_empty() {
        true => "ALL",
        false => &policy.command,
    }
}

/// What stands in `CHECK (…)`, if there is nothing else.
pub fn condition(definition: &str) -> Option<&str> {
    let definition = definition.strip_suffix(IDLE).unwrap_or(definition);
    let text = definition.strip_prefix("CHECK (")?.strip_suffix(')')?;
    is_whole(text).then(|| inner(text))
}

/// Whether no parenthesis closes one that was opened before the text.
fn is_whole(text: &str) -> bool {
    let (mut depth, mut quote) = (0, None);
    for c in text.chars() {
        match (c, quote) {
            (c, Some(open)) if c == open => quote = None,
            ('\'' | '"' | '`', None) => quote = Some(c),
            ('(', None) => depth += 1,
            (')', None) => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    depth == 0
}

/// Without the parentheses that the server puts around everything.
fn inner(text: &str) -> &str {
    let bare = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'));
    bare.filter(|text| is_whole(text)).unwrap_or(text)
}

fn some(text: String) -> Option<String> {
    Some(text).filter(|text| !text.trim().is_empty())
}

pub fn fields(model: &Model) -> Vec<Field<Model>> {
    match (model.page, model.at()) {
        (Page::Table, _) if !model.has().table_options.is_empty() => option_fields(model),
        (Page::Table, _) if model.has().engines.is_empty() => table_fields(model),
        (Page::Table, _) => engine_fields(model),
        (Page::Columns, Some(ix)) => column_fields(model, ix),
        (Page::Keys, Some(ix)) => key_fields(model, ix),
        (Page::ForeignKeys, Some(ix)) => foreign_key_fields(model, ix),
        (Page::Indexes, Some(ix)) => index_fields(model, ix),
        (Page::Checks, Some(ix)) => check_fields(model, ix),
        (Page::Policies, ix) => policy_fields(ix),
        (_, None) => Vec::new(),
    }
}

/// The fields of a column that stand in its row.
pub const IN_ROW: [&str; 6] = ["name", "type", "not null", "primary", "default", "comment"];

/// Fields of another row are other fields, so that nothing one has typed
/// ends up in the wrong place.
pub fn id_of(field: &str, key: &str) -> SharedString {
    format!("{field} {key}").into()
}

/// In [`Column::options`].
const INVISIBLE: &str = "INVISIBLE";

/// What a numbered column is called where no sequence belongs to it.
pub const COUNTS: &str = "Counts up";

fn list(names: &[&'static str]) -> Vec<SharedString> {
    names.iter().map(|name| (*name).into()).collect()
}

fn column_fields(model: &Model, ix: usize) -> Vec<Field<Model>> {
    let Some(column) = model.design.column(ix) else {
        return Vec::new();
    };
    let key = column.column.name.clone();
    let id = |field: &str| id_of(field, &key);
    let of = move |model: &Model| {
        model
            .design
            .table
            .columns
            .get(ix)
            .cloned()
            .unwrap_or_default()
    };
    fn change(
        ix: usize,
        act: impl Fn(&mut Column, String) + 'static,
    ) -> impl Fn(&mut Model, String) {
        move |model, text| {
            if let Some(column) = model.design.table.columns.get_mut(ix) {
                act(column, text);
            }
        }
    }
    let (name, primary, primary_set) = (ix, key.clone(), key.clone());
    let mut fields = vec![
        Field::text(
            id("name"),
            "Name",
            move |m: &Model| m.design.names.get(name).cloned().unwrap_or_default(),
            move |m, text| {
                if let Some(name) = m.design.names.get_mut(ix) {
                    *name = text;
                }
            },
        ),
        Field::text(
            id("type"),
            "Type",
            move |m| of(m).type_name,
            change(ix, |column, text| column.type_name = text),
        )
        .suggest(|m: &Model| known::types(m.ddl, &m.known))
        .mono(),
        Field::flag(
            id("not null"),
            "Not null",
            move |m: &Model| {
                let column = of(m);
                let is_new = m.design.column(ix).is_some_and(|column| !column.exists);
                let is_key = m.is_primary(&column.name) && (is_new || !m.has().nullable_keys);
                !column.nullable || is_identity(&column) || is_key
            },
            move |m, on| {
                if let Some(column) = m.design.table.columns.get_mut(ix) {
                    column.nullable = !on;
                }
            },
        ),
        Field::flag(
            id("primary"),
            "Primary key",
            move |m: &Model| m.is_primary(&primary),
            move |m, on| m.set_primary(&primary_set, on),
        ),
    ];
    if model.ddl.has_comment(ObjectKind::Column) {
        fields.push(Field::text(
            id("comment"),
            "Comment",
            move |m| of(m).comment.unwrap_or_default(),
            change(ix, |column, text| column.comment = some(text)),
        ));
    }
    if matches!(column.column.generated, Generated::No) {
        fields.push(
            Field::text(
                id("default"),
                "Default",
                move |m: &Model| m.shown(&of(m).default.unwrap_or_default()),
                move |m, text| {
                    let sql = some(m.design.keyed(m.ddl, &text));
                    if let Some(column) = m.design.table.columns.get_mut(ix) {
                        column.default = sql;
                    }
                },
            )
            .suggest(|m: &Model| list(m.has().defaults))
            .mono(),
        );
    }
    fields.push(Field::choice(
        id("value"),
        "Value",
        |m: &Model| {
            let has = m.has();
            let mut all = vec![("no".into(), "Plain".into())];
            if has.identity {
                all.push(("always".into(), "Identity, always".into()));
            }
            let counts = if has.identity {
                "Identity, by default"
            } else {
                COUNTS
            };
            all.push(("default".into(), counts.into()));
            all.push(("stored".into(), "Computed, stored".into()));
            if m.major >= 18 || !has.identity {
                all.push(("virtual".into(), "Computed, virtual".into()));
            }
            all
        },
        move |m| {
            match of(m).generated {
                Generated::No => "no",
                Generated::IdentityAlways => "always",
                Generated::IdentityByDefault => "default",
                Generated::Stored(_) => "stored",
                Generated::Virtual(_) => "virtual",
            }
            .into()
        },
        move |m, choice| {
            let Some(column) = m.design.table.columns.get_mut(ix) else {
                return;
            };
            let old = match &column.generated {
                Generated::Stored(sql) | Generated::Virtual(sql) => sql.clone(),
                _ => String::new(),
            };
            column.generated = match choice.as_str() {
                "always" => Generated::IdentityAlways,
                "default" => Generated::IdentityByDefault,
                "stored" => Generated::Stored(old),
                "virtual" => Generated::Virtual(old),
                _ => Generated::No,
            };
            if !matches!(column.generated, Generated::No) {
                column.default = None;
            }
            if is_identity(column) && column.type_name.is_empty() {
                column.type_name = m.ddl.features().key_type.into();
            }
            let (key, counts) = (column.name.clone(), is_identity(column));
            let counts = counts && m.has().identity;
            let has = m.design.sequences.iter().any(|(column, _)| *column == key);
            if counts && !has {
                let sequence = Sequence {
                    start: 1,
                    min: 1,
                    increment: 1,
                    cache: 1,
                    identity: true,
                    ..Sequence::default()
                };
                m.design.sequences.push((key, sequence));
            }
        },
    ));
    match &column.column.generated {
        Generated::Stored(_) | Generated::Virtual(_) => fields.push(Field::code(
            id("expression"),
            "Expression",
            3.,
            Model::scope,
            move |m: &Model| match of(m).generated {
                Generated::Stored(sql) | Generated::Virtual(sql) => m.shown(&sql),
                _ => String::new(),
            },
            move |m, text| {
                let sql = m.design.keyed(m.ddl, &text);
                if let Some(column) = m.design.table.columns.get_mut(ix)
                    && let Generated::Stored(old) | Generated::Virtual(old) = &mut column.generated
                {
                    *old = sql;
                }
            },
        )),
        Generated::IdentityAlways | Generated::IdentityByDefault if model.has().identity => {
            type Number = fn(&mut Sequence) -> &mut i64;
            let numbers: [(&str, &str, Number); 2] = [
                ("start", "Start with", |sequence| &mut sequence.start),
                ("increment", "Count by", |sequence| &mut sequence.increment),
            ];
            for (field, label, number) in numbers {
                let (read, write) = (key.clone(), key.clone());
                fields.push(Field::text(
                    id(field),
                    label,
                    move |m: &Model| {
                        let mut all = m.design.sequences.iter();
                        let found = all.find(|(column, _)| *column == read);
                        found.map_or(String::new(), |(_, sequence)| {
                            number(&mut sequence.clone()).to_string()
                        })
                    },
                    move |m, text| {
                        let mut all = m.design.sequences.iter_mut();
                        if let Some((_, sequence)) = all.find(|(column, _)| *column == write)
                            && let Ok(value) = text.trim().parse()
                        {
                            *number(sequence) = value;
                        }
                    },
                ));
            }
        }
        _ => {}
    }
    if model.has().hidden_columns {
        fields.push(Field::flag(
            id("invisible"),
            "Hidden from SELECT *",
            move |m: &Model| of(m).options.iter().any(|option| option == INVISIBLE),
            move |m, on| {
                if let Some(column) = m.design.table.columns.get_mut(ix) {
                    column.options.retain(|option| option != INVISIBLE);
                    if on {
                        column.options.push(INVISIBLE.into());
                    }
                }
            },
        ));
    }
    let usual = match model.has().engines.is_empty() {
        true if model.has().untyped_columns => "BINARY",
        true => "As in the database",
        false => "As in the table",
    };
    fields.push(
        Field::text(
            id("collation"),
            "Collation",
            move |m| of(m).collation.unwrap_or_default(),
            change(ix, |column, text| column.collation = some(text)),
        )
        .placeholder(usual)
        .suggest(|m: &Model| list(m.has().collations))
        .mono(),
    );
    if column.column.inherited {
        let text = "This column comes from the parent table. Its name and type can only be \
                    changed there.";
        fields.push(Field::note(id("inherited"), text));
    }
    fields
}

fn is_identity(column: &Column) -> bool {
    matches!(
        column.generated,
        Generated::IdentityAlways | Generated::IdentityByDefault
    )
}

/// Changes a key or check, and writes its definition again.
fn on_constraint(ix: usize, act: impl Fn(&mut Constraint)) -> impl Fn(&mut Model) {
    move |m| {
        if let Some(constraint) = m.design.table.constraints.get_mut(ix) {
            act(constraint);
        }
        m.design.define_constraint(m.ddl, ix);
    }
}

fn key_fields(model: &Model, ix: usize) -> Vec<Field<Model>> {
    let of = move |m: &Model| {
        let key = m.design.table.constraints.get(ix);
        key.cloned().unwrap_or_default()
    };
    let mut fields = vec![
        Field::text(
            format!("key name {ix}"),
            "Name",
            move |m| own_name(&of(m).name, of(m).unnamed),
            move |m, text| {
                let can_be = m.has().unnamed_constraints;
                let Some(key) = m.design.table.constraints.get_mut(ix) else {
                    return;
                };
                key.unnamed = can_be && text.trim().is_empty();
                let old = std::mem::replace(&mut key.name, text.clone());
                for index in &mut m.design.table.indexes {
                    if index.constraint && index.name == old && !old.is_empty() {
                        index.name.clone_from(&text);
                    }
                }
            },
        )
        .placeholder(no_name(model)),
        Field::choice(
            format!("key kind {ix}"),
            "Kind",
            |_| {
                vec![
                    ("primary".into(), "Primary key".into()),
                    ("unique".into(), "Unique".into()),
                ]
            },
            move |m| match of(m).kind {
                ConstraintKind::PrimaryKey => "primary".into(),
                _ => "unique".into(),
            },
            move |m, kind| {
                on_constraint(ix, |key| {
                    key.kind = match kind.as_str() {
                        "primary" => ConstraintKind::PrimaryKey,
                        _ => ConstraintKind::Unique,
                    };
                })(m);
            },
        ),
        Field::list(
            format!("key columns {ix}"),
            "Columns",
            |m: &Model| m.design.names.clone(),
            move |m| m.names(&of(m).columns),
            move |m, names| {
                let keys = m.keys(&names);
                on_constraint(ix, |key| key.columns.clone_from(&keys))(m);
            },
        ),
    ];
    if !model.has().deferrable {
        return fields;
    }
    fields.extend([
        Field::flag(
            format!("key deferrable {ix}"),
            "Deferrable",
            move |m| of(m).deferrable,
            move |m, on| {
                on_constraint(ix, |key| {
                    key.deferrable = on;
                    key.initially_deferred &= on;
                })(m);
            },
        ),
        Field::flag(
            format!("key deferred {ix}"),
            "Initially deferred",
            move |m| of(m).initially_deferred,
            move |m, on| {
                on_constraint(ix, |key| {
                    key.initially_deferred = on;
                    key.deferrable |= on;
                })(m);
            },
        ),
        comment(
            format!("key comment {ix}"),
            move |m| Some(&mut m.design.table.constraints.get_mut(ix)?.comment),
            move |m| of(m).comment,
        ),
    ]);
    fields
}

fn comment(
    id: String,
    place: impl Fn(&mut Model) -> Option<&mut Option<String>> + 'static,
    get: impl Fn(&Model) -> Option<String> + 'static,
) -> Field<Model> {
    Field::text(
        id,
        "Comment",
        move |m| get(m).unwrap_or_default(),
        move |m, text| {
            if let Some(place) = place(m) {
                *place = some(text);
            }
        },
    )
}

const ACTIONS: [(ForeignKeyAction, &str); 5] = [
    (ForeignKeyAction::NoAction, "NO ACTION"),
    (ForeignKeyAction::Restrict, "RESTRICT"),
    (ForeignKeyAction::Cascade, "CASCADE"),
    (ForeignKeyAction::SetNull, "SET NULL"),
    (ForeignKeyAction::SetDefault, "SET DEFAULT"),
];

fn on_foreign_key(ix: usize, act: impl Fn(&mut ForeignKey)) -> impl Fn(&mut Model) {
    move |m| {
        if let Some(key) = m.design.table.foreign_keys.get_mut(ix) {
            act(key);
        }
        m.design.define_foreign_key(m.ddl, ix);
    }
}

fn foreign_key_fields(model: &Model, ix: usize) -> Vec<Field<Model>> {
    let of = move |m: &Model| {
        let key = m.design.table.foreign_keys.get(ix);
        key.cloned().unwrap_or_default()
    };
    let mut fields = vec![
        Field::text(
            format!("fk name {ix}"),
            "Name",
            move |m| own_name(&of(m).name, of(m).unnamed),
            move |m, text| {
                let can_be = m.has().unnamed_constraints;
                if let Some(key) = m.design.table.foreign_keys.get_mut(ix) {
                    key.unnamed = can_be && text.trim().is_empty();
                    key.name = text;
                }
            },
        )
        .placeholder(no_name(model)),
        Field::text(
            format!("fk table {ix}"),
            "Refers to",
            move |m| {
                let name = of(m).references;
                match name.name.is_empty() && name.schema.is_empty() {
                    true => String::new(),
                    false => m.ddl.name(&name),
                }
            },
            move |m, text| {
                let name = m.ddl.read_name(&text).unwrap_or_default();
                let name = match name.schema.is_empty() && !name.name.is_empty() {
                    true => ObjectName::new(m.design.name.schema.clone(), name.name),
                    false => name,
                };
                let primary = m.known.relation(&name).and_then(Relation::primary_key);
                let primary = primary.map(|key| key.columns.clone());
                on_foreign_key(ix, |key| {
                    if key.references == name {
                        return;
                    }
                    key.references = name.clone();
                    // Most refer to the primary key.
                    let count = key.columns.len();
                    key.referenced_columns = match &primary {
                        Some(primary) if primary.len() == count => primary.clone(),
                        _ => vec![String::new(); count],
                    };
                })(m);
            },
        )
        .placeholder("Table")
        .suggest(|m| known::tables(m.ddl, &m.known)),
    ];
    let pairs = model.design.table.foreign_keys[ix].columns.len();
    for pair in 0..pairs {
        let options = |names: Vec<String>| {
            let names = names.into_iter().filter(|name| !name.is_empty());
            names.map(|name| (name.clone(), name.into())).collect()
        };
        let label = if pair == 0 { "Columns" } else { "" };
        let local = Field::choice(
            format!("fk column {ix} {pair}"),
            label,
            move |m: &Model| options(m.design.names.clone()),
            move |m| {
                let key = of(m).columns.get(pair).cloned().unwrap_or_default();
                m.design.name_of(&key).to_owned()
            },
            move |m, name| {
                let key = m.design.key_of(&name).unwrap_or(&name).to_owned();
                on_foreign_key(ix, |fk| fk.columns[pair].clone_from(&key))(m);
            },
        );
        let there = Field::choice(
            format!("fk there {ix} {pair}"),
            "Column there",
            move |m: &Model| options(m.referenced(&of(m))),
            move |m| {
                let key = of(m);
                let name = key
                    .referenced_columns
                    .get(pair)
                    .cloned()
                    .unwrap_or_default();
                match m.is_itself(&key.references) {
                    true => m.design.name_of(&name).to_owned(),
                    false => name,
                }
            },
            move |m, name| {
                let own = m.is_itself(&of(m).references);
                let name = match own {
                    true => m.design.key_of(&name).unwrap_or(&name).to_owned(),
                    false => name,
                };
                on_foreign_key(ix, |fk| {
                    fk.referenced_columns
                        .resize(fk.columns.len(), String::new());
                    fk.referenced_columns[pair].clone_from(&name);
                })(m);
            },
        )
        .beside();
        let there = match pairs > 1 {
            true => there.action(IconName::X, "Remove this pair of columns", move |m| {
                on_foreign_key(ix, |fk| {
                    if pair < fk.columns.len() {
                        fk.columns.remove(pair);
                    }
                    if pair < fk.referenced_columns.len() {
                        fk.referenced_columns.remove(pair);
                    }
                })(m);
            }),
            false => there,
        };
        fields.extend([local, there]);
    }
    fields.push(Field::button(
        format!("fk add {ix}"),
        "Add a column",
        IconName::Plus,
        move |m| {
            on_foreign_key(ix, |fk| {
                fk.columns.push(String::new());
                fk.referenced_columns
                    .resize(fk.columns.len(), String::new());
            })(m);
        },
    ));
    type Event = fn(&mut ForeignKey) -> &mut ForeignKeyAction;
    let events: [(&str, &str, Event); 2] = [
        ("delete", "On delete", |key| &mut key.on_delete),
        ("update", "On update", |key| &mut key.on_update),
    ];
    for (id, label, event) in events {
        fields.push(Field::choice(
            format!("fk {id} {ix}"),
            label,
            |m: &Model| {
                let all = ACTIONS
                    .iter()
                    .filter(|(action, _)| {
                        *action != ForeignKeyAction::SetDefault || m.has().deferrable_foreign_keys
                    })
                    .map(|(_, title)| ((*title).into(), (*title).into()));
                all.collect()
            },
            move |m| {
                let action = *event(&mut of(m));
                let found = ACTIONS.iter().find(|(other, _)| *other == action);
                found.map_or("", |(_, title)| title).into()
            },
            move |m, title| {
                let found = ACTIONS.iter().find(|(_, other)| *other == title);
                if let Some((action, _)) = found {
                    on_foreign_key(ix, |key| *event(key) = *action)(m);
                }
            },
        ));
    }
    if !model.has().deferrable_foreign_keys {
        return fields;
    }
    fields.extend([
        Field::flag(
            format!("fk deferrable {ix}"),
            "Deferrable",
            move |m| of(m).deferrable,
            move |m, on| {
                on_foreign_key(ix, |key| {
                    key.deferrable = on;
                    key.initially_deferred &= on;
                })(m);
            },
        ),
        Field::flag(
            format!("fk deferred {ix}"),
            "Initially deferred",
            move |m| of(m).initially_deferred,
            move |m, on| {
                on_foreign_key(ix, |key| {
                    key.initially_deferred = on;
                    key.deferrable |= on;
                })(m);
            },
        ),
    ]);
    if !model.has().deferrable {
        return fields;
    }
    fields.extend([
        Field::flag(
            format!("fk validated {ix}"),
            "Checked for existing rows",
            move |m| of(m).validated,
            move |m, on| on_foreign_key(ix, |key| key.validated = on)(m),
        ),
        comment(
            format!("fk comment {ix}"),
            move |m| Some(&mut m.design.table.foreign_keys.get_mut(ix)?.comment),
            move |m| of(m).comment,
        ),
    ]);
    fields
}

fn on_index(ix: usize, act: impl Fn(&mut Index)) -> impl Fn(&mut Model) {
    move |m| {
        if let Some(index) = m.design.table.indexes.get_mut(ix) {
            act(index);
        }
        m.design.define_index(m.ddl, ix);
    }
}

fn index_fields(model: &Model, ix: usize) -> Vec<Field<Model>> {
    let of = move |m: &Model| {
        let index = m.design.table.indexes.get(ix);
        index.cloned().unwrap_or_default()
    };
    let mut fields = vec![
        Field::text(
            format!("index name {ix}"),
            "Name",
            move |m| of(m).name,
            move |m, text| on_index(ix, |index| index.name.clone_from(&text))(m),
        )
        .placeholder(match model.has().unnamed_constraints {
            true => "Made from the columns",
            false => "Chosen by the server",
        }),
        Field::code(
            format!("index keys {ix}"),
            "Columns",
            2.,
            Model::scope,
            move |m| index_text(m, &of(m)),
            move |m, text| {
                let keys = m.ddl.index_keys(&m.design.keyed(m.ddl, &text));
                on_index(ix, |index| index.keys.clone_from(&keys))(m);
            },
        ),
        Field::note(
            format!("index hint {ix}"),
            match model.has().partial_indexes {
                true => "Columns or expressions, such as: lower(name), created DESC",
                false => "Columns, such as: name, note(10), created DESC",
            },
        ),
        Field::flag(
            format!("index unique {ix}"),
            "Unique",
            move |m| of(m).unique,
            move |m, on| on_index(ix, |index| index.unique = on)(m),
        ),
    ];
    if !model.ddl.index_methods().is_empty() {
        let method = Field::choice(
            format!("index method {ix}"),
            "Method",
            |m: &Model| {
                let all = m.ddl.index_methods().iter();
                all.map(|name| ((*name).into(), (*name).into())).collect()
            },
            move |m| method(&of(m)).into(),
            move |m, name| on_index(ix, |index| index.method.clone_from(&name))(m),
        );
        fields.insert(fields.len() - 1, method);
    }
    let has_comment = model.ddl.has_comment(ObjectKind::Index);
    if has_comment {
        fields.push(comment(
            format!("index comment {ix}"),
            move |m| Some(&mut m.design.table.indexes.get_mut(ix)?.comment),
            move |m| of(m).comment,
        ));
    }
    if model.has().idle_indexes {
        fields.push(Field::flag(
            format!("index used {ix}"),
            "Used by queries",
            move |m| of(m).valid,
            move |m, on| on_index(ix, |index| index.valid = on)(m),
        ));
        return fields;
    }
    let mut more = vec![
        Field::list(
            format!("index include {ix}"),
            "Include",
            |m: &Model| m.design.names.clone(),
            move |m| m.names(&of(m).included),
            move |m, names| {
                let keys = m.keys(&names);
                on_index(ix, |index| index.included.clone_from(&keys))(m);
            },
        ),
        Field::code(
            format!("index where {ix}"),
            "Where",
            2.,
            Model::scope,
            move |m| m.shown(inner(&of(m).predicate.unwrap_or_default())),
            move |m, text| {
                let sql = some(m.design.keyed(m.ddl, &text));
                on_index(ix, |index| index.predicate.clone_from(&sql))(m);
            },
        ),
    ];
    // The comment stays last.
    let at = fields.len() - usize::from(has_comment);
    if !model.has().included_columns {
        more.remove(0);
    }
    fields.splice(at..at, more);
    if model.major >= 15 && of(model).unique && model.has().included_columns {
        fields.push(Field::flag(
            format!("index nulls {ix}"),
            "NULLs aren't distinct",
            move |m| of(m).nulls_not_distinct,
            move |m, on| on_index(ix, |index| index.nulls_not_distinct = on)(m),
        ));
    }
    if !of(model).valid {
        let text = "Building this index has failed, so it isn't used. Remove it and add it again.";
        fields.push(Field::note(format!("index invalid {ix}"), text));
    }
    fields
}

/// Stands behind the condition of a check that is switched off.
const IDLE: &str = " NOT ENFORCED";

fn check_fields(model: &Model, ix: usize) -> Vec<Field<Model>> {
    let of = move |m: &Model| {
        let check = m.design.table.constraints.get(ix);
        check.cloned().unwrap_or_default()
    };
    let check = of(model);
    let simple = check.kind == ConstraintKind::Check
        && (check.definition.is_empty() || condition(&check.definition).is_some());
    let mut fields = vec![
        Field::text(
            format!("check name {ix}"),
            "Name",
            move |m| own_name(&of(m).name, of(m).unnamed),
            move |m, text| {
                let can_be = m.has().unnamed_constraints;
                if let Some(check) = m.design.table.constraints.get_mut(ix) {
                    check.unnamed = can_be && text.trim().is_empty();
                    check.name = text;
                }
            },
        )
        .placeholder(no_name(model)),
    ];
    if model.has().exclusions {
        fields.push(Field::choice(
            format!("check kind {ix}"),
            "Kind",
            |_| {
                vec![
                    ("check".into(), "Check".into()),
                    ("exclusion".into(), "Exclusion".into()),
                ]
            },
            move |m| match of(m).kind {
                ConstraintKind::Exclusion => "exclusion".into(),
                _ => "check".into(),
            },
            move |m, kind| {
                let Some(check) = m.design.table.constraints.get_mut(ix) else {
                    return;
                };
                (check.kind, check.definition) = match kind.as_str() {
                    "exclusion" => (
                        ConstraintKind::Exclusion,
                        "EXCLUDE USING gist (period WITH &&)".into(),
                    ),
                    _ => (ConstraintKind::Check, String::new()),
                };
            },
        ));
    }
    fields.push(match simple {
        true => Field::code(
            format!("check condition {ix}"),
            "Condition",
            4.,
            Model::scope,
            move |m| m.shown(condition(&of(m).definition).unwrap_or_default()),
            move |m, text| {
                let sql = m.design.keyed(m.ddl, &text);
                if let Some(check) = m.design.table.constraints.get_mut(ix) {
                    let idle = if check.definition.ends_with(IDLE) {
                        IDLE
                    } else {
                        ""
                    };
                    check.definition = match sql.trim().is_empty() {
                        true => String::new(),
                        false => format!("CHECK ({sql}){idle}"),
                    };
                }
            },
        ),
        false => Field::code(
            format!("check definition {ix}"),
            "Definition",
            4.,
            Model::scope,
            move |m| m.shown(&of(m).definition),
            move |m, text| {
                let sql = m.design.keyed(m.ddl, &text);
                if let Some(check) = m.design.table.constraints.get_mut(ix) {
                    check.definition = sql;
                }
            },
        ),
    });
    if model.has().idle_checks {
        fields.push(Field::flag(
            format!("check enforced {ix}"),
            "Enforced",
            move |m| of(m).validated,
            move |m, on| {
                if let Some(check) = m.design.table.constraints.get_mut(ix) {
                    check.validated = on;
                    let bare = check.definition.trim_end_matches(IDLE);
                    check.definition = format!("{bare}{}", if on { "" } else { IDLE });
                }
            },
        ));
    }
    if model.has().deferrable {
        fields.push(comment(
            format!("check comment {ix}"),
            move |m| Some(&mut m.design.table.constraints.get_mut(ix)?.comment),
            move |m| of(m).comment,
        ));
    }
    fields
}

fn policy_fields(ix: Option<usize>) -> Vec<Field<Model>> {
    let mut fields = vec![
        Field::flag(
            "row security",
            "Row level security",
            |m: &Model| m.design.table.row_security,
            |m, on| m.design.table.row_security = on,
        ),
        Field::flag(
            "force row security",
            "Also for the owner of the table",
            |m: &Model| m.design.table.force_row_security,
            |m, on| m.design.table.force_row_security = on,
        ),
    ];
    let Some(ix) = ix else {
        return fields;
    };
    let of = move |m: &Model| {
        let policy = m.design.table.policies.get(ix);
        policy.cloned().unwrap_or_default()
    };
    fn on(ix: usize, act: impl Fn(&mut Policy, String) + 'static) -> impl Fn(&mut Model, String) {
        move |m, text| {
            if let Some(policy) = m.design.table.policies.get_mut(ix) {
                act(policy, text);
            }
        }
    }
    fields.extend([
        Field::text(
            format!("policy name {ix}"),
            "Name",
            move |m| of(m).name,
            on(ix, |policy, text| policy.name = text),
        ),
        Field::choice(
            format!("policy command {ix}"),
            "For",
            |_| {
                ["ALL", "SELECT", "INSERT", "UPDATE", "DELETE"]
                    .map(|name| (name.into(), name.into()))
                    .to_vec()
            },
            move |m| command(&of(m)).into(),
            on(ix, |policy, text| policy.command = text),
        ),
        Field::choice(
            format!("policy kind {ix}"),
            "Kind",
            |_| {
                vec![
                    ("permissive".into(), "Allows rows".into()),
                    ("restrictive".into(), "Limits what others allow".into()),
                ]
            },
            move |m| match of(m).permissive {
                true => "permissive".into(),
                false => "restrictive".into(),
            },
            on(ix, |policy, text| policy.permissive = text == "permissive"),
        ),
        Field::list(
            format!("policy roles {ix}"),
            "Roles",
            |m: &Model| {
                let roles = known::roles(&m.known).into_iter().map(String::from);
                ["public".to_owned()].into_iter().chain(roles).collect()
            },
            move |m| of(m).roles,
            move |m, roles| {
                if let Some(policy) = m.design.table.policies.get_mut(ix) {
                    policy.roles = roles;
                }
            },
        ),
        Field::code(
            format!("policy using {ix}"),
            "Using",
            3.,
            Model::scope,
            move |m| m.shown(inner(&of(m).using.unwrap_or_default())),
            move |m, text| {
                let sql = some(m.design.keyed(m.ddl, &text));
                on(ix, move |policy, _| policy.using.clone_from(&sql))(m, String::new());
            },
        ),
        Field::code(
            format!("policy check {ix}"),
            "With check",
            3.,
            Model::scope,
            move |m| m.shown(inner(&of(m).check.unwrap_or_default())),
            move |m, text| {
                let sql = some(m.design.keyed(m.ddl, &text));
                on(ix, move |policy, _| policy.check.clone_from(&sql))(m, String::new());
            },
        ),
        comment(
            format!("policy comment {ix}"),
            move |m| Some(&mut m.design.table.policies.get_mut(ix)?.comment),
            move |m| of(m).comment,
        ),
    ]);
    fields
}

/// One of [`Relation::options`], such as `engine=InnoDB`.
fn option(m: &Model, name: &str) -> String {
    let mut all = m.design.table.options.iter();
    let found = all.find_map(|option| option.strip_prefix(name)?.strip_prefix('='));
    found.unwrap_or_default().to_owned()
}

fn set_option(m: &mut Model, name: &str, value: &str) {
    let options = &mut m.design.table.options;
    let own = |option: &String| {
        let rest = option.strip_prefix(name);
        rest.is_some_and(|rest| rest.starts_with('='))
    };
    let at = options.iter().position(own);
    let new = some(value.trim().to_owned()).map(|value| format!("{name}={value}"));
    match (at, new) {
        (Some(at), Some(new)) => options[at] = new,
        (Some(at), None) => drop(options.remove(at)),
        (None, Some(new)) => options.insert(0, new),
        (None, None) => {}
    }
}

/// Options with a field of their own.
fn is_shown(option: &str) -> bool {
    option.starts_with("engine=") || option.starts_with("collate=")
}

/// For databases where tables have an engine.
fn engine_fields(model: &Model) -> Vec<Field<Model>> {
    let mut fields = table_fields(model);
    let own = ["table name", "table schema", "table comment"];
    fields.retain(|field| own.contains(&&*field.id));
    fields.extend([
        Field::text(
            "table engine",
            "Engine",
            |m: &Model| option(m, "engine"),
            |m, text| set_option(m, "engine", &text),
        )
        .placeholder("As usual on the server")
        .suggest(|m: &Model| list(m.has().engines)),
        Field::text(
            "table collation",
            "Collation",
            |m: &Model| option(m, "collate"),
            |m, text| set_option(m, "collate", &text),
        )
        .placeholder("As in the schema")
        .suggest(|m: &Model| list(m.has().collations)),
        Field::text(
            "table options",
            "Options",
            |m: &Model| {
                let all = m.design.table.options.iter();
                let others: Vec<_> = all.filter(|o| !is_shown(o)).cloned().collect();
                others.join(", ")
            },
            |m, text| {
                let options = &mut m.design.table.options;
                options.retain(|option| is_shown(option));
                let all = text.split(',').map(str::trim).filter(|one| !one.is_empty());
                options.extend(all.map(str::to_owned));
            },
        )
        .placeholder("row_format=COMPRESSED, max_rows=1000")
        .mono(),
        Field::code(
            "table partitions",
            "Partitions",
            8.,
            Model::scope,
            |m: &Model| m.shown(m.design.table.partitions.as_deref().unwrap_or_default()),
            |m, text| {
                let sql = some(m.design.keyed(m.ddl, &text));
                let table = &mut m.design.table;
                table.kind = match sql {
                    Some(_) => RelationKind::PartitionedTable,
                    None => RelationKind::Table,
                };
                table.partitions = sql;
            },
        ),
        Field::note(
            "partitions hint",
            "Such as: PARTITION BY HASH (id) PARTITIONS 4",
        ),
    ]);
    fields
}

/// For databases where a table only has a few of [`Features::table_options`].
fn option_fields(model: &Model) -> Vec<Field<Model>> {
    let mut fields = table_fields(model);
    let own: &[&str] = match model.exists() {
        true => &["table name"],
        // Nothing moves from one file to another.
        false => &["table name", "table schema"],
    };
    fields.retain(|field| own.contains(&&*field.id));
    for (option, meaning) in model.has().table_options {
        let (option, meaning) = (*option, *meaning);
        let title = option[..1].to_uppercase() + &option[1..];
        fields.push(Field::flag(
            format!("table option {option}"),
            title,
            move |m: &Model| m.design.table.options.iter().any(|own| own == option),
            move |m, on| {
                m.design.table.options.retain(|own| own != option);
                if on {
                    m.design.table.options.push(option.to_owned());
                }
            },
        ));
        fields.push(Field::note(format!("table hint {option}"), meaning));
    }
    fields
}

fn table_fields(model: &Model) -> Vec<Field<Model>> {
    let mut fields = vec![
        Field::text(
            "table name",
            "Name",
            |m: &Model| m.design.name.name.clone(),
            |m, text| rename(m, |name| name.name.clone_from(&text)),
        ),
        Field::choice(
            "table schema",
            "Schema",
            |m: &Model| {
                let known = m.known.schemas.iter().filter(|schema| !schema.system);
                let mut names: BTreeSet<String> = known.map(|s| s.name.clone()).collect();
                names.insert(m.design.name.schema.clone());
                names
                    .into_iter()
                    .map(|name| (name.clone(), name.into()))
                    .collect()
            },
            |m| m.design.name.schema.clone(),
            |m, text| rename(m, |name| name.schema.clone_from(&text)),
        ),
        Field::text(
            "table owner",
            "Owner",
            |m: &Model| m.design.table.owner.clone(),
            |m, text| m.design.table.owner = text,
        )
        .placeholder("You")
        .suggest(|m| known::roles(&m.known)),
        Field::text(
            "table comment",
            "Comment",
            |m: &Model| m.design.table.comment.clone().unwrap_or_default(),
            |m, text| m.design.table.comment = some(text),
        ),
        Field::flag(
            "table unlogged",
            "Unlogged, so faster, but empty after a crash",
            |m: &Model| m.design.table.unlogged,
            |m, on| m.design.table.unlogged = on,
        ),
        Field::text(
            "table options",
            "Options",
            |m: &Model| m.design.table.options.join(", "),
            |m, text| {
                let all = text.split(',').map(str::trim).filter(|one| !one.is_empty());
                m.design.table.options = all.map(str::to_owned).collect();
            },
        )
        .placeholder("fillfactor=70, autovacuum_enabled=true")
        .mono(),
        Field::text(
            "table space",
            "Tablespace",
            |m: &Model| m.design.table.tablespace.clone().unwrap_or_default(),
            |m, text| m.design.table.tablespace = some(text),
        )
        .placeholder("As in the database"),
    ];
    if model.connection.is_none() {
        // Whoever creates it decides, and each database has its own.
        fields.retain(|field| !matches!(field.id.as_ref(), "table owner" | "table space"));
    }
    if !model.exists() {
        fields.push(
            Field::text(
                "table partitions",
                "Partition by",
                |m: &Model| m.design.table.partition_key.clone().unwrap_or_default(),
                |m, text| {
                    let table = &mut m.design.table;
                    table.partition_key = some(text);
                    table.kind = match table.partition_key {
                        Some(_) => RelationKind::PartitionedTable,
                        None => RelationKind::Table,
                    };
                },
            )
            .placeholder("RANGE (created), LIST (country), HASH (id)")
            .mono(),
        );
    } else if let Some(key) = &model.design.table.partition_key {
        fields.push(Field::note("partitions", format!("Partitioned by {key}.")));
    }
    fields
}

fn rename(m: &mut Model, act: impl Fn(&mut ObjectName)) {
    let old = m.design.name.clone();
    act(&mut m.design.name);
    if m.exists() {
        return;
    }
    // A new table that refers to itself goes by the name it will have.
    let new = m.design.name.clone();
    for ix in 0..m.design.table.foreign_keys.len() {
        if !old.name.is_empty() && m.design.table.foreign_keys[ix].references == old {
            m.design.table.foreign_keys[ix].references = new.clone();
            m.design.define_foreign_key(m.ddl, ix);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_are_shown_without_what_is_around_them() {
        assert_eq!(condition("CHECK ((price > 0))"), Some("price > 0"));
        assert_eq!(condition("CHECK (price > 0)"), Some("price > 0"));
        assert_eq!(
            condition("CHECK (((a > 0) AND (b > 0)))"),
            Some("(a > 0) AND (b > 0)")
        );
        assert_eq!(condition("CHECK ((a = ')'))"), Some("a = ')'"));
        assert_eq!(
            condition("CHECK ((`a)` > 0)) NOT ENFORCED"),
            Some("`a)` > 0")
        );
        assert_eq!(condition("CHECK ((a > 0)) NO INHERIT"), None);
        assert_eq!(condition("EXCLUDE USING gist (a WITH =)"), None);
        assert_eq!(inner("(a) OR (b)"), "(a) OR (b)");
    }
}
