# DBCraft MCP server

Gives AI agents **read-only** access to the connections you share with them. It talks MCP over
stdin/stdout.

> Early state: tested against MariaDB 11.4 and SQL Server 2022 test servers, not yet in daily use.

## Set up

1. In the app, open a connection's **Agents** page and choose *Read only*. Connections set to
   *Nothing* (the default) do not exist for agents.
2. Recommended: create a database user with read rights only, enter it as **Agent login** and save its
   password (the password is read from stdin, so it does not show up in the shell history):

   ```bash
   read -rs PW; printf '%s' "$PW" | dbcraft-cli mcp-password "My connection"; unset PW
   ```

3. Register the server in your MCP client, for example:

   ```bash
   claude mcp add dbcraft -- /path/to/dbcraft-cli mcp
   ```

   `dbcraft-cli --demo mcp` serves the demo data instead.

## Tools

`list_connections`, `list_databases`, `list_tables`, `describe_table`, `preview_table`, `query`,
`explain`. There is no tool that writes.

## Limits

- `query` and `explain` take one `SELECT` or `WITH … SELECT`. Comments, variables, a second statement,
  system schemas, linked servers and functions that wait, lock or read files are refused.
- At most 500 rows and about 1 MB per answer, 4 KB per cell, 30 s per statement.
- MySQL/MariaDB: the query runs as a prepared statement in a read-only transaction.
  SQL Server has no read-only transaction; the query is rolled back afterwards.
- SQLite: the file is opened read-only, and the database itself allows only reading; redacted columns are
  refused by name wherever a query reaches them.
- Redacted columns: on a connection with redaction patterns, a query may not name a matching column or
  table and may not use `*` (except `COUNT(*)`); names must be ASCII. `preview_table` leaves the
  columns out.
- Vault passwords are not used: the vault stays locked, so save agent passwords in the system keychain.
  An unknown SSH host key has to be confirmed in the app first.

## What this does not protect against

- **The checks are a second line of defence.** Only a database login without write rights, and without
  rights on secret columns, really enforces them. A view or function can expose a redacted column under
  another name.
- **It is no sandbox.** An agent that can run shell commands as you can call `dbcraft-cli` directly, with
  your own login.
- **Data can contain instructions** meant to steer the agent (prompt injection).

## Audit log

Every call is written to `agent_audit.log` in DBCraft's config folder before it runs: time, tool,
arguments (including the SQL, which may contain personal data), row count and error. Results are not
logged. If the file cannot be written, the call is refused.
