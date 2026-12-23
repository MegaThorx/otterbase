use otterbase_core::ConnectionProfile;
use rusqlite::params;
use uuid::Uuid;

use crate::{Reply, Store};

/// Saved connections and the folders they are in.
pub struct Connections<'a>(&'a Store);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub name: String,
}

impl Store {
    pub fn connections(&self) -> Connections<'_> {
        Connections(self)
    }
}

impl Connections<'_> {
    /// In the order the user gave them. A connection this version can't read
    /// is left out, but stays in the file.
    pub fn list(&self) -> Reply<Vec<ConnectionProfile>> {
        self.0.run(|db| {
            let mut statement =
                db.prepare("select profile, folder_id from connections order by position, rowid")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            let mut profiles = Vec::new();
            for row in rows {
                let (json, folder) = row?;
                if let Ok(mut profile) = serde_json::from_str::<ConnectionProfile>(&json) {
                    // The folder may have been deleted since.
                    profile.folder = folder.and_then(|id| id.parse().ok());
                    profiles.push(profile);
                }
            }
            Ok(profiles)
        })
    }

    /// Adds a connection at the end, or changes it where it is.
    pub fn save(&self, profile: &ConnectionProfile) -> Reply<()> {
        let (id, folder) = (profile.id.to_string(), profile.folder);
        let json = serde_json::to_string(profile);
        self.0.run(move |db| {
            db.execute(
                "insert into connections (id, folder_id, profile, position)
                 values (?1, ?2, ?3, (select ifnull(max(position), 0) + 1 from connections))
                 on conflict (id) do update
                 set folder_id = excluded.folder_id, profile = excluded.profile",
                params![id, folder.map(|id| id.to_string()), json?],
            )?;
            Ok(())
        })
    }

    pub fn delete(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from connections where id = ?", [id.to_string()])?;
            Ok(())
        })
    }

    /// Puts the connections in this order.
    pub fn reorder(&self, ids: Vec<Uuid>) -> Reply<()> {
        self.order("update connections set position = ? where id = ?", ids)
    }

    /// Puts the folders in this order.
    pub fn reorder_folders(&self, ids: Vec<Uuid>) -> Reply<()> {
        self.order("update folders set position = ? where id = ?", ids)
    }

    fn order(&self, update: &'static str, ids: Vec<Uuid>) -> Reply<()> {
        self.0.run(move |db| {
            let transaction = db.transaction()?;
            for (position, id) in (1_i64..).zip(ids) {
                transaction.execute(update, params![position, id.to_string()])?;
            }
            Ok(transaction.commit()?)
        })
    }

    pub fn folders(&self) -> Reply<Vec<Folder>> {
        self.0.run(|db| {
            let mut statement =
                db.prepare("select id, parent_id, name from folders order by position, name")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get(2)?,
                ))
            })?;
            let mut folders = Vec::new();
            for row in rows {
                let (id, parent, name) = row?;
                if let Ok(id) = id.parse() {
                    let parent = parent.and_then(|id| id.parse().ok());
                    folders.push(Folder { id, parent, name });
                }
            }
            Ok(folders)
        })
    }

    pub fn save_folder(&self, folder: &Folder) -> Reply<()> {
        let folder = folder.clone();
        self.0.run(move |db| {
            db.execute(
                "insert into folders (id, parent_id, name, position)
                 values (?, ?, ?, (select ifnull(max(position), 0) + 1 from folders))
                 on conflict (id) do update
                 set parent_id = excluded.parent_id, name = excluded.name",
                params![
                    folder.id.to_string(),
                    folder.parent.map(|id| id.to_string()),
                    folder.name
                ],
            )?;
            Ok(())
        })
    }

    /// Deletes a folder and those inside it. Their connections are kept,
    /// outside of any folder.
    pub fn delete_folder(&self, id: Uuid) -> Reply<()> {
        self.0.run(move |db| {
            db.execute("delete from folders where id = ?", [id.to_string()])?;
            Ok(())
        })
    }
}
