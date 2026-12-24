use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::TableDetails;
use super::{Filter, Grouping};
use crate::{
    Dialect, TypeCategory,
    catalog::{Column, ObjectName},
};

/// What a query has to know about a column of a table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    pub type_name: String,
    pub category: TypeCategory,
}

impl From<&Column> for TableColumn {
    fn from(column: &Column) -> Self {
        Self {
            name: column.name.clone(),
            type_name: column.type_name.clone(),
            category: column.category,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub column: String,
    #[serde(default)]
    pub descending: bool,
}

/// Rows of one table, for looking at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableQuery {
    pub table: ObjectName,
    pub columns: Vec<TableColumn>,
    pub filter: Filter,
    /// The first counts most.
    pub sort: Vec<Sort>,
    /// Also select what [`Dialect::row_address`] names, after the columns.
    pub with_address: bool,
    /// Only show the start of values longer than so many bytes. One more
    /// column at the very end then has a `1` for each column that was cut in
    /// this row and a `0` for the others.
    pub cut_after: Option<usize>,
    /// The index that has the rows in the order of `sort`, for servers that
    /// would rather sort them all. See [`TableDetails::index_for`].
    pub index: Option<String>,
}

impl TableQuery {
    fn from(&self, dialect: &dyn Dialect) -> String {
        dialect.qualified_name(&self.table.schema, &self.table.name)
    }

    fn tail(&self, dialect: &dyn Dialect) -> Result<String, String> {
        let mut sql = format!("from {}", self.from(dialect));
        if let Some(filter) = self.filter.where_sql(&self.columns, dialect)? {
            sql.push_str(&format!("\nwhere {filter}"));
        }
        Ok(sql)
    }

    /// The expressions after `select`.
    pub fn expressions(&self, dialect: &dyn Dialect) -> Vec<String> {
        let mut cut = Vec::new();
        let mut expressions: Vec<_> = self
            .columns
            .iter()
            .map(|column| {
                let name = dialect.quote_identifier(&column.name);
                let short = self.cut_after.and_then(|limit| {
                    dialect.shortened(&name, &column.type_name, column.category, limit)
                });
                match short {
                    Some(short) => {
                        cut.push(format!("case when {} then '1' else '0' end", short.is_cut));
                        format!("{} as {name}", short.value)
                    }
                    None => {
                        cut.push("'0'".into());
                        name
                    }
                }
            })
            .collect();
        if self.with_address {
            let address = dialect.row_address().iter();
            expressions.extend(address.map(|column| (*column).to_owned()));
        }
        if self.cut_after.is_some() {
            // Runs of columns that are never cut need no expression each.
            let mut parts: Vec<String> = Vec::new();
            for part in cut {
                match parts.last_mut() {
                    Some(last)
                        if part == "'0'" && last.ends_with("0'") && last.starts_with('\'') =>
                    {
                        last.insert(1, '0');
                    }
                    _ => parts.push(part),
                }
            }
            let flags = match parts.is_empty() {
                true => "''".into(),
                false => format!("concat({})", parts.join(", ")),
            };
            expressions.push(flags);
        }
        expressions
    }

    /// Every row. The error says what is wrong with the filter.
    pub fn select(&self, dialect: &dyn Dialect) -> Result<String, String> {
        let columns = self.expressions(dialect).join(", ");
        let mut sql = format!("select {columns}\n{}", self.tail(dialect)?);
        // With a filter it could mean to go through the whole index.
        let index = self.index.as_ref().filter(|_| self.filter.is_empty());
        if !self.sort.is_empty()
            && let Some(hint) = index.and_then(|index| dialect.sorted_by_index(index))
        {
            sql.push_str(&hint);
        }
        if !self.sort.is_empty() {
            let sort = self.sort.iter().map(|sort| {
                let name = dialect.quote_identifier(&sort.column);
                match sort.descending {
                    true => format!("{name} desc"),
                    false => name,
                }
            });
            sql.push_str(&format!(
                "\norder by {}",
                sort.collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(sql)
    }

    pub fn count(&self, dialect: &dyn Dialect) -> Result<String, String> {
        Ok(format!("select count(*)\n{}", self.tail(dialect)?))
    }

    /// One row for each group, the largest first.
    pub fn group(&self, grouping: &Grouping, dialect: &dyn Dialect) -> Result<String, String> {
        let by: Vec<_> = grouping
            .by
            .iter()
            .map(|name| dialect.quote_identifier(name))
            .collect();
        let mut columns = by.clone();
        columns.push(format!("count(*) as {}", dialect.quote_identifier("count")));
        for aggregate in &grouping.aggregates {
            let alias = dialect.quote_identifier(&aggregate.title());
            columns.push(format!(
                "{} as {alias}",
                aggregate.sql(&self.columns, dialect)
            ));
        }
        let mut sql = format!("select {}\n{}", columns.join(", "), self.tail(dialect)?);
        if !by.is_empty() {
            let places = (1..=by.len()).map(|place| place.to_string());
            let places = places.collect::<Vec<_>>().join(", ");
            sql.push_str(&format!("\ngroup by {places}"));
            sql.push_str(&format!("\norder by {} desc, {places}", by.len() + 1));
        }
        Ok(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        data::{Aggregate, Condition, Function, Operator},
        postgres::PostgresDialect,
    };

    fn query() -> TableQuery {
        let column = |name: &str, type_name: &str| TableColumn {
            name: name.into(),
            type_name: type_name.into(),
            category: PostgresDialect.type_category(type_name),
        };
        TableQuery {
            table: ObjectName::new("S", "order"),
            columns: vec![
                column("id", "integer"),
                column("n", "integer"),
                column("Note", "text"),
            ],
            ..TableQuery::default()
        }
    }

    #[test]
    fn selects() {
        let mut query = query();
        assert_eq!(
            query.select(&PostgresDialect).unwrap(),
            "select \"id\", \"n\", \"Note\"\nfrom \"S\".\"order\""
        );
        query.filter.conditions = vec![Condition::new("id", Operator::Less, "5")];
        query.sort = vec![
            Sort {
                column: "Note".into(),
                descending: true,
            },
            Sort {
                column: "id".into(),
                descending: false,
            },
        ];
        query.with_address = true;
        assert_eq!(
            query.select(&PostgresDialect).unwrap(),
            "select \"id\", \"n\", \"Note\", tableoid, ctid\nfrom \"S\".\"order\"\n\
             where \"id\" < 5\norder by \"Note\" desc, \"id\""
        );
        assert_eq!(
            query.count(&PostgresDialect).unwrap(),
            "select count(*)\nfrom \"S\".\"order\"\nwhere \"id\" < 5"
        );
    }

    #[test]
    fn long_values_are_cut_and_marked() {
        let mut query = query();
        query.cut_after = Some(100);
        let expressions = query.expressions(&PostgresDialect);
        assert_eq!(expressions.len(), 4);
        assert_eq!(expressions[0], "\"id\"");
        assert!(expressions[2].starts_with("case when") && expressions[2].ends_with("\"Note\""));
        assert!(expressions[3].starts_with("concat('00', case when"));
    }

    #[test]
    fn groups() {
        let grouping = Grouping {
            by: vec!["Note".into()],
            aggregates: vec![Aggregate {
                function: Function::Sum,
                column: "n".into(),
            }],
        };
        assert_eq!(
            query().group(&grouping, &PostgresDialect).unwrap(),
            "select \"Note\", count(*) as \"count\", sum(\"n\") as \"sum of n\"\n\
             from \"S\".\"order\"\ngroup by 1\norder by 2 desc, 1"
        );
    }
}
