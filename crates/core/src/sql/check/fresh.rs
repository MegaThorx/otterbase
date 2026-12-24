use std::collections::{BTreeMap, BTreeSet};

use crate::{
    Rows,
    catalog::Catalog,
    dialect::{Dialect, TokenKind, tokens},
    sql::analysis::unquote,
};

/// Longer statements would make a question that is too long.
const MAX_NAMES: usize = 500;

/// Every name in a statement. Ask [`Dialect::names_query`] about them, and
/// [`outdated`] what the answer means: others change a database as well, and
/// nobody tells us. `None` if there are too many.
pub fn names(statement: &str, dialect: &dyn Dialect) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for token in tokens(statement, dialect.lex_rules()) {
        let text = &statement[token.range];
        let name = match token.kind {
            TokenKind::Word => dialect.fold(text),
            TokenKind::QuotedIdentifier => unquote(text),
            _ => continue,
        };
        // Depending on the server, it can be the same.
        if dialect.ignores_case() {
            names.insert(name.to_lowercase());
        }
        names.insert(name);
    }
    (names.len() <= MAX_NAMES).then_some(names)
}

/// The schemas of which the catalog doesn't know the present state, as far as
/// `names` are concerned. `rows` is the answer to [`Dialect::names_query`].
/// Schemas that were never read are left out.
pub fn outdated(catalog: &Catalog, names: &BTreeSet<String>, rows: &Rows) -> BTreeSet<String> {
    let mut server = BTreeMap::new();
    let mut schemas = BTreeSet::new();
    for row in rows.iter() {
        let [kind, schema, name, detail] = [0, 1, 2, 3].map(|ix| row.text(ix).to_owned());
        match kind.as_str() {
            "schema" => drop(schemas.insert(schema)),
            // Some servers also find those with another case.
            _ if !names.contains(&name) => {}
            _ => drop(server.insert((schema, kind, name), detail)),
        }
    }
    let mut known = BTreeMap::new();
    let mut outdated = BTreeSet::new();
    for schema in &catalog.schemas {
        if names.contains(&schema.name) && !schemas.contains(&schema.name) {
            outdated.insert(schema.name.clone());
        }
        if !schema.loaded {
            continue;
        }
        let mut add = |kind: &str, name: &String, detail| {
            let key = (schema.name.clone(), kind.to_owned(), name.clone());
            known.insert(key, detail);
        };
        for relation in schema.relations.iter().filter(|r| names.contains(&r.name)) {
            let columns = relation.columns.iter().map(|column| column.name.as_str());
            let columns: Vec<_> = columns.collect();
            add("relation", &relation.name, columns.join(","));
        }
        for routine in schema.routines.iter().filter(|r| names.contains(&r.name)) {
            add("routine", &routine.name, String::new());
        }
    }
    for name in schemas {
        if catalog.schema(&name).is_none() {
            outdated.insert(name);
        }
    }
    let is_loaded = |name: &str| catalog.schema(name).is_some_and(|schema| schema.loaded);
    for (key, detail) in &server {
        if is_loaded(&key.0) && known.get(key) != Some(detail) {
            outdated.insert(key.0.clone());
        }
    }
    let gone = known.keys().filter(|key| !server.contains_key(key));
    outdated.extend(gone.map(|key| key.0.clone()));
    outdated
}
