use std::collections::BTreeMap;

use rusqlite::params;
use serde_json::Value;

use crate::{Reply, Store};

/// Settings the user changed. What a setting means and its default are the
/// app's business.
pub struct Settings<'a>(&'a Store);

impl Store {
    pub fn settings(&self) -> Settings<'_> {
        Settings(self)
    }
}

impl Settings<'_> {
    pub fn all(&self) -> Reply<BTreeMap<String, Value>> {
        self.0.run(|db| {
            let mut statement = db.prepare("select key, value from settings")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let rows = rows.collect::<Result<Vec<(String, String)>, _>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(key, json)| Some((key, serde_json::from_str(&json).ok()?)))
                .collect())
        })
    }

    pub fn set(&self, key: &str, value: &Value) -> Reply<()> {
        let (key, value) = (key.to_owned(), value.to_string());
        self.0.run(move |db| {
            db.execute(
                "insert or replace into settings values (?, ?)",
                params![key, value],
            )?;
            Ok(())
        })
    }

    /// Goes back to the default.
    pub fn reset(&self, key: &str) -> Reply<()> {
        let key = key.to_owned();
        self.0.run(move |db| {
            db.execute("delete from settings where key = ?", [key])?;
            Ok(())
        })
    }
}
