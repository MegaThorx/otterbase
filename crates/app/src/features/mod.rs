//! One module per feature. Adding one takes a line in each list below, both
//! sorted by name; `.gitattributes` lets branches add lines side by side.

pub mod admin;
pub mod appearance;
pub mod catalog;
pub mod charts;
pub mod connections;
pub mod explain;
pub mod grid;
pub mod history;
pub mod jobs;
pub mod object_tree;
pub mod query;
pub mod settings;
pub mod snippets;
pub mod statement_log;
pub mod table_data;
pub mod value_search;

use crate::registry::Registry;

pub const ALL: &[fn(&mut Registry)] = &[
    admin::register,
    appearance::register,
    catalog::register,
    charts::register,
    connections::register,
    explain::register,
    grid::register,
    history::register,
    jobs::register,
    object_tree::register,
    query::register,
    settings::register,
    snippets::register,
    statement_log::register,
    table_data::register,
    value_search::register,
];
