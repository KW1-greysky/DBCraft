//! Control port: lets scripts and agents reach the *running* app over loopback TCP (as in
//! FTPCraft). Off unless started with `dbcraft --control PORT`.
//!
//! The first line of a connection must prove the token:
//! `{"id":0,"method":"auth","params":{"token":"…"}}`. The token is 256 random bits, written to
//! `<config>/control-<port>.token` (readable by the user only) or taken from
//! `DBCRAFT_CONTROL_TOKEN`. Then one JSON request per line, one reply per line.
//!
//! Read only, until there is a security concept for writing:
//! - `agent.call {tool, arguments}`: the MCP tools with the same rules and audit log. They use
//!   connections of their own, never the tabs or transactions of the user.
//! - `ui.state`, `ui.screenshot`, and `ui.run` for the few [`UI_ALLOWED`] view commands.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use dbcraft_engine::agent::Agent;
use serde_json::{Value as Json, json};

/// Longest request line.
const MAX_LINE: u64 = 1 << 20;
/// Most connections at the same time.
const MAX_CONNECTIONS: usize = 8;
/// Time to send the token.
const MAX_AUTH_LINE: usize = 4096;
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Time the window has to answer (a minimized one may not draw at all).
const UI_TIMEOUT: Duration = Duration::from_secs(30);

/// App commands that only change what is shown. Nothing here may write, run SQL, open a
/// dialog that writes, or drop unsaved edits.
pub const UI_ALLOWED: &[&str] = &[
    "tab.next",
    "view.toggleSidebar",
    "view.toggleBottom",
    "view.jobs",
    "view.history",
    "view.log",
    "app.theme",
];

/// A request for the UI thread; answer through `reply` (`Err` = refused).
pub struct Request {
    pub method: String,
    pub params: Json,
    pub reply: Sender<Result<Json, String>>,
}

pub struct Control {
    pub port: u16,
    pub token_file: Option<PathBuf>,
    pub requests: Receiver<Request>,
}

impl Drop for Control {
    /// The token is only valid while the app runs.
    fn drop(&mut self) {
        if let Some(f) = &self.token_file {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// 256 random bits as hex.
fn new_token() -> Option<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compare without leaking where the first difference is.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A new file readable by the user only; an old one is replaced, never reused.
fn write_token_file(dir: &Path, port: u16, token: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("control-{port}.token"));
    let _ = std::fs::remove_file(&path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&path)?.write_all(token.as_bytes())?;
    Ok(path)
}

/// Start listening. `token`: given by the environment, else one is made and written to
/// `token_dir`. `wake` is called when a request waits for the UI thread.
pub fn start(
    port: u16,
    token: Option<String>,
    token_dir: Option<PathBuf>,
    agent: Agent,
    wake: impl Fn() + Send + Sync + 'static,
) -> Result<Control, String> {
    // Bind first: a second app on the same port must not replace the first one's token.
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (token, token_file) = match token {
        Some(t) if t.len() >= 16 => (t, None),
        Some(_) => return Err("the control token must have at least 16 characters".into()),
        None => {
            let t = new_token().ok_or("could not create a random token")?;
            let dir = token_dir.ok_or("no config folder")?;
            let file = write_token_file(&dir, port, &t).map_err(|e| format!("token file: {e}"))?;
            (t, Some(file))
        }
    };
    let (tx, requests) = channel::<Request>();
    let shared = Arc::new((token, agent, wake));
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("dbcraft-control".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    continue; // dropped = closed
                }
                open.fetch_add(1, Ordering::SeqCst);
                let (tx, shared, count) = (tx.clone(), shared.clone(), open.clone());
                let spawned = std::thread::Builder::new()
                    .name("dbcraft-control-conn".into())
                    .spawn(move || {
                        let (token, agent, wake) = &*shared;
                        let _ = serve(conn, token, agent, &tx, wake);
                        count.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    open.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Control {
        port,
        token_file,
        requests,
    })
}

fn answer(method: &str, params: Json, agent: &Agent, tx: &Sender<Request>, wake: &dyn Fn()) -> Result<Json, String> {
    match method {
        "commands" => Ok(json!({
            "methods": ["commands", "agent.call", "ui.state", "ui.run", "ui.screenshot"],
            "uiCommands": UI_ALLOWED,
            "note": "agent.call takes {tool, arguments} like the MCP server (docs/MCP.md)",
        })),
        "agent.call" => {
            let tool = params["tool"].as_str().ok_or("Missing parameter: tool")?;
            agent.call(tool, &params["arguments"], &Default::default())
        }
        "ui.state" | "ui.run" | "ui.screenshot" => {
            let (reply, result) = channel();
            let request = Request {
                method: method.to_string(),
                params,
                reply,
            };
            tx.send(request).map_err(|_| "the app is closing")?;
            wake();
            result.recv_timeout(UI_TIMEOUT).map_err(|_| "the app did not answer")?
        }
        _ => Err("unknown method (see commands)".into()),
    }
}

/// The first line, at most [`MAX_AUTH_LINE`] bytes and complete within [`AUTH_TIMEOUT`]:
/// without a token nobody holds a connection by sending byte after byte.
fn auth_line(conn: &TcpStream, reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let deadline = Instant::now() + AUTH_TIMEOUT;
    let mut line = Vec::new();
    while !line.ends_with(b"\n") && line.len() < MAX_AUTH_LINE {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        conn.set_read_timeout(Some(left))?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let n = buf.iter().position(|b| *b == b'\n').map_or(buf.len(), |p| p + 1);
        line.extend(buf.iter().take(n));
        reader.consume(n);
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn serve(conn: TcpStream, token: &str, agent: &Agent, tx: &Sender<Request>, wake: &dyn Fn()) -> std::io::Result<()> {
    let mut out = conn.try_clone()?;
    let mut reader = BufReader::new(conn.try_clone()?);
    // First line: the token, nothing else.
    let mut line = auth_line(&conn, &mut reader)?;
    let first: Json = serde_json::from_str(&line).unwrap_or(Json::Null);
    let ok = first["method"] == "auth" && first["params"]["token"].as_str().is_some_and(|t| same(t, token));
    if !ok {
        let refused = json!({ "id": first["id"], "ok": false, "error": "authentication required" });
        return writeln!(out, "{refused}");
    }
    writeln!(out, "{}", json!({ "id": first["id"], "ok": true, "result": {} }))?;
    conn.set_read_timeout(None)?;
    loop {
        line.clear();
        if (&mut reader).take(MAX_LINE).read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        // Anything that is not a request (also an overlong line) ends the connection.
        let Ok(req) = serde_json::from_str::<Json>(&line) else {
            return Ok(());
        };
        let method = req["method"].as_str().unwrap_or_default();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        let reply = match answer(method, params, agent, tx, wake) {
            Ok(result) => json!({ "id": req["id"], "ok": true, "result": result }),
            Err(error) => json!({ "id": req["id"], "ok": false, "error": error }),
        };
        writeln!(out, "{reply}")?;
    }
}

#[cfg(test)]
mod tests {
    use dbcraft_engine::agent::AgentSource;

    use super::*;

    const TOKEN: &str = "0123456789abcdef0123";

    fn roundtrip(port: u16, lines: &[Json]) -> Result<Vec<Json>, std::io::Error> {
        let conn = TcpStream::connect(("127.0.0.1", port))?;
        let mut out = conn.try_clone()?;
        let mut reader = BufReader::new(conn);
        let mut replies = Vec::new();
        for l in lines {
            if writeln!(out, "{l}").is_err() {
                break;
            }
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            replies.push(serde_json::from_str(&line).unwrap_or(Json::Null));
        }
        Ok(replies)
    }

    fn demo(dir: Option<PathBuf>, token: Option<&str>) -> Result<Control, String> {
        let agent = Agent::new(AgentSource::Demo);
        start(0, token.map(str::to_string), dir, agent, || {})
    }

    fn auth() -> Json {
        json!({ "id": 0, "method": "auth", "params": { "token": TOKEN } })
    }

    #[test]
    fn without_the_token_nothing_happens() -> Result<(), Box<dyn std::error::Error>> {
        let ctl = demo(None, Some(TOKEN))?;
        for first in [
            json!({ "id": 0, "method": "auth", "params": { "token": "nope-nope-nope-nope" } }),
            json!({ "id": 1, "method": "ui.run", "params": { "id": "app.theme" } }),
        ] {
            let r = roundtrip(ctl.port, &[first, json!({ "id": 2, "method": "commands" })])?;
            assert_eq!(r.len(), 1);
            assert_eq!(r[0]["ok"], false);
        }
        assert!(ctl.requests.try_recv().is_err());
        assert!(demo(None, Some("short")).is_err());
        Ok(())
    }

    #[test]
    fn data_is_read_by_the_agent_rules_and_nothing_else_exists() -> Result<(), Box<dyn std::error::Error>> {
        let ctl = demo(None, Some(TOKEN))?;
        let call = |id: u32, sql: &str| {
            json!({ "id": id, "method": "agent.call", "params":
                { "tool": "query", "arguments": { "connection": "Shop Staging", "sql": sql } } })
        };
        let r = roundtrip(
            ctl.port,
            &[
                auth(),
                call(1, "SELECT id FROM customers LIMIT 1"),
                call(2, "DELETE FROM customers"),
                json!({ "id": 3, "method": "engine.execute", "params": { "command": "conn.save" } }),
            ],
        )?;
        assert_eq!(r[1]["ok"], true, "{}", r[1]);
        assert_eq!(r[2]["ok"], false);
        assert_eq!(r[3]["ok"], false);
        Ok(())
    }

    #[test]
    fn the_token_file_is_private_and_removed() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("dbcraft-control-{}", std::process::id()));
        let ctl = demo(Some(dir.clone()), None)?;
        let file = ctl.token_file.clone().ok_or("no token file")?;
        assert_eq!(std::fs::read_to_string(&file)?.len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
        }
        drop(ctl);
        assert!(!file.exists());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod app_tests {
    use super::UI_ALLOWED;
    use crate::app::{App, UI_COMMANDS};
    use crate::theme::ThemeMode;

    #[test]
    fn only_view_commands_can_be_run() {
        let mut app = App::new(
            dbcraft_engine::demo::session(),
            ThemeMode::Light,
            dbcraft_i18n::Lang::En,
        );
        for c in UI_COMMANDS.iter().filter(|c| !UI_ALLOWED.contains(&c.id)) {
            assert!(app.control_run(c.id).is_err(), "{}", c.id);
        }
        assert!(app.control_run("view.log").is_ok());
        assert!(app.control_state()["tabs"].is_array());
        assert!(UI_ALLOWED.iter().all(|a| UI_COMMANDS.iter().any(|c| c.id == *a)));
    }
}
