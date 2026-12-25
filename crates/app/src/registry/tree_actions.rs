use gpui_kit::{App, Window};
use otterbase_core::catalog::{ObjectName, ObjectRef};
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
    /// Such as “Tables”, where one looks for a way to make another.
    Group {
        connection: Uuid,
        title: &'static str,
        /// The schema or the table it is in. Empty for what belongs to the
        /// server.
        of: ObjectName,
    },
}

impl TreeNode {
    /// For a folder this is an id that no connection has.
    pub fn connection(&self) -> Uuid {
        match self {
            Self::Folder(_) => Uuid::nil(),
            Self::Connection(connection)
            | Self::Object { connection, .. }
            | Self::Group { connection, .. } => *connection,
        }
    }
}

/// An entry in the context menu of the object tree.
#[derive(Clone, Copy)]
pub struct TreeAction {
    pub title: &'static str,
    /// Entries with the same group stand together. Groups are sorted by name,
    /// and those that `list_of` in `object_tree/view.rs` knows can become a
    /// list of their own.
    pub group: &'static str,
    /// Also runs on a double click. The first that applies wins.
    pub on_double_click: bool,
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
            danger: false,
            applies,
            run,
        }
    }

    pub const fn on_double_click(mut self) -> Self {
        self.on_double_click = true;
        self
    }

    pub const fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
}
