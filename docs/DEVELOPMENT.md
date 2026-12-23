# Working on Otterbase

[ARCHITECTURE.md](ARCHITECTURE.md) explains where things go.

## Rules

- Use at most 4 CPU cores. Run every build, test, and program through `scripts/limit`,
  or `scripts/hidden`, which does the same. Several people share those four cores, so
  build only the packages you need and prefer `cargo check` while iterating.
- Never open a window on the desktop. Run the app only through `scripts/hidden`.
- Never touch databases, containers, keychains, or settings that this project didn't
  create. Tests use containers from `scripts/test-db` or their own, named `otterbase-*`
  and started with `--cpuset-cpus 0-3`.
- Commits are one subject line: no body, no attribution, no tool names.
- Only dependencies under permissive licenses (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode,
  MPL-2.0 unmodified). No GPL, no webview.
- Nothing slow on the interface thread: no network, disk, parsing of large text, or
  waiting on locks held by such work.
- No password, or URL that contains one, in logs, errors, files, or history.
- Generated SQL always quotes identifiers and escapes literals through the shared helpers.

## Before a change is done

```bash
scripts/limit cargo fmt --all --check
scripts/limit cargo clippy --workspace --all-targets -- -D warnings
OTTERBASE_TEST_URL=$(scripts/test-db up) OTTERBASE_TEST_CONN=$(scripts/test-conn up) \
    OTTERBASE_TEST_ADMIN="$(scripts/test-admin up)" scripts/limit cargo test --workspace
```

After a change to the catalog or to DDL, also run the tests that create roles and databases,
against each supported version of PostgreSQL. They are skipped otherwise:

```bash
export OTTERBASE_TEST_SERVERS=$(scripts/test-servers up)
scripts/limit cargo test -p otterbase-core
scripts/test-servers down
```

`scripts/test-conn` starts servers with encryption and SSH, with certificates and keys made for
the occasion. `scripts/test-conn down` removes them.

`scripts/test-admin` starts one server for each supported version of PostgreSQL, for tests that
end sessions, change roles, and reset statistics. Never do that on the server of `scripts/test-db`,
which others use at the same time. `scripts/test-admin down` removes them.

Anything visible is also tried in the real window and looked at in a screenshot:

```bash
scripts/limit cargo build -p otterbase --features driver
scripts/hidden '(sleep 2; echo "click label:Run"; sleep 1; shot /tmp/run.png; echo quit) | GPUI_KIT_DRIVER=stdin target/debug/otterbase'
```

The driver's commands (`click`, `key`, `type`, `scroll`, `drag`, `find`) are described in
the `driver` module of the `gpui-kit` crate. Its own `screenshot` doesn't work on Linux; use `shot`.
`HIDDEN_WIDTH` and `HIDDEN_HEIGHT` set the size of the hidden display.

The hidden display has no keychain. To try one, build the mock with
`cargo build -p otterbase-store --example mock_keychain` and start it first in the same
`scripts/hidden` command.

A feature is ticked in [ROADMAP.md](ROADMAP.md) only when it works in the real app and has tests.
