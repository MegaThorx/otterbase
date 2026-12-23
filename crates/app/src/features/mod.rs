//! One module per feature. Adding one takes a line in each list below, both
//! sorted by name; `.gitattributes` lets branches add lines side by side.

pub mod appearance;
pub mod catalog;
pub mod connections;
pub mod history;
pub mod jobs;
pub mod object_tree;
pub mod query;
pub mod settings;
pub mod snippets;
pub mod statement_log;

use crate::registry::Registry;

pub const ALL: &[fn(&mut Registry)] = &[
    appearance::register,
    catalog::register,
    connections::register,
    history::register,
    jobs::register,
    object_tree::register,
    query::register,
    settings::register,
    snippets::register,
    statement_log::register,
];
