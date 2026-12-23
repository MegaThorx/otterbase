/// The words completion suggests apart from what is in the catalog and the
/// keywords that all databases share.
#[derive(Debug, Clone, Copy)]
pub struct Vocabulary {
    /// The schema with the built-in functions and types, if there is one.
    pub built_in: Option<&'static str>,
    /// Types by the names people write.
    pub types: &'static [&'static str],
    /// Functions that no catalog lists, with their arguments.
    pub functions: &'static [(&'static str, &'static str)],
    /// Built-in functions people use a lot, ahead of all the others.
    pub common: &'static [&'static str],
    /// Phrases other databases have, but not this one.
    pub without: &'static [&'static str],
    /// How statements can start.
    pub statements: &'static [&'static str],
    pub operators: &'static [&'static str],
    /// What can follow a table in `from`.
    pub after_table: &'static [&'static str],
    /// What can follow the values of an `insert`.
    pub after_values: &'static [&'static str],
    pub definitions: &'static [&'static str],
}

impl Vocabulary {
    pub const EMPTY: Self = Self {
        built_in: None,
        types: &[],
        functions: &[],
        common: &[],
        without: &[],
        statements: &[],
        operators: &[],
        after_table: &[],
        after_values: &[],
        definitions: &[],
    };
}
