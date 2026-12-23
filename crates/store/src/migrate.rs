use rusqlite::{Connection, TransactionBehavior, params};

use crate::StoreError;

/// Every file in `migrations`, by name.
pub(crate) const ALL: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// Applies what is missing, in order of the names.
///
/// What was applied is remembered by name and not as a version number, so two
/// branches can each add a migration and meet later in any order.
pub(crate) fn run(
    connection: &mut Connection,
    migrations: &[(&str, &str)],
) -> Result<(), StoreError> {
    connection.execute_batch(
        "create table if not exists migrations (name text primary key, applied text not null) \
         strict",
    )?;
    for (name, sql) in migrations {
        // Two windows may start at once, so look again with the lock held.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied: bool = transaction.query_row(
            "select exists (select 1 from migrations where name = ?)",
            [name],
            |row| row.get(0),
        )?;
        if !applied {
            transaction.execute_batch(sql)?;
            transaction.execute(
                "insert into migrations values (?, datetime('now'))",
                params![name],
            )?;
        }
        transaction.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_can_meet_in_any_order() {
        let mut db = Connection::open_in_memory().unwrap();
        let first = ("1_a", "create table a (x int)");
        let late = ("2_b", "create table b (x int)");
        let last = ("3_c", "create table c (x int)");
        run(&mut db, &[first, last]).unwrap();
        run(&mut db, &[first, late, last]).unwrap();
        run(&mut db, &[first, late, last]).unwrap();
        for table in ["a", "b", "c"] {
            db.execute(&format!("insert into {table} values (1)"), [])
                .unwrap();
        }
    }

    #[test]
    fn a_broken_migration_leaves_nothing_behind() {
        let mut db = Connection::open_in_memory().unwrap();
        let broken = ("1_a", "create table a (x int); nonsense");
        assert!(run(&mut db, &[broken]).is_err());
        run(&mut db, &[("1_a", "create table a (x int)")]).unwrap();
    }

    #[test]
    fn names_sort_by_time() {
        for (name, _) in ALL {
            let (date, rest) = name.split_once('_').unwrap();
            let (time, words) = rest.split_once('_').unwrap();
            assert!(date.len() == 8 && date.parse::<u32>().is_ok(), "{name}");
            assert!(time.len() == 4 && time.parse::<u32>().is_ok(), "{name}");
            assert!(!words.is_empty(), "{name}");
        }
    }
}
