//! The grid on SQLite, where each value has a type of its own.

use gpui_kit::TestAppContext;

use super::{CopyAs, GridView, edits::RowId, tests::start_in_file};

const MIXED: &str = "create table t (a, b, c);
    insert into t values (1, 'one', x'0102'), ('1', 1.5, null), (1.0, 9e999, ''), (x'31', '', 0);";

/// What is in a table, with the type of everything.
const ALL: &str = "select group_concat(quote(a) || ',' || quote(b) || ',' || quote(c), ' ')
    from (select * from t order by rowid)";

#[gpui_kit::test]
fn values_keep_their_types_when_copied(cx: &mut TestAppContext) {
    let mut t = start_in_file(MIXED, cx);
    t.open_table("t");
    t.act(|view, _, cx| view.change_grid(cx, |grid| grid.selection.select_all()));
    t.copy_as(CopyAs::Tsv, false);
    let before = t.sql(ALL)[0].clone().unwrap();
    t.act(|view, window, cx| view.paste(true, window, cx));
    std::thread::sleep(std::time::Duration::from_millis(50));
    t.idle();
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(t.sql("select count(*) from t"), [Some("8".into())]);
    t.sql("delete from t where rowid <= 4");
    let mut pasted: Vec<_> = t.sql(ALL)[0]
        .clone()
        .unwrap()
        .split(' ')
        .map(str::to_owned)
        .collect();
    let mut was: Vec<_> = before.split(' ').map(str::to_owned).collect();
    pasted.sort();
    was.sort();
    assert_eq!(pasted, was);
}

#[gpui_kit::test]
fn cells_are_pasted_over_others(cx: &mut TestAppContext) {
    let mut t = start_in_file(MIXED, cx);
    t.open_table("t");
    t.act(|view, _, cx| {
        view.change_grid(cx, |grid| {
            grid.selection.select(super::selection::Unit::Cells, 0, 0);
            grid.selection.extend(0, 2);
        });
    });
    t.copy_as(CopyAs::Tsv, false);
    t.select(1, 0);
    t.act(|view, window, cx| view.paste(false, window, cx));
    std::thread::sleep(std::time::Duration::from_millis(50));
    t.idle();
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql(ALL),
        [Some(
            "1,'one',X'0102' 1,'one',X'0102' 1.0,9.0e+999,'' X'31','',0".into()
        )]
    );
}

#[gpui_kit::test]
fn rows_are_changed_added_and_deleted(cx: &mut TestAppContext) {
    let sql = "create table t (id integer primary key, name text not null,
            twice int as (id * 2)) strict; insert into t values (1, 'a'), (2, 'b'), (3, 'c');";
    let mut t = start_in_file(sql, cx);
    t.open_table("t");
    assert_eq!(t.cells(), ["1|a|2", "2|b|4", "3|c|6"]);
    t.set(0, 2, "9");
    assert!(t.status().contains("computes"), "{}", t.status());
    t.set(1, 1, "B");
    t.select(2, 1);
    t.act(|view, _, cx| view.delete_rows(cx));
    t.select(0, 1);
    t.act(GridView::duplicate_rows);
    t.idle();
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select id || name from t order by id"),
        [Some("1a".into()), Some("2B".into()), Some("3a".into())]
    );
    // Somebody else was faster.
    t.set(1, 1, "mine");
    t.sql("update t set name = 'theirs'");
    t.save();
    assert_eq!(t.act(|view, _, _| view.conflicts.len()), 1);
}

#[gpui_kit::test]
fn a_row_without_an_identity_stays(cx: &mut TestAppContext) {
    let sql = "create table t (a); insert into t values (1), (1);
        create view v as select a from t;
        create table hidden (rowid, _rowid_, oid); insert into hidden values (1, 1, 1);";
    let mut t = start_in_file(sql, cx);
    // Two equal rows are told apart by their rowid.
    t.open_table("t");
    t.set(1, 0, "2");
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select a from t order by rowid"),
        [Some("1".into()), Some("2".into())]
    );
    for name in ["v", "hidden"] {
        t.open_table(name);
        t.set(0, 0, "3");
        assert_ne!(t.status(), "", "{name}");
    }
    assert_eq!(t.sql("select rowid from hidden"), [Some("1".into())]);
}

#[gpui_kit::test]
fn files_go_into_cells_as_what_they_are(cx: &mut TestAppContext) {
    let sql = "create table t (id integer primary key, data blob, anything);
        insert into t values (1, x'00ff', x'0102'), (2, 'text', 5), (3, null, null);";
    let mut t = start_in_file(sql, cx);
    t.open_table("t");
    t.select(0, 2);
    t.app.press("f3");
    let panel = t.act(|view, _, _| view.panel.clone());
    // A blob is shown as one, whatever the column says.
    t.app.wait(|_, cx| panel.read(cx).bytes() == Some(&[1, 2]));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("file");
    // Looks like hex, isn't text, looks like a number, is text.
    let files: [&[u8]; 4] = [b"0x31", b"\0\xfe\xff", b"12", "für".as_bytes()];
    for (row, column, file) in [
        (0, 1, 0),
        (0, 2, 1),
        (1, 1, 1),
        (1, 2, 0),
        (2, 1, 2),
        (2, 2, 3),
    ] {
        t.select(row, column);
        std::fs::write(&path, files[file]).unwrap();
        let before = t.act(|view, _, cx| view.model(cx).value(RowId::Read(row as u32), column));
        t.app
            .update(|_, cx| panel.update(cx, |panel, cx| panel.load(path.clone(), cx)));
        let view = t.act(|_, _, cx| cx.entity());
        t.app.wait(move |_, cx| {
            view.read(cx)
                .model(cx)
                .value(RowId::Read(row as u32), column)
                != before
        });
    }
    t.save();
    assert_eq!(t.problem(), "");
    assert_eq!(
        t.sql("select group_concat(quote(data) || ',' || quote(anything), ' ') from t"),
        [Some(
            "X'30783331',X'00FEFF' X'00FEFF','0x31' X'3132','für'".into()
        )]
    );
}
