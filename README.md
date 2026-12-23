# Otterbase

A fast, native SQL client written in Rust. PostgreSQL on Linux first.
See [docs/ROADMAP.md](docs/ROADMAP.md) for the plan.

## Run

```bash
cargo run --release
```

Enter a URL such as `postgres://user@localhost:5432/database`, or set `OTTERBASE_URL`
to connect at start. Ctrl+Enter runs the selection, or everything if nothing is selected.
Ctrl+F2 cancels.

Encrypted connections aren't supported yet: a URL with `sslmode=require` is refused, and
any other connection is unencrypted. Only use databases on your own machine or a trusted network.

## Layout

- `crates/core`: connections and query streaming. Knows nothing about the interface.
- `crates/app`: the window, built with GPUI and GPUI Kit.

## Test

The server tests need a throwaway database:

```bash
docker run -d --rm --name otterbase-test -p 127.0.0.1:55432:5432 -e POSTGRES_HOST_AUTH_METHOD=trust postgres:18.1-bookworm
```

```bash
OTTERBASE_TEST_URL=postgres://postgres@127.0.0.1:55432/postgres cargo test
```

Measure the real window against the speed targets:

```bash
OTTERBASE_URL=postgres://postgres@127.0.0.1:55432/postgres cargo run --release -- --bench
```
