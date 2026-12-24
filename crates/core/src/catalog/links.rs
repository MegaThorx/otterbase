//! Relations that a database doesn't know about.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{Catalog, ConstraintKind, ForeignKey, ObjectName, Relation, RelationKind};
use crate::{Dialect, TypeCategory, data::Reference, data::TableDetails};

/// What stands where a real foreign key has its name.
const NAME: &str = "Virtual key";

/// A foreign key that only Otterbase knows. The database never hears of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct VirtualKey {
    pub table: ObjectName,
    pub columns: Vec<String>,
    pub references: ObjectName,
    /// In the order of `columns`.
    pub referenced_columns: Vec<String>,
}

impl VirtualKey {
    pub fn foreign_key(&self) -> ForeignKey {
        ForeignKey {
            name: NAME.into(),
            columns: self.columns.clone(),
            references: self.references.clone(),
            referenced_columns: self.referenced_columns.clone(),
            is_virtual: true,
            ..ForeignKey::default()
        }
    }

    /// The key as the database has it, if somebody created it meanwhile.
    fn is_real(&self, table: &Relation) -> bool {
        let mut keys = table.foreign_keys.iter().filter(|key| !key.is_virtual);
        keys.any(|key| {
            key.references == self.references
                && key.columns == self.columns
                && key.referenced_columns == self.referenced_columns
        })
    }

    /// Whether the tables and columns that it needs are there. `None` if
    /// nobody has looked yet.
    pub fn fits(&self, catalog: &Catalog) -> Option<bool> {
        let has = |table: &ObjectName, columns: &[String]| {
            let schema = catalog.schema(&table.schema);
            if schema.is_some_and(|schema| !schema.loaded) {
                return None;
            }
            let relation = catalog.relation(table);
            let has = |relation: &Relation| columns.iter().all(|c| relation.column(c).is_some());
            Some(relation.is_some_and(has))
        };
        let here = has(&self.table, &self.columns);
        let there = has(&self.references, &self.referenced_columns);
        match (here, there) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        }
    }

    /// How many rows refer to one that isn't there.
    pub fn check_sql(&self, dialect: &dyn Dialect) -> String {
        let table = |name: &ObjectName| dialect.qualified_name(&name.schema, &name.name);
        let here: Vec<String> = self
            .columns
            .iter()
            .map(|c| format!("a.{}", dialect.quote_identifier(c)))
            .collect();
        let there = self.referenced_columns.iter().zip(&here);
        let pairs = there.map(|(c, here)| format!("b.{} = {here}", dialect.quote_identifier(c)));
        let given = here.iter().map(|column| format!("{column} IS NOT NULL"));
        format!(
            "SELECT count(*) FROM {} AS a WHERE {} AND NOT EXISTS (SELECT 1 FROM {} AS b WHERE {})",
            table(&self.table),
            given.collect::<Vec<_>>().join(" AND "),
            table(&self.references),
            pairs.collect::<Vec<_>>().join(" AND "),
        )
    }
}

impl Catalog {
    /// The catalog with these keys among the real ones. It is for looking at:
    /// never write DDL from it, and never keep it in place of the real one.
    pub fn with_virtual_keys(&self, keys: &[VirtualKey]) -> Self {
        let mut catalog = self.clone();
        for schema in &mut catalog.schemas {
            let own = keys.iter().filter(|key| key.table.schema == schema.name);
            let own: Vec<&VirtualKey> = own.collect();
            if own.is_empty() || !schema.loaded {
                continue;
            }
            let mut changed = (**schema).clone();
            for key in own {
                let mut relations = changed.relations.iter_mut();
                let table = relations.find(|relation| relation.name == key.table.name);
                if let Some(table) = table
                    && key
                        .columns
                        .iter()
                        .all(|column| table.column(column).is_some())
                    && !key.is_real(table)
                {
                    table.foreign_keys.push(key.foreign_key());
                }
            }
            *schema = changed.into();
        }
        catalog
    }
}

impl TableDetails {
    /// Adds the keys that go from or to this table.
    pub fn add_virtual_keys(&mut self, keys: &[VirtualKey]) {
        let relation = &self.relation;
        let has = |columns: &[String]| columns.iter().all(|c| relation.column(c).is_some());
        let from = keys
            .iter()
            .filter(|key| key.table == self.name && has(&key.columns) && !key.is_real(relation));
        let from: Vec<ForeignKey> = from.map(VirtualKey::foreign_key).collect();
        let to = keys.iter().filter(|key| {
            let is_real = self.referenced_by.iter().any(|reference| {
                reference.table == key.table
                    && reference.key.columns == key.columns
                    && reference.key.referenced_columns == key.referenced_columns
            });
            key.references == self.name && has(&key.referenced_columns) && !is_real
        });
        let to: Vec<Reference> = to
            .map(|key| Reference {
                table: key.table.clone(),
                key: key.foreign_key(),
            })
            .collect();
        self.relation.foreign_keys.extend(from);
        self.referenced_by.extend(to);
    }

    pub fn remove_virtual_keys(&mut self) {
        self.relation.foreign_keys.retain(|key| !key.is_virtual);
        self.referenced_by
            .retain(|reference| !reference.key.is_virtual);
    }
}

/// A relation that the names suggest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub key: VirtualKey,
    /// The names leave little doubt.
    pub is_likely: bool,
}

/// Looks for columns that seem to refer to another table by their name and
/// type, and aren't part of a foreign key. The sure ones come first. With a
/// schema, only its tables are looked at.
pub fn propose_keys(catalog: &Catalog, keys: &[VirtualKey], schema: Option<&str>) -> Vec<Proposal> {
    let targets = Targets::new(catalog);
    let mut found = Vec::new();
    for own in catalog.schemas.iter().filter(|own| !own.system) {
        if schema.is_some_and(|name| name != own.name) {
            continue;
        }
        for table in own.relations.iter().filter(|r| is_table(r)) {
            let name = ObjectName::new(own.name.clone(), table.name.clone());
            let known = table.foreign_keys.iter().flat_map(|key| &key.columns);
            let added = keys
                .iter()
                .filter(|key| key.table == name)
                .flat_map(|key| &key.columns);
            let taken: HashSet<&String> = known.chain(added).collect();
            for column in table.columns.iter().filter(|c| !taken.contains(&c.name)) {
                let target = targets.find(&name, table, &column.name, |target| {
                    is_same_kind(
                        (column.category, &column.type_name),
                        (target.category, target.type_name),
                    )
                });
                if let Some((target, is_likely)) = target {
                    let key = VirtualKey {
                        table: name.clone(),
                        columns: vec![column.name.clone()],
                        references: target.table.clone(),
                        referenced_columns: vec![target.column.to_owned()],
                    };
                    found.push(Proposal { key, is_likely });
                }
            }
        }
    }
    found.sort_by(|a, b| {
        b.is_likely
            .cmp(&a.is_likely)
            .then_with(|| a.key.cmp(&b.key))
    });
    found
}

fn is_table(relation: &Relation) -> bool {
    let is_table = matches!(
        relation.kind,
        RelationKind::Table | RelationKind::PartitionedTable | RelationKind::ForeignTable
    );
    is_table && relation.partition_of.is_none() && relation.extension.is_none()
}

fn is_same_kind(a: (TypeCategory, &str), b: (TypeCategory, &str)) -> bool {
    // `numeric(10,2)` never counts anything.
    let is_fraction = |name: &str| {
        let name = name.to_lowercase();
        ["float", "double", "real"]
            .iter()
            .any(|word| name.starts_with(word))
            || name.contains(',')
    };
    match a.0 {
        TypeCategory::Other => a.1 == b.1,
        TypeCategory::Number => b.0 == a.0 && !is_fraction(a.1) && !is_fraction(b.1),
        TypeCategory::Text | TypeCategory::Uuid | TypeCategory::Binary => a.0 == b.0,
        _ => false,
    }
}

struct Target<'a> {
    table: ObjectName,
    column: &'a str,
    type_name: &'a str,
    category: TypeCategory,
}

/// The tables that can be referred to, by the names a column would have.
struct Targets<'a> {
    all: Vec<Target<'a>>,
    /// `customer_id` for the key `id` of `customers`, and `customer_id` for a
    /// key with this very name.
    by_column: HashMap<String, Vec<usize>>,
    /// `customer` for `customers`.
    by_table: HashMap<String, Vec<usize>>,
}

impl<'a> Targets<'a> {
    fn new(catalog: &'a Catalog) -> Self {
        let mut targets = Self {
            all: Vec::new(),
            by_column: HashMap::new(),
            by_table: HashMap::new(),
        };
        for schema in catalog.schemas.iter().filter(|schema| !schema.system) {
            for table in schema.relations.iter().filter(|r| is_table(r)) {
                let Some(column) = key_column(table) else {
                    continue;
                };
                let ix = targets.all.len();
                targets.all.push(Target {
                    table: ObjectName::new(schema.name.clone(), table.name.clone()),
                    column: &column.name,
                    type_name: &column.type_name,
                    category: column.category,
                });
                let key = snake(&column.name);
                for name in names_of(&table.name) {
                    // A key such as `customer_id` says it all by itself.
                    let whole = match key.starts_with(&format!("{name}_")) {
                        true => key.clone(),
                        false => format!("{name}_{key}"),
                    };
                    for (map, name) in [
                        (&mut targets.by_column, whole),
                        (&mut targets.by_table, name),
                    ] {
                        let list = map.entry(name).or_default();
                        if !list.contains(&ix) {
                            list.push(ix);
                        }
                    }
                }
            }
        }
        targets
    }

    /// The table that a column seems to refer to, and whether that is likely.
    fn find(
        &self,
        from: &ObjectName,
        table: &Relation,
        column: &str,
        fits: impl Fn(&Target<'_>) -> bool,
    ) -> Option<(&Target<'a>, bool)> {
        let name = snake(column);
        let is_own_key = key_column(table).is_some_and(|key| key.name == column);
        let pick = |list: Option<&Vec<usize>>| {
            let targets = list.into_iter().flatten().map(|ix| &self.all[*ix]);
            let targets = targets.filter(|target| {
                let is_itself = target.table == *from;
                fits(target) && !(is_itself && target.column == column)
            });
            // Rather one of the same schema, and one with the shorter name.
            targets.min_by_key(|t| (t.table.schema != from.schema, t.table.name.len(), &t.table))
        };
        // `customer_id`
        if let Some(target) = pick(self.by_column.get(&name)) {
            // The own key only refers to something if that isn't this table.
            return (target.table != *from).then_some((target, true));
        }
        if is_own_key {
            return None;
        }
        // `billing_customer_id`, but only if it ends like a key.
        let mut rest = name.as_str();
        while let Some((_, shorter)) = rest.split_once('_') {
            rest = shorter;
            if rest.contains('_')
                && let Some(target) = pick(self.by_column.get(rest))
            {
                return Some((target, false));
            }
        }
        // `parent_id`
        if let Some(word) = name.strip_suffix("_id")
            && matches!(word, "parent" | "parent_node" | "reply_to")
        {
            let own = self.all.iter().find(|target| target.table == *from);
            return own
                .filter(|target| fits(target))
                .map(|target| (target, false));
        }
        // `customer`, for numbers and the like. A text would rather be a name.
        if let Some(target) = pick(self.by_table.get(&name)) {
            let is_text = target.category == TypeCategory::Text;
            return (!is_text && target.table != *from).then_some((target, false));
        }
        // `sku`, if this is the key of one other table only.
        if COMMON.contains(&name.as_str()) {
            return None;
        }
        let mut same = self.all.iter().filter(|target| {
            target.table != *from && target.column.eq_ignore_ascii_case(column) && fits(target)
        });
        let target = same.next()?;
        same.next().is_none().then_some((target, false))
    }
}

/// Names of keys that say nothing about their table.
const COMMON: [&str; 14] = [
    "id", "key", "code", "name", "number", "no", "nr", "uuid", "guid", "type", "title", "position",
    "version", "date",
];

/// The only column of the primary key.
fn key_column(table: &Relation) -> Option<&super::Column> {
    let key = table.primary_key().or_else(|| {
        let mut keys = table.constraints.iter();
        keys.find(|key| key.kind == ConstraintKind::Unique && key.columns.len() == 1)
    })?;
    match key.columns.as_slice() {
        [column] => table.column(column),
        _ => None,
    }
}

/// `customerId` and `Customer_ID` as `customer_id`.
fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut before: Option<char> = None;
    let mut letters = name.chars().peekable();
    while let Some(letter) = letters.next() {
        let is_start = letter.is_uppercase()
            && before.is_some_and(|before| {
                before.is_lowercase()
                    || before.is_ascii_digit()
                    || (before.is_uppercase()
                        && letters.peek().is_some_and(|next| next.is_lowercase()))
            });
        if is_start {
            out.push('_');
        }
        match letter {
            ' ' | '-' => out.push('_'),
            letter => out.extend(letter.to_lowercase()),
        }
        before = Some(letter);
    }
    out
}

/// What a table can be called in the name of a column: `customer` for
/// `customers`, `shop_customers`, or `tbl_customer`.
fn names_of(table: &str) -> Vec<String> {
    let name = snake(table);
    let mut names = Vec::new();
    let mut rest = name.trim_matches('_');
    loop {
        names.push(rest.to_owned());
        names.extend(singular(rest));
        // Only the first word can be one that all tables have.
        match rest.split_once('_') {
            Some((first, last)) if names.len() <= 2 && is_prefix(first) => rest = last,
            _ => break,
        }
    }
    names
}

fn is_prefix(word: &str) -> bool {
    matches!(
        word,
        "tbl" | "tb" | "t" | "app" | "dim" | "fact" | "core" | "auth" | "wp"
    )
}

fn singular(word: &str) -> Option<String> {
    for (many, one) in [
        ("ies", "y"),
        ("sses", "ss"),
        ("ches", "ch"),
        ("shes", "sh"),
        ("xes", "x"),
        ("uses", "us"),
        ("people", "person"),
        ("children", "child"),
    ] {
        if let Some(start) = word.strip_suffix(many) {
            return Some(format!("{start}{one}"));
        }
    }
    let one = word.strip_suffix('s')?;
    (!one.ends_with('s') && !one.is_empty()).then(|| one.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::{Column, Constraint, Schema},
        driver,
    };

    fn relation(name: &str, key: &str, columns: &[(&str, &str)]) -> Relation {
        let key_column = (key, "bigint");
        let all = std::iter::once(&key_column).chain(columns);
        Relation {
            name: name.into(),
            columns: all
                .map(|(name, type_name)| Column {
                    name: (*name).into(),
                    type_name: (*type_name).into(),
                    category: match *type_name {
                        "text" => TypeCategory::Text,
                        _ => TypeCategory::Number,
                    },
                    ..Column::default()
                })
                .collect(),
            constraints: vec![Constraint {
                kind: ConstraintKind::PrimaryKey,
                columns: vec![key.into()],
                ..Constraint::default()
            }],
            ..Relation::default()
        }
    }

    fn catalog(mut relations: Vec<Relation>) -> Catalog {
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

    fn key(table: &str, column: &str, references: &str) -> VirtualKey {
        VirtualKey {
            table: ObjectName::new("s", table),
            columns: vec![column.into()],
            references: ObjectName::new("s", references),
            referenced_columns: vec!["id".into()],
        }
    }

    fn proposed(catalog: &Catalog, keys: &[VirtualKey]) -> Vec<String> {
        let found = propose_keys(catalog, keys, None);
        let text = |p: &Proposal| {
            let mark = if p.is_likely { "" } else { "?" };
            let key = &p.key;
            format!(
                "{}.{} > {}.{}{mark}",
                key.table.name, key.columns[0], key.references.name, key.referenced_columns[0]
            )
        };
        found.iter().map(text).collect()
    }

    #[test]
    fn finds_what_the_names_say() {
        let catalog = catalog(vec![
            relation(
                "customers",
                "id",
                &[("parent_id", "bigint"), ("name", "text")],
            ),
            relation("Categories", "id", &[]),
            relation("tbl_address", "id", &[]),
            relation(
                "orders",
                "id",
                &[
                    ("customer_id", "bigint"),
                    ("categoryId", "integer"),
                    ("billing_address_id", "bigint"),
                    ("customer", "text"),
                    ("amount", "numeric(10,2)"),
                ],
            ),
            relation("tills", "till_no", &[]),
            relation(
                "receipts",
                "id",
                &[("till_no", "integer"), ("order_id", "text")],
            ),
        ]);
        assert_eq!(
            proposed(&catalog, &[]),
            [
                "orders.categoryId > Categories.id",
                "orders.customer_id > customers.id",
                "receipts.till_no > tills.till_no",
                "customers.parent_id > customers.id?",
                "orders.billing_address_id > tbl_address.id?",
            ]
        );
        // What is there already isn't proposed.
        let rest = proposed(&catalog, &[key("orders", "customer_id", "customers")]);
        assert_eq!(rest.len(), 4);
    }

    #[test]
    fn a_key_with_a_name_of_its_own() {
        let catalog = catalog(vec![
            relation("customer", "customer_id", &[]),
            relation("payment", "payment_id", &[("customer_id", "bigint")]),
            relation("profile", "customer_id", &[]),
        ]);
        assert_eq!(
            proposed(&catalog, &[]),
            [
                "payment.customer_id > customer.customer_id",
                "profile.customer_id > customer.customer_id",
            ]
        );
    }

    #[test]
    fn a_name_that_only_one_key_has() {
        let texts = [("sku", "text"), ("code", "text")];
        let mut all = vec![
            relation("items", "id", &texts),
            relation("products", "sku", &[]),
            relation("colors", "code", &[]),
        ];
        all[1].columns[0].category = TypeCategory::Text;
        all[2].columns[0].category = TypeCategory::Text;
        assert_eq!(
            proposed(&catalog(all.clone()), &[]),
            ["items.sku > products.sku?"]
        );
        // Now it could be either.
        let mut other = all[1].clone();
        other.name = "stock".into();
        all.push(other);
        assert!(!proposed(&catalog(all), &[]).contains(&"items.sku > products.sku?".into()));
    }

    #[test]
    fn stand_among_the_real_ones() {
        let real = catalog(vec![
            relation("customers", "id", &[]),
            relation("orders", "id", &[("customer_id", "bigint")]),
        ]);
        let keys = [
            key("orders", "customer_id", "customers"),
            key("orders", "gone", "customers"),
        ];
        assert_eq!(
            (keys[0].fits(&real), keys[1].fits(&real)),
            (Some(true), Some(false))
        );
        let linked = real.with_virtual_keys(&keys);
        let orders = ObjectName::new("s", "orders");
        let added = &linked.relation(&orders).unwrap().foreign_keys;
        assert_eq!(added.len(), 1);
        assert!(added[0].is_virtual);
        assert!(real.relation(&orders).unwrap().foreign_keys.is_empty());
        // Adding them twice changes nothing.
        let mut created = added[0].clone();
        created.is_virtual = false;
        let mut schema = (*real.schemas[0]).clone();
        schema.relations[1].foreign_keys.push(created);
        let created = Catalog {
            schemas: vec![schema.into()],
            server: None,
        };
        assert_eq!(created.with_virtual_keys(&keys), created);

        let mut details = TableDetails {
            name: ObjectName::new("s", "customers"),
            relation: real
                .relation(&ObjectName::new("s", "customers"))
                .unwrap()
                .clone(),
            ..TableDetails::default()
        };
        details.add_virtual_keys(&keys[..1]);
        assert_eq!(details.referenced_by[0].table, orders);
        details.remove_virtual_keys();
        assert!(details.referenced_by.is_empty());
    }

    #[test]
    fn names_are_quoted_when_checking() {
        let key = key("My orders", "customer id", "customers");
        let sql = |driver: &str| key.check_sql(driver::by_id(driver).unwrap().dialect());
        assert_eq!(
            sql("postgres"),
            "SELECT count(*) FROM \"s\".\"My orders\" AS a WHERE a.\"customer id\" IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM \"s\".\"customers\" AS b WHERE b.\"id\" = \
             a.\"customer id\")"
        );
        assert!(sql("mysql").contains("b.`id` = a.`customer id`"));
    }
}
