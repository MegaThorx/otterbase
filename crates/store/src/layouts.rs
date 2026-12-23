use rusqlite::{OptionalExtension as _, params};
use serde_json::Value;

use crate::{Reply, Store};

/// How windows were arranged, by name.
pub struct Layouts<'a>(&'a Store);

impl Store {
    pub fn layouts(&self) -> Layouts<'_> {
        Layouts(self)
    }
}

impl Layouts<'_> {
    pub fn get(&self, name: &str) -> Reply<Option<Value>> {
        let name = name.to_owned();
        self.0.run(move |db| {
            let json: Option<String> = db
                .query_row("select value from layouts where name = ?", [name], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
        })
    }

    pub fn set(&self, name: &str, value: Value) -> Reply<()> {
        let name = name.to_owned();
        self.0.run(move |db| {
            db.execute(
                "insert or replace into layouts values (?, ?)",
                params![name, value.to_string()],
            )?;
            Ok(())
        })
    }
}
