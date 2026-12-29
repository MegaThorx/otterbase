# Using Otterbase

## Where things are kept

Connections, history, and open tabs are kept in the folder `OTTERBASE_DATA_DIR` names, or else in

- `~/.local/share/otterbase` on Linux,
- `~/Library/Application Support/Otterbase` on macOS,
- `%LOCALAPPDATA%\Otterbase` on Windows.

Passwords are kept in the system keychain, until Otterbase quits, or not at all, as each connection
says. The keychain is the Secret Service on Linux, the login keychain on macOS, and the Credential
Manager on Windows.

If Otterbase closes unexpectedly, it writes a report into the folder `crashes` there, and says so at
the next start. “Show crash reports” in Ctrl+P opens the folder. A report holds the version, the
system, and where in the program it happened; passwords are replaced by `***`. It stays on your
computer. Read it, and add it to an [issue](https://github.com/MegaThorx/otterbase/issues) if you like.
Only the ten newest are kept.

A connection is encrypted if the server offers it. For databases outside your own machine or a
trusted network, choose “Verify the authority and the host” in its settings, where a hint points
this out for hosts that seem to be outside your network.

A database of SQLite is a file: `otterbase shop.db`, or drop it on the window.

## Opening a database

Add a connection with a URL such as `postgres://user@localhost:5432/database`, or set `OTTERBASE_URL`
to open one at start without saving it. Ctrl+Enter runs the selection, or the statement at the cursor.
Ctrl+F2 stops it. On macOS it is Cmd instead of Ctrl.

## Updates

With "Check for updates" switched on in the settings, Otterbase asks GitHub once a day for the newest
version and names it at the bottom of the window, with a link to what is new. The command "Check for
updates" asks right away. Nothing is downloaded or installed.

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
