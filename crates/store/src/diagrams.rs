use otterbase_core::catalog::VirtualKey;
use rusqlite::{OptionalExtension as _, params};
use serde_json::Value;
use uuid::Uuid;

use crate::{Reply, Store};

/// A database, by the saved connection that it is reached with.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    pub connection: Uuid,
    /// Empty if the connection shows all databases of its server.
    pub database: String,
}

/// Diagrams of databases, and the relations that only Otterbase knows. Both
/// go with the connection.
pub struct Diagrams<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq)]
pub struct StoredDiagram {
    pub id: Uuid,
    pub place: Place,
    pub name: String,
    pub state: Value,
}

impl Store {
    pub fn diagrams(&self) -> Diagrams<'_> {
        Diagrams(self)
    }
}

impl Diagrams<'_> {
    /// Those of one database, by name.
    pub fn list(&self, place: &Place) -> Reply<Vec<StoredDiagram>> {
        let place = place.clone();
        self.0.run(move |db| {
            let mut statement = db.prepare(
                "select id, name, state from diagrams
                 where connection_id = ? and database = ? order by name collate nocase, id",
            )?;
            let mut rows =
                statement.query(params![place.connection.to_string(), place.database])?;
            let mut diagrams = Vec::new();
            while let Some(row) = rows.next()? {
                let (id, state): (String, String) = (row.get(0)?, row.get(2)?);
                let Ok(id) = id.parse() else { continue };
                diagrams.push(StoredDiagram {
                    id,
                    place: place.clone(),
                    name: row.get(1)?,
                    state: serde_json::from_str(&state).unwrap_or_default(),
                });
            }
            Ok(diagrams)
        })
    }

    pub fn state(&self, id: Uuid) -> Reply<Option<Value>> {
        self.0.run(move |db| {
            let sql = "select state from diagrams where id = ?";
            let state: Option<String> = db
                .query_row(sql, [id.to_string()], |row| row.get(0))
                .optional()?;
            Ok(state.and_then(|state| serde_json::from_str(&state).ok()))
        })
    }

    /// Keeps nothing if the connection isn't saved itself.
    pub fn save(&self, diagram: &StoredDiagram) -> Reply<()> {
        let diagram = diagram.clone();
        self.0.run(move |db| {
            db.execute(
                "insert into diagrams (id, connection_id, database, name, state)
                 select ?1, id, ?3, ?4, ?5 from connections where id = ?2
                 on conflict (id) do update set name = excluded.name, state = excluded.state",
                params![
                    diagram.id.to_string(),
                    diagram.place.connection.to_string(),
                    diagram.place.database,
                    diagram.name,
                    diagram.state.to_string(),
                ],
            )?;
            Ok(())
        })
    }

    pub fn delete(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from diagrams where id = ?", [id.to_string()])?;
            Ok(())
        })
    }

    pub fn virtual_keys(&self) -> Reply<Vec<(Place, Vec<VirtualKey>)>> {
        self.0.run(|db| {
            let sql = "select connection_id, database, keys from virtual_keys";
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query([])?;
            let mut all = Vec::new();
            while let Some(row) = rows.next()? {
                let (connection, keys): (String, String) = (row.get(0)?, row.get(2)?);
                let Ok(connection) = connection.parse() else {
                    continue;
                };
                let place = Place {
                    connection,
                    database: row.get(1)?,
                };
                all.push((place, serde_json::from_str(&keys).unwrap_or_default()));
            }
            Ok(all)
        })
    }

    /// Keeps nothing if the connection isn't saved itself.
    pub fn save_virtual_keys(&self, place: &Place, keys: &[VirtualKey]) -> Reply<()> {
        let (place, json) = (place.clone(), serde_json::to_string(keys));
        self.0.run(move |db| {
            db.execute(
                "insert into virtual_keys (connection_id, database, keys)
                 select id, ?2, ?3 from connections where id = ?1
                 on conflict (connection_id, database) do update set keys = excluded.keys",
                params![place.connection.to_string(), place.database, json?],
            )?;
            Ok(())
        })
    }
}
