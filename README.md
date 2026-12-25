<p align="center"><img src="assets/icon/otterbase.svg" width="96" alt=""></p>
<h1 align="center">Otterbase</h1>
<p align="center">A fast, native SQL client for PostgreSQL, MySQL, MariaDB, and SQLite.</p>

![Otterbase: writing a query, changing rows, and looking at a diagram](docs/otterbase.webp)

Written in Rust and drawn on the GPU, without a browser inside. It starts in a fraction of a second and
scrolls smoothly through a million rows.

## Features

- **Query**: completion that knows your schema, checks while you type, formatting, parameters, history,
  and saved queries
- **Data**: filter, sort, and edit rows in place, follow foreign keys, and see the SQL before you save
- **Structure**: design tables, edit views and functions, draw diagrams, and find where something is used
- **Moving data**: import and export CSV, Excel, JSON, and SQL, back up and restore, copy tables between
  different databases
- **Comparing**: find the differences between two databases, in structure and rows, and bring them in line
- **Server**: dashboard, sessions, who blocks whom, slow queries, query plans, maintenance, and roles
- **More**: charts, maps, scheduled jobs, test data, a terminal, a PL/pgSQL debugger, and a command line
- **Safe**: TLS and SSH tunnels, passwords in the system keychain, and a question before production changes

Not every database has everything. The [roadmap](docs/ROADMAP.md) lists the details.

## Install

There is no release yet. Every [build](https://github.com/MegaThorx/otterbase/actions/workflows/build.yml)
of the main branch keeps its packages for two weeks. Downloading them needs a GitHub account.

- **Linux**: the `.AppImage` runs as it is, after `chmod +x`.
- **Windows and macOS**: these are built and tested automatically, but new. They aren't signed, so the
  system warns before the first start.

Or build it yourself with [Rust](https://rustup.rs): `cargo run --release`.
[What it needs](docs/DEVELOPMENT.md#build)

## More

- [Using it](docs/USAGE.md), also from scripts
- [Working on it](docs/DEVELOPMENT.md), and [how it is built](docs/ARCHITECTURE.md)

## License

[Apache 2.0](LICENSE). The fonts are under the [Open Font License](assets/fonts).
