# Changelog

## 0.5.0 (2026-12-31)

- **ER diagram:** loads much more directly (a few queries for the whole database instead of several per
  table), shows its last state at once and updates it when the database changed. Moved boxes stay where
  you put them.
- **Encrypted local data:** query history, saved queries and the kept diagrams are stored encrypted.
  Existing files are taken over automatically. The key is kept by the system's password store without
  asking you. Going back to 0.4.0 or older afterwards shows history and saved queries as empty; nothing
  is lost, 0.5.0 reads them again. Without a password store they stay unencrypted as before.
- macOS: after an update the new version no longer shows up as a second app in the Dock. This takes
  effect from the update after this one.

## 0.4.0 (2026-12-30)

- **Compare data:** compare the rows of two MySQL/MariaDB or two SQL Server databases, pick per table
  what to insert, update and delete, and apply it in transactions.
- **Compare structure:** compare the tables of two MySQL/MariaDB or two SQL Server databases, tick the
  differences and apply the script to the target (columns, keys, indexes, foreign keys, checks, comments).
- Table designer: index prefix lengths and directions, SQL Server included columns and index filters, and
  MariaDB column checks are no longer lost when the designer rewrites an index or a column.

## 0.3.0 (2026-12-29)

- **Updates:** DBCraft can look for new versions (asks first; "Check for updates…" in the Help menu,
  switch in the settings). On macOS it downloads, verifies and installs them; the old version stays
  until the new one has started. Update information is signed and checked against keys built into
  the app. 0.2.0 and older cannot update themselves.

## 0.2.0 (2026-12-29)

- **SQLite:** open a database file as a connection: tree, data grid with editing, SQL editor with
  explain, table designer, ER diagram, import, export, dump, run SQL files and read-only agent access.
  Changes SQLite cannot make directly rebuild the table in one transaction; tables whose definition
  would not survive that (`WITHOUT ROWID`, `STRICT`, comments, …) are refused. Only existing,
  unencrypted files are opened.
- ER diagram of a database or schema: tables with keys, foreign keys as lines, automatic layout,
  drag, zoom; double-click opens the table.
- `dbcraft-cli exec` connects before commands that need a server.
- Enter in the dialogs for the vault master password, a connection password and saving a query
  confirms them; before, only the button did. Tab now leaves their text field, so the checkbox and
  buttons are reachable by keyboard.
- macOS: shortcut hints show ⌘, ⌃ and ⇧; completing a name is ⌃Space (⌘Space belongs to
  Spotlight and never arrived).

## 0.1.0 (2026-12-28)

First release.

- MySQL ≥ 5.7, MariaDB ≥ 10.4 and SQL Server ≥ 2017, with TLS, SSH tunnel and passwords in the system
  keychain or an encrypted vault.
- Connection tree, data grid with filters and safe editing, SQL editor with explain, history and saved
  queries, table designer with ALTER preview.
- Export (CSV, JSON, SQL), CSV import, SQL dump and running SQL files as background jobs.
- Extra care for production connections.
- Command line client `dbcraft-cli`; read-only MCP server and control port for AI agents.
- Statements that carry a password are not kept in the query history. CSV exports put a `'` before
  text that a spreadsheet would run as a formula (can be switched off; `--raw-csv`).
- English and German, dark and light theme. Packages for Linux, Windows and macOS.

Known limits:

- Packages are not signed or notarized.
- On macOS, hints in the window say "Ctrl" where ⌘ is meant.
- Agents cannot write.
