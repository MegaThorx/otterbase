use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::Spots;
use crate::catalog::{Catalog, ConstraintKind, ObjectName, Relation, RelationKind};

/// Which tables a diagram shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Contents {
    /// All tables of this schema, and those of others that they refer to.
    pub schema: Option<String>,
    /// This table, with those that are at most so many relations away.
    pub around: Option<(ObjectName, u8)>,
    /// These as well.
    pub added: BTreeSet<ObjectName>,
    /// But not these.
    pub hidden: BTreeSet<ObjectName>,
}

impl Contents {
    pub fn schema(name: impl Into<String>) -> Self {
        Self {
            schema: Some(name.into()),
            ..Self::default()
        }
    }

    pub fn around(table: ObjectName) -> Self {
        Self {
            around: Some((table, 1)),
            ..Self::default()
        }
    }

    pub fn tables(tables: impl IntoIterator<Item = ObjectName>) -> Self {
        Self {
            added: tables.into_iter().collect(),
            ..Self::default()
        }
    }

    /// The schemas that have to be known to draw it.
    pub fn schemas(&self) -> BTreeSet<&str> {
        let named = self.around.iter().map(|(table, _)| table);
        let named = named.chain(&self.added).map(|table| table.schema.as_str());
        named.chain(self.schema.as_deref()).collect()
    }

    pub fn add(&mut self, table: ObjectName) {
        self.hidden.remove(&table);
        self.added.insert(table);
    }

    pub fn hide(&mut self, table: ObjectName) {
        self.added.remove(&table);
        self.hidden.insert(table);
    }

    /// Follows tables that were named here and have another name now.
    pub fn carry_over(&mut self, old: &Graph, now: &Catalog) {
        let new_name = |name: &ObjectName| {
            let is_known = now.schema(&name.schema).is_some_and(|schema| schema.loaded);
            if !is_known || now.relation(name).is_some() {
                return None;
            }
            let id = old.tables[old.place_of(name)?].id;
            let mut same = all(now).filter(|(_, relation)| id != 0 && relation.id == id);
            same.next().map(|(name, _)| name)
        };
        for names in [&mut self.added, &mut self.hidden] {
            let renamed = names
                .iter()
                .filter_map(|old| Some((old.clone(), new_name(old)?)));
            for (old, new) in renamed.collect::<Vec<_>>() {
                names.remove(&old);
                names.insert(new);
            }
        }
        if let Some((table, _)) = &mut self.around
            && let Some(new) = new_name(table)
        {
            *table = new;
        }
    }
}

/// Tables and how they refer to each other, before anything has a place.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    /// Sorted by name.
    pub tables: Vec<Table>,
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub id: u32,
    pub name: ObjectName,
    pub kind: RelationKind,
    pub comment: Option<String>,
    pub columns: Vec<TableColumn>,
    /// Not one of those that were asked for, but one of them refers to it.
    pub is_outside: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
    pub is_primary: bool,
    /// Part of a foreign key, or one that others refer to.
    pub is_linked: bool,
    pub is_reference: bool,
}

/// A foreign key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    /// The table that has the key.
    pub from: usize,
    /// The table it refers to.
    pub to: usize,
    pub name: String,
    pub columns: Vec<String>,
    pub referenced_columns: Vec<String>,
    /// A row of `to` can have more than one of `from`.
    pub is_many: bool,
    /// A row of `from` can be without one of `to`.
    pub is_optional: bool,
    /// Only known here, not in the database.
    pub is_virtual: bool,
}

/// The usual short names, as the long ones take too much room.
pub fn short_type(name: &str) -> String {
    name.replace("timestamp with time zone", "timestamptz")
        .replace("timestamp without time zone", "timestamp")
        .replace("time with time zone", "timetz")
        .replace("time without time zone", "time")
        .replace("character varying", "varchar")
        .replace("double precision", "double")
}

fn is_drawn(relation: &Relation) -> bool {
    let is_table = matches!(
        relation.kind,
        RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable
    );
    // Partitions only repeat the table they belong to.
    is_table && relation.partition_of.is_none()
}

/// Whether at most one row has the same values in these columns.
fn is_unique(relation: &Relation, columns: &[String]) -> bool {
    let within = |key: &[String]| !key.is_empty() && key.iter().all(|c| columns.contains(c));
    let by_key = relation.constraints.iter().any(|constraint| {
        let is_key = matches!(
            constraint.kind,
            ConstraintKind::PrimaryKey | ConstraintKind::Unique
        );
        is_key && within(&constraint.columns)
    });
    let by_index = relation.indexes.iter().any(|index| {
        let names: Option<Vec<String>> = index.columns.iter().cloned().collect();
        index.unique && index.predicate.is_none() && names.is_some_and(|names| within(&names))
    });
    by_key || by_index
}

fn all(catalog: &Catalog) -> impl Iterator<Item = (ObjectName, &Relation)> {
    catalog.schemas.iter().flat_map(|schema| {
        let relations = schema.relations.iter();
        relations.map(|r| (ObjectName::new(schema.name.clone(), r.name.clone()), r))
    })
}

fn near(catalog: &Catalog, table: &ObjectName, steps: u8) -> BTreeSet<ObjectName> {
    let mut neighbors: HashMap<ObjectName, Vec<ObjectName>> = HashMap::new();
    for (name, relation) in all(catalog).filter(|(_, relation)| is_drawn(relation)) {
        for key in &relation.foreign_keys {
            let other = key.references.clone();
            let of = |name: &ObjectName| name.clone();
            neighbors.entry(of(&name)).or_default().push(of(&other));
            neighbors.entry(other).or_default().push(of(&name));
        }
    }
    let mut found = BTreeSet::from([table.clone()]);
    let mut edge = vec![table.clone()];
    for _ in 0..steps {
        let next = edge.iter().flat_map(|table| neighbors.get(table));
        let next: Vec<ObjectName> = next.flatten().cloned().collect();
        edge = next
            .into_iter()
            .filter(|table| found.insert(table.clone()))
            .collect();
    }
    found
}

impl Graph {
    /// Reads what the diagram shows. The catalog can have virtual keys.
    pub fn read(catalog: &Catalog, contents: &Contents) -> Self {
        let mut wanted = contents.added.clone();
        if let Some(schema) = contents.schema.as_deref().and_then(|s| catalog.schema(s)) {
            // Those of an extension only if somebody adds them.
            let own = schema.relations.iter().filter(|r| r.extension.is_none());
            let drawn = own.filter(|r| is_drawn(r));
            wanted.extend(drawn.map(|r| ObjectName::new(schema.name.clone(), r.name.clone())));
        }
        if let Some((table, steps)) = &contents.around {
            wanted.extend(near(catalog, table, *steps));
        }
        wanted.retain(|table| !contents.hidden.contains(table));

        // What was asked for by name but isn't there is left out, unless
        // nobody has looked yet.
        let is_loaded = |name: &str| catalog.schema(name).is_none_or(|s| s.loaded);
        let is_there =
            |table: &ObjectName| catalog.relation(table).is_some() || !is_loaded(&table.schema);
        wanted.retain(is_there);
        let mut shown: BTreeMap<ObjectName, bool> =
            wanted.iter().map(|table| (table.clone(), false)).collect();
        if contents.schema.is_some() {
            let relations = wanted.iter().filter_map(|table| catalog.relation(table));
            for key in relations.flat_map(|relation| &relation.foreign_keys) {
                if !contents.hidden.contains(&key.references) && is_there(&key.references) {
                    shown.entry(key.references.clone()).or_insert(true);
                }
            }
        }

        let places: HashMap<&ObjectName, usize> = shown
            .keys()
            .enumerate()
            .map(|(ix, name)| (name, ix))
            .collect();
        let mut tables: Vec<Table> = Vec::with_capacity(shown.len());
        let mut links = Vec::new();
        for (from, (name, is_outside)) in shown.iter().enumerate() {
            let Some(relation) = catalog.relation(name) else {
                tables.push(Table {
                    name: name.clone(),
                    is_outside: *is_outside,
                    ..Table::default()
                });
                continue;
            };
            let primary = relation.primary_key().map(|key| &key.columns);
            let columns = relation.columns.iter().map(|column| TableColumn {
                name: column.name.clone(),
                type_name: short_type(&column.type_name),
                nullable: column.nullable,
                is_primary: primary.is_some_and(|key| key.contains(&column.name)),
                ..TableColumn::default()
            });
            tables.push(Table {
                id: relation.id,
                name: name.clone(),
                kind: relation.kind,
                comment: relation.comment.clone(),
                columns: columns.collect(),
                is_outside: *is_outside,
            });
            for key in &relation.foreign_keys {
                let Some(to) = places.get(&key.references) else {
                    continue;
                };
                let nullable = |name: &String| relation.column(name).is_some_and(|c| c.nullable);
                links.push(Link {
                    from,
                    to: *to,
                    name: key.name.clone(),
                    columns: key.columns.clone(),
                    referenced_columns: key.referenced_columns.clone(),
                    is_many: !is_unique(relation, &key.columns),
                    is_optional: key.columns.iter().any(nullable) || key.is_virtual,
                    is_virtual: key.is_virtual,
                });
            }
        }
        for link in &links {
            for column in &mut tables[link.from].columns {
                if link.columns.contains(&column.name) {
                    (column.is_linked, column.is_reference) = (true, true);
                }
            }
            for column in &mut tables[link.to].columns {
                column.is_linked |= link.referenced_columns.contains(&column.name);
            }
        }
        Self { tables, links }
    }

    pub fn place_of(&self, name: &ObjectName) -> Option<usize> {
        self.tables.binary_search_by(|t| t.name.cmp(name)).ok()
    }

    /// The tables that have another name now, of those that have a place.
    pub(super) fn renamed(&self, now: &Self, spots: &Spots) -> Vec<(ObjectName, ObjectName)> {
        let gone = self
            .tables
            .iter()
            .filter(|table| now.place_of(&table.name).is_none() && spots.contains_key(&table.name));
        let new = now.tables.iter().filter(|table| {
            self.place_of(&table.name).is_none() && !spots.contains_key(&table.name)
        });
        let new: Vec<&Table> = new.collect();
        let mut taken = BTreeSet::new();
        let mut renamed = Vec::new();
        for table in gone {
            let is_same = |other: &&&Table| match table.id {
                // The database doesn't number its tables.
                0 => !table.columns.is_empty() && other.columns == table.columns,
                id => other.id == id,
            };
            let mut same = new.iter().filter(is_same);
            if let (Some(found), None) = (same.next(), same.next())
                && taken.insert(&found.name)
            {
                renamed.push((table.name.clone(), found.name.clone()));
            }
        }
        renamed
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::catalog::{Column, Constraint, ForeignKey, Schema};

    /// `orders: id, customer_id > customers` in the schema `s`.
    pub fn catalog(tables: &[(&str, &[&str])]) -> Catalog {
        let mut relations: Vec<Relation> = tables
            .iter()
            .enumerate()
            .map(|(ix, (name, columns))| {
                let mut relation = Relation {
                    id: ix as u32 + 1,
                    name: (*name).to_owned(),
                    constraints: vec![Constraint {
                        kind: ConstraintKind::PrimaryKey,
                        columns: vec!["id".into()],
                        ..Constraint::default()
                    }],
                    ..Relation::default()
                };
                for column in *columns {
                    let (column, to) = column.split_once(" > ").unwrap_or((column, ""));
                    let (column, nullable) = match column.strip_suffix('?') {
                        Some(column) => (column, true),
                        None => (column, false),
                    };
                    relation.columns.push(Column {
                        name: column.into(),
                        type_name: "bigint".into(),
                        nullable,
                        ..Column::default()
                    });
                    if !to.is_empty() {
                        relation.foreign_keys.push(ForeignKey {
                            name: format!("{name}_{column}"),
                            columns: vec![column.into()],
                            references: ObjectName::new("s", to),
                            referenced_columns: vec!["id".into()],
                            ..ForeignKey::default()
                        });
                    }
                }
                relation
            })
            .collect();
        relations.sort_by(|a, b| a.name.cmp(&b.name));
        let schema = Schema {
            name: "s".into(),
            loaded: true,
            relations,
            ..Schema::default()
        };
        Catalog {
            schemas: vec![schema.into()],
            server: None,
        }
    }

    fn shop() -> Catalog {
        catalog(&[
            ("customers", &["id"]),
            ("orders", &["id", "customer_id > customers"]),
            (
                "items",
                &["id", "order_id > orders", "product_id? > products"],
            ),
            ("products", &["id"]),
            ("details", &["id > products"]),
            ("logs", &["id"]),
        ])
    }

    fn names(graph: &Graph) -> Vec<&str> {
        graph.tables.iter().map(|t| t.name.name.as_str()).collect()
    }

    #[test]
    fn relations_say_how_many() {
        let graph = Graph::read(&shop(), &Contents::schema("s"));
        assert_eq!(graph.tables.len(), 6);
        let link = |name: &str| graph.links.iter().find(|link| link.name == name).unwrap();
        let customer = link("orders_customer_id");
        assert!(customer.is_many && !customer.is_optional);
        assert_eq!(graph.tables[customer.to].name.name, "customers");
        assert!(link("items_product_id").is_optional);
        assert!(!link("details_id").is_many);
    }

    #[test]
    fn shows_what_was_asked_for() {
        let of = |name: &str| ObjectName::new("s", name);
        let mut contents = Contents::around(of("orders"));
        let read = |contents: &Contents| Graph::read(&shop(), contents);
        assert_eq!(names(&read(&contents)), ["customers", "items", "orders"]);
        contents.around = Some((of("orders"), 2));
        assert_eq!(read(&contents).tables.len(), 4);
        contents.hide(of("items"));
        contents.add(of("logs"));
        assert_eq!(
            names(&read(&contents)),
            ["customers", "logs", "orders", "products"]
        );
        let some = Contents::tables([of("items"), of("orders"), of("gone")]);
        let some = read(&some);
        assert_eq!(
            (names(&some), some.links.len()),
            (vec!["items", "orders"], 1)
        );
    }

    #[test]
    fn a_new_name_keeps_the_place() {
        let of = |name: &str| ObjectName::new("s", name);
        let before = Graph::read(&shop(), &Contents::schema("s"));
        let mut catalog = shop();
        let mut schema = (*catalog.schemas[0]).clone();
        schema.relations[0].name = "clients".into();
        catalog.schemas[0] = schema.into();
        let after = Graph::read(&catalog, &Contents::schema("s"));
        let spots = Spots::from([(of("customers"), super::super::Point::new(7., 8.))]);
        let renamed = (of("customers"), of("clients"));
        assert_eq!(before.renamed(&after, &spots), [renamed]);
        let mut contents = Contents::tables([of("customers"), of("orders")]);
        contents.carry_over(&before, &catalog);
        assert_eq!(contents, Contents::tables([of("clients"), of("orders")]));
    }
}
