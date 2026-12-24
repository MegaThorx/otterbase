//! Gives schemas another name, wherever they are named.

use std::{ops::Range, sync::Arc};

use crate::{
    Dialect,
    catalog::*,
    ddl::Renames,
    dialect::{TokenKind, tokens},
};

pub fn schemas(
    catalog: &Catalog,
    names: &[(String, String)],
    dialect: &'static dyn Dialect,
) -> Catalog {
    if names.is_empty() {
        return catalog.clone();
    }
    let renames = names.iter().map(|(old, new)| {
        (
            ObjectRef::schema(old.clone()),
            ObjectName::new(new.clone(), ""),
        )
    });
    let renames = Renames {
        objects: renames.collect(),
        ..Renames::default()
    };
    if let Some(ddl) = dialect.ddl() {
        let renamed = ddl.rename(catalog, &renames);
        // Where a schema can't get another name, nothing has happened.
        let is_done = |(_, new): &(String, String)| renamed.schema_by_scan(new).is_some();
        if names.iter().all(is_done) {
            return renamed;
        }
    }
    let speller = Speller { names, dialect };
    let mut catalog = catalog.clone();
    for schema in &mut catalog.schemas {
        speller.schema(Arc::make_mut(schema));
    }
    catalog
}

impl Catalog {
    /// Works before the schemas are sorted again.
    fn schema_by_scan(&self, name: &str) -> Option<&Arc<Schema>> {
        self.schemas.iter().find(|schema| schema.name == name)
    }
}

/// Every name that stands in front of a dot, but not behind one.
pub fn qualifiers(sql: &str, dialect: &dyn Dialect) -> Vec<(String, Range<usize>)> {
    let found: Vec<_> = tokens(sql, dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| found.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let mut names = Vec::new();
    for (ix, token) in found.iter().enumerate() {
        let is_first = ix == 0 || text(ix - 1) != ".";
        if !is_first || text(ix + 1) != "." {
            continue;
        }
        let written = text(ix);
        let name = match token.kind {
            TokenKind::Word => written.to_owned(),
            TokenKind::QuotedIdentifier => {
                let quote = &written[..1];
                let inner = written.get(1..written.len().max(2) - 1).unwrap_or_default();
                inner.replace(&quote.repeat(2), quote)
            }
            _ => continue,
        };
        names.push((name, token.range.clone()));
    }
    names
}

/// Changes the names of schemas in SQL.
pub struct Speller<'a> {
    pub names: &'a [(String, String)],
    pub dialect: &'static dyn Dialect,
}

impl Speller<'_> {
    fn find(&self, name: &str) -> Option<&str> {
        let mut names = self.names.iter();
        names
            .find(|(old, _)| old == name)
            .map(|(_, new)| new.as_str())
    }

    fn name(&self, name: &mut String) {
        if let Some(new) = self.find(name) {
            *name = new.to_owned();
        }
    }

    fn objects(&self, objects: &mut [ObjectRef]) {
        for object in objects {
            self.name(&mut object.name.schema);
        }
    }

    /// Changes `old.` in front of a name.
    pub fn text(&self, sql: &mut String) {
        let same = sql.clone();
        self.text_like(sql, &same);
    }

    /// Finds the names in `read`, where they have the same places.
    pub fn text_like(&self, sql: &mut String, read: &str) {
        let mut edits = Vec::new();
        for (name, range) in qualifiers(read, self.dialect) {
            if let Some(new) = self.find(&name) {
                edits.push((range, self.dialect.quote_identifier(new)));
            }
        }
        for (range, new) in edits.into_iter().rev() {
            sql.replace_range(range, &new);
        }
    }

    fn maybe(&self, sql: &mut Option<String>) {
        if let Some(sql) = sql {
            self.text(sql);
        }
    }

    fn schema(&self, schema: &mut Schema) {
        self.name(&mut schema.name);
        for relation in &mut schema.relations {
            self.relation(relation);
        }
        for routine in &mut schema.routines {
            self.maybe(&mut routine.definition);
            self.objects(&mut routine.depends_on);
        }
        for event in &mut schema.events {
            self.text(&mut event.definition);
        }
        for sequence in &mut schema.sequences {
            if let Some((table, _)) = &mut sequence.owned_by {
                self.name(&mut table.schema);
            }
        }
        for data_type in &mut schema.types {
            self.objects(&mut data_type.depends_on);
        }
    }

    fn relation(&self, relation: &mut Relation) {
        self.maybe(&mut relation.definition);
        self.objects(&mut relation.depends_on);
        for column in &mut relation.columns {
            self.maybe(&mut column.default);
            if let Generated::Stored(sql) | Generated::Virtual(sql) = &mut column.generated {
                self.text(sql);
            }
        }
        for constraint in &mut relation.constraints {
            self.text(&mut constraint.definition);
        }
        for key in &mut relation.foreign_keys {
            self.name(&mut key.references.schema);
            self.text(&mut key.definition);
        }
        for index in &mut relation.indexes {
            self.text(&mut index.definition);
        }
        for trigger in &mut relation.triggers {
            self.name(&mut trigger.function.schema);
            self.text(&mut trigger.definition);
        }
        for parent in &mut relation.inherits {
            self.name(&mut parent.schema);
        }
        if let Some(partition) = &mut relation.partition_of {
            self.name(&mut partition.parent.schema);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver;

    #[test]
    fn only_schemas_are_respelled() {
        let dialect = driver::by_id("mysql").unwrap().dialect();
        let names = [("shop".to_owned(), "my shop".to_owned())];
        let speller = Speller {
            names: &names,
            dialect,
        };
        for (sql, expected) in [
            (
                "select `shop`.`a`.`b`, 'shop.a' from shop.a",
                "select `my shop`.`a`.`b`, 'shop.a' from `my shop`.a",
            ),
            (
                "select x.shop.y, `shop` from t",
                "select x.shop.y, `shop` from t",
            ),
            ("/* shop.a */ select 1", "/* shop.a */ select 1"),
        ] {
            let mut text = sql.to_owned();
            speller.text(&mut text);
            assert_eq!(text, expected);
        }
    }
}
