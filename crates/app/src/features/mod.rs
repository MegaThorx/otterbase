//! One module per feature. Adding one takes a line in each list below, both
//! sorted by name; `.gitattributes` lets branches add lines side by side.

pub mod admin;
pub mod appearance;
pub mod catalog;
pub mod charts;
pub mod compare;
pub mod connections;
pub mod crash;
pub mod debugger;
pub mod design;
pub mod diagram;
pub mod explain;
pub mod finder;
pub mod grid;
pub mod history;
pub mod jobs;
pub mod map;
pub mod model;
pub mod object;
pub mod object_tree;
pub mod query;
pub mod rename;
pub mod schedule;
pub mod settings;
pub mod shortcuts;
pub mod sizes;
pub mod snippets;
pub mod table_data;
pub mod terminal;
pub mod transfer;
pub mod updates;
pub mod usages;
pub mod value_search;
pub mod virtual_keys;

use crate::registry::Registry;

pub const ALL: &[fn(&mut Registry)] = &[
    // What these offer in a menu comes before the rest.
    object::register,
    query::register,
    admin::register,
    appearance::register,
    catalog::register,
    charts::register,
    compare::register,
    connections::register,
    crash::register,
    design::register,
    debugger::register,
    diagram::register,
    explain::register,
    finder::register,
    grid::register,
    history::register,
    jobs::register,
    model::register,
    map::register,
    object_tree::register,
    schedule::register,
    rename::register,
    settings::register,
    shortcuts::register,
    sizes::register,
    snippets::register,
    transfer::register,
    table_data::register,
    terminal::register,
    updates::register,
    usages::register,
    value_search::register,
    virtual_keys::register,
];
