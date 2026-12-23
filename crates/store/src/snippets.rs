use rusqlite::params;
use uuid::Uuid;

use crate::{Reply, Store};

/// Saved queries, which can also be inserted by an abbreviation.
pub struct Snippets<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub id: Uuid,
    pub name: String,
    /// Empty for none.
    pub folder: String,
    pub abbreviation: Option<String>,
    pub sql: String,
    pub connection_id: Option<Uuid>,
}

impl Store {
    pub fn snippets(&self) -> Snippets<'_> {
        Snippets(self)
    }
}

impl Snippets<'_> {
    pub fn list(&self) -> Reply<Vec<Snippet>> {
        self.0.run(|db| {
            let mut statement = db.prepare(
                "select id, name, folder, abbreviation, sql, connection_id
                 from snippets order by folder, name",
            )?;
            let mut rows = statement.query([])?;
            let mut snippets = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let connection_id: Option<String> = row.get(5)?;
                let Ok(id) = id.parse() else { continue };
                snippets.push(Snippet {
                    id,
                    name: row.get(1)?,
                    folder: row.get(2)?,
                    abbreviation: row.get(3)?,
                    sql: row.get(4)?,
                    connection_id: connection_id.and_then(|id| id.parse().ok()),
                });
            }
            Ok(snippets)
        })
    }

    /// A connection that isn't saved itself can't be kept, so the snippet then
    /// belongs to none.
    pub fn save(&self, snippet: &Snippet) -> Reply<()> {
        let snippet = snippet.clone();
        self.0.run(move |db| {
            db.execute(
                "insert or replace into snippets
                   (id, name, folder, abbreviation, sql, connection_id)
                 values (?, ?, ?, ?, ?, (select id from connections where id = ?))",
                params![
                    snippet.id.to_string(),
                    snippet.name,
                    snippet.folder,
                    snippet.abbreviation,
                    snippet.sql,
                    snippet.connection_id.map(|id| id.to_string()),
                ],
            )?;
            Ok(())
        })
    }

    pub fn delete(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from snippets where id = ?", [id.to_string()])?;
            Ok(())
        })
    }
}
