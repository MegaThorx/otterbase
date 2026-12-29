# Contributing to Otterbase

Changes are welcome. [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) says how to build and test, and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) where things go. This page only has what to know before
you start.

## Before a large change

Open an [issue](https://github.com/MegaThorx/otterbase/issues) first, so no work is lost. Some things
were decided against. The [roadmap](docs/ROADMAP.md) lists them under "Not selected", and says "Not
planned for now" about other databases.

A small fix needs no issue.

## What can't change

- The interface is native. No webview, also not for a single panel.
- Dependencies are under permissive licenses only, such as MIT, Apache-2.0, and BSD. No GPL.
  DEVELOPMENT.md has the whole list.

## When a change is done

- `cargo fmt --all --check` passes, and `cargo clippy --workspace --all-targets -- -D warnings` gives no
  warning.
- `cargo test --workspace` passes. "A quick test" in DEVELOPMENT.md starts a throwaway database for it.
- A feature has tests against each real database it touches: PostgreSQL, MySQL, MariaDB, or SQLite.
  Tests of a server that isn't there are skipped, so say in the pull request which ones you ran.
- Anything visible was tried in the real window, in light and in dark.

## Commits

A commit message is one subject line, without a body. It is a plain sentence that says what changed,
such as "Know the columns before renaming one in a test".

## License

Otterbase is under [Apache 2.0](LICENSE). What you contribute comes under it too.
