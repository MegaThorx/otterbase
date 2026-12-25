use gpui_kit::{App, Window};
use otterbase_core::catalog::ObjectRef;
use uuid::Uuid;

/// A row of the object tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TreeNode {
    /// A folder with connections, or with more folders.
    Folder(Uuid),
    Connection(Uuid),
    Object {
        connection: Uuid,
        object: ObjectRef,
    },
}

impl TreeNode {
    /// For a folder this is an id that no connection has.
    pub fn connection(&self) -> Uuid {
        match self {
            Self::Folder(_) => Uuid::nil(),
            Self::Connection(connection) | Self::Object { connection, .. } => *connection,
        }
    }
}

/// An entry in the context menu of the object tree.
#[derive(Clone, Copy)]
pub struct TreeAction {
    pub title: &'static str,
    /// Entries with the same group stand together. Groups are sorted by name.
    pub group: &'static str,
    /// Also runs on a double click. The first that applies wins.
    pub on_double_click: bool,
    /// Behind “More”, see [`Entry`](crate::ui::menus::Entry).
    pub rare: bool,
    /// The same, but only for tables, which have more entries than all others.
    pub rare_on_tables: bool,
    /// Can't be undone.
    pub danger: bool,
    /// Whether the entry is there at all for this row.
    pub applies: fn(&TreeNode, &App) -> bool,
    pub run: fn(&TreeNode, &mut Window, &mut App),
}

impl TreeAction {
    pub const fn new(
        title: &'static str,
        group: &'static str,
        applies: fn(&TreeNode, &App) -> bool,
        run: fn(&TreeNode, &mut Window, &mut App),
    ) -> Self {
        Self {
            title,
            group,
            on_double_click: false,
            rare: false,
            rare_on_tables: false,
            danger: false,
            applies,
            run,
        }
    }

    pub const fn on_double_click(mut self) -> Self {
        self.on_double_click = true;
        self
    }

    pub const fn rare(mut self) -> Self {
        self.rare = true;
        self
    }

    pub const fn rare_on_tables(mut self) -> Self {
        self.rare_on_tables = true;
        self
    }

    pub const fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}
