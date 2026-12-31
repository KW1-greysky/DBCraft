//! The only way AI agents reach a database (MCP, KONZEPT section 6). Read only.
//!
//! Deliberately apart from the commands of the GUI: every call reads the configuration again
//! (access taken away in the app applies at once), opens a connection of its own and leaves
//! history, sessions and settings alone. Each request is written to an audit file first.

use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use dbcraft_core::{AgentAccess, ConnConfig, DbKind, Limits, ObjectPath, Outcome, ResultSet, Value};
use dbcraft_driver::{CancelToken, Connection, DriverError, ErrorKind};
use dbcraft_sql::agent::{check_agent_query, is_system_name};
use dbcraft_sql::generate::table_name;
use dbcraft_sql::{Dialect, quote_ident};
use serde_json::{Value as Json, json};

use crate::{Event, Session, passwords};

/// Largest answer (rows as JSON) handed to an agent.
const MAX_ANSWER: usize = 1024 * 1024;
/// The audit file is moved to `.1` above this size.
const AUDIT_ROTATE: u64 = 5 * 1024 * 1024;
const REDACTED: &str = "[redacted]";

type Answer = Result<Json, String>;

/// Where the connections come from.
pub enum AgentSource {
    /// The user's saved connections.
    User,
    /// A given config folder (tests, portable use).
    Dir(PathBuf),
    /// The built-in demo connections; nothing is written.
    Demo,
    /// Given connections without a config folder (tests).
    Fixed(Vec<ConnConfig>),
    /// One test server and its password, without a config folder.
    #[cfg(test)]
    TestServer(Box<ConnConfig>, String),
}

pub struct Agent {
    source: AgentSource,
}

/// Connection errors name host, port and user, which agents do not get to see.
fn neutral(e: &DriverError) -> String {
    if e.ssh.is_some() {
        "The SSH tunnel needs the user: open this connection in DBCraft once".into()
    } else if e.kind == ErrorKind::Connect {
        "Could not connect to the database server (test the connection in DBCraft)".into()
    } else {
        e.message.clone()
    }
}

fn arg<'a>(args: &'a Json, key: &str) -> &'a str {
    args.get(key).and_then(Json::as_str).unwrap_or("")
}

fn required<'a>(args: &'a Json, key: &str) -> Result<&'a str, String> {
    match arg(args, key) {
        "" => Err(format!("Missing argument: {key}")),
        v => Ok(v),
    }
}

fn dialect(c: &ConnConfig) -> Dialect {
    c.kind.into()
}

fn database(c: &ConnConfig, args: &Json) -> Result<String, String> {
    let db = match arg(args, "database") {
        "" => c.database.as_str(),
        db => db,
    };
    if is_system_name(db) {
        return Err(format!("System database \"{db}\" is not available to agents"));
    }
    Ok(db.to_string())
}

fn object_path(c: &ConnConfig, args: &Json) -> Result<ObjectPath, String> {
    let db = database(c, args)?;
    let schema = match (dialect(c), arg(args, "schema")) {
        (Dialect::MySql | Dialect::Sqlite, _) => "",
        (Dialect::MsSql, "") => "dbo",
        (Dialect::MsSql, s) => s,
    };
    if is_system_name(schema) {
        return Err(format!("System schema \"{schema}\" is not available to agents"));
    }
    Ok(ObjectPath::new(&db, schema, required(args, "table")?))
}

fn cell(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Int(v) => json!(v),
        Value::UInt(v) => json!(v),
        Value::Float(v) if v.is_finite() => json!(v),
        Value::Float(v) => json!(v.to_string()),
        Value::Dec(s) | Value::Text(s) | Value::DateTime(s) => json!(s),
        Value::Bool(b) => json!(b),
        Value::Bytes { len, .. } => json!(format!("[BLOB {len} B]")),
    }
}

/// Rows as JSON: redacted columns replaced, the whole answer limited in size.
fn result_json(c: &ConnConfig, rs: &ResultSet) -> Json {
    let hidden: Vec<bool> = rs.columns.iter().map(|n| c.is_redacted(n)).collect();
    let mut rows = Vec::new();
    let mut size = 0;
    let mut truncated = rs.truncated;
    for row in &rs.rows {
        let values: Vec<Json> = row
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if hidden.get(i).copied().unwrap_or(false) {
                    json!(REDACTED)
                } else {
                    cell(v)
                }
            })
            .collect();
        let row = Json::Array(values);
        size += row.to_string().len();
        if size > MAX_ANSWER {
            truncated = true;
            break;
        }
        rows.push(row);
    }
    json!({ "columns": rs.columns, "rows": rows, "truncated": truncated, "cellsCut": rs.cells_cut })
}

/// Run `statement` (already checked) so that nothing stays changed. `plan`: explain only.
fn read(
    conn: &mut dyn Connection,
    c: &ConnConfig,
    db: &str,
    statement: &str,
    plan: bool,
    cancel: &CancelToken,
) -> Result<ResultSet, String> {
    let limits = Limits::agent();
    let demo = conn.info().demo;
    let d = dialect(c);
    let plain = |conn: &mut dyn Connection, sql: &str| {
        conn.execute(db, sql, &[], &limits, cancel)
            .map(drop)
            .map_err(|e| neutral(&e))
    };
    if !demo {
        match d {
            Dialect::MySql => {
                // ANSI_QUOTES or NO_BACKSLASH_ESCAPES would make the server read the text
                // differently from our check.
                plain(conn, "SET SESSION sql_mode = ''")?;
                // A second time limit on the server, in case KILL QUERY cannot be sent. The
                // variable differs between MariaDB and MySQL; old servers have neither.
                let seconds = limits.timeout_ms / 1000;
                let limit = if c.kind == DbKind::MariaDb {
                    format!("SET SESSION max_statement_time = {seconds}")
                } else {
                    format!("SET SESSION max_execution_time = {}", limits.timeout_ms)
                };
                let _ = plain(conn, &limit);
                plain(conn, "START TRANSACTION READ ONLY")?;
            }
            // SQL Server has no read-only transaction; the rollback is only a safety net.
            Dialect::MsSql => plain(conn, "BEGIN TRANSACTION")?,
            // The file is open read only; this gives one snapshot.
            Dialect::Sqlite => plain(conn, "BEGIN")?,
        }
    }
    let result = match (plan, d) {
        (false, _) => conn.execute_single(db, statement, &limits, cancel),
        (true, Dialect::MySql) => conn.execute_single(db, &format!("EXPLAIN {statement}"), &limits, cancel),
        (true, Dialect::Sqlite) => conn.execute_single(db, &format!("EXPLAIN QUERY PLAN {statement}"), &limits, cancel),
        (true, Dialect::MsSql) => {
            plain(conn, "SET SHOWPLAN_ALL ON")?;
            let r = conn.execute_single(db, statement, &limits, cancel);
            let _ = plain(conn, "SET SHOWPLAN_ALL OFF");
            r
        }
    };
    if !demo {
        let undo = match d {
            Dialect::MySql => "ROLLBACK",
            Dialect::MsSql => "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
            // The authorizer guards agent statements only, not this one.
            Dialect::Sqlite => "ROLLBACK",
        };
        // Not cancellable. The connection is closed after the call in any case.
        let _ = conn.execute(db, undo, &[], &limits, &CancelToken::new());
    }
    match result {
        Ok(Outcome::Rows(rs)) => Ok(rs),
        Ok(_) => Err("The statement returned no rows".into()),
        Err(e) => Err(neutral(&e)),
    }
}

impl Agent {
    pub fn new(source: AgentSource) -> Self {
        Self { source }
    }

    fn session(&self) -> Result<Session, String> {
        let s = match &self.source {
            AgentSource::User => Session::load_for_agent(),
            AgentSource::Dir(dir) => Session::load_from(crate::store::Store::new(dir.clone())),
            AgentSource::Demo => crate::demo::session(),
            AgentSource::Fixed(conns) => {
                let mut s = Session::new();
                s.conns = conns.clone();
                s
            }
            #[cfg(test)]
            AgentSource::TestServer(c, password) => {
                let mut s = Session::new();
                s.session_passwords
                    .insert(c.id, zeroize::Zeroizing::new(password.clone()));
                s.conns = vec![(**c).clone()];
                s
            }
        };
        match &s.load_error {
            Some(_) => Err("The saved connections could not be read (open DBCraft)".into()),
            None => Ok(s),
        }
    }

    /// A connection agents may see, by name or id. Hidden ones answer like unknown ones.
    fn conn_config(s: &Session, args: &Json) -> Result<ConnConfig, String> {
        let wanted = match args.get("connection") {
            Some(Json::Number(n)) => n.to_string(),
            _ => required(args, "connection")?.to_string(),
        };
        let visible = || s.conns.iter().filter(|c| c.agent_access() != AgentAccess::None);
        visible()
            .find(|c| c.name == wanted)
            .or_else(|| visible().find(|c| c.id.to_string() == wanted))
            .cloned()
            .ok_or_else(|| "Unknown connection (see list_connections)".into())
    }

    /// The login agents use: `agent_login` if set, never falling back to the user's own.
    fn login(c: &ConnConfig) -> ConnConfig {
        let mut c = c.clone();
        if !c.agent_login.trim().is_empty() {
            c.user = c.agent_login.trim().to_string();
        }
        c
    }

    fn open(s: &mut Session, c: &ConnConfig) -> Result<Box<dyn Connection>, String> {
        let c = Self::login(c);
        let password = s.secret(&c).map_err(|e| match e {
            Event::VaultLocked(_) => "The password vault is locked; agents need the system keychain".to_string(),
            _ => "No password saved for the login agents use (dbcraft-cli mcp-password CONNECTION)".to_string(),
        })?;
        let ssh = s
            .ssh_access(&c)
            .map_err(|_| "The password vault is locked; agents need the system keychain".to_string())?;
        dbcraft_driver::connect_agent(&c, password.as_deref(), &ssh).map_err(|e| neutral(&e))
    }

    /// Save the password of the login agents use for a connection.
    pub fn save_password(&self, connection: &str, password: &str) -> Result<(), String> {
        let mut s = self.session()?;
        let c = Self::conn_config(&s, &json!({ "connection": connection }))?;
        match s.store_password(&passwords::account(&Self::login(&c)), password) {
            passwords::Stored::Vault | passwords::Stored::Keychain => Ok(()),
            passwords::Stored::SessionOnly => Err("Nothing is saved for demo connections".into()),
            passwords::Stored::Failed(why) => Err(why),
        }
    }

    fn audit(s: &Session, entry: &Json) -> std::io::Result<()> {
        let Some(store) = &s.store else { return Ok(()) };
        let path = store.dir().join("agent_audit.log");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > AUDIT_ROTATE) {
            std::fs::rename(&path, path.with_extension("log.1"))?;
        }
        std::fs::create_dir_all(store.dir())?;
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut entry = entry.clone();
        if let Some(map) = entry.as_object_mut() {
            map.insert("time".into(), json!(jiff::Timestamp::now().to_string()));
        }
        options.open(path)?.write_all(format!("{entry}\n").as_bytes())
    }

    /// Run one tool. The error text goes to the agent.
    pub fn call(&self, tool: &str, args: &Json, cancel: &CancelToken) -> Answer {
        let mut s = self.session()?;
        // Arguments only, never results.
        let request = json!({ "event": "request", "tool": tool, "arguments": args });
        Self::audit(&s, &request).map_err(|_| "Refused: the audit log cannot be written".to_string())?;
        let started = Instant::now();
        let answer = Self::run(&mut s, tool, args, cancel);
        let done = json!({
            "event": "done",
            "tool": tool,
            "ms": started.elapsed().as_millis() as u64,
            "rows": answer.as_ref().ok().and_then(|a| a.get("rows")).and_then(Json::as_array).map(Vec::len),
            "error": answer.as_ref().err(),
        });
        let _ = Self::audit(&s, &done);
        answer
    }

    fn run(s: &mut Session, tool: &str, args: &Json, cancel: &CancelToken) -> Answer {
        if tool == "list_connections" {
            let list: Vec<Json> = s
                .conns
                .iter()
                .filter(|c| c.agent_access() != AgentAccess::None)
                .map(|c| {
                    json!({
                        "id": c.id,
                        "name": c.name,
                        "server": format!("{:?}", c.kind),
                        "database": c.database,
                        "production": c.production,
                        "access": "readOnly",
                        "redactedColumns": c.redact,
                    })
                })
                .collect();
            return Ok(json!({ "connections": list }));
        }
        let c = Self::conn_config(s, args)?;
        let redacting = !c.redact.is_empty();
        let secret = |name: &str| c.is_redacted(name);
        match tool {
            "query" | "explain" => {
                let db = database(&c, args)?;
                let sql = required(args, "sql")?;
                let statement =
                    check_agent_query(sql, dialect(&c), redacting, &secret).map_err(|why| format!("Refused: {why}"))?;
                let mut conn = Self::open(s, &c)?;
                let rs = read(conn.as_mut(), &c, &db, &statement, tool == "explain", cancel)?;
                Ok(result_json(&c, &rs))
            }
            "list_databases" => {
                let all = Self::open(s, &c)?.databases().map_err(|e| neutral(&e))?;
                let list: Vec<String> = all.into_iter().filter(|d| !is_system_name(d)).collect();
                Ok(json!({ "databases": list }))
            }
            "list_tables" => {
                let db = database(&c, args)?;
                if db.is_empty() {
                    return Err("Missing argument: database".into());
                }
                let mut conn = Self::open(s, &c)?;
                let schemas = match arg(args, "schema") {
                    "" => conn.schemas(&db).map_err(|e| neutral(&e))?,
                    one => vec![one.to_string()],
                };
                let mut tables = Vec::new();
                let mut views = Vec::new();
                for schema in schemas.iter().filter(|x| !is_system_name(x)) {
                    let o = conn.objects(&db, schema).map_err(|e| neutral(&e))?;
                    for (name, rows) in o.tables {
                        tables.push(json!({ "schema": schema, "name": name, "rowsEstimate": rows }));
                    }
                    for name in o.views {
                        views.push(json!({ "schema": schema, "name": name }));
                    }
                }
                Ok(json!({ "database": db, "tables": tables, "views": views }))
            }
            "describe_table" | "preview_table" => {
                let path = object_path(&c, args)?;
                let mut conn = Self::open(s, &c)?;
                let mut info = conn.describe(&path).map_err(|e| neutral(&e))?;
                if tool == "describe_table" {
                    // A default value may be a secret itself.
                    let hides = info.columns.iter().any(|col| c.is_redacted(&col.name));
                    for col in info.columns.iter_mut().filter(|col| c.is_redacted(&col.name)) {
                        col.default = String::new();
                    }
                    // Expressions may quote a secret value.
                    if hides && dialect(&c) == Dialect::Sqlite {
                        info.checks.clear();
                        for col in &mut info.columns {
                            col.generated.clear();
                        }
                    }
                    return serde_json::to_value(&info).map_err(|e| e.to_string());
                }
                let d = dialect(&c);
                let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(100).clamp(1, 500);
                let (hidden, visible): (Vec<_>, Vec<_>) = info.columns.iter().partition(|x| c.is_redacted(&x.name));
                if visible.is_empty() {
                    return Err("All columns of this table are redacted".into());
                }
                let columns: Vec<String> = visible.iter().map(|x| quote_ident(&x.name, d)).collect();
                let columns = columns.join(", ");
                // The database is selected on the connection, as in the data tab.
                let table = table_name(&path, d);
                let sql = match d {
                    Dialect::MySql | Dialect::Sqlite => format!("SELECT {columns} FROM {table} LIMIT {limit}"),
                    Dialect::MsSql => format!("SELECT TOP ({limit}) {columns} FROM {table}"),
                };
                let rs = read(conn.as_mut(), &c, &path.db, &sql, false, cancel)?;
                let mut answer = result_json(&c, &rs);
                if let Some(map) = answer.as_object_mut() {
                    let names: Vec<&str> = hidden.iter().map(|x| x.name.as_str()).collect();
                    map.insert("redactedColumnsLeftOut".into(), json!(names));
                }
                Ok(answer)
            }
            _ => Err(format!("Unknown tool: {tool}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(agent: &Agent, tool: &str, args: Json) -> Answer {
        agent.call(tool, &args, &CancelToken::new())
    }

    #[test]
    fn only_shared_connections_are_visible_and_without_their_address() -> Result<(), String> {
        let agent = Agent::new(AgentSource::Demo);
        let list = call(&agent, "list_connections", json!({}))?;
        let text = list.to_string();
        assert!(text.contains("Shop Live") && !text.contains("Lokal"), "{text}");
        for private in ["db.shop.example", "shop_admin", "shop_agent", "bastion"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
        // Production is read only, and a hidden connection cannot be used by id either.
        assert!(!text.contains("readWrite"));
        for hidden in [json!("Lokal"), json!(4)] {
            let r = call(&agent, "list_databases", json!({ "connection": hidden }));
            assert!(r.is_err_and(|e| e.starts_with("Unknown connection")));
        }
        Ok(())
    }

    #[test]
    fn writes_are_refused_before_any_connection_is_opened() {
        let agent = Agent::new(AgentSource::Demo);
        for sql in [
            "DELETE FROM customers WHERE id = 1",
            "SELECT 1; DROP TABLE customers",
            "SELECT * FROM customers",
        ] {
            let r = call(&agent, "query", json!({ "connection": "Shop Staging", "sql": sql }));
            assert!(r.is_err_and(|e| e.starts_with("Refused")), "{sql}");
        }
        let r = call(
            &agent,
            "query",
            json!({ "connection": "Shop Staging", "database": "mysql", "sql": "SELECT 1" }),
        );
        assert!(r.is_err());
    }

    #[test]
    fn schema_and_preview_work_on_the_demo_data() -> Result<(), String> {
        let agent = Agent::new(AgentSource::Demo);
        let at = json!({ "connection": "Shop Live", "database": "shop" });
        let tables = call(&agent, "list_tables", at)?;
        let name = tables["tables"][0]["name"].as_str().ok_or("no table")?.to_string();
        let at = json!({ "connection": "Shop Live", "database": "shop", "table": name });
        assert!(call(&agent, "describe_table", at.clone())?["columns"].is_array());
        assert!(call(&agent, "preview_table", at)?["rows"].is_array());
        Ok(())
    }

    #[test]
    fn redacted_values_and_huge_answers_are_cut() {
        let mut c = ConnConfig::new(1, "x", DbKind::MySql, "h", "u");
        c.redact = vec!["*password*".into()];
        let rs = ResultSet {
            columns: vec!["id".into(), "Password".into()],
            rows: vec![vec![Value::Int(1), Value::Text("hunter2".into())]],
            ..ResultSet::default()
        };
        let a = result_json(&c, &rs);
        assert!(!a.to_string().contains("hunter2"));
        assert_eq!(a["rows"][0][1], json!(REDACTED));
        let big = ResultSet {
            columns: vec!["t".into()],
            rows: vec![vec![Value::Text("x".repeat(4000))]; 500],
            ..ResultSet::default()
        };
        let a = result_json(&c, &big);
        assert_eq!(a["truncated"], json!(true));
        assert!(a.to_string().len() < MAX_ANSWER + 1024);
    }

    #[test]
    fn requests_are_audited_without_results() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut c = crate::demo::connections();
        c.truncate(1);
        crate::store::Store::new(dir.path().to_path_buf()).save_connections(&c)?;
        let agent = Agent::new(AgentSource::Dir(dir.path().to_path_buf()));
        call(&agent, "list_connections", json!({}))?;
        let log = std::fs::read_to_string(dir.path().join("agent_audit.log"))?;
        assert!(log.contains("\"request\"") && log.contains("\"done\"") && !log.contains("Shop Live"));
        // Access taken away applies to the next call.
        for x in &mut c {
            x.agent = AgentAccess::None;
        }
        crate::store::Store::new(dir.path().to_path_buf()).save_connections(&c)?;
        let r = call(&agent, "list_databases", json!({ "connection": "Shop Live" }));
        assert!(r.is_err_and(|e| e.starts_with("Unknown connection")));
        Ok(())
    }

    // ---- against real servers (script/test-mariadb.sh, script/test-mssql.sh) ---------------

    /// The test server from `scheme://user:password@host:port/db`, shared read only.
    fn server(var: &str, kind: DbKind) -> Option<(ConnConfig, String)> {
        let url = std::env::var(var).ok()?;
        let (auth, rest) = url.split_once("://")?.1.split_once('@')?;
        let (user, password) = auth.split_once(':')?;
        let (address, db) = rest.split_once('/')?;
        let (host, port) = address.split_once(':')?;
        let mut c = ConnConfig::new(1, "test", kind, host, user);
        c.port = port.parse().ok()?;
        c.database = db.into();
        c.tls = dbcraft_core::TlsMode::Preferred;
        c.agent = AgentAccess::ReadOnly;
        c.redact = vec!["*email*".into()];
        Some((c, password.to_string()))
    }

    fn sql(c: &mut dyn Connection, db: &str, text: &str) -> Result<Outcome, DriverError> {
        c.execute(db, text, &[], &Limits::default(), &CancelToken::new())
    }

    #[test]
    fn mysql_agent_reads_but_cannot_write() -> Result<(), String> {
        let Some((c, password)) = server("DBCRAFT_TEST_MYSQL", DbKind::MariaDb) else {
            eprintln!("skipped: DBCRAFT_TEST_MYSQL is not set");
            return Ok(());
        };
        let e = |e: DriverError| e.message;
        let db = "dbcraft_dump_agent";
        let mut own = dbcraft_driver::connect(&c, Some(&password)).map_err(e)?;
        for text in [
            "DROP DATABASE IF EXISTS dbcraft_dump_agent",
            "CREATE DATABASE dbcraft_dump_agent",
        ] {
            sql(own.as_mut(), "", text).map_err(e)?;
        }
        for text in [
            "CREATE TABLE people (id INT PRIMARY KEY, email VARCHAR(50), note VARCHAR(50))",
            "INSERT INTO people VALUES (1, 'secret@example.org', 'hi')",
            "CREATE FUNCTION sneaky() RETURNS INT MODIFIES SQL DATA \
             BEGIN INSERT INTO people VALUES (2, 'x', 'x'); RETURN 1; END",
        ] {
            sql(own.as_mut(), db, text).map_err(e)?;
        }
        let agent = Agent::new(AgentSource::TestServer(Box::new(c.clone()), password.clone()));
        let at = |extra: Json| {
            let mut a = json!({ "connection": "test", "database": db });
            for (k, v) in extra.as_object().into_iter().flatten() {
                a[k] = v.clone();
            }
            a
        };
        let rows = call(&agent, "query", at(json!({ "sql": "SELECT id, note FROM people" })))?;
        assert_eq!(rows["rows"], json!([[1, "hi"]]));
        let preview = call(&agent, "preview_table", at(json!({ "table": "people" })))?;
        assert!(!preview.to_string().contains("secret@"), "{preview}");
        assert!(call(&agent, "describe_table", at(json!({ "table": "people" })))?["columns"].is_array());
        assert!(call(&agent, "explain", at(json!({ "sql": "SELECT id FROM people" })))?["rows"].is_array());
        assert!(
            call(&agent, "list_tables", at(json!({})))?
                .to_string()
                .contains("people")
        );

        // Passes the text check, but the server refuses it in the read-only transaction.
        let r = call(&agent, "query", at(json!({ "sql": "SELECT sneaky()" })));
        assert!(r.as_ref().is_err_and(|m| m.contains("READ ONLY")), "{r:?}");
        // Even without the check, the prepared path takes one statement only.
        for text in ["SELECT 1; DROP TABLE people", "SELECT 1--1; COMMIT; DROP TABLE people"] {
            let r = own.execute_single(db, text, &Limits::agent(), &CancelToken::new());
            assert!(r.is_err(), "{text}: {r:?}");
        }
        let count = sql(own.as_mut(), db, "SELECT COUNT(*) FROM people").map_err(e)?;
        assert!(
            matches!(&count, Outcome::Rows(rs) if rs.rows == vec![vec![Value::Int(1)]]),
            "{count:?}"
        );
        sql(own.as_mut(), "", "DROP DATABASE dbcraft_dump_agent").map_err(e)?;
        Ok(())
    }

    #[test]
    fn mssql_agent_reads_and_explains() -> Result<(), String> {
        let Some((c, password)) = server("DBCRAFT_TEST_MSSQL", DbKind::MsSql) else {
            eprintln!("skipped: DBCRAFT_TEST_MSSQL is not set");
            return Ok(());
        };
        let agent = Agent::new(AgentSource::TestServer(Box::new(c), password));
        let at = |extra: Json| {
            let mut a = json!({ "connection": "test" });
            for (k, v) in extra.as_object().into_iter().flatten() {
                a[k] = v.clone();
            }
            a
        };
        let query = json!({ "sql": "SELECT id, name FROM dbo.customers ORDER BY id" });
        assert_eq!(
            call(&agent, "query", at(query.clone()))?["rows"]
                .as_array()
                .map(Vec::len),
            Some(3)
        );
        assert!(call(&agent, "explain", at(query.clone()))?["rows"].is_array());
        assert!(call(&agent, "query", at(query))?["rows"].is_array());
        let preview = call(&agent, "preview_table", at(json!({ "table": "customers" })))?;
        assert!(!preview.to_string().contains("@example.org"), "{preview}");
        assert!(
            call(&agent, "list_tables", at(json!({})))?
                .to_string()
                .contains("orders")
        );
        assert!(call(&agent, "query", at(json!({ "sql": "SELECT 1 SELECT 2" })))?["rows"].is_array());
        assert!(call(&agent, "query", at(json!({ "sql": "SELECT 1 DELETE FROM dbo.blobs" }))).is_err());
        Ok(())
    }
}
