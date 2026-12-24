//! Changing rows in a grid.

use otterbase_core::{
    Session, Storage, Stored,
    catalog::ObjectName,
    data::{
        Change, ConflictKind, EditTarget, Known, Locator, NewValue, SaveError, SavedRow,
        TableDetails, TableQuery, save,
    },
};

use crate::{
    File, all,
    common::{block_on, fetch},
    one,
};

fn details(file: &File, name: &str) -> TableDetails {
    let name = ObjectName::new("main", name);
    file.connection
        .describe_table(&name)
        .recv_blocking()
        .unwrap()
        .unwrap()
        .unwrap()
}

struct Shown {
    query: TableQuery,
    target: EditTarget,
    rows: Vec<Vec<Option<Stored>>>,
}

fn show(file: &File, session: &Session, name: &str) -> Shown {
    let details = details(file, name);
    let dialect = file.connection.dialect();
    let query = TableQuery {
        table: details.name.clone(),
        columns: details.columns(),
        address: match details.keys.is_empty() {
            true => details.row_address(dialect),
            false => Vec::new(),
        },
        ..TableQuery::default()
    };
    let names: Vec<_> = details
        .relation
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let target = EditTarget::find(&details, &names, true, dialect).unwrap();
    let rows = fetch(session, &query.select(dialect).unwrap()).unwrap();
    let width = rows.columns().len();
    let rows = rows
        .iter()
        .map(|row| (0..width).map(|ix| row.stored(ix)).collect());
    Shown {
        rows: rows.collect(),
        query,
        target,
    }
}

impl Shown {
    fn known(&self, row: usize, names: &[&str]) -> Known {
        let columns = self.query.columns.iter().map(|column| column.name.as_str());
        let all: Vec<_> = columns
            .chain(self.query.address.iter().map(String::as_str))
            .collect();
        let place = |name: &str| all.iter().position(|other| *other == name).unwrap();
        names
            .iter()
            .map(|name| ((*name).to_owned(), self.rows[row][place(name)].clone()))
            .collect()
    }

    fn update(&self, row: usize, set: &[(&str, NewValue)]) -> Change {
        let locator: Vec<_> = self
            .target
            .locator
            .columns()
            .iter()
            .map(String::as_str)
            .collect();
        let columns: Vec<_> = self.query.columns.iter().map(|c| c.name.as_str()).collect();
        Change::Update {
            row: self.known(row, &locator),
            compared: self.known(row, &columns),
            set: set
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        }
    }

    fn save(
        &self,
        file: &File,
        session: &Session,
        changes: Vec<Change>,
    ) -> Result<Vec<SavedRow>, SaveError> {
        let expressions = self.query.expressions(file.connection.dialect());
        block_on(save(
            session,
            &self.target,
            changes,
            expressions,
            None,
            None,
        ))
    }
}

const EVERY_KIND: &str = "create table t (a, b); \
    insert into t values (1, 'n'), ('1', 'n'), (1.0, 'n'), (x'31', 'n'), (null, 'n'), \
    ('0x31', 'n'), (cast(x'ff' as text), 'n'), (9e999, 'n'), ('a' || char(0) || 'b', 'n')";

#[test]
fn a_change_finds_its_row_among_those_that_look_the_same() {
    let file = File::new(EVERY_KIND);
    let session = file.session();
    let shown = show(&file, &session, "t");
    assert_eq!(shown.target.locator, Locator::Address(vec!["rowid".into()]));
    let before = all(&session, "select rowid, typeof(a), hex(a) from t");
    for row in 0..shown.rows.len() {
        let change = shown.update(row, &[("b", NewValue::Text(format!("row {row}")))]);
        shown.save(&file, &session, vec![change]).unwrap();
        assert_eq!(
            one(
                &session,
                &format!("select b from t where rowid = {}", row + 1)
            ),
            format!("row {row}")
        );
    }
    assert_eq!(
        all(&session, "select rowid, typeof(a), hex(a) from t"),
        before
    );
}

#[test]
fn copies_of_a_value_are_exactly_that() {
    let file = File::new(EVERY_KIND);
    let session = file.session();
    let shown = show(&file, &session, "t");
    let copies = shown.rows.iter().map(|row| {
        let value = row[0].clone().map_or(NewValue::Null, NewValue::Stored);
        Change::Insert {
            values: vec![("a".into(), value), ("b".into(), NewValue::Default)],
        }
    });
    let copies = copies.collect::<Vec<_>>();
    let count = copies.len();
    shown.save(&file, &session, copies).unwrap();
    let kinds = |from: usize| {
        all(
            &session,
            &format!("select typeof(a), quote(a) from t limit {count} offset {from}"),
        )
    };
    assert_eq!(kinds(0), kinds(count));
    assert_eq!(
        one(&session, "select count(*) from t where b is null"),
        count.to_string()
    );
}

#[test]
fn a_value_of_another_kind_is_a_conflict() {
    let file = File::new("create table t (id integer primary key, a, b default (1 + 1))");
    let session = file.session();
    crate::setup(&session, "insert into t values (1, 5, 'x')");
    let shown = show(&file, &session, "t");
    assert_eq!(shown.target.locator, Locator::Key(vec!["id".into()]));
    file.other().execute("update t set a = '5'", []).unwrap();
    let change = shown.update(0, &[("b", NewValue::Default)]);
    let Err(SaveError::Conflicts(conflicts)) = shown.save(&file, &session, vec![change]) else {
        panic!();
    };
    let ConflictKind::Changed(now) = &conflicts[0].kind else {
        panic!("{conflicts:?}");
    };
    assert_eq!(now[1], Some(Stored::new("5", Some(Storage::Text))));
    let shown = show(&file, &session, "t");
    let change = shown.update(0, &[("b", NewValue::Default)]);
    let saved = shown.save(&file, &session, vec![change]).unwrap();
    assert!(matches!(&saved[0], SavedRow::Now(row) if row[2].as_deref() == Some("2")));
}

#[test]
fn rows_are_found_by_what_identifies_them() {
    let file = File::new(
        "create table plain (rowid text, a); create table named (k text primary key, a); \
         create table strict_ (k text primary key, a any) strict; \
         create table bare (x, y, primary key (x, y)) without rowid; \
         create table hidden (rowid, _rowid_, oid); \
         create table uniq (a text not null unique collate nocase, b); \
         create view v as select * from plain; \
         create virtual table f using fts5(a, b); insert into f values ('one', 'two')",
    );
    let found = |name: &str| {
        let details = details(&file, name);
        let names: Vec<_> = details
            .relation
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        EditTarget::find(&details, &names, true, file.connection.dialect()).map(|t| t.locator)
    };
    let key = |names: &[&str]| {
        Ok(Locator::Key(
            names.iter().map(|name| (*name).into()).collect(),
        ))
    };
    let address = |name: &str| Ok(Locator::Address(vec![name.into()]));
    assert_eq!(found("plain"), address("_rowid_"));
    // Any number of rows can have a NULL there.
    assert_eq!(found("named"), address("rowid"));
    assert_eq!(found("strict_"), key(&["k"]));
    assert_eq!(found("bare"), key(&["x", "y"]));
    assert_eq!(found("uniq"), key(&["a"]));
    assert_eq!(found("f"), address("rowid"));
    assert!(found("hidden").unwrap_err().contains("no primary key"));
    assert!(found("v").unwrap_err().contains("is a view"));
    assert!(found("f_data").is_err());

    let session = file.session();
    let shown = show(&file, &session, "f");
    let change = shown.update(0, &[("a", NewValue::Text("three".into()))]);
    let new = Change::Insert {
        values: vec![("b".into(), NewValue::Text("new".into()))],
    };
    let saved = shown.save(&file, &session, vec![change, new]).unwrap();
    assert!(matches!(&saved[1], SavedRow::Now(row) if row[1].as_deref() == Some("new")));
    assert_eq!(
        all(&session, "select a, b from f where f match 'three'"),
        [["three", "two"]]
    );
}
