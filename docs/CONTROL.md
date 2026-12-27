# Control port

Lets scripts and agents reach the **running** app. It is closed unless you start the app with a port:

```bash
dbcraft --control 7979
dbcraft-cli control 7979 commands
dbcraft-cli control 7979 ui.state
dbcraft-cli control 7979 ui.run '{"id":"view.log"}'
dbcraft-cli control 7979 ui.screenshot '{"path":"/tmp/dbcraft.png"}'
dbcraft-cli control 7979 agent.call '{"tool":"query","arguments":{"connection":"Shop","sql":"SELECT 1"}}'
```

**Read only**, on every connection, until there is a security concept for writing.

| Method | What it does |
|---|---|
| `commands` | lists the methods and the allowed app commands |
| `agent.call` | the tools of the [MCP server](MCP.md), with the same limits, redaction and audit log; it sees only connections shared with agents and uses connections of its own |
| `ui.state` | open tabs (kind, title, connection) and whether a dialog is open |
| `ui.run` | view commands only: switch tab or theme, show the sidebar, jobs, history or log; refused while a dialog is open |
| `ui.screenshot` | saves the window to a new `.png` file (absolute path, never overwrites) |

## Security

- Listens on `127.0.0.1` only. The first line of every connection must carry the token
  (`{"id":0,"method":"auth","params":{"token":"…"}}`), then one JSON request per line.
- The token is random, written to `control-PORT.token` in DBCraft's config folder (readable by you
  only) and removed when the app is closed normally. `DBCRAFT_CONTROL_TOKEN` (at least 16 characters)
  replaces it, for the app and the client.
- **A screenshot shows whatever is on screen**, also data of connections that are not shared with
  agents and redacted columns. Only start the port when you need it.
- Passwords typed for this session only, and an unlocked vault, are not used by `agent.call`; save
  agent passwords in the system keychain.
