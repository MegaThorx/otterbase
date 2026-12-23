# Otterbase

A fast, native SQL client written in Rust. PostgreSQL on Linux first.
See [docs/ROADMAP.md](docs/ROADMAP.md) for the plan.

## Run

```bash
cargo run --release
```

Add a connection with a URL such as `postgres://user@localhost:5432/database`. Or set
`OTTERBASE_URL` to open one at start without saving it. Ctrl+Enter runs the selection, or
everything if nothing is selected. Ctrl+F2 cancels.

Connections, history, and open tabs are kept in `~/.local/share/otterbase`, or in the folder
`OTTERBASE_DATA_DIR` names. Passwords aren't saved; Otterbase asks again after a restart.

Encrypted connections aren't supported yet: a URL with `sslmode=require` is refused, and
any other connection is unencrypted. Only use databases on your own machine or a trusted network.

## Layout

- `crates/core`: drivers, sessions, and the catalog. Knows nothing about the interface.
- `crates/store`: what is kept on disk.
- `crates/app`: the window, built with GPUI and GPUI Kit.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how to add to them.

## Test

The server tests need a throwaway database:

```bash
docker run -d --rm --name otterbase-test -p 127.0.0.1:55432:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres:18.1-bookworm
```

```bash
OTTERBASE_TEST_URL=postgres://postgres@127.0.0.1:55432/postgres cargo test
```

MySQL and MariaDB have variables of their own, see [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

Measure the real window against the speed targets:

```bash
OTTERBASE_URL=postgres://postgres@127.0.0.1:55432/postgres cargo run --release -- --bench
```
