//! Rows on the screen: looking at them, changing them, and everything around
//! that. [`GridView`] is the whole of it, for results of queries and for
//! tables. It doesn't load rows itself; see [`Results`](super::Results).

mod cell_editor;
mod columns;
mod copying;
mod delegate;
mod editing;
mod edits;
mod filter_bar;
mod grouping;
mod keys;
mod loaded;
mod menus;
mod model;
#[cfg(test)]
mod mysql_tests;
mod panel;
mod places;
mod saving;
mod selection;
mod source;
#[cfg(test)]
mod sqlite_tests;
mod summary;
#[cfg(test)]
mod tab_tests;
#[cfg(test)]
mod tests;
mod values;
mod view;

pub use copying::{COPY_NAMES, CopyAs};
pub use delegate::ResultGrid;
pub use edits::RowId;
pub use keys::{CONTEXT as GRID, KEYS, ROWS, bind};
pub use loaded::LoadedRows;
pub use model::Model;
pub use source::{Source, TabSession, Worker};
pub use view::{GridEvent, GridView, SavedLayout, current, hand_over};
