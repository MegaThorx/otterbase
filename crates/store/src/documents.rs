use rusqlite::params;
use serde_json::Value;
use uuid::Uuid;

use crate::{Reply, Store};

/// The tabs that are open, with their unsaved text. Where they are on screen
/// is part of the window layout.
pub struct Documents<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq)]
pub struct StoredDocument {
    pub id: Uuid,
    /// Which type of document it is, such as `query`.
    pub kind: String,
    pub connection_id: Option<Uuid>,
    /// Whatever that type needs to come back.
    pub state: Value,
    pub text: String,
}

impl Store {
    pub fn documents(&self) -> Documents<'_> {
        Documents(self)
    }
}

impl Documents<'_> {
    pub fn list(&self) -> Reply<Vec<StoredDocument>> {
        self.0.run(|db| {
            let mut statement = db.prepare(
                "select id, kind, connection_id, state, text from documents order by rowid",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get(4)?,
                ))
            })?;
            let mut documents = Vec::new();
            for row in rows {
                let (id, kind, connection_id, state, text) = row?;
                if let Ok(id) = id.parse() {
                    documents.push(StoredDocument {
                        id,
                        kind,
                        connection_id: connection_id.and_then(|id| id.parse().ok()),
                        // The text matters more than its trimmings.
                        state: serde_json::from_str(&state).unwrap_or_default(),
                        text,
                    });
                }
            }
            Ok(documents)
        })
    }

    pub fn save(&self, document: StoredDocument) -> Reply<()> {
        self.0.run(move |db| {
            db.prepare_cached(
                "insert into documents (id, kind, connection_id, state, text)
                 values (?, ?, ?, ?, ?)
                 on conflict (id) do update set kind = excluded.kind,
                   connection_id = excluded.connection_id, state = excluded.state,
                   text = excluded.text",
            )?
            .execute(params![
                document.id.to_string(),
                document.kind,
                document.connection_id.map(|id| id.to_string()),
                serde_json::to_string(&document.state)?,
                document.text,
            ])?;
            Ok(())
        })
    }

    pub fn delete(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from documents where id = ?", [id.to_string()])?;
            Ok(())
        })
    }
}
