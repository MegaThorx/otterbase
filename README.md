# Otterbase

A fast, native SQL client written in Rust. It works with PostgreSQL, MySQL, MariaDB, and SQLite. It
is developed on Linux. Windows and macOS are prepared, but nobody has tried them on a real computer
yet. See [docs/ROADMAP.md](docs/ROADMAP.md) for the plan.

## Run

```bash
cargo run --release
```

rustup fetches the right version of Rust by itself. What else is needed:

- **Linux**: a C compiler, CMake, and the development files of libxcb and libxkbcommon. On Debian and
  Ubuntu: `sudo apt install build-essential cmake libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`.
- **macOS** 11 or newer: the command line tools of Xcode (`xcode-select --install`) and CMake.
- **Windows** 10 1809 or newer: the Build Tools for Visual Studio with “Desktop development with C++”,
  which bring the compiler, CMake, and the Windows SDK. Without NASM, set `AWS_LC_SYS_PREBUILT_NASM=1`.

`scripts/package` packs it for the system it runs on into `target/packages`: a `.tar.gz` with an
`install.sh` for Linux, a `.dmg` for macOS, and a `.zip` for Windows (from the Git Bash). They aren't
signed, so macOS and Windows warn before they start it. The script says where signing goes.

Add a connection with a URL such as `postgres://user@localhost:5432/database`. Or set
`OTTERBASE_URL` to open one at start without saving it. Ctrl+Enter runs the selection, or
the statement at the cursor if nothing is selected. Ctrl+F2 cancels. On macOS it is Cmd+Enter.

Connections, history, and open tabs are kept in the folder `OTTERBASE_DATA_DIR` names, or else in

- `~/.local/share/otterbase` on Linux,
- `~/Library/Application Support/Otterbase` on macOS,
- `%LOCALAPPDATA%\Otterbase` on Windows.

Passwords are kept in the system keychain, until Otterbase quits, or not at all, as each connection
says. The keychain is the Secret Service on Linux, the login keychain on macOS, and the Credential
Manager on Windows.

A connection is encrypted if the server offers it. For databases outside your own machine or a
trusted network, choose “Verify the authority and the host” in its settings.

A database of SQLite is a file: `otterbase shop.db`, or drop it on the window.

## From a script

```bash
otterbase export -c Shop public.orders -o orders.csv.zst
otterbase import -c Shop customers.xlsx public.customers
otterbase backup -c Shop -o shop.dump
otterbase compare --help    # also: sync, copy, snapshot
```

These open no window. `-c` names a saved connection; `OTTERBASE_URL` and `OTTERBASE_PASSWORD` work
as well. Changes to a production connection need `--allow-production`. `otterbase --help` lists
everything, including the exit codes. On macOS the program is
`Otterbase.app/Contents/MacOS/otterbase`. On Windows it is `otterbase.com`, next to `otterbase.exe`.

## Layout

- `crates/core`: drivers, sessions, and the catalog. Knows nothing about the interface.
- `crates/store`: what is kept on disk.
- `crates/app`: the window, built with GPUI and GPUI Kit.
- `crates/console`: a small program for the console of Windows, which starts the app and waits.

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
