# Architecture

Where things go, and how to add to them. Read [DEVELOPMENT.md](DEVELOPMENT.md) for the
rules first.

## The three crates

| Crate | Job | Must not |
| --- | --- | --- |
| `crates/core` | Drivers, sessions, SQL splitting, catalog. Runs on its own threads. | know about any interface |
| `crates/store` | Everything kept on disk, in one SQLite file with its own thread. | ever see a password |
| `crates/app` | The window. | block, or talk to a server except through `core` |

`core` and `store` don't know each other, except that `store` saves `ConnectionProfile`.
Both answer through channels (`Pending`, `Reply`, `Query::events`) that any async code can
wait on. `recv_blocking` is for tests only.

```
crates/core/src
  driver/      Driver, DriverConnection, Capabilities, and the list of drivers
  dialect/     Dialect: quoting, splitting, keywords, type categories, redaction
  session/     Session: the only way to run a statement; paging, cancel, log
  catalog/     the model of what a database contains
  data/        rows as text, files, and SQL; filters; saving changed rows
  transport/   byte streams: direct, SSH and TLS (both still to be filled in)
  postgres/    the first driver, including introspection
crates/store
  migrations/  one file per change
  src/         one file per table: connections, history, snippets, documents, ...
crates/app/src
  registry/    what features can plug in
  features/    one module per feature
  state/       connections, catalogs, jobs, notices, setting values
  shell/       window, dock, tabs, saving and restoring
  ui/          views and helpers that several features use
```

## How a statement runs

`Session::run(Request)` splits the text with the dialect and sends one statement at a
time. This is the one gate for all SQL, whoever sends it. For each statement it

1. refuses writes on a read-only connection (the server refuses them too),
2. lets the driver run it, page by page: no row is read before someone asks for it,
3. adds a `LogEntry` to `Core::log()`, with passwords in the SQL replaced.

Statements the app sends for itself use `Session::fetch` and have `Origin::App`.
The history keeps only `Origin::User`.

A `Connection` holds a metadata session for browsing. Every editor tab opens its own with
`Connection::open_session`, so neither waits for the other.

A script isn't wrapped in a transaction. Each statement stands alone, as in `psql`.

## Add a feature

Create `crates/app/src/features/<name>/mod.rs` with

```rust
pub fn register(registry: &mut Registry) { /* see below */ }
```

and add two lines to `features/mod.rs`, in order of the names: `pub mod <name>;` and
`<name>::register,`. Git merges that file line by line, so branches don't collide there.
Everything else belongs into the feature's own folder. Move code to `ui/` or `state/` once
a second feature needs it, not before.

Features may call each other's public functions, as results of queries do with
`table_data::open` to follow a foreign key. Commands can also be run by name: `commands::run("connection.add", window, cx)`.

`registry.on_start(|window, cx| ...)` runs once connections and settings are loaded. Use it
to subscribe to state.

A test makes sure that no two features use the same name or shortcut.

### Command

```rust
registry.command(
    Command::new("query.run", "Run", |window, cx| { ... })
        .menu(Menu::Query, "1 run")
        .shortcut("secondary-enter")
        .enabled(|cx| ...),
);
```

The id never changes. `secondary` is Ctrl, or Cmd on macOS. `context` limits the shortcut to
a key context, for example an editor. In a menu, entries of one group stand together and
groups are sorted by name, hence the number. `enabled` runs often, so keep it cheap.

### Tab

Implement `Document` for a view and call `registry.document::<MyView>()`. Open one with
`shell::open::<MyView>(Saved { .. }, window, cx)`. Get the one in front with
`shell::active::<MyView>(cx)`. Use `shell::show_single` for tabs that exist once, like the
settings.

Emit `DocumentEvent::Changed` whenever `save()` or `title()` would return something else. The
shell then writes it to disk after a short pause, and on quitting. `open` must accept
`Saved::default()` and state from older versions. A tab of an unknown kind isn't shown, but
stays saved.

A tab whose changes are not on disk returns `true` from `is_unsaved`. It gets a dot, and
closing it asks first.

### Panel at the side

Implement `Tool` and call `registry.tool::<MyPanel>()`. The command that shows it, with its
menu entry, comes for free.

### Entry in the object tree's context menu

```rust
registry.tree_action(TreeAction::new("Copy name", "3 copy", applies, run));
```

`applies` and `run` get a `TreeNode`: a connection, or an object of its catalog.
`.on_double_click()` also runs it on a double click; the first that applies wins.

### Setting

```rust
pub static PAGE_ROWS: Setting<u32> = Setting::new("query.page_rows", 10_000);
registry.setting(SettingRow::new("Queries", |_| number(&PAGE_ROWS, "Rows to load at once", ...)));
```

Read it with `PAGE_ROWS.get(cx)`. Any type that serde can handle works; `switch`, `choice`,
and `number` build the usual rows. Only values that differ from the default are saved. A
saved value that can't be read counts as the default. To react to changes, observe the
global `SettingValues`.

### Status bar

`registry.status(StatusItem { id, side, render })`, where `render` may return `None`.

## Rows

`otterbase_core::data` knows nothing of the interface. Use it for anything that exports,
imports, copies, or compares rows. Values are the server's own text, and `None` is NULL.

- `RowWriter` writes rows in a `Format`: CSV, TSV, JSON, Markdown, `INSERT`, `UPDATE`, or an
  `IN` list. Call `start`, `row` for each, and `finish`; it appends to a `String` that can be
  written out and cleared in between, so rows needn't all be in memory.
- `delimited` reads CSV and pasted cells, `parse_array` reads arrays, `json` checks and
  formats JSON without changing its numbers.
- `TableQuery` with a `Filter` and `Sort`s builds the SQL that shows, counts, or groups a
  table. Conditions that the user writes go through `check_condition`.
- `Connection::describe_table` returns `TableDetails`: columns, keys, references in both
  directions, and what the user may do.
- `EditTarget` finds the key of a table, or says why its rows can't be changed. `save` runs
  a list of `Change`s in one transaction. Each has to find exactly one row that still has
  the values it had, or nothing is saved and the `Conflict`s come back. It returns the rows
  as they are now.

```rust
let columns = vec![OutputColumn { .. }];
let mut writer = RowWriter::new(Format::csv(true), &columns, connection.dialect());
let mut out = String::new();
writer.start(&mut out);
writer.row(&mut out, &[Some("1"), None]);
writer.finish(&mut out);
```

### The grid

`ui::Results` runs a statement and feeds a `GridView` (`ui/grid`), which does all the rest:
selection, changes, filter, groups, copying, and the panel for one value or row. Queries
use `Results::new`. A tab with a table uses `Results::of_table`, where the server filters
and sorts. `ui::grid::current(cx)` is the grid the user worked in last, for commands.

- `model.rs` maps what is on the screen to rows and columns of the data. `edits.rs` holds
  the changes, with undo. Neither knows GPUI's views, so test there first.
- `Source` is the table behind the rows. Without one, `fixed` says why nothing can be
  changed.
- `GridView::write` in `saving.rs` is the only place that saves. A question before writing
  to a production server belongs in front of it.
- Commands call `GridView::settle` first, which takes over what is still being typed.
- Table tabs read only the start of values over 5,000 bytes. Anything that needs all of
  them, like copying and saving, goes through `with_whole_values`.

## App-wide state

`State::global(cx)` has these entities. Subscribe to them instead of polling.

- `connections`: saved connections, which are open, and which is active.
- `catalogs`: the latest `Arc<Catalog>` of each open connection. Snapshots never change, so
  take one to a background thread freely. `want_schema` reads a schema unless it is there.
- `jobs`: work the user can watch and stop.
- `notices`: `notices::error(title, message, cx)` tells the user something.

### Long work

```rust
jobs::start("Exporting", cx, async move |job, cx| {
    job.report(Some(0.5), "orders", cx);
    ...
    Ok::<_, QueryError>(())
});
```

It shows up in the status bar with a Stop button. Stopping drops the future at its next
`await`, which also cancels the queries it holds. The future itself runs on the interface
thread: put anything heavy into `cx.background_spawn`.

### Two traps in GPUI

- An entity can't be read or updated from inside its own `update`; that panics. Pass the
  value along, or use `cx.defer`.
- A `Task` or `Subscription` stops when dropped. Keep it in a field, or call `detach`.

## Add something to the store

Add a file `crates/store/migrations/YYYYMMDD_HHMM_<name>.sql`; nothing lists it by hand.
Migrations are remembered by name, so two branches can meet in any order. Two rules follow:

- Never change or rename a file that was merged. Add another.
- Don't rely on a file from a branch that isn't merged.

Then add a file in `crates/store/src` in the style of `snippets.rs`. Every method hands a
closure to `Store::run` and returns a `Reply`. Pass replies of writes to `notices::report`,
so that a full disk doesn't go unnoticed.

Passwords only ever go into `Secrets`. For now they are forgotten on quitting; a keychain
implements the same trait and is put in at `init` in `crates/app/src/main.rs`.

## Add a driver

Write a module next to `postgres/` and add it to `driver::ALL`. Nothing in the app names a
database. It needs

- a `Dialect`: start with `LexRules` for strings, quotes, and comments. The splitter, the
  quoting helpers, and the read-only check all build on it.
- `Driver`: `parse_url`, `connect`, `introspect`, and `resolve_columns`.
- `DriverConnection::run`, which runs one statement and passes everything to `Output`:
  `start_result`, `row`, `notice`. `Output::row` returns when the next row is wanted; that is
  the paging. `Output::next` waits for the server or a cancel, whichever is first. Return
  only when the server is entirely done, or a late cancel could hit the next statement.
- `Capabilities` for what the interface should leave out.

Open streams only through `transport::for_params`, and use `Transport::reopen` for the cancel
request, so that both take the same way. Values are passed on as the server's own text.
Names for messages come from `ConnectionParams`, never from the URL, which can hold a password.

SSH goes into `transport/ssh.rs` and encryption into `transport/tls.rs`. Until then,
connections that ask for either are refused, never quietly downgraded. `COPY` data needs a
new method on `DriverConnection`.

### Catalog

`Catalog` is shared by completion, DDL, diagrams, and comparison. Add fields there with
`#[serde(default)]` rather than keeping a separate model in a feature. Read in few large
queries, not one per table: `cargo run --release -p otterbase-core --example catalog`
measures it with 10,000 tables.

## Tests

- Pure logic: `#[cfg(test)]` next to the code.
- Against a server: `crates/core/tests`, with the helpers in `common`. They are skipped
  without `OTTERBASE_TEST_URL`. Create objects in a schema of the test's own.
- Store: `crates/store/tests`, on a temporary folder or `Store::in_memory()`.
- The app: `TestApp` in `crates/app/src/tests` runs all of it in a window without a screen.

```rust
#[gpui_kit::test]
fn opens_a_tab(cx: &mut TestAppContext) {
    let mut app = TestApp::start(Store::in_memory(), cx);
    app.press("ctrl-t");
    app.input("select 1");
    assert!(app.update(|_, cx| shell::active::<QueryEditor>(cx)).is_some());
}
```

Use `app.wait(|window, cx| ...)` for anything from another thread. These tests don't see
colors or overlaps, so look at a screenshot as well. In dark mode too: the driver command
`appearance dark` switches.

Run `otterbase --bench` after changing the shell, the grid, the editor, or the tree.
