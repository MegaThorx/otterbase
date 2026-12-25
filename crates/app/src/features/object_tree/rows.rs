//! Turns connections and catalogs into the rows of the tree. Only what is
//! expanded gets rows, so a closed schema costs nothing.

use std::{collections::HashSet, ops::Range, sync::Arc};

use gpui_kit::{SharedString, assets::IconName};
use otterbase_core::{
    ConnectionColor, Environment,
    catalog::{Catalog, ObjectKind, ObjectName, ObjectRef, Schema},
};
use uuid::Uuid;

use super::contents;
use crate::{registry::TreeNode, state::connections::ConnectionState, ui};

/// What isn't inside a connection.
pub enum Entry {
    Folder {
        id: Uuid,
        name: SharedString,
        entries: Vec<Entry>,
    },
    Connection(Box<Source>),
}

/// A connection as the tree shows it.
pub struct Source {
    pub id: Uuid,
    pub name: SharedString,
    pub color: Option<ConnectionColor>,
    pub environment: Environment,
    pub state: ConnectionState,
    pub catalog: Option<Arc<Catalog>>,
    pub is_reading_schema: Box<dyn Fn(&str) -> bool>,
    pub is_reading_server: bool,
    /// Connections to other databases of the same server, by their name.
    pub databases: Vec<(String, Source)>,
}

/// What the user chose to see.
#[derive(Clone, Default)]
pub struct View {
    /// Rows that aren't as they are at first: closed ones that were opened,
    /// and the other way around.
    pub toggled: HashSet<u64>,
    /// Also show system schemas, and what came with an extension.
    pub system: bool,
    /// Only show objects with these words in their names.
    pub filter: Vec<String>,
}

pub struct Row {
    /// Made from the names on the way to this row, so it stays the same after
    /// a restart.
    pub id: u64,
    pub depth: usize,
    pub label: SharedString,
    /// Shown behind the label: a type, a comment, a number of objects.
    pub detail: SharedString,
    /// `None` for rows that only group others or say something.
    pub node: Option<TreeNode>,
    /// What a row like “Tables” is about.
    pub group: Option<TreeNode>,
    pub icon: Option<IconName>,
    /// Whether it is expanded, if it can be.
    pub expanded: Option<bool>,
    pub busy: bool,
    pub muted: bool,
    pub color: Option<ConnectionColor>,
    pub environment: Environment,
    /// The part of the label that the filter found.
    pub found: Option<Range<usize>>,
}

/// Something that has to be read to show what is expanded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Want {
    Schema(Uuid, String),
    Server(Uuid),
}

#[derive(Default)]
pub struct Built {
    pub rows: Vec<Row>,
    pub wants: Vec<Want>,
}

pub struct Builder<'a> {
    pub view: &'a View,
    pub built: Built,
    connection: Uuid,
    /// How many folders are around the rows that come next. Their own depth
    /// doesn't count them.
    folders: usize,
}

pub fn build(entries: &[Entry], view: &View) -> Built {
    let mut builder = Builder {
        view,
        built: Built::default(),
        connection: Uuid::nil(),
        folders: 0,
    };
    builder.entries(entries);
    builder.built
}

pub fn connection_id(id: Uuid) -> u64 {
    child_id(0, "connection", &id.to_string())
}

pub fn folder_id(id: Uuid) -> u64 {
    child_id(0, "folder", &id.to_string())
}

/// The rest of the path to a row. FNV-1a, because the standard library's
/// hashes may change from one version to the next.
pub fn child_id(parent: u64, kind: &str, name: &str) -> u64 {
    let bytes = parent.to_le_bytes().into_iter();
    let bytes = bytes.chain(kind.bytes()).chain([0]).chain(name.bytes());
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl Row {
    pub fn new(id: u64, depth: usize, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            depth,
            label: label.into(),
            detail: SharedString::default(),
            node: None,
            group: None,
            icon: None,
            expanded: None,
            busy: false,
            muted: false,
            color: None,
            environment: Environment::default(),
            found: None,
        }
    }
}

impl View {
    pub fn is_filtering(&self) -> bool {
        !self.filter.is_empty()
    }

    pub fn is_expanded(&self, id: u64, at_first: bool) -> bool {
        self.toggled.contains(&id) != at_first
    }

    /// Where the filter matches. All of its words have to.
    pub fn matches(&self, name: &str) -> Option<Range<usize>> {
        let mut found = None;
        for word in &self.filter {
            let at = find(name, word)?;
            found.get_or_insert(at);
        }
        found
    }
}

/// Finds `word`, which is in lower case, whatever the case of `name`. Only
/// letters without accents count as the same in both cases.
fn find(name: &str, word: &str) -> Option<Range<usize>> {
    let (name, word) = (name.as_bytes(), word.as_bytes());
    let start = name
        .windows(word.len().max(1))
        .position(|part| part.eq_ignore_ascii_case(word))?;
    Some(start..start + word.len())
}

impl Builder<'_> {
    pub fn push(&mut self, mut row: Row) {
        row.depth += self.folders;
        self.built.rows.push(row);
    }

    pub fn object(&self, object: ObjectRef) -> Option<TreeNode> {
        Some(TreeNode::Object {
            connection: self.connection,
            object,
        })
    }

    /// A row like “Tables” in a schema or a table.
    pub fn group_node(&self, title: &'static str, of: ObjectName) -> Option<TreeNode> {
        Some(TreeNode::Group {
            connection: self.connection,
            title,
            of,
        })
    }

    /// A row that only says something.
    fn note(&mut self, parent: u64, depth: usize, text: &'static str) {
        let mut row = Row::new(child_id(parent, "note", ""), depth, text);
        row.muted = true;
        self.push(row);
    }

    fn entries(&mut self, entries: &[Entry]) {
        for entry in entries {
            match entry {
                Entry::Folder { id, name, entries } => self.folder(*id, name, entries),
                Entry::Connection(source) => self.connection(source),
            }
        }
    }

    /// Open at first, so that nobody has to look for what is in a new one.
    fn folder(&mut self, folder: Uuid, name: &SharedString, entries: &[Entry]) {
        let id = folder_id(folder);
        let filtering = self.view.is_filtering();
        let expanded = self.view.is_expanded(id, true) || filtering;
        let start = self.built.rows.len();
        self.push(Row {
            node: Some(TreeNode::Folder(folder)),
            icon: Some(match expanded {
                true => IconName::FolderOpen,
                false => IconName::Folder,
            }),
            expanded: Some(expanded),
            found: self.view.matches(name),
            ..Row::new(id, 0, name.clone())
        });
        if !expanded {
            return;
        }
        self.folders += 1;
        self.entries(entries);
        if entries.is_empty() && !filtering {
            self.note(id, 0, "Empty");
        }
        self.folders -= 1;
        let is_empty = self.built.rows.len() == start + 1;
        if filtering && is_empty && self.built.rows[start].found.is_none() {
            self.built.rows.truncate(start);
        }
    }

    fn connection(&mut self, source: &Source) {
        let id = connection_id(source.id);
        let expanded = self.view.is_expanded(id, false);
        let can_open = matches!(
            source.state,
            ConnectionState::Open | ConnectionState::Connecting
        );
        let start = self.built.rows.len();
        self.push(Row {
            node: Some(TreeNode::Connection(source.id)),
            icon: Some(IconName::Database),
            expanded: Some(can_open && (expanded || self.view.is_filtering())),
            busy: source.state == ConnectionState::Connecting,
            muted: source.state != ConnectionState::Open,
            color: source.color,
            environment: source.environment,
            found: self.view.matches(&source.name),
            ..Row::new(id, 0, source.name.clone())
        });
        if self.view.is_filtering() {
            self.contents(source, id, 1);
            for (_, database) in &source.databases {
                self.contents(database, connection_id(database.id), 1);
            }
            let is_empty = self.built.rows.len() == start + 1;
            if is_empty && self.built.rows[start].found.is_none() {
                self.built.rows.truncate(start);
            }
            return;
        }
        if !(expanded && can_open) {
            return;
        }
        match &source.catalog {
            Some(catalog) if !catalog.schemas.is_empty() => {
                self.contents(source, id, 1);
                self.connection = source.id;
                self.server(source, id, catalog);
            }
            Some(_) => self.note(id, 1, "Reading…"),
            None => self.note(id, 1, "Connecting…"),
        }
    }

    /// The schemas of a database.
    fn contents(&mut self, source: &Source, parent: u64, depth: usize) {
        self.connection = source.id;
        let Some(catalog) = &source.catalog else {
            return;
        };
        // The database's own schemas are rarely what someone looks for.
        let schemas = catalog.schemas.iter();
        let (system, own): (Vec<_>, Vec<_>) = schemas.partition(|schema| schema.system);
        for schema in own {
            self.schema(source, schema, parent, depth);
        }
        if self.view.system {
            for schema in system {
                self.schema(source, schema, parent, depth);
            }
        }
    }

    fn schema(&mut self, source: &Source, schema: &Schema, parent: u64, depth: usize) {
        let id = child_id(parent, "schema", &schema.name);
        let filtering = self.view.is_filtering();
        let is_reading = (source.is_reading_schema)(&schema.name);
        let expanded = self.view.is_expanded(id, false) || filtering;
        let start = self.built.rows.len();
        self.push(Row {
            detail: contents::first_line(schema.comment.as_deref()),
            node: self.object(ObjectRef::schema(schema.name.clone())),
            icon: Some(IconName::Layers),
            expanded: Some(expanded),
            busy: is_reading,
            muted: schema.system,
            found: self.view.matches(&schema.name),
            ..Row::new(id, depth, schema.name.clone())
        });
        if !expanded {
            return;
        }
        if schema.loaded {
            contents::schema(self, schema, id, depth + 1);
        } else if !filtering {
            self.note(id, depth + 1, "Reading…");
        }
        if !schema.loaded && !is_reading && !(filtering && schema.system) {
            let want = Want::Schema(source.id, schema.name.clone());
            self.built.wants.push(want);
        }
        let is_empty = self.built.rows.len() == start + 1;
        if filtering {
            if is_empty && self.built.rows[start].found.is_none() {
                self.built.rows.truncate(start);
            }
        } else if is_empty {
            self.note(id, depth + 1, "Empty");
        }
    }

    /// What isn't in a schema: databases, roles, and so on.
    fn server(&mut self, source: &Source, parent: u64, catalog: &Catalog) {
        let Some(server) = &catalog.server else {
            if !source.is_reading_server {
                self.built.wants.push(Want::Server(source.id));
            }
            return;
        };
        self.connection = source.id;
        let count = server.databases.len();
        let (id, expanded) = self.group(parent, 1, "Databases", "", count, false);
        if expanded {
            for database in &server.databases {
                let is_current = database.name == server.current_database;
                let other = source.databases.iter();
                let other = other.map(|(name, source)| (name, source));
                let other = other.clone().find(|(name, _)| **name == database.name);
                self.connection = source.id;
                self.database(id, database, is_current, other.map(|(_, source)| source));
            }
        }
        self.connection = source.id;
        contents::server(self, server, parent);
    }

    fn database(
        &mut self,
        parent: u64,
        database: &otterbase_core::catalog::Database,
        is_current: bool,
        source: Option<&Source>,
    ) {
        let id = match source {
            Some(source) => connection_id(source.id),
            None => contents::object_id(parent, &database.name, None),
        };
        let expanded = source.is_some() && self.view.is_expanded(id, false);
        let state = source.map(|source| &source.state);
        self.push(Row {
            detail: match is_current {
                true => "connected".into(),
                false => contents::first_line(database.comment.as_deref()),
            },
            node: self.object(ObjectRef::server(
                ObjectKind::Database,
                database.name.clone(),
            )),
            icon: Some(IconName::Database),
            expanded: (!is_current).then_some(expanded),
            busy: state == Some(&ConnectionState::Connecting),
            muted: !is_current && state != Some(&ConnectionState::Open),
            ..Row::new(id, 2, database.name.clone())
        });
        if let Some(source) = source.filter(|_| expanded && !is_current) {
            match (&source.catalog, &source.state) {
                (Some(catalog), _) if !catalog.schemas.is_empty() => self.contents(source, id, 3),
                (Some(_), _) => self.note(id, 3, "Reading…"),
                (None, ConnectionState::Connecting) => self.note(id, 3, "Connecting…"),
                (None, _) => self.note(id, 3, "Not connected"),
            }
        }
    }

    /// A row such as `Tables 12`. Returns its id and whether to go on with
    /// what is in it.
    pub fn group(
        &mut self,
        parent: u64,
        depth: usize,
        title: &'static str,
        schema: &str,
        count: usize,
        open_at_first: bool,
    ) -> (u64, bool) {
        let id = child_id(parent, "group", title);
        if count == 0 {
            return (id, false);
        }
        self.group_row(id, depth, title, schema, count, open_at_first)
    }

    /// The same for a group with nothing in it.
    pub fn empty_group(&mut self, parent: u64, depth: usize, title: &'static str, schema: &str) {
        let id = child_id(parent, "group", title);
        if self.group_row(id, depth, title, schema, 0, false).1 {
            self.note(id, depth + 1, "Empty");
        }
    }

    fn group_row(
        &mut self,
        id: u64,
        depth: usize,
        title: &'static str,
        schema: &str,
        count: usize,
        open_at_first: bool,
    ) -> (u64, bool) {
        let expanded = self.view.is_expanded(id, open_at_first) || self.view.is_filtering();
        self.push(Row {
            detail: ui::grouped(count).into(),
            group: self.group_node(title, ObjectName::new(schema, "")),
            expanded: Some(expanded),
            ..Row::new(id, depth, title)
        });
        (id, expanded)
    }
}
