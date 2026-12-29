//! DBCraft command line. Everything goes through the engine's commands, like the GUI.
//!
//! ```text
//! dbcraft-cli [--demo] <command>
//!   mcp                              MCP server for AI agents (stdio, read only)
//!   control PORT METHOD [JSON]       ask a running app (docs/CONTROL.md)
//!   mcp-password CONN                save the password of the agent login
//!   commands                         all engine commands (JSON)
//!   exec ID [JSON]                   run a command; waits for its request, prints JSON
//!   conns                            list connections
//!   tables CONN [--db DB] [--schema S]
//!   query CONN SQL [--db DB] [--format table|csv|json] [--max-rows N]
//!   export CONN (TABLE | --sql SQL) --out FILE [--format csv|json|sql] …
//!   dump CONN [TABLE …] --out FILE [--db DB] [--schema S] [--structure-only | --data-only] …
//!   run-file CONN FILE [--db DB] [--continue] [--confirmed]
//!   blob-save CONN TABLE COLUMN FILE --key k=v[,k=v] …  /  blob-load … [--confirmed] [--preview]
//!   import CONN TABLE FILE [--db DB] [--schema S] [--columns a,-,b] [--blocks] …
//! ```
//! CONN is a connection id or name. Exit codes: 0 ok, 1 error, 2 wrong usage.

use std::process::ExitCode;
use std::time::Duration;

use dbcraft_core::{Outcome, ResultSet};
use dbcraft_engine::agent::{Agent, AgentSource};
use dbcraft_engine::{Reply, ReqState, Session};
use serde_json::{Value as Json, json};

const USAGE: &str = "dbcraft-cli [--demo] <command>
  mcp                               MCP server for AI agents on stdin/stdout (read only)
  control PORT METHOD [JSON]        ask a running `dbcraft --control PORT` (read only)
  mcp-password CONN                 save the password of the agent login (read from stdin)
  commands                          all engine commands (JSON)
  exec ID [JSON]                    run a command; waits for its request, prints JSON
  conns                             list connections
  tables CONN [--db DB] [--schema S]
  query CONN SQL [--db DB] [--format table|csv|json] [--max-rows N]
  export CONN (TABLE | --sql SQL) --out FILE [--db DB] [--schema S] [--format csv|json|sql]
         [--where W] [--delimiter , ; tab |] [--bom] [--no-header] [--raw-csv] [--overwrite]
  dump CONN [TABLE ...] --out FILE [--db DB] [--schema S] [--structure-only | --data-only]
         [--drop] [--overwrite]
                                    SQL dump of the database (tables, views, routines,
                                    triggers, data) or of the given tables only; --drop adds
                                    DROP ... IF EXISTS; objects that could not be read are
                                    named in the file and FILE.errors.log (exit code 1)
  run-file CONN FILE [--db DB] [--continue] [--confirmed]
                                    run an SQL file (UTF-8, or UTF-16 with BOM); stops at the
                                    first error unless --continue (errors then go to
                                    FILE.errors.log, exit code 1); production connections
                                    need --confirmed
  blob-save CONN TABLE COLUMN FILE --key K=V[,K=V] [--db DB] [--schema S] [--overwrite]
                                    save one cell (binary or text) to FILE; --key names the
                                    row by its key columns
  blob-load CONN TABLE COLUMN FILE --key K=V[,K=V] [--db DB] [--schema S] [--confirmed]
         [--preview]                load FILE (at most 64 MB; text columns: UTF-8) into one cell
                                    with one UPDATE; --preview prints it without running;
                                    production connections need --confirmed
  import CONN TABLE FILE [--db DB] [--schema S] [--delimiter , ; tab |] [--no-header]
         [--columns a,-,b] [--keep-empty] [--blocks] [--identity-insert] [--confirmed] [--preview]
                                    import a CSV file into an existing table; columns by header
                                    name (or position with --no-header, or --columns, - = skip);
                                    empty fields are NULL unless --keep-empty (\"\" stays empty
                                    text); one transaction unless --blocks (commit every 1000
                                    rows, failed blocks to FILE.errors.log); --preview prints
                                    the mapping and the first rows
CONN is a connection id or name. Without --demo the saved connections are used;
--demo uses the built-in demo connections.
Passwords come from the keychain or vault. For scripts: DBCRAFT_PASSWORD (connection
password), DBCRAFT_SSH_PASSWORD (SSH password or key passphrase) and DBCRAFT_VAULT_PASSWORD
(master password) in the environment, never as arguments (they would show up in the
process list). An unknown SSH host key is shown with the command that trusts it.";

const WAIT: Duration = Duration::from_secs(300);

struct Fail(String, u8);

fn usage(msg: &str) -> Fail {
    Fail(format!("{msg}\n\n{USAGE}"), 2)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let demo = take_flag(&mut args, "--demo");
    if args.is_empty() || take_flag(&mut args, "--help") || take_flag(&mut args, "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if matches!(
        args.first().map(String::as_str),
        Some("mcp" | "mcp-password" | "control")
    ) {
        let apart = if args[0] == "control" {
            control(&args[1..])
        } else {
            mcp(args, demo)
        };
        return match apart {
            Ok(()) => ExitCode::SUCCESS,
            Err(Fail(msg, code)) => {
                eprintln!("{msg}");
                ExitCode::from(code)
            }
        };
    }
    let mut s = if demo {
        dbcraft_engine::demo::session()
    } else {
        Session::load()
    };
    if let Some(e) = &s.load_error {
        eprintln!("Saved connections could not be read: {e}");
    }
    // Scripts may unlock the vault up front (needed e.g. to save a password into it).
    if let Ok(master) = std::env::var("DBCRAFT_VAULT_PASSWORD")
        && s.vault.as_ref().is_some_and(|v| v.exists())
        && let Err(e) = s.execute("vault.unlock", &json!({ "master": master }))
    {
        eprintln!("{}", e.0);
        return ExitCode::from(1);
    }
    match run(&mut s, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail(msg, code)) => {
            eprintln!("{msg}");
            ExitCode::from(code)
        }
    }
}

/// The MCP server and the password of its login. Apart from the other commands: it shares no
/// session with them and never unlocks the vault.
fn mcp(mut args: Vec<String>, demo: bool) -> Result<(), Fail> {
    let agent = Agent::new(if demo { AgentSource::Demo } else { AgentSource::User });
    let cmd = args.remove(0);
    match (cmd.as_str(), args.as_slice()) {
        ("mcp", []) => dbcraft_mcp::serve(&agent, std::io::BufReader::new(std::io::stdin()), std::io::stdout())
            .map_err(|e| Fail(e.to_string(), 1)),
        ("mcp-password", [conn]) => {
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| Fail(e.to_string(), 1))?;
            let password = line.trim_end_matches(['\r', '\n']);
            if password.is_empty() {
                return Err(usage("mcp-password reads the password from stdin"));
            }
            agent.save_password(conn, password).map_err(|e| Fail(e, 1))
        }
        _ => Err(usage("Wrong arguments for mcp")),
    }
}

/// Talk to a running `dbcraft --control PORT`. The token comes from `DBCRAFT_CONTROL_TOKEN`
/// or the app's token file.
fn control(args: &[String]) -> Result<(), Fail> {
    use std::io::{BufRead, BufReader, Write};
    let (port, method) = match args {
        [port, method] | [port, method, _] => (port.parse::<u16>(), method),
        _ => return Err(usage("control PORT METHOD [JSON]")),
    };
    let port = port.map_err(|_| usage("control: PORT is a number"))?;
    let params: Json = match args.get(2) {
        None => json!({}),
        Some(p) => serde_json::from_str(p).map_err(|e| usage(&format!("Invalid JSON: {e}")))?,
    };
    let token = std::env::var("DBCRAFT_CONTROL_TOKEN")
        .ok()
        .or_else(|| {
            let file = dbcraft_engine::store::config_dir()?.join(format!("control-{port}.token"));
            std::fs::read_to_string(file).ok().map(|t| t.trim().to_string())
        })
        .ok_or_else(|| Fail(format!("No control token: is `dbcraft --control {port}` running?"), 1))?;
    let io = |e: std::io::Error| Fail(format!("127.0.0.1:{port}: {e}"), 1);
    let conn = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(io)?;
    let mut out = conn.try_clone().map_err(io)?;
    let mut reader = BufReader::new(conn);
    let mut ask = |request: Json| -> Result<Json, Fail> {
        writeln!(out, "{request}").map_err(io)?;
        let mut line = String::new();
        reader.read_line(&mut line).map_err(io)?;
        serde_json::from_str(&line).map_err(|_| Fail("The app sent no answer".into(), 1))
    };
    let mut reply = ask(json!({ "id": 0, "method": "auth", "params": { "token": token } }))?;
    if reply["ok"] == json!(true) {
        reply = ask(json!({ "id": 1, "method": method, "params": params }))?;
    }
    println!("{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
    if reply["ok"] == json!(true) {
        Ok(())
    } else {
        Err(Fail("The request failed".into(), 1))
    }
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

fn take_opt(args: &mut Vec<String>, name: &str) -> Result<Option<String>, Fail> {
    let Some(i) = args.iter().position(|a| a == name) else {
        return Ok(None);
    };
    if i + 1 >= args.len() {
        return Err(usage(&format!("{name} needs a value")));
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Ok(Some(v))
}

fn exec(s: &mut Session, id: &str, p: &Json) -> Result<Json, Fail> {
    let r = s.execute(id, p).map_err(|e| Fail(e.0, 1));
    // Notices (e.g. "keychain not available") go to stderr instead of being lost.
    s.events.retain(|e| match e {
        dbcraft_engine::Event::Notice(msg) => {
            eprintln!("{msg}");
            false
        }
        _ => true,
    });
    r
}

/// Run a command; if it started a request, wait for it.
fn exec_wait(s: &mut Session, id: &str, p: &Json) -> Result<(Json, Option<Reply>), Fail> {
    let r = exec(s, id, p)?;
    let Some(req) = r.get("request").and_then(Json::as_u64) else {
        return Ok((r, None));
    };
    match s.wait(req, WAIT).map_err(|e| Fail(e.0, 1))? {
        ReqState::Done(reply) => Ok((r, Some(reply.clone()))),
        ReqState::Failed(e) => Err(Fail(e.clone(), 1)),
        ReqState::Pending => Err(Fail("timed out".into(), 1)),
    }
}

fn find_conn(s: &Session, arg: &str) -> Result<u32, Fail> {
    if s.conns.is_empty() {
        return Err(Fail(
            "No connections. Add one in the app, or use --demo for the demo connections.".into(),
            1,
        ));
    }
    let found = arg
        .parse::<u32>()
        .ok()
        .filter(|id| s.conn(*id).is_some())
        .or_else(|| s.conns.iter().find(|c| c.name.eq_ignore_ascii_case(arg)).map(|c| c.id));
    found.ok_or_else(|| Fail(format!("Unknown connection: {arg}"), 1))
}

/// Open the connection; answer password questions from the environment.
fn connect(s: &mut Session, conn: u32) -> Result<(), Fail> {
    let name = s.conn(conn).map(|c| c.name.clone()).unwrap_or_default();
    s.events.clear();
    exec(s, "conn.connect", &json!({ "conn": conn }))?;
    for _ in 0..2 {
        let events = std::mem::take(&mut s.events);
        if events.contains(&dbcraft_engine::Event::VaultLocked(conn)) {
            let master = std::env::var("DBCRAFT_VAULT_PASSWORD").map_err(|_| {
                Fail(
                    format!("{name}: the password vault is locked; set DBCRAFT_VAULT_PASSWORD"),
                    1,
                )
            })?;
            exec(s, "vault.unlock", &json!({ "master": master }))?;
            exec(s, "conn.connect", &json!({ "conn": conn }))?;
        } else if events.contains(&dbcraft_engine::Event::NeedPassword(conn)) {
            let pw = std::env::var("DBCRAFT_PASSWORD").map_err(|_| {
                Fail(
                    format!("{name}: no saved password; save it in the app or set DBCRAFT_PASSWORD"),
                    1,
                )
            })?;
            exec(s, "conn.connect", &json!({ "conn": conn, "password": pw }))?;
        }
    }
    s.settle(WAIT);
    // The SSH tunnel asks only after trying: host key first, then password or passphrase.
    let events = std::mem::take(&mut s.events);
    for e in &events {
        if let dbcraft_engine::Event::SshHostKey {
            host,
            port,
            key_type,
            fingerprint,
            expected,
            ..
        } = e
        {
            let what = match expected {
                Some(old) => format!(
                    "the SSH host key of {host}:{port} has CHANGED (trusted: {old}, now: {key_type} {fingerprint})"
                ),
                None => format!("unknown SSH host key of {host}:{port}: {key_type} {fingerprint}"),
            };
            let replace = if expected.is_some() { ", \"replace\": true" } else { "" };
            return Err(Fail(
                format!(
                    "{name}: {what}\nCheck it with the server administrator, then trust it:\n  dbcraft-cli exec ssh.trust '{{\"host\": \"{host}\", \"port\": {port}, \"fingerprint\": \"{fingerprint}\"{replace}}}'"
                ),
                1,
            ));
        }
    }
    if events
        .iter()
        .any(|e| matches!(e, dbcraft_engine::Event::NeedSshSecret { conn: c, .. } if *c == conn))
    {
        let pw = std::env::var("DBCRAFT_SSH_PASSWORD").map_err(|_| {
            Fail(
                format!(
                    "{name}: SSH password or key passphrase needed; save it in the app or set DBCRAFT_SSH_PASSWORD"
                ),
                1,
            )
        })?;
        exec(s, "conn.connect", &json!({ "conn": conn, "sshSecret": pw }))?;
        s.settle(WAIT);
    }
    match s.conn_state(conn) {
        dbcraft_engine::ConnState::Open(_) => Ok(()),
        dbcraft_engine::ConnState::Failed(e) => Err(Fail(format!("{name}: {e}"), 1)),
        _ => Err(Fail(format!("{name}: not connected"), 1)),
    }
}

fn demo_note(s: &Session, conn: u32) {
    if s.server(conn).is_some_and(|i| i.demo) {
        eprintln!("(demo database: nothing reaches a real server, nothing is stored)");
    }
}

fn print_json(v: &Json) -> Result<(), Fail> {
    let text = serde_json::to_string_pretty(v).map_err(|e| Fail(e.to_string(), 1))?;
    println!("{text}");
    Ok(())
}

fn run(s: &mut Session, mut args: Vec<String>) -> Result<(), Fail> {
    let cmd = args.remove(0);
    match cmd.as_str() {
        "commands" => {
            let list: Vec<_> = dbcraft_engine::COMMANDS.iter().map(|c| c.info()).collect();
            print_json(&serde_json::to_value(list).map_err(|e| Fail(e.to_string(), 1))?)
        }
        "exec" => {
            let id = args.first().cloned().ok_or_else(|| usage("exec needs a command id"))?;
            let p: Json = match args.get(1) {
                Some(text) => serde_json::from_str(text).map_err(|e| usage(&format!("invalid JSON: {e}")))?,
                None => json!({}),
            };
            // Commands on a server need the connection first; this process has none yet.
            if ["schema.", "table.", "data."].iter().any(|g| id.starts_with(g))
                && let Some(conn) = p.get("conn").and_then(Json::as_u64).and_then(|c| u32::try_from(c).ok())
            {
                connect(s, conn)?;
            }
            let (r, reply) = exec_wait(s, &id, &p)?;
            if let Some(job) = r.get("job").and_then(Json::as_u64) {
                // Jobs run in this process: wait for the end, then show the job.
                let ended = wait_job(s, job);
                let info = s.jobs.get(job).map(serde_json::to_value);
                if let Some(Ok(v)) = info {
                    print_json(&v)?;
                }
                return ended.map(|_| ());
            }
            match reply {
                Some(reply) => print_json(&dbcraft_engine::cmd::reply_json(&reply).map_err(|e| Fail(e.0, 1))?),
                None => print_json(&r),
            }
        }
        "conns" => {
            for c in &s.conns {
                let mut flags = Vec::new();
                if c.production {
                    flags.push("production");
                }
                if c.demo.is_some() {
                    flags.push("demo");
                }
                let target = if c.kind == dbcraft_core::DbKind::Sqlite {
                    c.file.clone()
                } else {
                    format!("{}@{}:{}", c.user, c.host, c.port)
                };
                println!(
                    "{:>3}  {:<16} {:<10} {target}  {}",
                    c.id,
                    c.name,
                    c.kind.label(),
                    flags.join(", ")
                );
            }
            if s.conns.is_empty() {
                eprintln!("No connections. Add one in the app, or use --demo for the demo connections.");
            }
            Ok(())
        }
        "tables" => {
            let db = take_opt(&mut args, "--db")?;
            let schema = take_opt(&mut args, "--schema")?;
            let conn = find_conn(s, args.first().ok_or_else(|| usage("tables needs a connection"))?)?;
            connect(s, conn)?;
            let db = db
                .or_else(|| s.conn(conn).map(|c| c.database.clone()))
                .unwrap_or_default();
            let schema = schema.unwrap_or_else(|| {
                if s.conn(conn).is_some_and(|c| c.kind.has_schemas()) {
                    "dbo".into()
                } else {
                    String::new()
                }
            });
            let (_, reply) = exec_wait(s, "schema.objects", &json!({"conn": conn, "db": db, "schema": schema}))?;
            if let Some(Reply::Objects(o)) = reply {
                for (t, rows) in o.tables {
                    println!("{t:<32} ~{rows} rows");
                }
                for v in o.views {
                    println!("{v:<32} view");
                }
            }
            demo_note(s, conn);
            Ok(())
        }
        "query" => {
            let db = take_opt(&mut args, "--db")?;
            let format = take_opt(&mut args, "--format")?.unwrap_or_else(|| "table".into());
            let max_rows = take_opt(&mut args, "--max-rows")?;
            if args.len() != 2 {
                return Err(usage("query needs a connection and SQL"));
            }
            let conn = find_conn(s, &args[0])?;
            connect(s, conn)?;
            let mut p = json!({"conn": conn, "sql": args[1]});
            if let Some(db) = db {
                p["db"] = json!(db);
            }
            if let Some(n) = max_rows {
                let n: u64 = n.parse().map_err(|_| usage("--max-rows needs a number"))?;
                p["maxRows"] = json!(n);
            }
            let (_, reply) = exec_wait(s, "query.run", &p)?;
            let Some(Reply::Statements(list)) = reply else {
                return Err(Fail("no result".into(), 1));
            };
            let mut failed = None;
            for st in &list {
                match &st.outcome {
                    Ok(Outcome::Rows(r)) => print_rows(r, &format)?,
                    Ok(Outcome::Affected { rows }) => eprintln!("{rows} rows affected"),
                    Ok(Outcome::Ok) => eprintln!("OK"),
                    Err(e) => failed = Some(e.message.clone()),
                }
            }
            demo_note(s, conn);
            match failed {
                Some(e) => Err(Fail(e, 1)),
                None => Ok(()),
            }
        }
        "export" => {
            let db = take_opt(&mut args, "--db")?;
            let schema = take_opt(&mut args, "--schema")?;
            let sql = take_opt(&mut args, "--sql")?;
            let out = take_opt(&mut args, "--out")?.ok_or_else(|| usage("export needs --out FILE"))?;
            let format = take_opt(&mut args, "--format")?.unwrap_or_else(|| {
                match out.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
                    Some("json") => "json".into(),
                    Some("sql") => "sql".into(),
                    _ => "csv".into(),
                }
            });
            let filter = take_opt(&mut args, "--where")?;
            let delimiter = take_opt(&mut args, "--delimiter")?;
            let bom = take_flag(&mut args, "--bom");
            let no_header = take_flag(&mut args, "--no-header");
            let raw = take_flag(&mut args, "--raw-csv");
            let overwrite = take_flag(&mut args, "--overwrite");
            let conn = find_conn(s, args.first().ok_or_else(|| usage("export needs a connection"))?)?;
            let mut p = json!({"conn": conn, "path": out, "format": format, "overwrite": overwrite,
                "header": !no_header, "bom": bom, "raw": raw});
            p["db"] = json!(
                db.or_else(|| s.conn(conn).map(|c| c.database.clone()))
                    .unwrap_or_default()
            );
            match (sql, args.get(1)) {
                (Some(sql), None) => p["sql"] = json!(sql),
                (None, Some(table)) => {
                    p["table"] = json!(table);
                    let default_schema = if s.conn(conn).is_some_and(|c| c.kind.has_schemas()) {
                        "dbo"
                    } else {
                        ""
                    };
                    p["schema"] = json!(schema.unwrap_or_else(|| default_schema.into()));
                    if let Some(w) = filter {
                        p["where"] = json!(w);
                    }
                }
                _ => return Err(usage("export needs a TABLE or --sql SQL")),
            }
            if let Some(d) = delimiter {
                p["delimiter"] = json!(d);
            }
            connect(s, conn)?;
            let r = exec(s, "export.run", &p)?;
            if r.get("exists").and_then(Json::as_bool) == Some(true) {
                return Err(Fail(format!("{out} exists already; add --overwrite to replace it"), 1));
            }
            let job = r
                .get("job")
                .and_then(Json::as_u64)
                .ok_or_else(|| Fail("no job started".into(), 1))?;
            let summary = wait_job(s, job)?;
            eprintln!("{summary}");
            demo_note(s, conn);
            Ok(())
        }
        "dump" => {
            let db = take_opt(&mut args, "--db")?;
            let schema = take_opt(&mut args, "--schema")?;
            let out = take_opt(&mut args, "--out")?.ok_or_else(|| usage("dump needs --out FILE"))?;
            let structure_only = take_flag(&mut args, "--structure-only");
            let data_only = take_flag(&mut args, "--data-only");
            if structure_only && data_only {
                return Err(usage("--structure-only and --data-only exclude each other"));
            }
            let drop = take_flag(&mut args, "--drop");
            let overwrite = take_flag(&mut args, "--overwrite");
            let conn = find_conn(s, args.first().ok_or_else(|| usage("dump needs a connection"))?)?;
            let db = db
                .or_else(|| s.conn(conn).map(|c| c.database.clone()))
                .unwrap_or_default();
            if db.is_empty() {
                return Err(usage("dump needs --db DB (the connection has no default database)"));
            }
            let tables: Vec<&String> = args.iter().skip(1).collect();
            let mut p = json!({"conn": conn, "path": out, "db": db, "tables": tables,
                "structure": !data_only, "data": !structure_only, "drop": drop, "overwrite": overwrite});
            if let Some(sc) = schema {
                p["schema"] = json!(sc);
            }
            connect(s, conn)?;
            let r = exec(s, "dump.run", &p)?;
            if r.get("exists").and_then(Json::as_bool) == Some(true) {
                return Err(Fail(format!("{out} exists already; add --overwrite to replace it"), 1));
            }
            let job = r
                .get("job")
                .and_then(Json::as_u64)
                .ok_or_else(|| Fail("no job started".into(), 1))?;
            let summary = wait_job(s, job)?;
            eprintln!("{summary}");
            demo_note(s, conn);
            Ok(())
        }
        "run-file" => {
            let db = take_opt(&mut args, "--db")?;
            let go_on = take_flag(&mut args, "--continue");
            let confirmed = take_flag(&mut args, "--confirmed");
            if args.len() != 2 {
                return Err(usage("run-file needs a connection and a file"));
            }
            let conn = find_conn(s, &args[0])?;
            let mut p = json!({"conn": conn, "path": args[1], "continueOnError": go_on, "confirmed": confirmed});
            if let Some(db) = db {
                p["db"] = json!(db);
            }
            connect(s, conn)?;
            let r = exec(s, "sqlfile.run", &p)?;
            let job = r
                .get("job")
                .and_then(Json::as_u64)
                .ok_or_else(|| Fail("no job started".into(), 1))?;
            let summary = wait_job(s, job)?;
            eprintln!("{summary}");
            demo_note(s, conn);
            Ok(())
        }
        "blob-save" | "blob-load" => {
            let load = cmd == "blob-load";
            let db = take_opt(&mut args, "--db")?;
            let schema = take_opt(&mut args, "--schema")?;
            let key = take_opt(&mut args, "--key")?.ok_or_else(|| usage("--key K=V[,K=V] is needed"))?;
            let overwrite = take_flag(&mut args, "--overwrite");
            let confirmed = take_flag(&mut args, "--confirmed");
            let preview = take_flag(&mut args, "--preview");
            if args.len() != 4 {
                return Err(usage(
                    "blob-save/blob-load need a connection, a table, a column and a file",
                ));
            }
            let mut k = serde_json::Map::new();
            for pair in key.split(',') {
                let (name, value) = pair
                    .split_once('=')
                    .ok_or_else(|| usage("--key needs K=V pairs, separated by commas"))?;
                k.insert(name.trim().to_string(), json!(value.trim()));
            }
            let conn = find_conn(s, &args[0])?;
            let default_schema = if s.conn(conn).is_some_and(|c| c.kind.has_schemas()) {
                "dbo"
            } else {
                ""
            };
            let p = json!({
                "conn": conn,
                "db": db.or_else(|| s.conn(conn).map(|c| c.database.clone())).unwrap_or_default(),
                "schema": schema.unwrap_or_else(|| default_schema.into()),
                "table": args[1],
                "column": args[2],
                "path": args[3],
                "key": k,
                "overwrite": overwrite,
                "confirmed": confirmed,
                "preview": preview,
            });
            connect(s, conn)?;
            exec_wait(s, "table.describe", &p)?;
            let r = exec(s, if load { "blob.load" } else { "blob.save" }, &p)?;
            if r.get("exists").and_then(Json::as_bool) == Some(true) {
                return Err(Fail(
                    format!("{} exists already; add --overwrite to replace it", args[3]),
                    1,
                ));
            }
            if load && (preview || r.get("job").is_none()) {
                println!("{}", r.get("statement").and_then(Json::as_str).unwrap_or(""));
                return Ok(());
            }
            let job = r
                .get("job")
                .and_then(Json::as_u64)
                .ok_or_else(|| Fail("no job started".into(), 1))?;
            let summary = wait_job(s, job)?;
            eprintln!("{summary}");
            demo_note(s, conn);
            Ok(())
        }
        "import" => {
            let db = take_opt(&mut args, "--db")?;
            let schema = take_opt(&mut args, "--schema")?;
            let delimiter = take_opt(&mut args, "--delimiter")?;
            let columns = take_opt(&mut args, "--columns")?;
            let no_header = take_flag(&mut args, "--no-header");
            let keep_empty = take_flag(&mut args, "--keep-empty");
            let blocks = take_flag(&mut args, "--blocks");
            let identity = take_flag(&mut args, "--identity-insert");
            let confirmed = take_flag(&mut args, "--confirmed");
            let preview = take_flag(&mut args, "--preview");
            if args.len() != 3 {
                return Err(usage("import needs a connection, a table and a file"));
            }
            let conn = find_conn(s, &args[0])?;
            let default_schema = if s.conn(conn).is_some_and(|c| c.kind.has_schemas()) {
                "dbo"
            } else {
                ""
            };
            let mut p = json!({
                "conn": conn,
                "db": db.or_else(|| s.conn(conn).map(|c| c.database.clone())).unwrap_or_default(),
                "schema": schema.unwrap_or_else(|| default_schema.into()),
                "table": args[1],
                "path": args[2],
                "header": !no_header,
                "emptyIsNull": !keep_empty,
                "blocks": blocks,
                "identityInsert": identity,
                "confirmed": confirmed,
            });
            if let Some(d) = delimiter {
                p["delimiter"] = json!(d);
            }
            if let Some(c) = columns {
                // a,b,-,c: "-" skips a file column.
                let list: Vec<Json> = c
                    .split(',')
                    .map(|n| match n.trim() {
                        "-" | "" => Json::Null,
                        n => json!(n),
                    })
                    .collect();
                p["columns"] = json!(list);
            }
            connect(s, conn)?;
            // Known table: the engine checks the mapping before the job starts.
            exec_wait(s, "table.describe", &p)?;
            if preview {
                let r = exec(s, "import.preview", &p)?;
                return print_json(&r);
            }
            let r = exec(s, "import.run", &p)?;
            if let Some(c) = r.get("identity").and_then(Json::as_str) {
                return Err(Fail(
                    format!(
                        "{c} is an identity column: add --identity-insert to write its values, or leave it out with --columns"
                    ),
                    1,
                ));
            }
            let job = r
                .get("job")
                .and_then(Json::as_u64)
                .ok_or_else(|| Fail("no job started".into(), 1))?;
            let summary = wait_job(s, job)?;
            eprintln!("{summary}");
            demo_note(s, conn);
            Ok(())
        }
        other => Err(usage(&format!("unknown command: {other}"))),
    }
}

/// Wait for a job; progress on stderr (when it is a terminal), summary or error at the end.
fn wait_job(s: &mut Session, id: u64) -> Result<String, Fail> {
    use dbcraft_engine::jobs::JobState;
    use std::io::IsTerminal;
    let tty = std::io::stderr().is_terminal();
    let mut last = std::time::Instant::now();
    loop {
        s.tick();
        let Some(j) = s.jobs.get(id) else {
            return Err(Fail("the job disappeared".into(), 1));
        };
        match &j.state {
            JobState::Done => {
                if tty {
                    eprint!("\r\x1b[K");
                }
                // Went on after errors: done, but not a success.
                if j.progress.errors > 0 {
                    let log = if j.error_log.is_empty() {
                        String::new()
                    } else {
                        format!("\nerrors: {}", j.error_log)
                    };
                    return Err(Fail(format!("{}: {}{log}", j.path, j.summary), 1));
                }
                return Ok(format!("{}: {}", j.path, j.summary));
            }
            JobState::Failed(e) => return Err(Fail(e.clone(), 1)),
            JobState::Cancelled => return Err(Fail("cancelled".into(), 1)),
            JobState::Queued | JobState::Running => {}
        }
        if tty && last.elapsed() >= Duration::from_millis(500) {
            last = std::time::Instant::now();
            let p = &j.progress;
            let size = dbcraft_engine::export::human_bytes(p.bytes);
            if j.kind == "sqlfile" || j.kind == "import" {
                let what = if j.kind == "import" { "rows" } else { "statements" };
                let total = dbcraft_engine::export::human_bytes(p.total_bytes.unwrap_or(0));
                eprint!("\r\x1b[K{} {what}, {size} of {total}", p.rows);
            } else {
                eprint!("\r\x1b[K{} rows, {size}", p.rows);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn print_rows(r: &ResultSet, format: &str) -> Result<(), Fail> {
    match format {
        "json" => {
            let rows: Vec<Json> = r
                .rows
                .iter()
                .map(|row| {
                    let obj: serde_json::Map<String, Json> = r
                        .columns
                        .iter()
                        .zip(row)
                        .map(|(c, v)| {
                            let j = match v {
                                dbcraft_core::Value::Null => Json::Null,
                                dbcraft_core::Value::Int(i) => json!(i),
                                dbcraft_core::Value::UInt(u) => json!(u),
                                dbcraft_core::Value::Float(f) => json!(f),
                                dbcraft_core::Value::Bool(b) => json!(b),
                                other => json!(other.display()),
                            };
                            (c.clone(), j)
                        })
                        .collect();
                    Json::Object(obj)
                })
                .collect();
            print_json(&Json::Array(rows))?;
        }
        "csv" => {
            let esc = |s: &str| {
                if s.contains([',', '"', '\n', '\r']) {
                    format!("\"{}\"", s.replace('"', "\"\""))
                } else {
                    s.to_string()
                }
            };
            println!("{}", r.columns.iter().map(|c| esc(c)).collect::<Vec<_>>().join(","));
            for row in &r.rows {
                let cells: Vec<String> = row
                    .iter()
                    .map(|v| if v.is_null() { String::new() } else { esc(&v.display()) })
                    .collect();
                println!("{}", cells.join(","));
            }
        }
        "table" => {
            const MAX_W: usize = 40;
            let cut = |s: String| -> String {
                let s = s.replace(['\n', '\r', '\t'], " ");
                if s.chars().count() > MAX_W {
                    let t: String = s.chars().take(MAX_W - 1).collect();
                    format!("{t}…")
                } else {
                    s
                }
            };
            let cells: Vec<Vec<String>> = r
                .rows
                .iter()
                .map(|row| row.iter().map(|v| cut(v.display())).collect())
                .collect();
            let widths: Vec<usize> = r
                .columns
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    cells
                        .iter()
                        .filter_map(|row| row.get(i).map(|v| v.chars().count()))
                        .chain([c.chars().count().min(MAX_W)])
                        .max()
                        .unwrap_or(0)
                })
                .collect();
            let line = |vals: Vec<String>| -> String {
                vals.iter()
                    .zip(&widths)
                    .map(|(v, w)| format!("{v:<w$}"))
                    .collect::<Vec<_>>()
                    .join("  ")
                    .trim_end()
                    .to_string()
            };
            println!("{}", line(r.columns.iter().map(|c| cut(c.clone())).collect()));
            println!(
                "{}",
                widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  ")
            );
            for row in cells {
                println!("{}", line(row));
            }
            let more = if r.truncated { " (limited; more rows exist)" } else { "" };
            eprintln!("{} rows{more}", r.rows.len());
        }
        other => return Err(usage(&format!("unknown format: {other}"))),
    }
    Ok(())
}
