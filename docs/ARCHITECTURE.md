# Architecture

Where things go, and how to add to them. Read [DEVELOPMENT.md](DEVELOPMENT.md) for the
rules first.

## The three crates

| Crate | Job | Must not |
| --- | --- | --- |
| `crates/core` | Drivers, sessions, SQL splitting, catalog. Runs on its own threads. | know about any interface |
| `crates/store` | Everything kept on disk, in one SQLite file with its own thread. | write a password to its file |
| `crates/app` | The window. | block, or talk to a server except through `core` |

`core` and `store` don't know each other, except that `store` saves `ConnectionProfile`.
Both answer through channels (`Pending`, `Reply`, `Query::events`) that any async code can
wait on. `recv_blocking` is for tests only.

```
crates/core/src
  driver/      Driver, DriverConnection, Capabilities, and the list of drivers
  dialect/     Dialect: quoting, splitting, keywords, type categories, redaction
  session/     Session: the only way to run a statement; paging, cancel, log
  catalog/     the model of what a database contains, and the search for names in it
  data/        rows as text, files, and SQL; filters; saving changed rows
  ddl/         DDL written from the catalog, comparing catalogs, and running the changes
  admin/       sessions, metrics, plans, roles, maintenance, value search: the trait and its model
  compare/     what differs between two schemas or tables, making it the same, copying tables
  transfer/    export, import, backup, and test data, as jobs that are plain data
  schedule/    when a job runs, what it does, and which of its files may go
  mail.rs      mail over SMTP
  chart/       charts from rows: reading, grouping, axes, shapes, and SVG
  diagram/     tables and relations as boxes and lines: layout, routing, SVG, and PNG
  model/       tables planned in a file, and how they differ from a database
  geo/         shapes on a map: reading, places, drawing, borders, and tiles
  sql/         understanding SQL without a server: analysis, checks, names, completion, format
  rename.rs    which functions and scripts name an object, and their text with another name
  client.rs    the database's own command line program, ready to start
  transport/   byte streams: direct, through SSH, encrypted with TLS
  postgres/    the first driver, including introspection and administration
  mysql/       MySQL and MariaDB, with its own client for the network protocol
  sqlite/      SQLite, compiled in, with a thread for each session
crates/store
  migrations/  one file per change
  src/         one file per table: connections, history, snippets, documents, ...
               secrets and keychain are the exception: they never touch the file
crates/app/src
  registry/    what features can plug in
  features/    one module per feature
  state/       connections, catalogs, jobs, notices, setting values
  shell/       window, dock, tabs, saving and restoring
  ui/          views and helpers that several features use
  guard.rs     asks before SQL changes production
  cli/         the command line mode, which opens no window
  schedule/    runs scheduled jobs without a window, and tells the system about them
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

A script isn't wrapped in a transaction. Each statement stands alone, as in `psql`. With
`Request::begin`, the session opens a transaction before a statement if none is open; that is
manual commit. `Session::transaction()` is what the server last reported, never a guess.

### Results that wait

The server sends rows only as they are wanted, and an unfinished result blocks its session.
So only the last result of a run can load more when you scroll. The others are cut off after
their first page, and the last one as soon as the session is needed again: for the next run, a
commit, or when its tab closes. That is `Query::finish`. Rows that arrived stay, pinned or not,
and the statement still takes full effect. `Query::cancel` and dropping a query do stop it.

To cut a query off, the server is stopped only if that changes nothing: `Dialect::only_reads`
has to agree, which knows the text, and `Driver::only_reads`, which looks up in the catalog
what views, row policies, operators, and casts call. That runs on the connection's own session
while the rest of the rows is already being read, so it costs no time if they are few. In
doubt all of them are read and thrown away.

### Runs from the editor

Every run goes through `QueryEditor::run_steps`: choose the text, ask for parameters, prepare,
`may_run`, connect, start. `may_run` gets the SQL as it will be sent, and hands it to the guard
described next.

### Ask before a change

Whatever changes data or a schema asks the guard first, whether the user wrote the SQL or a
feature generated it. In async code, and elsewhere:

```rust
if !guard::allows(connection, &sql, cx).await { return; }
guard::confirm(self, connection, &sql, cx, |this, cx| this.apply(cx));
```

`confirm` calls the closure at once if nothing has to be asked, or after the user agreed, and
never if they didn't. Pass exactly the SQL that will run, all statements in one text. What it asks
depends on the connection's environment:

| | Production | Staging | Others |
| --- | --- | --- | --- |
| Any change | asks | | |
| `UPDATE` or `DELETE` without `WHERE`, `DROP`, `TRUNCATE` | wants the connection's name typed in | asks | |

A read-only connection isn't asked about: `Session` and the server refuse the change. The
guard reads SQL with `dialect::risks`, which can't see what a function does when it is called.
Only the read-only mode is a lock.

`ui::environment_tag`, `ui::environment_tint`, and `ui::connection_color` mark whatever belongs
to a connection. Tabs get this by themselves if `Document::connection` returns it.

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
        .place(Place::new("In a query", |cx| ...)),
);
```

`place` says where the command works. Say it once there instead of checking inside of `run`:
the search for commands lists those that work now first and shows the word next to the others, menus
leave them out, and their shortcuts do nothing. Features with several commands keep a `const` with
their `Place`. Without one, the command works everywhere. The check runs often, so keep it cheap.

The id never changes. `secondary` is Ctrl, or Cmd on macOS. `context` limits the shortcut to
a key context, for example an editor. There it wins over a command without one. `menu` is for the menu bar of macOS and for the list of
shortcuts. There, entries of one group stand together and groups are sorted by name, hence the number.
The menu behind the otter only has the six entries in `MAIN_MENU`, and nothing is added to it.

The command also appears in Ctrl+P and in the list of shortcuts, where the user can change its keys. Never
write keys into a text; `commands::with_shortcut(text, id, cx)` adds them to a tooltip.

### Tab

Implement `Document` for a view and call `registry.document::<MyView>()`. Open one with
`shell::open::<MyView>(Saved { .. }, window, cx)`. Get the one in front with
`shell::active::<MyView>(cx)`. Use `shell::show_single` for tabs that exist once, like the
settings. New tabs open in the group of tabs the user works in.

Return a sentence from `closing()` if closing the tab would lose something; the user is asked
first. If that also gets lost by quitting, return `false` from `is_kept()`: the tab gets a dot,
and quitting asks, too. Changed rows and open transactions are such cases.

Emit `DocumentEvent::Changed` whenever `save()` or `title()` would return something else. The
shell then writes it to disk after a short pause, and on quitting. `open` must accept
`Saved::default()` and state from older versions. A tab of an unknown kind isn't shown, but
stays saved.

If the only tab of a group is split, a second one opens from `copy()`, which is `save()` unless
the document says otherwise.

### Panel at the side

Implement `Tool` and call `registry.tool::<MyPanel>()`. The command that shows it, with its
menu entry, comes for free. Tools stay at the sides and documents in
the middle, wherever they are dropped. The names of those at the bottom always stand below the sheet if
they are in `OFFERED` (`registry/tools.rs`). Any other tool, such as usages, only shows up once something
asked for it. The user may move a tool to another side, so use `shell::show_tool`
and `shell::tool` instead of assuming a place. None of them is named on the start page
without a connection, unless one is open or its `is_busy` says that something goes on in it.

### Entry in the object tree's context menu

```rust
registry.tree_action(TreeAction::new("Copy name", "3 copy", applies, run));
```

`applies` and `run` get a `TreeNode`: a connection, an object of its catalog, or a folder of
connections, which has no connection, or a group such as "Tables". The command palette offers it for the
selected object, too. `.on_double_click()` also runs it on a double click; the first that applies wins.
`.danger()` makes it red and the last one. The group decides which list it goes to if the menu gets too
long, see `list_of` in `object_tree/view.rs`. What is in the group `2 new` and applies to a
`TreeNode::Group` is also behind the "+" of that group. See [Menus](#menus).

### Setting

```rust
pub static PAGE_ROWS: Setting<u32> = Setting::new("query.page_rows", 10_000);
registry.setting(SettingRow::new("Queries", |_| number(&PAGE_ROWS, "Rows to load at once", ...)));
```

Read it with `PAGE_ROWS.get(cx)`. Any type that serde can handle works; `switch`, `choice`, `segments`,
`pixels`, and `number` build the usual rows. `.heading("Dark colors")` sets a row apart from
the others, for what needs more room than a line. Only values that differ from the default are saved. A
saved value that can't be read counts as the default. To react to changes, observe the
global `SettingValues`.

### Status bar

`registry.status(StatusItem { id, side, render })`, where `render` may return `None`. It stands in the
water at the bottom of the window.

## The look

`docs/DESIGN.md` says how everything should look, and `crates/app/src/ui` has the parts. A page is put
together from them and has no colors, letters, or button shapes of its own. Take
`features/table_data/document.rs` for a page, `features/transfer/export.rs` for a drawer, and
`features/history/panel.rs` for a panel as examples.

```rust
use crate::ui::{self, ActiveLook as _, Letters as _, Scene, size};
```

- **Colors** are roles: `cx.look().quiet`, `.sheet`, `.danger`. `ui/look.rs` says what each is for. Never
  write a color, and take one from `cx.theme()` only for what the toolkit draws. `Look::of` derives the
  roles from any scheme and makes them readable; a test checks 4.5:1 for all schemes. On `chosen`, only
  `text` can be read.
- **Letters**: `.page_title()`, `.part_title()`, `.title_font()`, `.body()`, and `.small_text()`.
- **Sizes**: `size(12.)` is 12 pixels that grow with the interface. `px` doesn't grow.

| For | Use |
| --- | --- |
| Buttons | `primary_button`, `plain_button`, `ghost_button`, `danger_button`, `icon_button`, `icon_toggle`. `button` only for a shape that none of them has |
| One of a few | `segments` if all of them fit, `Choice` in forms, `select_button` for a button with a menu |
| On or off | `checkbox` in forms, `toggle` for what takes effect at once |
| Text to fill in | `field`, `search_field`, and `form_row` for the label in front |
| A word about something | `tag` with a `Tone`, `environment_tag`, `keys_of` for the keys of a command |
| Something to know | `note` in a page or dialog, `banner` at the top of a page, `notices::error` for what just happened |
| Rows that aren't a result | `list_head` and `list_row` |
| SQL to read | `code_block` |
| Something set apart | `card` |

### A page

```rust
v_flex()
    .size_full()
    .child(
        ui::bar()
            .child(ui::primary_button("save", "Save"))
            .child(ui::ghost_button("check", "Check"))
            .child(ui::gap())
            .child(ui::menus::more_button("page-more", entries, cx)),
    )
    .child(content)
```

There is one bar, with one primary button at most. While something runs, “Stop” takes the place of what
started it. What is needed now and then goes behind the “…”.

A page around a grid turns the bar of the grid off with `has_page_bar` and puts `GridView::note` and
`GridView::tools` into its own.

While there is nothing on a page, it shows an otter with a sentence and the next step:

```rust
ui::empty(Scene::Dive, "Nothing found", "No table has this name.")
    .child(ui::plain_button("all", "Show all"))
```

`Scene` says which otter is for what. Without otters, which is a setting, the words stay.

### Dialogs and drawers

A question or a single field is a dialog: `ui::open_dialog` with `dialog_footer("Save")`, or with
`danger_footer(id, "Delete all rows")` for what can't be undone. `ui::ask_text` asks for a name. Don't use
`window.open_dialog`, which looks different.

A form with more fields is a drawer from the right:

```rust
let drawer = ui::Drawer::new("Export", move |_, _| form.clone())
    .about("sales.customers")
    .buttons(|_, _| ui::drawer_buttons("Export"))
    .on_ok(move |_, cx| submitted.update(cx, ExportForm::submit));
ui::open_drawer(drawer, window, cx);
```

It closes if `on_ok` returns true. Enter does the same as the button on the right, and Escape closes both
kinds. Focus the first field afterwards and call `ui::hold_focus`.

### Menus

Every menu is a list of `ui::menus::Entry`, which `ui::menus::fill` puts into a `PopupMenu`:

```rust
let mut entries = vec![Entry::new("Copy name", "copy", move |_, cx| { ... })];
entries.extend(Entry::command("grid.export", "file", cx));
entries.push(Entry::new("Drop…", "drop", drop).danger());
```

`fill` draws lines between groups and puts red entries last. With more than ten entries, those with the same
`.in_list("Maintenance")` get a list of their own, the longer ones first; "New table" is "Table" in a list
called "New". Leave out what can't work instead of graying it out; `Entry::command` returns
`None` by itself if the command doesn't work here. `Entry::list` opens a list next to it, such as formats.
Every menu gets as tall as the window and scrolls beyond that, so don't limit one yourself.

### The window

- `shell/title_bar.rs` draws the bar at the top, and only what the system leaves to the app: no window
  buttons where the system draws its own.
- `shell/skin.rs` draws the tabs, the sheet, and the names of the panels around the dock of the toolkit.
  The dock can't be read while it draws, so `look_up` notes what the skin needs before that.
- `shell/waterline.rs` draws the water. It moves as long as a `Work` from `state::work::start(cx)` is kept,
  and draws nothing by itself otherwise. Keep one for whatever the user waits for. Statements, grids,
  connections, and jobs do that already.
- Plain `div`s with an id are only found by tests and the driver after `.test_support()`.
  `list_row` and `segment` have that.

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
- `GridView::write` in `saving.rs` is the only place that saves. It asks `guard::allows` with
  the statements it is about to send. After a click on Save below the full preview it asks
  `guard::allows_seen` instead, which only insists on what needs more than a click.
- Results of a query tab share its `TabSession`, so that none of them keeps the session, and
  its transaction, when the tab lets go of it. They save on that session.
  `GridEvent::NeedsSession` makes the tab end a query that waits.
- Changed rows outlive a lost connection and are saved on the next one, provided that it has
  the same parameters.
- A result with changed rows stays when the next run begins, as if it was pinned.
- Commands call `GridView::settle` first, which takes over what is still being typed.
- Table tabs read only the start of values over 5,000 bytes. Anything that needs all of
  them, like copying and saving, goes through `with_whole_values`.

### Charts

`otterbase_core::chart` does all the work, without an interface: `ChartData::read` takes rows as
text, `suggest` picks columns, `prepare` groups, adds up, or samples them into a `Chart`, and
`Plot` turns that into shapes for a size. `Plot::hover` answers what is under the pointer, and
`Plot::svg` is the export. `Chart` carries the notes that say what was left out or summed up.
`ui::ChartView` draws one. The dashboard uses the same parts as charts from results.

### Maps

`otterbase_core::geo` works without an interface, too. `Geometry::read` takes the text of a value:
the hex of PostGIS, or what MySQL sends. Everything is then kept in meters of the web's map
(`Place`), or as it is if nobody knows where that would be. SRID 4326 and 3857 are computed here,
`to_degrees` asks PostGIS for all others. `sketch` leaves out what is too small to see at a scale,
which keeps thousands of shapes quick, and `Sketch::at` finds the one under the pointer.

`features/map` draws them. It never does more than draw and look up on the interface thread:
reading, coloring, and sketching happen in the background. A map follows a grid by its `RowId`s,
so it stays right when rows are sorted, filtered, or changed, and moves on to the next result of
the same editor. Tables show long values cut off, so it reads those shapes again as a whole.

The outline of the world, `geo/world.bin`, comes from Natural Earth and is made by
`scripts/world-outline`. `geo::tiles` fetches pictures of maps, but only if the user turned that
on. It keeps to the rules of OpenStreetMap: its own name in the requests, a cache that respects
what the server says, few connections at once, and nothing in advance. Never fetch from a real
tile server in tests.

### Lists that aren't results

`ui::record_table` and `ui::record_view` show a sortable list of structs that is read again
and again, such as sessions. Implement `Record`, whose key keeps the selection on the same
entry after a refresh.

### Diagrams

`otterbase_core::diagram` turns a catalog into a picture without knowing any screen:

```rust
let graph = Graph::read(&catalog, &Contents::schema("shop"));
let drawing = Drawing::new(graph, look.detail, &letters, look.spots());
```

- Do both on a background thread. The same tables always get the same places.
- Tables with a place in `Spots` keep it, and only the others are arranged around them. This is
  why a new table doesn't move the rest. `Look` holds the places, one set for each level of
  detail, with colors and groups. The store keeps it for each diagram.
- `svg` writes the same `Drawing` to a file, and `png` makes pixels of that.

In the app, `ui::diagram::DiagramView` paints a drawing and handles the mouse and the keyboard:
moving, zooming, choosing, the small map, and drawing a relation. It says what happened in a
`DiagramEvent`. `Camera` is the part to share for anything else that pans and zooms. The view
paints only what is on the screen, and only the lines of a table that moves are led anew.

### Virtual keys

A `VirtualKey` is a relation that only Otterbase knows. The store keeps them for each connection
and database, and `state::links` hands them out.

- `links::linked(connection, cx)` returns the catalog with them. Its `catalog()` makes a copy
  the first time, so call it on a background thread.
- `ForeignKey::is_virtual` tells them from real ones.
- Never put such a catalog into `State::catalogs`, and never hand one to `ddl`: the keys would
  end up in the database.
- `propose_keys` suggests some by names and types. `VirtualKey::check_sql` counts the rows that
  refer to nothing.

## Moving many rows

`otterbase_core::transfer` exports, imports, backs up, restores, and makes test data. A `Job` is
plain data: it can be saved as JSON and run by the window, the command line, or a schedule. It
never holds a password.

```rust
let mut running = Job::Export(export).start(connection);
while let Some(progress) = running.progress().await { .. }
let report = running.result().await?;
```

- A job runs on a thread of its own and may block there. It waits only through
  `Control::wait`, which ends when the job is cancelled, and tells how far it is with
  `Control::progress`. Dropping `Running` cancels it. `stop_all` is for the end of the program.
- `Job::sql` is what the guard asks about. Always pass it on before a job starts.
- Files are written under another name next to the target and renamed at the end, by `Output`.
  Nothing that fails or is cancelled leaves half a file, or harms the one that was there.
- `transfer::read` reads CSV, Excel, JSON, and XML row by row. `sample`, `guess`, and `convert`
  are what the preview of an import uses.
- Rows go in with `Session::copy_in`, which goes through the same gate as every statement, so
  read-only connections hold. `COPY` can't skip or update rows, so for that they go to a
  temporary table first. A driver without `COPY` leaves `copy_in` and `copy_out` alone.
- MySQL and MariaDB load with `LOAD DATA LOCAL`. Its warnings become errors, as the server would
  otherwise change values until they fit. `Dialect::refuses_bulk` notices that the server doesn't
  allow it, and inserts of many rows take over. `Dialect::bulk_takes` keeps out types that it
  would change. Making a table commits there, so the transaction of an import starts after it.

### Backups

`Driver::backup_tools` returns a `BackupTools`. For PostgreSQL that is `postgres/tools.rs`, which
picks the oldest installed `pg_dump` or `pg_restore` that fits the server. The programs never
see how to reach it: `Door` in the same file opens a socket in a private folder (`postgres/proxy.rs`)
whose other side goes through the connection's SSH tunnel and TLS. It also holds the environment
for them and a password file that only the user can read. Never put a password into arguments.

For MySQL and MariaDB it is `mysql/tools.rs`, with the programs of the same family as the server
if they are installed. `mysql/door.rs` goes further than its relative: Otterbase plays the server
until the program is in, without a password, and logs in on the real one itself. `--binary-mode`
keeps a script from using commands of the client, such as `system`. What `mariadb-dump` writes
about generated columns can't be restored into MySQL, so such a backup is refused.

`BackupTerms` has the words and the abilities of a database's programs, for the dialogs and the
command line.

### Comparing and copying

`otterbase_core::compare` has three jobs that need two databases. The connection of the job is
always the side that changes, and `Other` is the one that is only read.

- `schema` compares two catalogs. `SchemaPair` says which schemas belong together, `SchemaDiff`
  has an `Item` for each object. `choose` draws in what the chosen objects can't do without,
  `migrate` writes the way there and back with `DdlWriter::alter`. A rename is only suggested:
  until somebody accepts it, it is one object less and one more. Servers whose `is_same_ddl` is
  false, such as MySQL and MariaDB, are only compared.
- `Loaded` is a side: a connection, a `Snapshot` in a file, or a script. A script has to be run to
  be understood, so `Scratch` makes a database for it and drops it again in any case. A driver with a
  `Workbench` needs no server for that: SQLite runs scripts in memory, without access to any file.
- `rows` compares tables of any size with little memory. Both servers send their rows in the order
  of the key, and `RowDialect` writes that order so that all of them agree on it, whatever their
  collations. The client checks the order as it reads and stops if a server breaks it. Values are
  the same if they mean the same; what was treated like that is in the notes.
- `Spool` keeps the differences on disk. `Sync` loads them into temporary tables and changes the
  rows in one transaction, tables in the order of their foreign keys.
- `copy` finds a type for each column, lists what can't come along, and says for each row what
  doesn't fit. Nothing is changed silently. On PostgreSQL all of it is one transaction. MySQL and
  MariaDB fill tables under other names and rename them at the end. Then both sides are compared.
- A column of SQLite is a `Shape::Loose`: what its type means, and how it stores values (`Affinity`).
  Its values keep their kinds all the way (`loose.rs`). Between two files, `5` and `'5'` differ, and the
  same column written another way doesn't. Next to a server, a value counts as what the type means.
- While a file is written, no other session can read it, not even through another connection or an
  attached database. `Driver::same_file` finds such tables. The session that writes reads them itself,
  before anything changes, and keeps the rows in a temporary file.

`ui/diff` shows differences as a tree and two texts side by side, for any feature that has some.

### Command line

`cli/args.rs` has the arguments, `cli/jobs.rs` turns them into a `Job`. It runs before anything
that needs a display. Results go to standard output, everything else to standard error. The exit
codes are part of the interface: scripts rely on them, so never change one. They are listed in
`otterbase --help`.

In the app, `features/transfer/run.rs` runs any `Job` with the guard, progress, and a notice, and
keeps what became of it for the panel “Transfers”. A dialog gives it `run::again`, which opens the
dialog as it was after a failure.

### Scheduled jobs

A `Schedule` in the store holds a `Plan`: when it runs (`When`), its steps, and who gets a mail.
Each `Step` is a `Job` with a connection. `otterbase schedule run ID` does the work, for “Run now”
as well as for the system, so both do the same. All that the system knows is the number of the job.

- `schedule/system` makes the system start jobs. `System` is the trait for it. `systemd.rs` writes
  user timers, `launchd.rs` agents, and `task_scheduler.rs` tasks. Tests and the hidden display use a
  fake, `scripts/test-systemd` a real systemd in a container. Never try it on the user's own.
- launchd and the Task Scheduler can't be told every time exactly, so they start some jobs too often.
  `told_at` says so, and `schedule run --by-timer` asks `is_due` before it does anything.
- Nobody can answer a question while a job runs. So `unattended_keychain()` fails at once if the
  keychain is locked, and nothing else may ask either.
- What needs a question in the window needs an agreement here. `Work::read` finds out what a step
  is about to do, and `fingerprint` stands for the job, the server, and the SQL. The editor asks
  and keeps that. If it isn't the same any more when the job runs, the step is refused.
- A lock on a file keeps a job from running twice. It goes away with the process.
- `keep` deletes old files, but only those that this very step wrote and nobody changed since:
  the store has their checksums.
- A job has to work again and again. `features/schedule::add` lets an import create its table only
  if it is missing, and change the rows it knows if the new table has a key. `Step::job_at` and
  `Generate::go_on` give each run of test data other rows, with numbers that count on.

`mail::send` is the only thing that sends mail. It runs only for a job whose plan says so, or for
the button in the settings.

## App-wide state

`State::global(cx)` has these entities. Subscribe to them instead of polling.

- `connections`: saved connections and their folders, which are open, and which is active.
  `open` returns a receiver for the `Connection`. A lost one is opened again by itself, but no
  statement is ever repeated: after `Closed { lost: true }`, wait for `Opened` and take new
  sessions.
- `catalogs`: the latest `Arc<Catalog>` of each open connection. Snapshots never change, so
  take one to a background thread freely. `want_schema` reads a schema unless it is there.
- `jobs`: work the user can watch and stop.
- `notices`: `notices::error(title, message, cx)` tells the user something. An error goes by
  itself after 15 seconds, unless the pointer is on it, and “Notices” in the history lists the
  latest ones. `notices::trouble` is for a connection, and goes once that is open again.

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

### Panics

A panic on any thread leaves a report in the folder `crashes`, see `crash.rs`, and `features/crash`
tells the user at the next start. The message goes through `crash::redact` first. Arguments and the
environment are never written. The hook runs while the program dies: what panics in there ends the
program without a report, so it has no `unwrap` and cuts no text by hand.

Work on another thread that panics closes its channel. Whoever reads it must say so, and not wait.

## Add something to the store

Add a file `crates/store/migrations/YYYYMMDD_HHMM_<name>.sql`; nothing lists it by hand.
Migrations are remembered by name, so two branches can meet in any order. Two rules follow:

- Never change or rename a file that was merged. Add another.
- Don't rely on a file from a branch that isn't merged.

Then add a file in `crates/store/src` in the style of `snippets.rs`. Every method hands a
closure to `Store::run` and returns a `Reply`. Pass replies of writes to `notices::report`,
so that a full disk doesn't go unnoticed.

### Passwords

Passwords only ever go into `Secrets`. `keychain()` returns the one of the system: the Secret
Service on Linux, the login keychain on macOS, and the Credential Manager on Windows, which takes no
secret longer than 2560 bytes. `NoSecrets` stands in elsewhere.

`Vault` puts a memory in front of it and follows the connection's `Remember`: in the keychain,
until Otterbase quits, or never. A keychain can wait for the user to unlock it, so the app only
calls the vault on another thread, in order for each connection. A password is kept once it has
opened a connection, or when the user typed it into the form and saved.

Each secret is kept in one piece with the server it is for: `ConnectionParams::password_target`
and `ssh_target`. If the host, port, user, or way there is different now, the vault only says
that something is outdated, and the question tells the user why it is asked. Credentials that
don't come from the vault, such as those of an open connection, go through
`Credentials::moved` before they are used with other settings. Never merge them without it.

`Password` doesn't show itself in `{:?}`. Call `reveal` only where it is handed on.

## Add a driver

Write a module next to `postgres/` and add it to `driver::ALL`. Nothing in the app names a
database. It needs

- a `Dialect`: start with `LexRules` for strings, quotes, and comments. The splitter, the
  quoting helpers, and the read-only check all build on it. `Vocabulary` has the words
  that completion offers. `only_reads` must say no to anything that isn't known.
- `Driver`: `parse_url`, `connect`, `introspect`, `resolve_columns`, and `only_reads`.
- `DriverConnection::run`, which runs one statement and passes everything to `Output`:
  `start_result`, `row`, `notice`. `Output::row` returns when the next row is wanted; that is
  the paging. `Output::next` waits for the server or a cancel, whichever is first. Return
  only when the server is entirely done, or a late cancel could hit the next statement.
- `Capabilities` for what the interface should leave out.

Open streams only through `transport::for_params`, and use `Transport::reopen` for the cancel
request, so that both take the same way. Values are passed on as the server's own text.
Names for messages come from `ConnectionParams`, never from the URL, which can hold a password.

A database that is a file has no host, port, or password: `Driver::is_file` says so, and
`ConnectionParams::file` has the path. `file_endings`, `starts_file`, and `create_file` do the rest
for the app. Look at a file that could be a database only through `driver::read_start` and
`driver::by_file`; see [SQLite](#sqlite) for the reason. `Driver::watcher` tells what other
programs do to it.

`copy_in` and `copy_out` move many rows at once, and `Driver::backup_tools` knows the programs for
backups. Both are optional.

### The database's own programs

`Connection::client` prepares `psql`, or what `Driver::client` names, to connect the way the
connection does. `postgres/door.rs` does the same for `pg_dump`: a `Door` is a private socket that
leads through the connection's SSH tunnel and TLS, with the password in a private file. The
password is never an argument. The door closes when it is dropped, so keep it while the program
runs. `features/terminal` draws the program with GPUI; `alacritty_terminal` runs and
understands it.

For MySQL and MariaDB, `mysql/client.rs` does it with the door that backups use. Otterbase plays
the server at a private socket until the program is in, and logs in on the real one itself. So the
program needs no password and never sees one. The user's option files count in the terminal, as
for `psql`, but where to connect is an argument and comes after them.

For SQLite, `sqlite/client.rs` only has to name the file, and opens it with the same settings.

### Encryption and SSH

`transport/tls.rs` follows libpq's `sslmode`, including its files in `~/.postgresql`. A
connection is never quietly less protected than its settings ask for.

`transport/ssh.rs` starts the system's `ssh`, one process per connection, and forwards a socket
in a private folder to each database host. All sessions and cancel requests share it. Host keys
are checked by `ssh` as usual, and never switched off. The process ends with the connection, and
with the app even if that crashes.

`ssh` asks its questions through `SSH_ASKPASS`, which is this same program: it is started with
a socket in its environment, and `askpass::answer_if_asked`, the first line of `main`, passes
the question on.

### Questions while connecting

`Core::open_with` takes `Prompts`. Whatever needs an answer, from the driver or from `ssh`,
sends a `Prompt` there and waits; time the user takes doesn't count towards the timeout. Dropping
a prompt declines it. `Core::open` has nobody to ask and fails instead. The app shows them in
`features/connections/prompts.rs`.

### MySQL and MariaDB

One driver serves both. `mysql/stream.rs` and `mysql/packets.rs` speak the text protocol
themselves, because the usual clients open their own streams or read results to the end when
they are dropped; `mysql_common` only does the handshake and the login methods. A few things
work differently from Postgres:

- A schema of the catalog is a database. `use name` is what the search path is there.
- The server has no portals. A result waits because nobody reads its socket, so the session
  sets `net_write_timeout` high enough that the server doesn't give up.
- Cancel sends `kill query` over a second connection to the same server and waits for the
  answer before the statement counts as done, so it can't hit the next one.
- Definitions commit. The transaction state comes from the flags in each answer of the
  server, and from a ping after an error, which carries none.
- Read-only is `set session transaction read only`. As functions can switch that off on
  MariaDB, it is set again before every statement, and the dialect refuses whatever it
  doesn't know to only read.
- `ANSI_QUOTES` and `NO_BACKSLASH_ESCAPES` are switched off for the session, because they
  change how SQL is read.
- Without encryption, a password is only encrypted with the server's own key if that key can't
  come from somebody else: on this machine, through a tunnel, or if the connection's settings
  allow it. Otherwise connecting fails and says what to do.
- `information_schema` isn't read in one snapshot, not even in a transaction. A read that finds
  a table without the indexes its columns speak of is done again (`mysql/introspect`).
- A function and a procedure can have the same name and arguments, so `Schema::routine` wants
  the kind.
- `Driver::default_schema` is the database of the connection, where Postgres means `public`.

### SQLite

SQLite 3.54.1 is a part of the program, through `rusqlite` with `bundled`. JSON, FTS3 to FTS5, R*Tree,
`dbstat`, `stat4`, and `soundex` are on. `regexp` is ours. Extensions can't be loaded.

- **Never open a database file yourself**, not even to read a few bytes. On Linux, closing it lets
  go of all locks that this program has on it, in the middle of the transactions of other sessions.
  `sqlite::is_database` asks SQLite instead.
- Every call blocks, so each session has a thread (`worker.rs`), and rows come through a pipe that
  holds a few batches. Cancel is `sqlite3_interrupt`, and also ends the wait for a lock.
- A result that nobody reads on would lock the file for others. After 0.3 s, outside of a
  transaction, the next rows go to an unnamed temporary file, and then the statement is ended. If
  more is wanted, it runs again and skips what is known, as long as nobody has written since.
- Any column can hold values of any kind, so rows carry the kind of each (`Stored`, `Storage`). Pass
  it on when a value is copied, saved, or written: `5` and `'5'` are different.
- `Dialect::examines_freely`: SQLite compiles what is typed and says what is wrong. The shared checks
  only add warnings (`Grammar::only_warnings`).
- `alter table` does little. `sqlite/ddl` tries a change in an empty copy in memory (`scratch.rs`),
  edits the text of the definitions so that comments and spelling stay, and makes the table again
  the way sqlite.org describes where it has to. It counts rows and broken references before and
  after, in the same transaction, and takes all of it back if they differ.
- `.backup` and `.restore` are statements of our own (`copy.rs`), so that a copy of the whole
  database goes through the session, the log, and the guard like anything else.
- `watch.rs` looks at the size and time of the files each second, and only then asks for
  `data_version` and `schema_version`. A connection whose file was deleted or replaced is closed, as
  whatever it writes would be lost.

### Catalog

`Catalog` is shared by completion, DDL, diagrams, and comparison. Add fields there with
`#[serde(default)]` rather than keeping a separate model in a feature. Read in few large
queries, not one per table: `cargo run --release -p otterbase-core --example catalog`
measures it with 10,000 tables.

An `ObjectRef` names any object, and `Introspect::object` reads all that its DDL needs. `NameIndex` finds names that are
only half typed. `Connection::usages` asks the server what depends on an object and searches the
bodies of views and functions; `Evidence` tells which of the two it was. `Connection::sizes` is
apart from the catalog because it is slow on large schemas.

### DDL

`dialect.ddl()` gives a `DdlWriter`, if there is one for the database. `create` writes one object
with everything that belongs to it, `create_all` the whole catalog in an order that works. `column`
is a column as `CREATE TABLE` and `ADD COLUMN` want it. The result is a `Script` of single statements, so that a
preview can show them and a migration can run them one by one. Whatever the writer needs has to be
in the catalog, never in the answer of `SHOW CREATE`: the tests write a database, run the DDL in an empty one, and compare both catalogs.

MySQL and MariaDB keep the `sql_mode`, collation, and time zone of whoever creates a routine,
trigger, event, or view. Their scripts set these for each object and restore them at the end. If a
statement has a `;` in its body, `Script::delimiter` makes the text use `DELIMITER`, which both
our editor and the `mysql` program understand. Users are written locked, as passwords can't be read.

### Changing a schema

`DdlWriter::alter` compares two catalogs and returns the way from one to the other as a `Plan`,
or `None` if the database can't do it yet.

```rust
let plan = ddl.alter(Change { from: &now, to: &wanted, renames: &renames, options: &options })?;
let apply = ddl::apply(&connection, plan, Some(Baseline { what, catalog }));
```

- It works for a single table as well as for whole schemas. Nothing but the catalogs counts, so
  both have to be read with the same `Introspect`, or one be made from the other.
- A name that is only in `Renames` is a rename. Without it, the old object is dropped and a
  new one is created.
- Each `PlanStep` has its warnings: what is lost, rewritten, blocked, or may fail. Ask before a
  plan with a `Warning::is_serious` runs. `recreated` says what is dropped and made again.
- `alone` marks what can't run in a transaction. `transactions` groups the other steps.
- `apply` reads the objects again in its first transaction and stops with `Changed` if somebody
  else was faster. `Failed` says how many steps are final. Reading lets go of locks after a
  moment, so it is done again while somebody is busy; the steps themselves wait longer.
- `act` writes what isn't a difference: copying, emptying, dropping, partitions, extensions,
  schemas, and databases.
- `TableDesign` is a table while somebody changes it. Columns go by a key that stays, and
  `names` holds what they are called. `define_index` and the like write the SQL of a part anew
  after it has changed. A new part has to set `validated`. `rebase` puts the changes on top of
  what the server has now. `TypeDesign` does the same for types, and `Changed` for the rest.
- `save_text` makes a plan from the text of a view, routine, trigger, or rule, and
  `place_in_text` finds the place of an error in it. `TextPlan::otherwise` drops the object and
  makes it again with all that depends on it, for when the server refuses to replace it.

The Postgres part is in `postgres/ddl/alter`: `fates.rs` decides what can stay, `tables.rs`,
`columns.rs`, and `objects.rs` write the steps, and `ddl/order.rs` sorts them. Another database
implements `DdlWriter`. The interface needs `alter`, `act`, `name`, and `read_name` from it, offers
changes only if `can_alter` says so, and shows only what `features` says there is.

MySQL and MariaDB share `mysql/ddl`. `Connection::ddl` gives the writer for the server at hand, as
they differ in much. `table.rs` joins the changes of a table into one ALTER TABLE and says which
of them copy it or block others, `alter.rs` puts the steps in order, and `objects.rs` writes the
rest. What is different there:

- Every step is final, so all are `alone`. Settings of the session are marked `session` and don't
  count as steps.
- MySQL can't replace routines, triggers, and events. The new one is made under another name first,
  or the step has a `Rescue`, which puts the old one back if the new one fails. `restored` in
  `Failed` says how that went. Definer, `sql_mode`, character set, and grants stay.
- MariaDB leaves the old table behind if one statement copies and renames it, so renaming is a
  statement of its own there.
- MySQL gives expressions and some bodies in a broken encoding. `mysql/introspect/repair.rs` reads
  them right.

A new rule needs a case in `crates/core/tests/fixtures/alter.sql`. The test runs each case there
and back, from nothing and to nothing, and compares the result with the target.
`OTTERBASE_ALTER_CASE` picks one. The same test makes random pairs: `OTTERBASE_ALTER_PAIRS` says
how many, and `OTTERBASE_ALTER_SEED` repeats one. `alter_mysql.sql`, `mysql/alter.rs`, and
`mysql/random.rs` do the same for MySQL and MariaDB, and also measure whether a step copies the
table or blocks others as it says. `chosen.rs` next to each of them makes only some of the
differences, and takes them back.

In the app, `features/design` has the tabs (`table`, `text`) and the dialogs (`objects.rs`).
`Form` shows a model as fields, `ask` is a dialog with a form and the SQL it leads to, and
`Runner` is the only place that runs a plan. It asks the guard. A tab locks itself from saving
until it has read the object again, or what is typed meanwhile would be lost.

### Models

A `model::Model` is a `Catalog` that somebody plans, with the names things had before and the
`Look` of its diagram. `to_text` writes it as JSON with one line for each column and key, always
in the same order, so that changes read well in git.

- `design` and `changed` take a table out as a `TableDesign` and put it back. The app edits it
  with the same `Sheet` as the table designer.
- `Comparison` compares a model with a catalog that was read with definitions. `plan` returns
  what the database needs, which runs through `Runner` like any other change, and `take` changes
  the model instead.
- A server writes types, defaults, and conditions in its own way. After a plan has run, `settle`
  takes that over, or the same tables would differ again.
- `script` makes everything in an empty database.

Models are offered for each database whose writer says `can_alter`.

### Administration

`Driver::administration` returns an `Administration`, if there is one for the database. Every
method has a default that says the database can't do it, so a driver can start with a few.
`Capabilities` tells the interface what to offer.

- Whatever changes something returns SQL and never runs it. The interface shows it, asks the
  guard with it, and sends it through a `Session`.
- What it reads for itself runs after `prepare`, which limits how long a query may take.
- Role changes and grants are differences for one role, unlike the DDL writer, which writes whole
  objects. A password in them is already hashed when the SQL is made.
- `explain` builds the statement, `read_plan` reads the answer into a `Plan`, and `plan_tips`
  judges it with the `PlanFacts` about its tables. The rules are in `postgres/admin/tips.rs`,
  with tests for when they speak and when they stay silent.

`Terms` says what a server calls things and which numbers it has: the charts of the dashboard, the
columns of lists, and what can be granted. Add to it rather than asking which database it is.

`mysql/admin` serves MySQL and MariaDB. They differ more than their names suggest:

- MySQL gives a plan as a tree, in text or JSON depending on its version, and `explain analyze`
  never changes rows. MariaDB has JSON of its own, and `analyze` runs the statement, so one that
  writes is rolled back afterwards, and refused for tables such as those of MyISAM, which can't
  take anything back. `plan_tree.rs` and `plan_blocks.rs` read the answers.
- Locks come from `performance_schema` on MySQL and from `information_schema` on MariaDB. What a
  user may not see is said in `hidden`, together with the grant that is missing.
- The statistics of statements need the performance schema, which MariaDB has off by default.
  `Statements::Off` carries the steps to turn it on.
- Accounts are `user@host`, and roles are accounts on MySQL but not on MariaDB. Only `show grants`
  tells all privileges, so `roles.rs` reads its text.

In the app, `features/admin` polls through `poll.rs`, which stops while its tab isn't visible.
`admin::open` opens a section, `explain::open` a plan, and `value_search::open` the search.

### The debugger

`Driver::debugger()` gives a `Debugger`, if a database has one. `start` returns a `Debugging`, which
takes `Command`s and tells `Event`s (`core/src/debug.rs`); dropping it ends everything on the server.
The tab is `features/debugger`. `debug::stop_all` runs before the app quits.

For PostgreSQL it uses the `pldbgapi` extension (`core/src/postgres/debug`), with sessions of its own:

- The **target** runs the call, in a transaction that waits for Keep or Undo at the end. When
  waiting for a call of others, the target is their session.
- The **proxy** tells the target what to do. It has the breakpoint at the start of the routine.
- The **holder** only has the user's other breakpoints. The extension can't take a breakpoint away
  from a target that is attached, but they all go when their session ends. So removing one means
  closing the holder and opening another.

The extension is easy to break, so these rules matter:

- Only select a frame in which the debugger has stopped. Reading any other crashes the **server**
  after a few times. `Track` keeps count of what is safe, and the tab says so for the others.
- Nothing may interrupt the proxy while it waits for the target: no timer (`statement_timeout`, or
  the one for statistics that starts when a session is idle outside a transaction). A timer that is
  already running goes off even after the setting is 0, so after attaching it is slept through.
- Signals of the server interrupt it as well: new settings, or anybody who creates or drops a
  database. `Proxy::recover` reads the answer that was left if a step had been running for a while.
  Otherwise half an answer may be waiting, which the extension can't cope with, so the debugging
  ends and says why.
- The wait for a target ends in rounds, as the server only notices between statements that the app is
  gone. A round can end right after a target was accepted, whose number is lost then, and which would
  wait forever. So the statement also takes an advisory lock on the number, which outlives it. If the
  round ends in the middle of the first message, which takes far less than a millisecond, the wait
  starts over, and that one call goes on without a stop.
- The proxy has to `settle` the target before it goes away. With the wrong `errno` left over, the
  target would read from the closed connection forever, and not even `pg_terminate_backend` ends it.
- Waiting for a target takes turns with a short time limit. A waiting proxy doesn't notice that the
  app is gone before its statement ends.
- Every command to the target takes about 80 ms, so stops that nobody asked for are expensive.
- There are 50 places for debugged sessions on the whole server. The extension keeps the place of a
  call that ended well, and without one, a call runs without any stop. So `Actor::reserve` takes the
  place with an empty `DO` block (function 0, the only block that a read-only session
  may send) before the call, and `Actor::release` runs that block again when the proxy is gone, as only a failed connection frees a place. The sessions of others
  can't be made to do that, so a server that debugs many of them needs a restart at some point.
- There is room for about 20 breakpoints on the whole server, and only superusers may set them.

## Understanding SQL

`otterbase_core::sql` works on half-typed text, on any thread. All positions are byte ranges
into the text that was passed in.

```rust
let analysis = analyze(sql, statement.range, dialect);
let scope = analysis.scope_at(cursor);
let resolver = Resolver { analysis: &analysis, catalog: &catalog, search_path: &path };
```

- `Analysis` has the scopes (one for each query, inside each other) with their CTEs, tables,
  aliases, and clauses, and every reference to a table, column, or function with its range.
  `reference_at(offset)` finds the one under the cursor.
- `Resolver` looks references up in a catalog: `table`, `columns`, `column`, `routines`. It
  tells where a column comes from, also through subqueries and CTEs. Error checks, going to a
  definition, and renaming should build on it instead of reading SQL themselves.
- `check::check` finds mistakes and offers fixes. A wrong alarm is worse than a missed mistake, so
  it only speaks where the statement matches `Dialect::grammar` as a whole; without one, it is
  silent. `Touched` is what a script or session has made or changed itself, which the catalog can't
  know. `crates/core/tests/check.rs` runs it over valid SQL and compares it with the server:
  add a line to `fixtures/valid.sql` for every wrong alarm.
- `navigate::Script` answers what the name at a place is: its definition, description, uses, and
  the edits that rename it. It refuses to rename what it doesn't understand.
- `complete(&Request)` gives the completion list. `cargo run --release -p otterbase-core
  --example completion` measures it with 10,000 tables.
- `format` returns `None` rather than text that could mean something else.
- `parameters` and `fill` find and replace `:name`, `$1`, and `${name}`.

In the app, `features/query/problems.rs` checks after a short pause, on another thread, and only
the statements that changed. The catalog can be old, so before it says that a name is unknown it
asks the server with `Dialect::names_query`, and reads what is outdated again. `Session::examine`
lets the server read a statement without running it. That is off by default, since servers may write
mistakes into their log. `features/query/names.rs` has everything about the name at the cursor.

MySQL and MariaDB have a parser of their own in `check/parse/mysql.rs`, and `MySqlRules` in the
grammar says what the server at hand knows. `fixtures/valid_mysql.sql` and its relatives hold what
must stay without a mark. `tests/mysql/checking.rs` also breaks each statement in many ways and
asks the server about every error found. Preparing a statement can run functions there, so
`mysql/examine.rs` decides which ones the server gets to see.

`Connection::naming` finds the code that has to change with the name of an object. On Postgres,
`Dialect::rename` writes the statement. Where the server doesn't follow names into code,
`Naming::plan` makes a `Plan` with everything in it: `DdlWriter::code` finds the body in a
definition, and new texts are tried under another name before anything changes. For each definer
that a rename sets, something empty is made first, as only some users may do that. A name that
exists is refused by `Changed::is_taken`, because a plan would drop what has it.
`features/rename.rs` shows all of it before it runs.

## Windows and macOS

What differs between systems is behind one interface with a file for each, so that nothing else asks
where it runs:

| In `crates/core/src` | Linux | macOS | Windows |
| --- | --- | --- | --- |
| `private.rs`: files that only the user may open | modes | modes | access lists |
| `socket.rs`: `Listener`, for programs of PostgreSQL | Unix socket | Unix socket | Unix socket |
| `socket.rs`: `PipeListener`, for our own and those of MySQL | Unix socket | Unix socket | named pipe |
| `process.rs`: `Group`, a program that ends with us, with all it started | parent death signal | a watching shell | job object |
| `transport/ssh`: how streams get through `ssh` | forwarded socket | forwarded socket | one `ssh -W` for each |

- Never listen on a TCP port in place of a private socket. Every user of the computer could connect.
- The `ssh` of Windows can't forward sockets. So each session has an `ssh` of its own, and its
  streams are the input and output of that. It can't lead to a socket on the far side. Tests do the
  same on Linux if `OTTERBASE_TEST_SSH_STREAMS` is set.
- What a system lacks isn't offered, or an error says what is missing. Nothing fails silently.
- The menus are at the top of the screen on macOS, see `registry/macos.rs`. Write `secondary` for Cmd
  or Ctrl.
- `otterbase.exe` is a program with windows, and a shell doesn't wait for those. `crates/console`
  becomes `otterbase.com`, which does.
- `scripts/icons` makes all pictures in `assets/icon` from the two SVG files there. X11 gets the icon
  from the program, Wayland from the `.desktop` file that has the name in `app_id`, Windows from the
  resource in `crates/app/build.rs`, and macOS from the bundle.

## Tests

- Pure logic: `#[cfg(test)]` next to the code.
- Against a server: `crates/core/tests`, with the helpers in `common`. They are skipped
  without `OTTERBASE_TEST_URL`. Create objects in a schema of the test's own.
- Administration: `crates/core/tests/admin.rs` and `features/admin/tests.rs`, against the servers
  from `scripts/test-admin`. They are skipped without `OTTERBASE_TEST_ADMIN`. For MySQL and
  MariaDB it is `crates/core/tests/mysql_admin` and `OTTERBASE_TEST_ADMIN_MYSQL`.
- Encryption and SSH: `crates/core/tests/tls.rs` and `ssh.rs`, against the servers from
  `scripts/test-conn`. They are skipped, and say so, without `OTTERBASE_TEST_CONN`.
- MySQL and MariaDB: `crates/core/tests/mysql`, where each test runs on both, and
  `mysql_tests.rs` or `tests/mysql.rs` next to the features of the app. Backups need the programs of both in
  `OTTERBASE_TEST_MYSQL_TOOLS`.
- SQLite: `crates/core/tests/sqlite` and `sqlite_tests.rs` in the app. They need no server and always
  run. `rebuild.rs` makes random tables and changes them at random, there and back, and compares every
  row and definition. `OTTERBASE_TEST_SEEDS=0..5000` runs more of them.
- Nonsense from outside: `noise_tests.rs` next to the readers of packets, shapes, files, and SQL
  breaks valid input at random and expects an error or an answer, never a panic or a loop. The
  helpers are in `crates/core/src/noise.rs`. `OTTERBASE_TEST_SEEDS=0..50000` runs more of them.
- A million rows: `crates/core/tests/million.rs` also checks the memory of its process. It takes
  about a minute in a debug build.
- Store: `crates/store/tests`, on a temporary folder or `Store::in_memory()`.
  The keychain is tested on a mock with a bus of its own, never on the user's.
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

Run `otterbase --bench` after changing the shell, the grid, the editor, the tree, or the checks.
`scripts/bench-check` does it and fails when a number is over its limit.
