//! The pragmas that matter, in plain words.

use crate::{
    QueryError, Session,
    admin::{DatabaseSetting, SettingChoice},
    chart::Unit,
};

pub async fn read(session: &Session) -> Result<Vec<DatabaseSetting>, QueryError> {
    let rows = session
        .fetch(
            "select (select journal_mode from pragma_journal_mode), \
             (select auto_vacuum from pragma_auto_vacuum), \
             (select page_size from pragma_page_size), \
             (select page_count from pragma_page_count), \
             (select freelist_count from pragma_freelist_count), \
             (select encoding from pragma_encoding), \
             (select user_version from pragma_user_version), \
             (select application_id from pragma_application_id), \
             (select foreign_keys from pragma_foreign_keys), \
             sqlite_version()",
        )
        .await?;
    let row = rows.iter().next();
    let row = row.ok_or_else(|| QueryError::new("SQLite didn't answer."))?;
    let number = |ix: usize| row.parse::<f64>(ix).unwrap_or_default();
    let (journal, page) = (row.text(0), number(2));
    // It is not only read-only sessions that can't.
    let can_change = !session.is_read_only() && !session.server().is_protected;
    let choices = |choices: Vec<SettingChoice>| match can_change {
        true => choices,
        false => Vec::new(),
    };
    let choice = |label, sql: String, note| SettingChoice { label, sql, note };
    const REWRITES: Option<&str> = Some(
        "The whole file is written anew. That needs free disk space for a copy, and nobody else \
         can write meanwhile.",
    );
    let journal_choices = match journal {
        // In memory there is none, as it needs none. Going back from the log
        // only works for a program that is alone, and with one session.
        "memory" | "wal" => Vec::new(),
        _ => vec![choice(
            "Write-ahead log",
            "pragma main.journal_mode = wal".into(),
            None,
        )],
    };
    let vacuums = [
        ("0", "Never", "none"),
        ("1", "After every change", "full"),
        ("2", "On request", "incremental"),
    ];
    let vacuum = vacuums.iter().find(|(value, ..)| *value == row.text(1));
    let vacuum_choices = vacuums.iter().filter(|(value, ..)| *value != row.text(1));
    let vacuum_choices = vacuum_choices.map(|(_, label, name)| {
        let sql = format!("pragma main.auto_vacuum = {name}; vacuum main");
        choice(label, sql, REWRITES)
    });
    let sizes = [
        ("4 kB", 4096.),
        ("8 kB", 8192.),
        ("16 kB", 16384.),
        ("32 kB", 32768.),
    ];
    let size_choices = sizes
        .iter()
        .filter(|(_, size)| *size != page && journal != "wal");
    let size_choices = size_choices.map(|(label, size)| {
        let sql = format!("pragma main.page_size = {size}; vacuum main");
        choice(label, sql, REWRITES)
    });
    let journal_about = match journal {
        "wal" => {
            " To go back, make a backup: the copy has a rollback journal and is a single file."
        }
        _ => "",
    };
    let page_about = match journal {
        "wal" => " It can't change while there is a write-ahead log.",
        _ => "",
    };
    Ok(vec![
        DatabaseSetting {
            name: "journal_mode",
            title: "Journal",
            value: match journal {
                "wal" => "Write-ahead log".into(),
                "delete" | "truncate" | "persist" => "Rollback journal".into(),
                "memory" => "In memory".into(),
                "off" => "None".into(),
                other => other.to_owned(),
            },
            about: format!(
                "What protects the database if the computer stops in the middle of a change. \
                    With a write-ahead log, reading and writing don't wait for each other. It \
                    needs two more files next to the database, and doesn't work on network \
                    drives.{journal_about}"
            ),
            choices: choices(journal_choices),
        },
        DatabaseSetting {
            name: "auto_vacuum",
            title: "Give space back",
            value: vacuum.map_or(String::new(), |(_, label, _)| (*label).to_owned()),
            about: "When the file gets smaller after rows were deleted. Otherwise the space stays \
                    in the file for new rows, until a vacuum. Doing it after every change makes \
                    deleting slower and spreads tables all over the file."
                .into(),
            choices: choices(vacuum_choices.collect()),
        },
        DatabaseSetting {
            name: "page_size",
            title: "Page size",
            value: Unit::Bytes.exact(page),
            about: format!(
                "What is read and written at once. 4 kB is right for nearly everything. Larger \
                 pages help with large texts and pictures.{page_about}"
            ),
            choices: choices(size_choices.collect()),
        },
        DatabaseSetting {
            name: "freelist_count",
            title: "Free space",
            value: format!(
                "{} of {}",
                Unit::Bytes.exact(number(4) * page),
                Unit::Bytes.exact(number(3) * page)
            ),
            about: "Pages of the file that nothing is in. A vacuum gives them back to the disk."
                .into(),
            choices: Vec::new(),
        },
        DatabaseSetting {
            name: "foreign_keys",
            title: "Foreign keys",
            value: if row.bool(8) {
                "Checked"
            } else {
                "Not checked"
            }
            .into(),
            about: "Not kept in the file: every program decides for itself, and SQLite leaves \
                    them off unless it is asked. What Otterbase does is a setting of the \
                    connection."
                .into(),
            choices: Vec::new(),
        },
        DatabaseSetting {
            name: "encoding",
            title: "Text encoding",
            value: row.text(5).to_owned(),
            about: "Decided when the first table was created.".into(),
            choices: Vec::new(),
        },
        DatabaseSetting {
            name: "user_version",
            title: "Version of the tables",
            value: row.text(6).to_owned(),
            about: "A number that the program the file belongs to can use as it likes, mostly to \
                    tell whether its tables have to be updated."
                .into(),
            choices: Vec::new(),
        },
        DatabaseSetting {
            name: "application_id",
            title: "Kind of file",
            value: row.text(7).to_owned(),
            about: "A number by which a program recognizes its own files. 0 if it doesn't care."
                .into(),
            choices: Vec::new(),
        },
        DatabaseSetting {
            name: "sqlite_version",
            title: "SQLite",
            value: row.text(9).to_owned(),
            about: "Built into Otterbase, with full-text search (FTS3 to FTS5), JSON, R*Tree, \
                    and mathematical functions."
                .into(),
            choices: Vec::new(),
        },
    ])
}
