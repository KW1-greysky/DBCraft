# DBCraft

A native, open-source database client for **MySQL, MariaDB, SQL Server and SQLite**, written in pure Rust, for Linux,
Windows and macOS. It works the way you expect: connections and tables on the left, tabs on the right, F5 and
Ctrl+Enter. It changes nothing on a server before it has shown you the SQL, and it treats production
databases with extra care. Everything the interface can do is also a command, so scripts and AI agents
can use it from the command line.

<img alt="DBCraft in light and dark mode, split diagonally: the connection tree on the left, a data tab with the orders table on the right" src="docs/images/main-en-split.png">

> **Status: early releases (0.5.0).** The features listed here are built and tested against real MariaDB
> and SQL Server servers, and with real SQLite database files. Agents can only read: see the [MCP server](docs/MCP.md) and the
> [control port](docs/CONTROL.md). What changed: [CHANGELOG](CHANGELOG.md).

## Download

Get the package for your system from the [releases page](https://github.com/KW1-greysky/DBCraft/releases).
The packages are **not signed** with a paid certificate, so the system warns on the first start.

| System | File | First start |
|---|---|---|
| macOS 11 or later (Apple Silicon and Intel) | `dbcraft-<version>-macos-universal.dmg` | Drag DBCraft to Applications, start it once, then allow it under System Settings → Privacy & Security. |
| Windows 64-bit | `dbcraft-<version>-windows-x86_64.zip` | Unpack and run `dbcraft.exe`. In the SmartScreen notice choose "More info" → "Run anyway". |
| Linux 64-bit | `dbcraft-<version>-linux-x86_64.tar.gz` | Unpack and run `./dbcraft` (needs a current glibc, and a desktop with Wayland or X11). |

Each release is built by GitHub Actions and carries a build provenance, which you can check with
`gh attestation verify <file> --repo KW1-greysky/DBCraft`.

### Updates
From 0.3.0 on, DBCraft can look for new versions. It asks once whether it may do so automatically
(once a day, from GitHub, which then sees your IP address; nothing else about you is sent). "Check
for updates…" in the Help menu does it on request. On macOS the app can also install the update: it
downloads it, checks it, and restarts when you say so; open transactions and unsaved changes are
asked about first. On Windows and Linux it shows the new version and you download it yourself.

The app only accepts update information signed with one of the two keys built into it. The private
key of the first one never leaves the Secure Enclave of the maintainer's Mac and needs Touch ID for
every signature. Versions before 0.3.0 have to be replaced by hand once.

## Features

### Connections
- **MySQL ≥ 5.7, MariaDB ≥ 10.4, SQL Server ≥ 2017** (SQL Server login).
- **SQLite** database files. An existing, unencrypted file; DBCraft creates none.
- **TLS** with clear modes: verified (public CA or your own CA file), required (encrypted, marked as not
  safe against interception), preferred, off. The status bar always shows the state as a lock icon and text.
- **SSH tunnel** with password, key file (OpenSSH or PuTTY `.ppk`, with or without passphrase) or SSH agent.
  Host keys are confirmed by fingerprint the first time and pinned afterwards.
- **Passwords** go to the system keychain or to DBCraft's own vault (Argon2id, XChaCha20-Poly1305), or
  are asked each time. They are never written in plain text and never logged.
- **Production connections** get a red frame and the word PRODUCTION. Every statement that may write
  asks for a confirmation first.
- **Reconnect:** a lost connection is reported and opened again. A transaction that was open is never
  repeated silently.

<img alt="The dialog for a new connection: type, host, user, password, database, folder and colour, with tabs for TLS, SSH tunnel and agents" src="docs/images/connect-en-light.png">

### Browse and edit data
- Tree: connections → databases → (schemas) → tables, views, procedures, functions, triggers. Loaded
  on demand, with a filter.
- **Data grid** with pages of 1,000 rows, sorting, filters, and NULL kept apart from empty text. Long
  values and binary data are shown cut short, with their full size.
- **Edits only where a row can be found again** (primary or unique key). Changes are marked by colour
  and icon. You see the SQL first, then they run in one transaction.
- **Value editor** for long text and JSON. Cells can be **saved to a file** or **loaded from a file**
  (BLOBs and text, up to 64 MB).
- Copy rows as TSV, CSV, JSON or INSERT statements.

<img alt="Changed cells are marked in the data grid, and a dialog lists the four SQL statements before they run in one transaction" src="docs/images/edits-en-light.png">

### SQL editor
- One server connection per tab, with your choice of database. Syntax highlighting for the MySQL,
  T-SQL and SQLite dialects, plus completion for keywords, databases, tables and columns.
- Run the statement at the cursor or a selection (Ctrl+Enter), or the whole script (Ctrl+Shift+Enter).
  `DELIMITER` (MySQL), `GO` (SQL Server) and trigger bodies (SQLite) are understood.
- Several results per run, messages and timing. **Stop** a running query (MySQL `KILL QUERY`, SQL Server
  attention).
- **Explain**, query **history** (searchable; statements with passwords are left out), **saved queries**, auto-commit or manual transactions with
  a visible "transaction open" state.
- History and saved queries are **encrypted on disk**. The system's password store keeps the key, without
  asking you; on macOS this protects copies and backups, not against programs running as your user. Without
  a password store they stay plain.

<img alt="SQL editor with two statements and their results in tabs below" src="docs/images/query-en-light.png">

<img alt="A query tab with two results, and below it the searchable history with connection, statement, duration and rows" src="docs/images/history-en-light.png">

### Table designer
- Columns, indexes, foreign keys and checks, for new and existing tables.
- **Always an ALTER preview** before anything runs. It can be copied, and it warns where a change cannot
  be rolled back.
- **SQLite** cannot change most parts of a table. DBCraft then rebuilds it: new table, copy of the rows,
  swap, all in one transaction, with foreign keys checked. It refuses when the definition holds something
  it could not keep (`WITHOUT ROWID`, `STRICT`, `ON CONFLICT`, comments, …). SQLite has no column comments.

<img alt="Table designer: columns of the orders table with the ALTER TABLE preview below" src="docs/images/design-en-light.png">

### Compare structure
File → **Compare structure…** (or right-click a database): compare two databases of the same type,
MySQL/MariaDB or SQL Server, and bring the target up to the source.

- Differences per table and column, with the definition on both sides. Additions and changes are ticked;
  anything that removes or cuts data is not, and is ticked one by one.
- The whole SQL script can be read first. Before applying, the target is read again; production targets and
  data loss need the database name typed.
- SQL Server: the script runs in one transaction. MySQL/MariaDB cannot roll back structure changes: what
  ran before an error stays. The script runs in strict mode, so values that do not fit stop it.
- Not compared: views, routines, triggers, column order, table engine and character set. A renamed column
  shows as one removed and one added. New MySQL tables get utf8mb4. SQLite is not supported yet.

<img alt="Compare structure: staging as source and production as target, the differing tables on the left, columns, index and foreign key with warnings and the ALTER statements on the right" src="docs/images/compare-en-light.png">

### Compare data
File → **Compare data…**: compare the rows of two MySQL/MariaDB or two SQL Server databases and bring
them into the target.

- Per table: insert new rows, update changed ones, delete rows only the target has. Deletions are never
  ticked for you. Columns that may differ can be left out. Rows are shown before anything runs.
- Rows are matched by primary key or a unique NOT NULL index; tables need the same columns on both sides.
- New and changed rows are written first (referenced tables first), deletions last. Each table and step is
  one transaction: the table is locked and read again, and nothing is saved if the changes are no longer the
  ones you saw. The first error stops everything.
- A deletion never cascades: it stops if other rows still belong to the row.
- Not copied safely, so left out and marked: `xml`, geometry, `sql_variant` and similar types. Tables with
  data masking, row-level security, `INSTEAD OF` triggers or without InnoDB are not written.
- Triggers of the target run. Foreign keys or triggers the login cannot see are not taken into account.

<img alt="Compare data: rows to insert, update and delete per table; deletions are not ticked" src="docs/images/datasync-en-light.png">

### ER diagram
Right-click a database or schema → **ER diagram**: every table with its columns and keys, foreign keys
as lines. Referenced tables are placed to the left; drag boxes, scroll, and zoom with Ctrl/⌘ + wheel or
a pinch (+, −, 0 on the keyboard). A double-click opens the table. It reads at most 200 tables and
changes nothing in the database. The last state and the positions of moved boxes are kept, encrypted like
the history, so a diagram shows at once and is updated when the database changed.

<img alt="ER diagram of the shop database: customers, orders, order items and products linked by their foreign keys" src="docs/images/erd-en-light.png">

### Import, export, dump
All of these run as **jobs** in the background, each on a connection of its own. They show progress, can
be cancelled and do not block the rest of the app.
- **Export** a table (with its filter and order) or a query result to **CSV, JSON or SQL INSERT**. Rows
  are streamed, so large tables do not fill the memory. Files are written as `.part` first, so a failed
  export leaves no half file. Text that a spreadsheet would run as a formula gets a `'` in front in
  CSV (switch it off, or `--raw-csv`, to keep it as it is).
- **CSV import** into an existing table: columns are mapped by header name, with a preview of the first
  rows. It runs in one transaction, or in blocks of 1,000 rows with an error log.
- **SQL dump** of a database or single tables, written in Rust (no `mysqldump` needed):
  - Structure, data, views, routines and triggers.
  - A consistent snapshot where the server allows one.
  - SQLite: the definitions as stored, triggers and indexes after the data.
  - Triggers and (SQL Server) foreign keys come after the data.
  - Anything that could not be read is named in the file, never silently left out.
- **Run SQL files** (UTF-8 or UTF-16) with progress. Stop at the first error, or go on and log errors.

<img alt="CSV import dialog with column mapping and a preview of the first rows" src="docs/images/import-en-light.png">

<img alt="SQL dump dialog: whole database or one table, structure and/or data, target file" src="docs/images/dump-en-light.png">

<img alt="The jobs panel with a running export, a SQL file that finished with errors, and a failed import" src="docs/images/jobs-en-light.png">

### Production safety

<img alt="A SQL Server production connection with a red frame: before a statement that may write, DBCraft shows it and asks for a confirmation" src="docs/images/production-en-light.png">

### Interface
- Dark, light or system theme. English and German.
- Command palette (Ctrl+K), keyboard operation, and text contrast of at least 4.5:1. Colour is never the
  only signal.
- A log of every statement sent, with secrets redacted.

<img alt="The command palette finds the tables orders and order_items after typing ord" src="docs/images/palette-en-light.png">

## Keyboard

On macOS use ⌘ where the table says Ctrl (the app shows ⌘ there). Two differences: completing a name is
⌃Space (⌘Space belongs to Spotlight), and deleting a row needs the forward-delete key (fn+⌫ on laptops).

| Key | Action |
|---|---|
| Ctrl+K | command palette |
| Ctrl+T | new query tab |
| Ctrl+Enter | run the statement at the cursor (or the selection) |
| Ctrl+Shift+Enter | run all |
| Ctrl+E | explain |
| Ctrl+Space | complete a name |
| Ctrl+S | apply changes (data tab) / save query (query tab) |
| F5 | refresh |
| Ctrl+F | filter rows |
| Ctrl+I / Ctrl+Delete | add row / delete row |
| Ctrl+D | design table |

## Command line

`dbcraft-cli` uses the same engine and the same saved connections as the app:

```text
dbcraft-cli conns                                   list connections
dbcraft-cli tables CONN [--db DB]                   list tables
dbcraft-cli query CONN "SELECT …" --format csv      run SQL (table, csv or json output)
dbcraft-cli export CONN TABLE --out orders.csv      export a table or --sql result
dbcraft-cli import CONN TABLE file.csv              import a CSV file
dbcraft-cli dump CONN --db shop --out shop.sql      SQL dump
dbcraft-cli run-file CONN script.sql                run an SQL file
dbcraft-cli blob-save CONN TABLE COLUMN FILE --key id=7
dbcraft-cli commands                                every engine command (JSON)
dbcraft-cli exec ID '{…}'                           run any engine command
dbcraft-cli mcp                                     read-only MCP server (docs/MCP.md)
dbcraft-cli control PORT METHOD [JSON]              ask a running app (docs/CONTROL.md)
```

`--demo` uses built-in demo connections, which never reach a real server. Passwords for scripts come from
the environment (`DBCRAFT_PASSWORD`, `DBCRAFT_SSH_PASSWORD`, `DBCRAFT_VAULT_PASSWORD`), never from
arguments.

## Build from source

You need a current stable Rust toolchain (edition 2024) and a C compiler (for `aws-lc-rs`, the TLS crypto
library; SQLite is compiled in).

```bash
git clone https://github.com/KW1-greysky/DBCraft.git
cd DBCraft
cargo build --release
./target/release/dbcraft --demo      # try it with the demo connections
./target/release/dbcraft             # your own connections
```

The binaries are `dbcraft` (the app) and `dbcraft-cli`. CI builds and tests on Linux, Windows and macOS;
the Windows app has not been tried by hand yet.

## Roadmap

- **Next:** polish, accessibility, signed packages.
- **Then:** writing for agents, once there is a security concept for it.
- **Later:** PostgreSQL, a native file dialog, Windows-1252 CSV files.

## Design principles

- **Safe by default:** TLS on, passwords in the keychain or vault, and no data change without a
  preview. Values are always sent as parameters, never pasted into SQL text.
- **Never crash:** server answers are treated as hostile. Rows, cell sizes and memory are limited, and
  the code contains no `unsafe` and no panics.
- **The GUI is just one client of the engine:** the CLI can do everything the interface
  can.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at
your option.
