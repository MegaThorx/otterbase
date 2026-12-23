/// What a statement does, as far as its text tells. A query can still change
/// data through a function it calls, so this is for hints and warnings, not
/// for safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementClass {
    /// Only returns rows.
    Query,
    /// Changes rows.
    Write,
    /// Changes the schema, roles, or anything else that isn't rows.
    Definition,
    /// Starts, ends, or marks a transaction.
    Transaction,
    /// Changes something about the session only.
    Session,
    Other,
}
