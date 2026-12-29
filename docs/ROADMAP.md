# Otterbase roadmap

A fast, native desktop client for SQL databases.
It knows PostgreSQL, MySQL, MariaDB, and SQLite.

Status: every feature below works on Linux, except for those without a tick. Windows and macOS pass
their tests, but nobody has used them yet.

## Stack

Decided: a Rust core and a native interface, using only open source parts under permissive
licenses. No Electron, Tauri, or any other webview, including for single panels.

| Part | Choice | License | Why |
| --- | --- | --- | --- |
| Interface | GPUI | Apache-2.0 | The GPU-drawn toolkit behind the Zed editor; Linux, Windows, and macOS |
| Components | GPUI Kit | Apache-2.0 | Virtual data table, SQL editor with completion and diagnostics, docking, charts, themes |
| Core | Rust library without any interface code | | Shared by the app and the command line mode |
| SQL parsing | Our own lexer and parsers | | Completion needs a reader that never fails on half-typed SQL; checks need one that gives up rather than guess; the server can be asked as well |
| Postgres driver | tokio-postgres | MIT or Apache-2.0 | Streaming, COPY, and cancel, on connections we open ourselves |
| MySQL driver | Our own client on mysql_common | MIT or Apache-2.0 | mysql_common does the login; rows, paging, and cancel are ours, as no permissive client takes our streams |
| SQLite driver | SQLite 3.54.1 with rusqlite, compiled in | Public domain, MIT | No server, so each session has a thread of its own |
| Local storage | SQLite with rusqlite | Public domain, MIT | Connections, history, saved queries, and tabs; never passwords |
| Encryption | rustls with aws-lc-rs | Apache-2.0, ISC, MIT, and BSD-3-Clause | TLS in Rust |
| SSH tunnels | The system's OpenSSH | not shipped | Respects `~/.ssh/config`, agents, hardware keys, and jump hosts |
| Passwords | System keychain, with oo7 on Linux, security-framework on macOS, and the Credential Manager through windows-sys | MIT or Apache-2.0 | KWallet or GNOME Keyring on Linux |
| Excel files | calamine to read, zip to write | MIT | Both row by row |
| JSON and XML files | serde_json, quick-xml | MIT or Apache-2.0, MIT | Read as a stream, numbers unchanged |
| Encodings | encoding_rs, chardetng | Apache-2.0, MIT, and BSD-3-Clause | What browsers use to read and to guess them |
| Compressed files | flate2, zstd | MIT or Apache-2.0, BSD-3-Clause | zstd is the reference library in C |
| Diagrams as PNG | resvg, png | MIT or Apache-2.0 | Draws the SVG that we write, so both files look the same |
| Test data from patterns | regex-syntax | MIT or Apache-2.0 | Understands regular expressions, so text can be made from them |
| Backups | The system's pg_dump and pg_restore | not shipped | Only they know every version of the server |
| Terminal | alacritty_terminal | Apache-2.0 | The emulator of Alacritty and Zed; we only draw it |
| Command line | clap, rpassword | MIT or Apache-2.0, Apache-2.0 | Help with examples; asks for passwords without showing them |
| Mail | lettre | MIT | SMTP with rustls, so no second TLS |
| Map tiles | ureq | MIT or Apache-2.0 | Small, uses our rustls; only runs if tiles are turned on |
| Borders on maps | Natural Earth 1:50m | Public domain | 200 kB, so maps work without the internet |

Alternatives considered: Slint is GPL or its own license; Iced and egui are permissive but
don't come with an SQL-grade editor and data table; Qt means C++ or a bridge to it.

Main risk: GPUI is below version 1.0 and changes its API between releases, and it needs a
recent Rust. Versions are pinned in `Cargo.lock` and `rust-toolchain.toml`, and upgrades are
done on purpose, one at a time.

## Speed targets

Measured in release builds with `otterbase --bench`. First results, from a hidden 60 Hz
display on the development machine, 2026-12-23:

| Action | Target | Measured |
| --- | --- | --- |
| Start to usable window | under 300 ms | 135 to 241 ms (2026-12-29), with other builds running; 486 ms on the very first launch |
| Drawing a frame while typing | under 16 ms | 1.4 ms busy on average |
| The same in a script of 10,000 lines, checked against 10,000 tables | under 16 ms | 2.1 to 3.0 ms busy on average, with other builds running; the check takes 10 to 25 ms on another thread, 1 to 3 ms after a change |
| Drawing a frame while scrolling 1 million rows | under 16 ms | 2.0 to 2.2 ms busy on average |
| A diagram of 500 tables with 625 relations, moving a table, going around, zooming | under 16 ms | 1.4 to 2.0 ms busy on average, with other builds running; it is there after 0.6 s, laid out on another thread |
| Memory when idle with one connection | under 150 MB | **no**: 185 to 189 MB (2026-12-29), two seconds after the catalog was read; 141 MB right after connecting, which is what was measured before |
| First rows on screen after the server sends them | under 50 ms | 17 to 19 ms typically, 25 ms for the slowest of 100 (2026-12-29), with other builds running; a page of 10,000 rows, from the first row read to the frame that shows it |
| Autocomplete list, with 10,000 tables cached | under 50 ms | 1 to 5 ms; 11 ms with other builds running |
| Search by name in 10,000 tables with 100,000 columns | under 50 ms | 9 ms for the slowest, with other builds running |

Of about 187 MB, only 34 MB are allocated by the program and its libraries. The rest is code that the
system reads from files, shares, and can drop: about 94 MB of the program itself, nearly all of its
121 MB, as the system maps what lies next to each page that is used, and 53 MB of the graphics
driver, here Mesa for a Radeon. Of those, 15 MB are Mesa's OpenGL, which the toolkit loads next to
Vulkan and never uses on a machine with a graphics card. How much of the program is mapped changes
from 57 to 93 MB with the run and the file system, so the 34 MB are the number to compare. The
fonts are 1.2 MB and the outline of the world 0.2 MB of the program's file, and one allocator arena
instead of many changes the total by 3 MB. So the target needs a smaller program or a toolkit that
loads less, not a change to what Otterbase keeps. Without a graphics card it is 267 MB, as the
driver then compiles its drawing code inside the program.

`scripts/bench-check` fails when a number is far over its target. Its limits are in
`crates/app/src/bench/check.rs`.

In a schema with 5,000 tables, the table designer opens in 50 ms, or in 550 ms for a table that all
others refer to (2026-12-24). Comparing two such schemas takes 0.2 to 0.6 s on another thread; the
example `alter` of the core measures it.

SQLite, a table of 5 million rows and 6 columns in a file of 507 MB (two runs on 2026-12-24, with other
builds running): the first 10,000 rows are on screen after 22 and 35 ms. All of them take 4.3 and
4.8 s, and 940 MB of memory. Jumping around in them keeps a frame busy for 3.5 and 4.4 ms. A query
that would never end stops 15 and 6 ms after Cancel.

For tables of 1 million rows (2026-12-24, servers in containers): comparing takes 2 to 4 s, changing
300,000 rows 5 to 10 s, and copying with a second comparison at the end 7 to 29 s. All of it stays
below 130 MB of memory. `compare_million.rs` in the tests of the core measures it.

Loading 1 million rows of 8 columns takes about 0.8 s and brings memory to about 260 MB.
Building the object tree's rows for 10,000 tables takes 1 to 3 ms, without reading or drawing them.

## Design rules from the start

- The interface thread never waits for the network, the disk, or a query. That work runs on
  worker threads and can always be cancelled.
- The window opens before any connection does. A slow or dead server never blocks it.
- Unsaved work is written to disk continuously, so a crash doesn't lose it.
- Everything specific to one database sits behind a driver interface that reports what
  it supports. The interface shows or hides features based on that, not on the database name.
- The core has no knowledge of the window, so the command line mode can reuse it.
- Results are streamed in pages. A full result set is never loaded by default.
- Every statement the app sends goes through one place, which feeds the statement log (3.13)
  and enforces read-only mode (1.5).
- Integration tests run against real PostgreSQL versions in Docker.

## Phases

Each phase ends with something usable.

### Phase 1: connect and query

- [x] 1.1 Saved connections with folders and colors
- [x] 1.2 SSL/TLS certificates
- [x] 1.3 SSH tunnel and jump hosts
- [x] 1.4 Passwords stored in the system keychain
- [x] 1.5 Read-only mode and production warnings
- [x] 1.9 Open a connection from a pasted database URL
- [x] 2.1 Tree of schemas, tables, views, functions, and more
- [x] 3.1 Tabs, syntax highlighting, and formatting
- [x] 3.2 Schema-aware autocomplete
- [x] 3.3 Run selection or current statement, and cancel it
- [x] 3.4 Several result sets, with pinning
- [x] 3.5 Query history
- [x] 3.8 Manual or automatic commit, with rollback
- [x] 3.13 Log of every statement the app runs
- [x] 4.1 Fast scrolling through large tables
- [x] 9.1 Light and dark themes
- [x] 9.4 Restore tabs and unsaved work after restart

### Phase 2: work with data

- [x] 2.2 Search for any object by name
- [x] 2.3 View the DDL of any object
- [x] 2.7 Table and index sizes at a glance
- [x] 3.6 Saved queries and snippets
- [x] 3.7 Query parameters
- [x] 4.2 Edit, add, and delete rows inline
- [x] 4.3 Preview the generated SQL before saving
- [x] 4.4 Filter and sort
- [x] 4.5 Follow foreign keys to related rows
- [x] 4.6 Form view for a single row
- [x] 4.7 JSON, array, image, and binary cell viewers
- [x] 4.8 Copy rows as INSERT, CSV, JSON, or Markdown
- [x] 4.9 Sum, average, and count of selected cells
- [x] 4.10 Group and count result rows without writing SQL
- [x] 6.1 Export to CSV, JSON, SQL, and Excel
- [x] 6.2 Import CSV with column mapping
- [x] 9.2 Command palette
- [x] 9.3 Customizable keyboard shortcuts

### Phase 3: design schemas and smarter editing

- [x] 2.4 Find where an object is used
- [x] 3.9 Live error checks and quick fixes
- [x] 3.10 Go to definition and rename refactoring
- [x] 3.14 Built-in psql terminal
- [x] 4.12 Virtual foreign keys for databases without them
- [x] 5.1 Visual table designer: columns, keys, indexes, checks
- [x] 5.2 Editors for views, functions, triggers, and sequences
- [x] 5.3 Postgres extras: enums, partitions, extensions, RLS
- [x] 5.4 ER diagram generated from a database
- [x] 9.5 Split editors and movable panels

### Phase 4: performance and administration

- [x] 2.5 Search for a value across all tables
- [x] 6.4 Backup and restore using pg_dump and pg_restore
- [x] 7.1 Visual EXPLAIN plan
- [x] 7.2 View active sessions and end them
- [x] 7.3 Server monitoring dashboard
- [x] 7.4 Manage users, roles, and privileges
- [x] 7.5 Maintenance: vacuum, analyze, reindex
- [x] 7.7 Lock viewer showing who blocks whom
- [x] 7.8 Slowest queries from pg_stat_statements
- [x] 7.9 Plan tips, such as missing indexes
- [x] 8.3 Charts from query results

### Phase 5: MySQL, comparing, and moving data

- [x] MySQL driver, covering the features of phases 1 to 4 where MySQL has an equivalent
  (MySQL 8.4 and MariaDB 11; see [what is different there](#on-mysql-and-mariadb))
- [x] 6.3 Import Excel, JSON, and XML
- [x] 6.5 Compare two schemas and generate a migration
- [x] 6.6 Compare and sync data between databases
- [x] 6.7 Copy tables between different database types
- [x] 6.8 Generate test data
- [x] 9.7 Command line mode for scripted exports

### Phase 6: specialist tools

- [x] 4.11 Map view for PostGIS data
- [x] 5.5 Visual data modeling, with SQL generated from the model
- [x] 7.6 PL/pgSQL debugger
- [x] 8.1 Scheduled jobs for queries, backups, and exports (tested on Linux with systemd)
- [x] 8.2 Email notifications for jobs

### Later

- [ ] Windows and macOS builds. Both pass their tests, but nobody has used them yet, see below
- [x] SQLite, with everything of phases 1 to 5 that it has

Not planned for now: other databases, such as SQL Server and Oracle.

## Known constraints

- 7.6 needs the `pldbgapi` extension installed and preloaded on the server, and a superuser, so it
  won't work on every hosted database. It is for PostgreSQL 14 and newer, and was tried with 15 to
  18. Records, `NEW`, and `OLD` can't be read, as the extension doesn't give them out. It only has
  room for 50 debugged sessions, and forgets to give the place of a foreign one back, so a server
  that waits for many calls of others needs a restart at some point. Creating or dropping a
  database on the same server can end the debugging. The tab says so in both cases.
- 7.8 needs `pg_stat_statements` preloaded and enabled on the server, and for MySQL and MariaDB
  the performance schema, which MariaDB has off by default.
- 6.7 needs a second database type, so it can't come before MySQL.
- 8.1 runs through systemd user timers, which call the command line mode. They only run while the
  user is signed in, unless `loginctl enable-linger` was used. Without systemd, jobs can be
  kept and run by hand.
- 6.5 builds on the schema model and DDL generation from phase 3. MySQL and MariaDB write
  definitions differently, so between those two it only compares.
- 6.7 leaves out views and routines, as nothing translates them.

## On Windows and macOS

Every push to the main branch builds, tests, and packs Otterbase on Windows Server 2025 and on
macOS 15 with an Apple processor. This is what is known:

- **Both**: all tests that can run there pass, with a real server of PostgreSQL. That includes the
  keychain of macOS, and jobs with launchd and the Task Scheduler. The packed programs start and answer
  on the command line.
- **Windows**: the tests with servers of MySQL and MariaDB only ran in Wine, where they pass.
- **Not tried yet**: the window, with a person in front of it. SSH, and MySQL and MariaDB on macOS.
  Macs with an Intel processor, for which there is no package.

The box can be ticked once somebody has used both.

These work differently there:

- Jobs only run while the user is signed in. After a time the computer slept through, launchd and the
  Task Scheduler start a job once.
- SSH on Windows logs in once for each session, so a one-time code is asked for as often. It can't lead
  to a socket on the server, only to a port.
- macOS asks again whether Otterbase may read its passwords after an update, until it is signed.

## On MySQL and MariaDB

These have no equivalent on the servers, so Otterbase doesn't offer them there:

- Materialized views, rules, row-level security, extensions, and types as objects of their own.
  An enum is a part of its column. There are no arrays either, so nothing to view as one.
- Partitions as tables of their own. The designer changes the partitions of a table as text.
- Sequences on MySQL. MariaDB has them.
- Owners, constraints that wait for the end of a transaction, partial indexes, and dropping
  something with all that needs it. Views and routines that used it stay, and fail.
- Renaming a database.
- Vacuum and reindex. There is optimize, analyze, and check instead.
- Backups in a format of their own. They are SQL scripts, so a restore takes all of one.
- Building an index beside a table that is written to is up to the server. The designer says which
  changes copy a table or block others.

These work differently:

- Nothing that changes a schema can be rolled back. Such changes run step by step, and the dialogs
  say so. What has replaced something is put back if the next step fails.
- Neither server follows names into routines, triggers, and events. Renaming writes them again,
  which needs the right to set a definer if they belong to somebody else. Whether the user has it
  is tried out before anything changes. Names in SQL that is put together while it runs are only
  shown, never changed by themselves.
- MySQL only tells who holds a lock with `performance_schema` on, which it is unless somebody turned
  it off. Otherwise the page of the locks says so. The slowest queries need it on both.
- The terminal uses the option files of the user, but not for where to connect. Only `dns-srv-name`
  in one of them gets in the way of `mysql`, which then says so and ends.
- A backup keeps six digits of a `float`, as `mysqldump` and `mariadb-dump` write no more. Other
  numbers are exact.
- Functions that were loaded from a library are in no catalog. So a function without a match is
  only marked if its name is close to a known one, or if the server is asked, too.
- Text in version comments, such as `/*!80000 … */`, isn't checked while typing.
- The server is only asked about statements that can do nothing but calculate, as preparing the
  others can already run functions.

## On SQLite

These have no equivalent, so Otterbase doesn't offer them there: roles, sessions, locks, the server
dashboard, the slowest queries, routines, events, sequences, types, comments, materialized views, and
partitions. Encrypted databases, such as those of SQLCipher, can't be opened.

These work differently:

- Plans only name the steps. SQLite neither guesses nor measures how long they take.
- A change that `alter table` can't do copies the table. The dialog says so and shows all of the SQL.
  SQLite refuses a few, such as renaming something that a broken view names.
- Renaming a column also renames it in the result of the views that show it. Views can't be renamed.
- Changing only the kind of a value, from `5` to `'5'`, takes SQL. The grid shows both the same.
- `regexp` works in Otterbase, but other programs may not have it. `like` ignores the case of A to Z only.
- A backup is a copy of the database or SQL. A copy replaces all of `main` when it is restored, and
  attached databases are backed up one at a time. If something is there already, the window asks
  again, and the command line mode wants `--clean`. SQL leaves out rows of FTS tables that don't keep
  their text.
- JSON files don't tell blobs from text in columns without a type. Numbers with more digits than SQLite
  keeps are refused in an import.
- Mistakes are marked one at a time for each statement, as SQLite stops at the first. There are no quick
  fixes for them.
- Switching write-ahead logging off again isn't offered.
- Comparing definitions leaves out attached databases that only one side has, as a script can't create
  a file. `sqlite3` dumps virtual tables by writing into the list of all tables, which scripts for
  comparing can't do. If only the `on conflict` part of a column or key is different, it is only noted.
- Comparing rows needs a key. Tables without one take the columns that you choose. Triggers can't be kept
  from running, so that option is missing.
- Changes by other programs are noticed within a second or two. Tables that are open then offer to be
  read again; they never do so by themselves.
- Copying gives other databases the types below. Computed columns arrive as plain ones, and rules, indexes
  on expressions, virtual tables, and collations such as `nocase` stay behind. So do comments on the way
  into a file. All of it is said for each table.

| From another database | In SQLite | From SQLite | In another database |
|---|---|---|---|
| Whole numbers | `integer` | `integer`, `bigint`, … | `bigint` |
| `numeric`, `decimal` | `decimal(p,s)`, at most 15 digits are kept | `decimal(p,s)`, `numeric` | the same |
| `real`, `double` | `real` | `real`, `float`, `double` | `double precision` |
| `boolean` | `boolean`, as 0 and 1 | `boolean` | `boolean`, `tinyint(1)` |
| Text, `enum`, bits, arrays, own types | `text`, or with its length | `text`, `varchar(n)` | `text` or `longtext`, `varchar(n)` |
| `bytea`, `blob` | `blob` | `blob` | `bytea`, `longblob` |
| `date`, `time` | the same, as text | `date`, `time` | the same |
| Moments | `datetime`, as text; with a time zone in UTC and `+00:00` | `datetime` | `timestamp`, `datetime(6)` |
| `json`, `uuid` | `text` | `json`, `uuid` | the same, or text |
| | | no type | text, with a note |

A value that its new type can't hold is reported with its row, such as a blob in a text column, or more
than 15 digits in a number.

## Not selected

1.6 Import connections, 1.7 Sync across devices, 1.8 Cloud sign-in, 2.6 Offline schema browsing,
3.11 Local file history and Git, 3.12 Visual query builder, 3.15 SQL notebooks,
6.9 Query CSV files as tables, 8.4 BI dashboards,
8.5 AI assistance, 9.6 Plugin system.
