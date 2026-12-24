use crate::sql::check::Grammar;

/// SQLite reads every statement itself, so all that is needed is what a parser
/// can stumble over.
pub(super) const GRAMMAR: Grammar = Grammar {
    statements: &[],
    hidden_columns: &["rowid", "oid", "_rowid_"],
    bare_functions: &["current_date", "current_time", "current_timestamp"],
    special_functions: &[],
    only_warnings: true,
    mysql: None,
};
