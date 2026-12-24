//! Models as text that is good to read, and to compare line by line: one line
//! for each column, key, and place, always in the same order, and nothing that
//! goes without saying.

use std::fmt::Write as _;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use super::{Model, empty_schema, put};
use crate::{
    catalog::*,
    ddl::{DdlWriter, Part, Renames},
};

const FORMAT: &str = "otterbase-model";
/// Older versions of Otterbase can't read files with a higher number.
const VERSION: u64 = 1;

/// What comes first in a line. The rest follows by name.
const ORDER: [&str; 26] = [
    "format",
    "version",
    "driver",
    "schemas",
    "renames",
    "diagram",
    "schema",
    "table",
    "name",
    "type",
    "kind",
    "comment",
    "columns",
    "keys",
    "constraints",
    "references",
    "referenced_columns",
    "foreign_keys",
    "indexes",
    "policies",
    "types",
    "sequences",
    "tables",
    "detail",
    "spots",
    "colors",
];

/// What has a line for each of its entries.
const LINES: [&str; 14] = [
    "columns",
    "constraints",
    "foreign_keys",
    "indexes",
    "policies",
    "types",
    "sequences",
    "schemas",
    "tables",
    "objects",
    "labels",
    "spots",
    "colors",
    "places",
];

impl Model {
    /// The text of its file. The same model always gives the same text.
    pub fn to_text(&self) -> String {
        let ddl = self.ddl();
        let schemas = self.catalog.schemas.iter().map(|schema| {
            let mut out = Map::new();
            out.insert("name".into(), json!(schema.name));
            if let Some(comment) = &schema.comment {
                out.insert("comment".into(), json!(comment));
            }
            if let Some(collation) = &schema.collation {
                out.insert("collation".into(), json!(collation));
            }
            let mut list = |name: &str, all: Vec<Value>| {
                if !all.is_empty() {
                    out.insert(name.into(), Value::Array(all));
                }
            };
            list("types", lean_all(&schema.types, &DataType::default()));
            list(
                "sequences",
                lean_all(&schema.sequences, &Sequence::default()),
            );
            let tables = schema.relations.iter().map(|table| {
                let name = ObjectName::new(schema.name.clone(), table.name.clone());
                write_table(ddl, &name, table)
            });
            list("tables", tables.collect());
            Value::Object(out)
        });
        let mut out = json!({
            "format": FORMAT,
            "version": VERSION,
            "driver": self.driver,
            "schemas": schemas.collect::<Vec<_>>(),
        });
        if !self.renames.is_empty() {
            out["renames"] = lean(&self.renames, &Renames::default());
        }
        // Where somebody looks is nothing to share.
        let mut look = self.look.clone();
        look.camera = None;
        out["diagram"] = json!(look);
        let mut text = String::new();
        write(&mut text, &out, 0, false);
        text.push('\n');
        text
    }

    /// Reads the text of a file. The error says what is wrong with it.
    pub fn from_text(text: &str) -> Result<Self, String> {
        let file: Value =
            serde_json::from_str(text).map_err(|error| format!("This isn't a model: {error}."))?;
        if file["format"] != FORMAT {
            return Err("This file holds no model.".into());
        }
        if file["version"]
            .as_u64()
            .is_none_or(|version| version > VERSION)
        {
            return Err("A newer version of Otterbase has written this model.".into());
        }
        let driver = file["driver"].as_str().unwrap_or_default();
        let mut model = Self {
            driver: driver.to_owned(),
            ..Self::default()
        };
        let Some(dialect) = model.dialect() else {
            return Err(format!(
                "The model is for “{driver}”, which isn't known here."
            ));
        };
        let ddl = dialect.ddl();
        for schema in list(&file, "schemas") {
            let name = schema["name"].as_str().unwrap_or_default();
            let mut own = Schema {
                comment: schema["comment"].as_str().map(str::to_owned),
                collation: schema["collation"].as_str().map(str::to_owned),
                types: read_all(schema, "types", &DataType::default())?,
                sequences: read_all(schema, "sequences", &Sequence::default())?,
                ..empty_schema(name)
            };
            for table in list(schema, "tables") {
                own.relations.push(read_table(ddl, name, table)?);
            }
            // Somebody may have edited it by hand, or merged it.
            own.relations.sort_by(|a, b| a.name.cmp(&b.name));
            own.types.sort_by(|a, b| a.name.cmp(&b.name));
            own.sequences.sort_by(|a, b| a.name.cmp(&b.name));
            if let Some(twice) = own
                .relations
                .windows(2)
                .find(|two| two[0].name == two[1].name)
            {
                return Err(format!("The table {} is there twice.", twice[0].name));
            }
            put(&mut model.catalog, own);
        }
        if let Some(renames) = file.get("renames") {
            model.renames = read(renames, &Renames::default(), "renames")?;
        }
        if let Some(look) = file.get("diagram") {
            // A diagram can always be arranged again.
            model.look = serde_json::from_value(look.clone()).unwrap_or_default();
        }
        Ok(model)
    }
}

fn list<'a>(value: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    value[name].as_array().into_iter().flatten()
}

fn usual_constraint() -> Constraint {
    Constraint {
        validated: true,
        ..Constraint::default()
    }
}

fn usual_key() -> ForeignKey {
    ForeignKey {
        validated: true,
        ..ForeignKey::default()
    }
}

fn usual_index(ddl: Option<&dyn DdlWriter>) -> Index {
    let method = ddl.and_then(|ddl| ddl.index_methods().first().copied());
    Index {
        valid: true,
        method: method.unwrap_or_default().to_owned(),
        ..Index::default()
    }
}

fn write_table(ddl: Option<&'static dyn DdlWriter>, name: &ObjectName, table: &Relation) -> Value {
    let defined = |part: Part| ddl.map(|ddl| ddl.define(part)).unwrap_or_default();
    let columns = table.columns.iter().map(|column| {
        let mut out = lean(column, &Column::default());
        if let Some(out) = out.as_object_mut()
            && let Some(type_name) = out.remove("type_name")
        {
            out.insert("type".into(), type_name);
        }
        out
    });
    // What follows from the rest isn't written, unless a server has its own
    // words for it.
    let without = |mut value: Value, is_usual: bool| {
        if let Some(value) = value.as_object_mut().filter(|_| is_usual) {
            value.remove("definition");
        }
        value
    };
    let constraints = table.constraints.iter().map(|one| {
        let is_usual = defined(Part::Constraint(one)) == one.definition
            && one.kind != ConstraintKind::Check
            && one.kind != ConstraintKind::Exclusion;
        let mut out = without(lean(one, &usual_constraint()), is_usual);
        out["kind"] = json!(one.kind);
        out
    });
    let keys = table.foreign_keys.iter().map(|one| {
        let is_usual = defined(Part::ForeignKey(one)) == one.definition;
        without(lean(one, &usual_key()), is_usual)
    });
    let indexes = table.indexes.iter().map(|one| {
        let is_usual = defined(Part::Index(name, one)) == one.definition;
        let mut out = without(lean(one, &usual_index(ddl)), is_usual);
        // Of plain columns, one of the two lists says it all.
        let columns = columns_of(ddl, &one.keys);
        if one.columns == columns
            && let Some(out) = out.as_object_mut()
        {
            out.remove("columns");
            let keys = one
                .keys
                .iter()
                .map(|key| match lean(key, &IndexKey::default()) {
                    Value::Object(all) if all.len() == 1 => json!(key.expression),
                    key => key,
                });
            out.insert("keys".into(), keys.collect());
        }
        out
    });
    let bare = Relation {
        columns: Vec::new(),
        constraints: Vec::new(),
        foreign_keys: Vec::new(),
        indexes: Vec::new(),
        policies: Vec::new(),
        ..table.clone()
    };
    let mut out = lean(&bare, &Relation::default());
    let mut list = |name: &str, all: Vec<Value>| {
        if !all.is_empty() {
            out[name] = Value::Array(all);
        }
    };
    list("columns", columns.collect());
    list("constraints", constraints.collect());
    list("foreign_keys", keys.collect());
    list("indexes", indexes.collect());
    list("policies", lean_all(&table.policies, &Policy::default()));
    out
}

/// The columns that an index is sorted by. An expression has none.
fn columns_of(ddl: Option<&'static dyn DdlWriter>, keys: &[IndexKey]) -> Vec<Option<String>> {
    let names = keys.iter().map(|key| ddl?.plain_name(&key.expression));
    names.collect()
}

fn read_table(
    ddl: Option<&'static dyn DdlWriter>,
    schema: &str,
    value: &Value,
) -> Result<Relation, String> {
    let mut rest = value.clone();
    for name in [
        "columns",
        "constraints",
        "foreign_keys",
        "indexes",
        "policies",
    ] {
        if let Some(rest) = rest.as_object_mut() {
            rest.remove(name);
        }
    }
    let mut table: Relation = read(&rest, &Relation::default(), "table")?;
    let name = ObjectName::new(schema, table.name.clone());
    let within = |error: String| format!("Table {}: {error}", name.name);
    for column in list(value, "columns") {
        let mut column = column.clone();
        if let Some(column) = column.as_object_mut()
            && let Some(type_name) = column.remove("type")
        {
            column.insert("type_name".into(), type_name);
        }
        let column = read(&column, &Column::default(), "column").map_err(within)?;
        table.columns.push(column);
    }
    table.constraints = read_all(value, "constraints", &usual_constraint()).map_err(within)?;
    table.foreign_keys = read_all(value, "foreign_keys", &usual_key()).map_err(within)?;
    table.policies = read_all(value, "policies", &Policy::default()).map_err(within)?;
    for index in list(value, "indexes") {
        let mut index = index.clone();
        let has_columns = index.get("columns").is_some();
        if let Some(keys) = index["keys"].as_array_mut() {
            for key in keys {
                if key.is_string() {
                    *key = json!({ "expression": key });
                }
            }
        }
        let mut index: Index = read(&index, &usual_index(ddl), "index").map_err(within)?;
        if !has_columns {
            index.columns = columns_of(ddl, &index.keys);
        }
        table.indexes.push(index);
    }
    if let Some(ddl) = ddl {
        for one in &mut table.constraints {
            if one.definition.is_empty() {
                one.definition = ddl.define(Part::Constraint(one));
            }
        }
        for one in &mut table.foreign_keys {
            if one.definition.is_empty() {
                one.definition = ddl.define(Part::ForeignKey(one));
            }
        }
        for one in &mut table.indexes {
            if one.definition.is_empty() {
                one.definition = ddl.define(Part::Index(&name, one));
            }
        }
    }
    Ok(table)
}

/// Only what differs from the usual. A name is always there.
fn lean<T: Serialize>(item: &T, usual: &T) -> Value {
    let (item, usual) = (json!(item), json!(usual));
    let (Value::Object(item), Value::Object(usual)) = (item, usual) else {
        return Value::Null;
    };
    let other = item
        .into_iter()
        .filter(|(name, value)| usual.get(name) != Some(value));
    Value::Object(other.collect())
}

fn lean_all<T: Serialize>(items: &[T], usual: &T) -> Vec<Value> {
    items.iter().map(|item| lean(item, usual)).collect()
}

fn read<T: Serialize + DeserializeOwned>(
    value: &Value,
    usual: &T,
    what: &str,
) -> Result<T, String> {
    let mut all = json!(usual);
    let (Some(all_fields), Some(fields)) = (all.as_object_mut(), value.as_object()) else {
        return Err(format!("this {what} can't be read."));
    };
    for (name, value) in fields {
        all_fields.insert(name.clone(), value.clone());
    }
    serde_json::from_value(all).map_err(|error| {
        let name = value["name"].as_str().unwrap_or_default();
        format!("the {what} {name} can't be read: {error}.")
    })
}

fn read_all<T: Serialize + DeserializeOwned>(
    value: &Value,
    name: &str,
    usual: &T,
) -> Result<Vec<T>, String> {
    list(value, name)
        .map(|item| read(item, usual, "entry"))
        .collect()
}

fn write(out: &mut String, value: &Value, indent: usize, is_line: bool) {
    let pad = |out: &mut String, indent: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', indent * 2));
    };
    match value {
        Value::Object(fields) => {
            let mut names: Vec<&String> = fields.keys().collect();
            names.sort_by_key(|name| {
                let place = ORDER.iter().position(|known| known == name);
                (place.unwrap_or(ORDER.len()), *name)
            });
            out.push('{');
            for (ix, name) in names.iter().enumerate() {
                if ix > 0 {
                    out.push_str(if is_line { ", " } else { "," });
                }
                if !is_line {
                    pad(out, indent + 1);
                }
                let _ = write!(out, "{}: ", json!(name));
                let value = &fields[*name];
                match value.as_array().filter(|_| !is_line) {
                    Some(all) if LINES.contains(&name.as_str()) => {
                        // Tables and schemas have lists of their own.
                        let is_long = matches!(name.as_str(), "tables" | "schemas");
                        write_lines(out, all, indent + 1, !is_long);
                    }
                    _ => write(out, value, indent + 1, is_line || !value.is_object()),
                }
            }
            if !is_line && !names.is_empty() {
                pad(out, indent);
            }
            out.push('}');
        }
        Value::Array(all) => {
            // Places are pairs of a table and a list, on their own lines too.
            out.push('[');
            for (ix, value) in all.iter().enumerate() {
                if ix > 0 {
                    out.push_str(", ");
                }
                write(out, value, indent, true);
            }
            out.push(']');
        }
        _ => {
            let _ = write!(out, "{value}");
        }
    }
}

fn write_lines(out: &mut String, all: &[Value], indent: usize, is_line: bool) {
    out.push('[');
    for (ix, value) in all.iter().enumerate() {
        if ix > 0 {
            out.push(',');
        }
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', (indent + 1) * 2));
        write(out, value, indent + 1, is_line);
    }
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', indent * 2));
    out.push(']');
}
