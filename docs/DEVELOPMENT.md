# Working on Otterbase

[ARCHITECTURE.md](ARCHITECTURE.md) explains where things go.

## Build

```bash
cargo run --release
```

rustup fetches the right version of Rust by itself. What else is needed:

- **Linux**: a C compiler, CMake, and the development files of libxcb and libxkbcommon. On Debian and
  Ubuntu: `sudo apt install build-essential cmake libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`.
- **macOS** 11 or newer: the command line tools of Xcode (`xcode-select --install`) and CMake.
- **Windows** 10 1809 or newer: the Build Tools for Visual Studio with “Desktop development with C++”,
  which bring the compiler, CMake, and the Windows SDK. Without NASM, set `AWS_LC_SYS_PREBUILT_NASM=1`.

`scripts/package` packs it for the system it runs on into `target/packages`: an `.AppImage` and a
`.tar.gz` for Linux, a `.dmg` for macOS, and a `.zip` for Windows (from the Git Bash). The AppImage needs
`squashfs-tools`. None of them is signed. The script says where signing goes.

- `crates/core`: drivers, sessions, and the catalog. Knows nothing about the interface.
- `crates/store`: what is kept on disk.
- `crates/app`: the window, built with GPUI and GPUI Kit.
- `crates/console`: a small program for the console of Windows, which starts the app and waits.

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
  MPL-2.0 unmodified). No GPL, no webview. Fonts may be under the SIL Open Font License.
- Nothing slow on the interface thread: no network, disk, parsing of large text, or
  waiting on locks held by such work.
- No password, or URL that contains one, in logs, errors, files, or history.
- Generated SQL always quotes identifiers and escapes literals through the shared helpers.

## Before a change is done

```bash
scripts/limit cargo fmt --all --check
scripts/limit cargo clippy --workspace --all-targets -- -D warnings
export OTTERBASE_TEST_URL=$(scripts/test-db up)
export OTTERBASE_TEST_MYSQL_URL=$(scripts/test-db up mysql)
export OTTERBASE_TEST_MARIADB_URL=$(scripts/test-db up mariadb)
export OTTERBASE_TEST_CONN=$(scripts/test-conn up)
export OTTERBASE_TEST_CONN_MYSQL=$(scripts/test-conn up mysql)
export OTTERBASE_TEST_ADMIN="$(scripts/test-admin up)"
export OTTERBASE_TEST_ADMIN_MYSQL="$(scripts/test-admin up mysql)"
export OTTERBASE_TEST_MYSQL_TOOLS=$(scripts/test-mysql-tools)
export OTTERBASE_TEST_MAIL=$(scripts/test-mail up)
export OTTERBASE_TEST_SYSTEMD=$(scripts/test-systemd up)
export OTTERBASE_TEST_POSTGIS=$(scripts/test-postgis up)
export OTTERBASE_TEST_DEBUGGER="$(scripts/test-debugger up)"
scripts/limit cargo test --workspace
```

Tests of a server whose variable isn't set are skipped. The containers are shared by
everybody on the machine, so only stop those that you started (`scripts/test-db down mysql`).

After a change to the catalog or to DDL, also run the tests that create roles and databases,
against each supported version of PostgreSQL. They are skipped otherwise:

```bash
export OTTERBASE_TEST_SERVERS=$(scripts/test-servers up)
scripts/limit cargo test -p otterbase-core
scripts/test-servers down
```

`scripts/test-conn` starts servers with encryption and SSH, with certificates and keys made for
the occasion. `scripts/test-conn down` removes them, `scripts/test-conn down mysql` those with
MySQL and MariaDB.

The DDL tests write their scripts to the folder in `OTTERBASE_DDL_KEEP`, if that is set.

`scripts/test-admin` starts one server for each supported version of PostgreSQL, for tests that
end sessions, change roles, and reset statistics. Never do that on the server of `scripts/test-db`,
which others use at the same time. `scripts/test-admin down` removes them. With `mysql` behind
it, both commands are about one server each of MySQL and MariaDB.

`scripts/test-mysql-tools` takes `mysqldump`, `mysql`, and their relatives of MariaDB out of the
images of the test servers and puts them into `target/mysql-tools`, so nothing has to be installed.

`scripts/test-mail` starts mail servers that keep what they get and never pass it on. Look at it on
http://127.0.0.1:56525, and never use another server for a test. `scripts/test-systemd` starts a
systemd of its own in a container, as tests must not touch the timers of the user.
`scripts/test-postgis` starts a server with PostGIS. `scripts/test-debugger` starts four, PostgreSQL
15 to 18, with the `pldbgapi` extension; one of its tests kills a copy of itself, to see that a
crash leaves nothing on the server. `down` removes them.

Anything visible is also tried in the real window and looked at in a screenshot:

```bash
scripts/limit cargo build -p otterbase --features driver
scripts/hidden '(sleep 2; echo "click label:Run"; sleep 1; shot /tmp/run.png; echo quit) | GPUI_KIT_DRIVER=stdin target/debug/otterbase'
```

The driver's commands (`click`, `key`, `type`, `scroll`, `drag`, `find`) are described in
the `driver` module of the `gpui-kit` crate. Its own `screenshot` doesn't work on Linux; use `shot`.
`HIDDEN_WIDTH` and `HIDDEN_HEIGHT` set the size of the hidden display.

The hidden display has a `systemctl` that only pretends, so scheduled jobs can be tried there. When
you run `otterbase schedule` by hand, set `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, and
`XDG_CONFIG_HOME` to folders that don't exist, or it reaches your own keychain and timers.

The hidden display has no keychain. To try one, build the mock with
`cargo build -p otterbase-store --example mock_keychain` and start it first in the same
`scripts/hidden` command.

## Windows and macOS

`scripts/cross` checks both from Linux, without the SDK of either. It needs zig and `llvm-rc`, and for
tests on Windows also Wine:

```bash
cargo install cargo-zigbuild --locked --root target/tools
rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin
scripts/cross windows clippy --workspace --all-targets -- -D warnings
scripts/cross windows test -p otterbase-core --lib
scripts/cross macos clippy --workspace --all-targets -- -D warnings
```

Wine has a prefix of its own in `target/wine` and runs on the hidden display. It has no Unix sockets
and hardly any fonts. Tests that need them are skipped there, and say so. Programs for macOS can't be
linked.

The window doesn't open in Wine, which lacks some of what the toolkit needs. To look at it anyway,
apply `scripts/cross.d/window.patch` to a copy of `gpui_platform_windows` in `target`, name that with
`--config 'patch.crates-io.gpui_platform_windows.path="…"'`, and leave the changed `Cargo.lock` out.
Then run it with `GPUI_DISABLE_DIRECT_COMPOSITION=1`, and with `renderer` set to `gl` in Wine's
`HKCU\Software\Wine\Direct3D`. Its X11 driver needs `kwin_wayland --xwayland`, and with that of
Wayland, Wine draws the title bar.

These builds are only for tests. `.github/workflows/build.yml` builds, tests, and packs on the systems
themselves. There, `OTTERBASE_TEST_JOBS` lets tests use the real launchd and Task Scheduler, and
`OTTERBASE_TEST_KEYCHAIN` the real keychain of macOS. Don't set them on a computer that somebody uses.

Each system tests with a PostgreSQL of its own. Linux, the only one with Docker, tests a second time
with every server of “Before a change is done” and of `scripts/test-servers`, started by the same
scripts. Every run says in a notice which `OTTERBASE_TEST_*` variables were not set, and so which tests
were skipped there. `scripts/test-conn` needs an OpenSSL that knows `-x509v1`.
That of the runners, 3.0, doesn't, so the workflow gives the scripts that of an image.

The job `deny` runs `cargo deny check` with the rules of `deny.toml`. It fails for a dependency with a
known vulnerability, one that is no longer maintained, one under a license that `deny.toml` doesn't
allow, and one that isn't from crates.io. To run it yourself:

```bash
cargo install cargo-deny --locked --root target/tools
PATH=$PWD/target/tools/bin:$PATH scripts/limit cargo deny check
```

An advisory that has no fix goes into the `ignore` list of `deny.toml`, with the reason. A new license is
only added there if it is as permissive as those of the rules above.

Dependabot proposes newer crates and actions once a week, in one pull request each
(`.github/dependabot.yml`). It leaves out GPUI and what belongs to it, as those are upgraded on purpose,
one at a time.

For a release, set the version in `Cargo.toml`, write `docs/releases/TAG.md`, and push the tag, such as
`v0.1.0`. Once everything has passed, the workflow publishes the packages with `scripts/release`.

A feature is ticked in [ROADMAP.md](ROADMAP.md) only when it works in the real app and has tests.

## A quick test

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

With `--check` behind `--bench`, it ends with a failure if a number is over its limit, and says
which. The limits are in `crates/app/src/bench/check.rs`. They are loose, so that a slow machine
passes, and only catch what got much worse. `scripts/bench-check` runs that check in a display that
nobody sees: it builds the release program if there is none and starts the test server. Without
KWin it uses Xvfb and draws without a graphics card, which a machine that only builds can do too.
