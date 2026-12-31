//! Command registry. Ids are `area.action`; params and results are JSON so the GUI, the CLI
//! and the MCP server share one interface. `dbcraft-cli commands` prints this table.
//!
//! Commands that need the server answer `{"request": id}` at once; the result arrives through
//! `Session::tick` (GUI) or `Session::wait` (CLI) and is read with `request.get`.

use crate::worker::{COMPARE_TABLES, DIAGRAM_TABLES};
use dbcraft_core::{ConnConfig, ConnId, DbKind, Limits, ObjectPath, Outcome, TableDesign, TableInfo, Value};
use dbcraft_driver::{CancelToken, SchemaChange};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::Dialect;
use dbcraft_sql::ddl::{self, Problem};
use dbcraft_sql::generate::{self, Stmt};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::worker::Job;
use crate::{EngineError, LogKind, Purpose, Reply, ReqKind, ReqState, Result, Session, SessionId, err};

pub type Run = fn(&mut Session, &Json) -> Result<Json>;
pub type Enabled = fn(&Session, &Json) -> std::result::Result<(), String>;

pub struct CommandSpec {
    pub id: &'static str,
    /// English label; translate with `tr` for display.
    pub label: &'static str,
    /// Parameters, for humans and agents.
    pub params: &'static str,
    pub enabled: Enabled,
    pub run: Run,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommandInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub params: &'static str,
}

impl CommandSpec {
    pub fn info(&self) -> CommandInfo {
        CommandInfo {
            id: self.id,
            label: self.label,
            params: self.params,
        }
    }
}

pub fn find(id: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.id == id)
}

fn always(_: &Session, _: &Json) -> std::result::Result<(), String> {
    Ok(())
}

// ---- parameter helpers ---------------------------------------------------------------------

fn missing(key: &str) -> EngineError {
    EngineError(trf("Missing parameter: {name}", &[("name", key)]))
}

fn req_str<'a>(p: &'a Json, key: &str) -> Result<&'a str> {
    p.get(key).and_then(Json::as_str).ok_or_else(|| missing(key))
}

fn opt_str<'a>(p: &'a Json, key: &str) -> &'a str {
    p.get(key).and_then(Json::as_str).unwrap_or("")
}

fn opt_bool(p: &Json, key: &str, default: bool) -> bool {
    p.get(key).and_then(Json::as_bool).unwrap_or(default)
}

fn req_conn(s: &Session, p: &Json) -> Result<ConnId> {
    let id = p
        .get("conn")
        .and_then(Json::as_u64)
        .and_then(|v| ConnId::try_from(v).ok())
        .ok_or_else(|| missing("conn"))?;
    if s.conn(id).is_none() {
        return err(trf("Unknown connection {id}", &[("id", &id.to_string())]));
    }
    Ok(id)
}

fn path(p: &Json) -> Result<ObjectPath> {
    Ok(ObjectPath::new(
        req_str(p, "db")?,
        opt_str(p, "schema"),
        req_str(p, "table")?,
    ))
}

fn dialect(s: &Session, conn: ConnId) -> Dialect {
    // An unknown connection fails on its own right after.
    s.conn(conn).map_or(Dialect::MySql, |c| c.kind.into())
}

/// JSON cell value: plain JSON (`null`, number, string, bool) or the tagged form of [`Value`].
pub fn json_to_value(v: &Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), ..) => Value::Int(i),
            (_, Some(u), _) => Value::UInt(u),
            (.., Some(f)) => Value::Float(f),
            _ => Value::Text(n.to_string()),
        },
        Json::String(s) => Value::Text(s.clone()),
        Json::Object(o) if o.contains_key("t") => {
            serde_json::from_value(v.clone()).unwrap_or_else(|_| Value::Text(v.to_string()))
        }
        other => Value::Text(other.to_string()),
    }
}

/// Text typed into the grid becomes a number for numeric columns (exact: integers as Int,
/// everything else with a decimal point as Dec, never through f64). Other text stays text.
fn typed(v: Value, column_type: &str) -> Value {
    let Value::Text(s) = &v else { return v };
    let ty = column_type.to_ascii_lowercase();
    let t = s.trim();
    let integer = ["int", "bit", "tinyint", "smallint", "mediumint", "bigint", "year"]
        .iter()
        .any(|k| ty.starts_with(k) || ty.contains(&format!(" {k}")));
    let exact = ["decimal", "numeric", "money", "smallmoney", "float", "double", "real"]
        .iter()
        .any(|k| ty.starts_with(k));
    if integer && let Ok(i) = t.parse::<i64>() {
        return Value::Int(i);
    }
    if integer && let Ok(u) = t.parse::<u64>() {
        return Value::UInt(u);
    }
    let looks_numeric = !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        && t.parse::<f64>().is_ok();
    if (exact || integer) && looks_numeric {
        return Value::Dec(t.to_string());
    }
    v
}

fn to_json<T: Serialize>(v: &T) -> Result<Json> {
    serde_json::to_value(v).map_err(|e| EngineError(e.to_string()))
}

fn request(id: u64) -> Json {
    json!({ "request": id })
}

fn shorten(sql: &str) -> String {
    let one_line: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    match one_line.char_indices().nth(500) {
        Some((i, _)) => format!("{} …", one_line.get(..i).unwrap_or("")),
        None => one_line,
    }
}

// ---- connections ---------------------------------------------------------------------------

fn conn_json(s: &Session, c: &ConnConfig) -> Result<Json> {
    let mut v = to_json(c)?;
    let (state, error) = match s.conn_state(c.id) {
        crate::ConnState::Closed => ("closed", None),
        crate::ConnState::Connecting => ("connecting", None),
        crate::ConnState::Open(_) => ("open", None),
        crate::ConnState::Failed(e) => ("failed", Some(e.clone())),
    };
    if let Some(o) = v.as_object_mut() {
        o.insert("state".into(), json!(state));
        if let Some(e) = error {
            o.insert("error".into(), json!(e));
        }
        if let Some(info) = s.server(c.id) {
            o.insert("server".into(), to_json(info)?);
        }
    }
    Ok(v)
}

fn conn_list(s: &mut Session, _: &Json) -> Result<Json> {
    let list = s.conns.iter().map(|c| conn_json(s, c)).collect::<Result<Vec<_>>>()?;
    Ok(Json::Array(list))
}

fn conn_get(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    match s.conn(id) {
        Some(c) => conn_json(s, c),
        None => err(tr("Unknown connection")),
    }
}

/// A SQLite connection is a file and nothing else: no server, login, TLS or tunnel.
fn file_only(c: &mut ConnConfig) -> Result<()> {
    c.file = c.file.trim().to_string();
    if c.demo.is_none() {
        // `~` is the home directory, as for the other paths the app takes.
        if c.file.starts_with('~') {
            c.file = dbcraft_driver::keys::expand_home(&c.file)
                .to_string_lossy()
                .into_owned();
        }
        if !std::path::Path::new(&c.file).is_absolute() {
            return err(tr("Choose the database file (full path)"));
        }
    }
    if c.file.len() > 4096 {
        return err(tr("Name, host or user is too long"));
    }
    c.host.clear();
    c.user.clear();
    c.database.clear();
    c.agent_login.clear();
    c.port = 0;
    c.ssh = None;
    Ok(())
}

fn conn_save(s: &mut Session, p: &Json) -> Result<Json> {
    let cfg = p.get("config").ok_or_else(|| missing("config"))?;
    let mut c: ConnConfig = serde_json::from_value(cfg.clone()).map_err(|e| EngineError(e.to_string()))?;
    if c.name.trim().is_empty() {
        return err(tr("The connection needs a name"));
    }
    if c.kind == DbKind::Sqlite {
        file_only(&mut c)?;
    } else if c.host.trim().is_empty() && c.demo.is_none() {
        return err(tr("The connection needs a host"));
    } else {
        c.file.clear();
    }
    if c.name.len() > 200 || c.host.len() > 255 || c.user.len() > 255 || c.ca_file.len() > 4096 {
        return err(tr("Name, host or user is too long"));
    }
    if let Some(ssh) = &c.ssh
        && c.demo.is_none()
        && (ssh.host.trim().is_empty() || ssh.user.trim().is_empty() || ssh.port == 0)
    {
        return err(tr("The SSH tunnel needs a host, a port and a user"));
    }
    let before = s.conns.clone();
    match s.conns.iter_mut().find(|x| x.id == c.id && c.id != 0) {
        Some(existing) => {
            let changed_target = (
                existing.kind,
                &existing.host,
                existing.port,
                &existing.user,
                &existing.demo,
                &existing.file,
            ) != (c.kind, &c.host, c.port, &c.user, &c.demo, &c.file);
            let tls_changed = (existing.tls, &existing.ca_file) != (c.tls, &c.ca_file);
            let ssh_changed = existing.ssh != c.ssh;
            *existing = c.clone();
            if changed_target {
                s.session_password_forget(c.id);
            }
            if ssh_changed {
                s.ssh_secret_forget(c.id);
            }
            if changed_target || tls_changed || ssh_changed {
                s.close(c.id);
            }
        }
        None => {
            c.id = s.conns.iter().map(|x| x.id).max().unwrap_or(0) + 1;
            s.conns.push(c.clone());
        }
    }
    if let Err(e) = s.persist() {
        s.conns = before;
        return Err(e);
    }
    if let Some(pw) = p.get("password").and_then(Json::as_str)
        && c.kind != DbKind::Sqlite
    {
        s.remember_password(c.id, pw);
        if opt_bool(p, "savePassword", true) {
            let account = crate::passwords::account(&c);
            s.save_password(c.id, &account, pw);
        }
    }
    remember_ssh(s, c.id, p, "saveSshSecret", true);
    if let Some(old) = before.iter().find(|x| x.id == c.id) {
        s.drop_diagrams(old);
    }
    Ok(json!({ "id": c.id }))
}

/// `sshSecret` (SSH password or key passphrase) for this session, saved if `save_key` says so.
/// Returns whether one was given.
fn remember_ssh(s: &mut Session, id: ConnId, p: &Json, save_key: &str, save_default: bool) -> bool {
    let Some(secret) = p.get("sshSecret").and_then(Json::as_str) else {
        return false;
    };
    s.remember_ssh_secret(id, secret);
    if opt_bool(p, save_key, save_default)
        && let Some(account) = s
            .conn(id)
            .and_then(|c| c.ssh.as_ref())
            .and_then(crate::passwords::ssh_account)
    {
        s.save_password(id, &account, secret);
    }
    true
}

fn conn_delete(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    let before = s.conns.clone();
    let account = s
        .conn(id)
        .filter(|c| c.kind != DbKind::Sqlite)
        .map(crate::passwords::account);
    s.close(id);
    s.conns.retain(|c| c.id != id);
    if let Err(e) = s.persist() {
        s.conns = before;
        return Err(e);
    }
    s.state.remove(&id);
    if let Some(deleted) = before.iter().find(|c| c.id == id) {
        s.drop_diagrams(deleted);
    }
    s.session_password_forget(id);
    s.ssh_secret_forget(id);
    // The saved password goes too, unless another connection uses the same login.
    if let Some(a) = account
        && !s.conns.iter().any(|c| crate::passwords::account(c) == a)
    {
        s.forget_password(&a);
    }
    Ok(json!({}))
}

fn conn_connect(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    if let Some(pw) = p.get("password").and_then(Json::as_str) {
        s.remember_password(id, pw);
        if opt_bool(p, "savePassword", false)
            && let Some(c) = s.conn(id).cloned()
        {
            let account = crate::passwords::account(&c);
            s.save_password(id, &account, pw);
        }
        // A new password replaces a failed attempt.
        if matches!(s.conn_state(id), crate::ConnState::Failed(_)) {
            s.close(id);
        }
    }
    if remember_ssh(s, id, p, "saveSshSecret", false) && matches!(s.conn_state(id), crate::ConnState::Failed(_)) {
        s.close(id);
    }
    s.open(id)?;
    let state = match s.conn_state(id) {
        crate::ConnState::Connecting => "connecting",
        crate::ConnState::Open(_) => "open",
        // No password yet: the NeedPassword or VaultLocked event tells the client.
        _ => "waiting",
    };
    Ok(json!({ "state": state }))
}

fn conn_set_password(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    let pw = req_str(p, "password")?.to_string();
    s.remember_password(id, &pw);
    if opt_bool(p, "save", true)
        && let Some(c) = s.conn(id).cloned()
    {
        let account = crate::passwords::account(&c);
        s.save_password(id, &account, &pw);
    }
    Ok(json!({}))
}

fn conn_forget_password(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    s.session_password_forget(id);
    if let Some(c) = s.conn(id).cloned() {
        s.forget_password(&crate::passwords::account(&c));
    }
    Ok(json!({}))
}

fn conn_test(s: &mut Session, p: &Json) -> Result<Json> {
    let cfg = p.get("config").ok_or_else(|| missing("config"))?;
    let mut c: ConnConfig = serde_json::from_value(cfg.clone()).map_err(|e| EngineError(e.to_string()))?;
    if c.kind == DbKind::Sqlite {
        file_only(&mut c)?;
    } else if c.host.trim().is_empty() && c.demo.is_none() {
        return err(tr("The connection needs a host"));
    } else {
        c.file.clear();
    }
    // The typed password, else the saved one of this connection (when it exists).
    let pw = match p.get("password").and_then(Json::as_str) {
        Some(pw) => Some(pw.to_string()),
        None => s.saved_password(&crate::passwords::account(&c)).ok().flatten(),
    };
    let ssh = p.get("sshSecret").and_then(Json::as_str).map(str::to_string);
    Ok(request(s.test_connection(c, pw, ssh)))
}

fn ssh_trust(s: &mut Session, p: &Json) -> Result<Json> {
    let host = req_str(p, "host")?.to_string();
    let port = p
        .get("port")
        .and_then(Json::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| missing("port"))?;
    let fp = req_str(p, "fingerprint")?.to_string();
    s.trust_host_key(&host, port, &fp, opt_bool(p, "replace", false))?;
    Ok(json!({}))
}

fn ssh_forget(s: &mut Session, p: &Json) -> Result<Json> {
    let host = req_str(p, "host")?.to_string();
    let port = p
        .get("port")
        .and_then(Json::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| missing("port"))?;
    s.known_hosts
        .forget(&host, port)
        .map_err(|e| EngineError(e.to_string()))?;
    Ok(json!({}))
}

// ---- vault and settings --------------------------------------------------------------------

fn vault_status(s: &mut Session, _: &Json) -> Result<Json> {
    let (exists, unlocked) = s.vault.as_ref().map_or((false, false), |v| (v.exists(), v.unlocked()));
    Ok(json!({ "exists": exists, "unlocked": unlocked, "passwordStore": s.settings.password_store }))
}

fn need_store(s: &Session) -> Result<()> {
    if s.store.is_none() {
        return err(tr("Nothing is saved in this session (demo)"));
    }
    Ok(())
}

fn vault_create(s: &mut Session, p: &Json) -> Result<Json> {
    need_store(s)?;
    let master = req_str(p, "master")?;
    let path = s
        .store
        .as_ref()
        .map(crate::store::Store::vault_path)
        .ok_or_else(|| missing("store"))?;
    let mut v = match s.vault.take() {
        Some(v) => v,
        None => crate::vault::Vault::load(&path).map_err(|e| EngineError(e.to_string()))?,
    };
    let r = v.create(master);
    s.vault = Some(v);
    r.map_err(|e| EngineError(e.to_string()))?;
    Ok(json!({}))
}

fn vault_unlock(s: &mut Session, p: &Json) -> Result<Json> {
    let master = req_str(p, "master")?;
    match s.vault.as_mut() {
        Some(v) => v.unlock(master).map_err(|e| EngineError(e.to_string()))?,
        None => return err(tr("There is no password vault yet")),
    }
    Ok(json!({}))
}

fn vault_lock(s: &mut Session, _: &Json) -> Result<Json> {
    if let Some(v) = s.vault.as_mut() {
        v.lock();
    }
    Ok(json!({}))
}

fn settings_get(s: &mut Session, _: &Json) -> Result<Json> {
    to_json(&s.settings)
}

fn settings_set(s: &mut Session, p: &Json) -> Result<Json> {
    need_store(s)?;
    let mut next = s.settings.clone();
    if let Some(v) = p.get("passwordStore") {
        next.password_store = serde_json::from_value(v.clone()).map_err(|e| EngineError(e.to_string()))?;
    }
    if let Some(v) = p.get("keepHistory").and_then(Json::as_bool) {
        next.keep_history = v;
        if !v {
            s.delete_history_files();
        }
    }
    if let Some(st) = &s.store {
        st.save_settings(&next).map_err(|e| EngineError(e.to_string()))?;
    }
    s.settings = next;
    to_json(&s.settings)
}

fn conn_disconnect(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    s.close(id);
    Ok(json!({}))
}

fn conn_reconnect(s: &mut Session, p: &Json) -> Result<Json> {
    let id = req_conn(s, p)?;
    s.reconnect(id)?;
    Ok(json!({}))
}

// ---- schema --------------------------------------------------------------------------------

fn schema_databases(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    s.submit(conn, ReqKind::Databases, Job::Databases).map(request)
}

fn schema_schemas(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    s.submit(conn, ReqKind::Schemas(db.clone()), Job::Schemas(db))
        .map(request)
}

fn schema_objects(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    let schema = opt_str(p, "schema").to_string();
    s.submit(
        conn,
        ReqKind::Objects(db.clone(), schema.clone()),
        Job::Objects(db, schema),
    )
    .map(request)
}

fn table_describe(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    s.submit(conn, ReqKind::Describe(path.clone()), Job::Describe(path))
        .map(request)
}

fn schema_diagram(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    let schema = opt_str(p, "schema").to_string();
    let limit = if opt_bool(p, "complete", false) {
        COMPARE_TABLES
    } else {
        DIAGRAM_TABLES
    };
    s.submit(conn, ReqKind::Diagram, Job::Diagram(db, schema, limit))
        .map(request)
}

/// Like [`schema_diagram`], with only what the ER diagram draws; the result is kept.
fn diagram_load(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    let schema = opt_str(p, "schema").to_string();
    let server = s.conn(conn).and_then(crate::diagram_cache::identity);
    let kind = ReqKind::DiagramView {
        server,
        db: db.clone(),
        schema: schema.clone(),
    };
    s.submit(conn, kind, Job::DiagramView(db, schema)).map(request)
}

fn diagram_layout(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    let schema = opt_str(p, "schema").to_string();
    let places = p.get("places").cloned().unwrap_or_else(|| json!([]));
    let places = serde_json::from_value(places).map_err(|e| EngineError(e.to_string()))?;
    s.place_diagram(conn, &db, &schema, places);
    Ok(json!({}))
}

/// Run the script of a structure comparison: statement by statement, stopping at the first
/// error. Always confirmed, whatever the connection.
fn schema_apply(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let db = req_str(p, "db")?.to_string();
    let statements: Vec<String> = p
        .get("statements")
        .and_then(Json::as_array)
        .ok_or_else(|| missing("statements"))?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if !opt_bool(p, "preview", false) && !opt_bool(p, "confirmed", false) {
        return err(tr("Structure changes: confirm the statements first (confirmed: true)"));
    }
    if opt_bool(p, "preview", false) || statements.is_empty() {
        return run_ddl(s, conn, &db, p, statements, false);
    }
    confirm(s, conn, p, false)?;
    let Some(guard) = ddl::script_guard(dialect(s, conn)) else {
        return err(tr("Structure comparison is not available for this database type"));
    };
    let list = guard
        .before
        .iter()
        .map(|sql| sql.to_string())
        .chain(statements.iter().cloned())
        .chain(guard.after.iter().map(|sql| sql.to_string()))
        .map(|sql| (sql, Vec::new()))
        .collect();
    let undo = Some(guard.undo.to_string());
    let id = run_statements(s, (conn, 0), &db, Purpose::Ddl, list, Limits::default(), undo)?;
    Ok(json!({ "request": id, "statements": statements }))
}

fn data_compare(s: &mut Session, p: &Json) -> Result<Json> {
    let side = |key: &str| -> Result<(ConnId, String)> {
        let v = p.get(key).ok_or_else(|| missing(key))?;
        Ok((req_conn(s, v)?, req_str(v, "db")?.to_string()))
    };
    let (from, to) = (side("source")?, side("target")?);
    let d = dialect(s, to.0);
    if d == Dialect::Sqlite || dialect(s, from.0) != d {
        return err(tr(
            "Only two databases of the same type (MySQL/MariaDB or SQL Server) can be compared",
        ));
    }
    if from == to {
        return err(tr("Source and target are the same database"));
    }
    let ignored = p
        .get("ignore")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| missing(&format!("ignore: {e}")))?
        .unwrap_or_default();
    let spec = crate::datasync::CompareSpec {
        source: s.job_login(from.0)?,
        from,
        to: to.clone(),
        dialect: d,
        ignored,
        target: s.conn(to.0).cloned().ok_or_else(|| missing("target"))?,
    };
    let slot = crate::datasync::CompareSlot::default();
    let id = s.start_job(
        to.0,
        crate::jobs::NewJob {
            kind: "compare",
            label: trf("Compare data: {db}", &[("db", &to.1)]),
            path: to.1,
            work: crate::datasync::compare_work(spec, slot.clone()),
        },
    )?;
    s.data_compares.insert(id, slot);
    // Results can be large: only the newest ones stay.
    while s.data_compares.len() > 3 {
        s.data_compares.pop_first();
    }
    Ok(json!({ "job": id }))
}

fn data_sync(s: &mut Session, p: &Json) -> Result<Json> {
    if !opt_bool(p, "confirmed", false) {
        return err(tr("Data changes: confirm them first (confirmed: true)"));
    }
    let job = p.get("job").and_then(Json::as_u64).ok_or_else(|| missing("job"))?;
    let comparison = s
        .data_comparison(job)
        .ok_or_else(|| EngineError(tr("The comparison is not there any more. Compare again.").into()))?;
    let selection: Vec<crate::datasync::Selection> = p
        .get("tables")
        .and_then(Json::as_array)
        .ok_or_else(|| missing("tables"))?
        .iter()
        .map(|t| {
            Ok(crate::datasync::Selection {
                table: req_str(t, "table")?.to_string(),
                take: [
                    opt_bool(t, "insert", false),
                    opt_bool(t, "update", false),
                    opt_bool(t, "delete", false),
                ],
            })
        })
        .collect::<Result<_>>()?;
    if selection.iter().all(|t| t.take == [false; 3]) {
        return err(tr("No changes"));
    }
    let (conn, db) = comparison.target.clone();
    let now = [comparison.source.0, conn].map(|c| s.conn(c).map(crate::datasync::endpoint));
    if now
        .iter()
        .zip(&comparison.endpoints)
        .any(|(n, then)| n.as_ref() != Some(then))
    {
        return err(tr("A connection was changed since the comparison. Compare again."));
    }
    let busy = |j: &crate::jobs::JobInfo| j.kind == "sync" && j.conn == conn && j.path == db && j.state.is_active();
    if s.jobs.list.iter().any(busy) {
        return err(tr("This database is already being synchronised"));
    }
    let spec = crate::datasync::SyncSpec {
        source: s.job_login(comparison.source.0)?,
        comparison,
        selection,
    };
    let slot = crate::datasync::SyncSlot::default();
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "sync",
            label: trf("Synchronise data: {db}", &[("db", &db)]),
            path: db,
            work: crate::datasync::sync_work(spec, slot.clone()),
        },
    )?;
    s.data_syncs.insert(id, slot);
    Ok(json!({ "job": id }))
}

fn table_ddl(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    s.submit(conn, ReqKind::Ddl(path.clone()), Job::Ddl(path)).map(request)
}

// ---- data ----------------------------------------------------------------------------------

/// Statements against `db`: log them (placeholders only) and queue them.
fn run_statements(
    s: &mut Session,
    (conn, session): (ConnId, SessionId),
    db: &str,
    purpose: Purpose,
    statements: Vec<(String, Vec<Value>)>,
    limits: Limits,
    on_error: Option<String>,
) -> Result<u64> {
    for (sql, params) in &statements {
        let extra = if params.is_empty() {
            String::new()
        } else {
            format!("  -- {} parameters", params.len())
        };
        s.log(conn, LogKind::Sent, format!("{}{extra}", shorten(sql)));
    }
    s.submit_to(
        conn,
        session,
        ReqKind::Execute {
            db: db.to_string(),
            purpose,
        },
        Job::Execute {
            db: db.to_string(),
            statements,
            limits,
            cancel: CancelToken::new(),
            on_error,
        },
    )
}

fn data_page(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    let page = p.get("page").and_then(Json::as_u64).unwrap_or(0);
    let size = p
        .get("pageSize")
        .and_then(Json::as_u64)
        .unwrap_or(1000)
        .clamp(1, 10_000);
    let order = p
        .get("orderBy")
        .and_then(Json::as_str)
        .map(|c| (c, opt_bool(p, "desc", false)));
    let key: Vec<String> = s
        .table(conn, &path)
        .map(|t| {
            t.key_columns()
                .into_iter()
                .filter_map(|i| t.columns.get(i).map(|c| c.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let key: Vec<&str> = key.iter().map(String::as_str).collect();
    let d = dialect(s, conn);
    let sql = generate::select_page(
        &path,
        d,
        opt_str(p, "where"),
        order,
        &key,
        size,
        page.saturating_mul(size),
    );
    let limits = Limits {
        max_rows: size as usize,
        ..Limits::default()
    };
    let id = run_statements(
        s,
        (conn, 0),
        &path.db,
        Purpose::Page,
        vec![(sql.clone(), Vec::new())],
        limits,
        None,
    )?;
    Ok(json!({ "request": id, "sql": sql }))
}

/// Statements for grid changes. Rows are found by their key columns only.
fn change_statements(s: &Session, conn: ConnId, t: &TableInfo, p: &Json) -> Result<Vec<Stmt>> {
    let d = dialect(s, conn);
    let changes = p.get("changes").ok_or_else(|| missing("changes"))?;
    let key_names: Vec<&str> = t
        .key_columns()
        .into_iter()
        .filter_map(|i| t.columns.get(i).map(|c| c.name.as_str()))
        .collect();
    let pairs = |v: Option<&Json>, what: &str| -> Result<Vec<(String, Value)>> {
        let Some(obj) = v.and_then(Json::as_object) else {
            return err(trf("Missing parameter: {name}", &[("name", what)]));
        };
        let mut out = Vec::new();
        for (k, v) in obj {
            let Some(col) = t.columns.iter().find(|c| &c.name == k) else {
                return err(trf("Unknown column {name}", &[("name", k)]));
            };
            let value = typed(json_to_value(v), &col.ty);
            // SQLite would store any text in a number column without a word.
            if d == Dialect::Sqlite
                && crate::csvimport::sqlite_kind(&col.ty) == crate::csvimport::Kind::Number
                && let Value::Text(t) = &value
            {
                return err(trf(
                    "Column {name} takes numbers, not \"{value}\"",
                    &[("name", k), ("value", &shorten(t))],
                ));
            }
            out.push((k.clone(), value));
        }
        // Table order, not the alphabetical order of JSON objects: easier to read and check.
        out.sort_by_key(|(k, _)| t.columns.iter().position(|c| &c.name == k));
        Ok(out)
    };
    let key_of = |v: Option<&Json>| -> Result<Vec<(String, Value)>> {
        if key_names.is_empty() {
            return err(tr(
                "This table has no primary or unique key, so rows cannot be changed safely",
            ));
        }
        let k = pairs(v, "key")?;
        // SQLite allows NULL in keys, many times over: such a row cannot be told apart.
        if d == Dialect::Sqlite && k.iter().any(|(_, v)| v.is_null()) {
            return err(tr("A row with NULL in its key cannot be changed here"));
        }
        if key_names.iter().any(|n| !k.iter().any(|(c, _)| c == n)) || k.len() != key_names.len() {
            return err(trf(
                "The key must name exactly: {cols}",
                &[("cols", &key_names.join(", "))],
            ));
        }
        Ok(k)
    };
    let refs = |v: &[(String, Value)]| -> Vec<(String, Value)> { v.to_vec() };
    let mut out = Vec::new();
    for u in changes.get("updates").and_then(Json::as_array).into_iter().flatten() {
        let key = key_of(u.get("key"))?;
        let set = refs(&pairs(u.get("set"), "set")?);
        if set.is_empty() {
            continue;
        }
        let set_r: Vec<(&str, &Value)> = set.iter().map(|(c, v)| (c.as_str(), v)).collect();
        let key_r: Vec<(&str, &Value)> = key.iter().map(|(c, v)| (c.as_str(), v)).collect();
        out.push(generate::update(&t.path, d, &set_r, &key_r));
    }
    for i in changes.get("inserts").and_then(Json::as_array).into_iter().flatten() {
        let vals = pairs(Some(i), "inserts")?;
        let vals_r: Vec<(&str, &Value)> = vals.iter().map(|(c, v)| (c.as_str(), v)).collect();
        out.push(generate::insert(&t.path, d, &vals_r));
    }
    for del in changes.get("deletes").and_then(Json::as_array).into_iter().flatten() {
        let key = key_of(del.get("key"))?;
        let key_r: Vec<(&str, &Value)> = key.iter().map(|(c, v)| (c.as_str(), v)).collect();
        out.push(generate::delete(&t.path, d, &key_r));
    }
    if out.len() > 10_000 {
        return err(tr("Too many changes at once (at most 10,000)"));
    }
    Ok(out)
}

fn described(s: &Session, conn: ConnId, path: &ObjectPath) -> Result<TableInfo> {
    s.table(conn, path)
        .cloned()
        .ok_or_else(|| EngineError(tr("Describe the table first (table.describe)").into()))
}

fn data_preview(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let t = described(s, conn, &path(p)?)?;
    let stmts = change_statements(s, conn, &t, p)?;
    Ok(json!({ "statements": stmts.iter().map(|s| s.display.clone()).collect::<Vec<_>>() }))
}

/// The row a cell command means: `key` must name exactly the table's key columns.
fn row_key(t: &TableInfo, p: &Json) -> Result<Vec<(String, Value)>> {
    let key_names: Vec<String> = t
        .key_columns()
        .into_iter()
        .filter_map(|i| t.columns.get(i).map(|c| c.name.clone()))
        .collect();
    let given = p.get("key").and_then(Json::as_object).ok_or_else(|| missing("key"))?;
    if key_names.is_empty() || key_names.len() != given.len() || key_names.iter().any(|k| !given.contains_key(k)) {
        return err(trf(
            "The key must name exactly: {cols}",
            &[("cols", &key_names.join(", "))],
        ));
    }
    Ok(key_names
        .iter()
        .filter_map(|k| {
            let ty = t
                .columns
                .iter()
                .find(|c| &c.name == k)
                .map(|c| c.ty.as_str())
                .unwrap_or("");
            given.get(k).map(|v| (k.clone(), typed(json_to_value(v), ty)))
        })
        .collect())
}

/// The full value of one cell (data pages cut long values): `{conn, db, schema?, table, key,
/// column}`; up to 16 MB.
fn data_cell(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    let t = described(s, conn, &path)?;
    let column = req_str(p, "column")?;
    if !t.columns.iter().any(|c| c.name == column) {
        return err(trf("Unknown column {name}", &[("name", column)]));
    }
    let key = row_key(&t, p)?;
    let key_r: Vec<(&str, &Value)> = key.iter().map(|(c, v)| (c.as_str(), v)).collect();
    let st = generate::select_cell(&path, dialect(s, conn), column, &key_r);
    let limits = Limits {
        max_rows: 1,
        max_cell_bytes: 16 * 1024 * 1024,
        ..Limits::default()
    };
    let id = run_statements(
        s,
        (conn, 0),
        &path.db,
        Purpose::Page,
        vec![(st.sql, st.params)],
        limits,
        None,
    )?;
    Ok(request(id))
}

fn tx_words(d: Dialect) -> (&'static str, &'static str, &'static str) {
    match d {
        Dialect::MySql => ("START TRANSACTION", "COMMIT", "ROLLBACK"),
        Dialect::MsSql => ("BEGIN TRANSACTION", "COMMIT TRANSACTION", "ROLLBACK TRANSACTION"),
        Dialect::Sqlite => ("BEGIN", "COMMIT", "ROLLBACK"),
    }
}

fn data_apply(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let production = s.conn(conn).is_some_and(|c| c.production);
    if production && !opt_bool(p, "confirmed", false) {
        return err(tr(
            "Production connection: confirm the statements first (confirmed: true)",
        ));
    }
    let path = path(p)?;
    let t = described(s, conn, &path)?;
    let stmts = change_statements(s, conn, &t, p)?;
    if stmts.is_empty() {
        return err(tr("No changes"));
    }
    // One transaction: the worker stops at the first error and rolls back (Job::Execute);
    // with all statements fine, COMMIT ends it.
    let d = dialect(s, conn);
    let (mut begin, commit, rollback) = tx_words(d);
    // Take the write lock at once: a later one could fail in the middle of the changes.
    if d == Dialect::Sqlite {
        begin = "BEGIN IMMEDIATE";
    }
    let mut list = vec![(begin.to_string(), Vec::new())];
    list.extend(stmts.into_iter().map(|st| (st.sql, st.params)));
    list.push((commit.to_string(), Vec::new()));
    let id = run_statements(
        s,
        (conn, 0),
        &path.db,
        Purpose::Apply,
        list,
        Limits::default(),
        Some(rollback.to_string()),
    )?;
    Ok(request(id))
}

// ---- structure (designer, tree) ------------------------------------------------------------

/// The designer's problems in words (for the engine's errors and the designer itself).
pub fn problem_text(p: &Problem) -> String {
    match p {
        Problem::NoTableName => tr("The table needs a name").into(),
        Problem::NoColumns => tr("The table needs at least one column").into(),
        Problem::ColumnWithoutName(n) => trf("Column {n} needs a name", &[("n", &n.to_string())]),
        Problem::DuplicateColumn(c) => trf("Column {name} exists twice", &[("name", c)]),
        Problem::ColumnWithoutType(c) => trf("Column {name} needs a type", &[("name", c)]),
        Problem::AutoNeedsKey(c) => trf(
            "Auto increment column {name} must be the (first) column of a key",
            &[("name", c)],
        ),
        Problem::TwoAutoColumns => tr("Only one column can be auto increment").into(),
        Problem::IndexWithoutName => tr("An index needs a name").into(),
        Problem::DuplicateIndex(n) => trf("Index {name} exists twice", &[("name", n)]),
        Problem::IndexWithoutColumns(n) => trf("Index {name} needs columns", &[("name", n)]),
        Problem::UnknownColumn { owner, column } => trf(
            "{owner} names column {column}, which the table does not have",
            &[("owner", owner), ("column", column)],
        ),
        Problem::ForeignKeyIncomplete(n) => trf(
            "Foreign key {name} needs columns, a table and as many referenced columns",
            &[("name", n)],
        ),
        Problem::CheckWithoutExpr(n) => trf("Check {name} needs an expression", &[("name", n)]),
        Problem::IdentityChange(c) => trf(
            "SQL Server cannot switch identity on or off for the existing column {name}",
            &[("name", c)],
        ),
        Problem::ColumnOrder => tr("SQL Server cannot move columns; new columns can only be added at the end").into(),
        Problem::ComputedChange(c) => trf(
            "SQL Server cannot turn column {name} into a computed column or back",
            &[("name", c)],
        ),
        Problem::KeyChange => tr(
            "The primary key would end up different from both sides: tick the key together with its columns \
             (a change of the column order only cannot be taken over)",
        )
        .into(),
        Problem::ExpressionIndex(n) => trf(
            "Index {name} is built on an expression, which cannot be taken over",
            &[("name", n)],
        ),
    }
}

fn design_param(p: &Json) -> Result<TableDesign> {
    let v = p.get("design").ok_or_else(|| missing("design"))?;
    serde_json::from_value(v.clone())
        .map_err(|e| EngineError(trf("Invalid design: {error}", &[("error", &e.to_string())])))
}

/// Writes to the structure need `confirmed: true` on production connections; destructive ones
/// (`always`) need it everywhere.
fn confirm(s: &Session, conn: ConnId, p: &Json, always: bool) -> Result<()> {
    let production = s.conn(conn).is_some_and(|c| c.production);
    if (always || production) && !opt_bool(p, "confirmed", false) {
        return err(if always {
            tr("This deletes data: confirm it first (confirmed: true)")
        } else {
            tr("Production connection: confirm the statements first (confirmed: true)")
        });
    }
    Ok(())
}

/// Preview (`preview: true`) or run DDL statements on the main connection, one after the
/// other, stopping at the first error. The schema cache is reloaded afterwards.
fn run_ddl(s: &mut Session, conn: ConnId, db: &str, p: &Json, statements: Vec<String>, always: bool) -> Result<Json> {
    if opt_bool(p, "preview", false) {
        return Ok(json!({ "statements": statements }));
    }
    if statements.is_empty() {
        return err(tr("No changes"));
    }
    confirm(s, conn, p, always)?;
    // First a lock limit: behind another connection's open transaction DDL waits only briefly
    // (the engine removes this statement from the result again).
    let d = dialect(s, conn);
    let mut list: Vec<(String, Vec<Value>)> = ddl::lock_limit(d)
        .map(|sql| (sql.to_string(), Vec::new()))
        .into_iter()
        .collect();
    list.extend(statements.iter().map(|sql| (sql.clone(), Vec::new())));
    // SQL Server: the limit would stay for the whole session; lift it again, also after an error.
    let reset = ddl::lock_reset(d).map(str::to_string);
    if let Some(r) = &reset {
        list.push((r.clone(), Vec::new()));
    }
    let id = run_statements(s, (conn, 0), db, Purpose::Ddl, list, Limits::default(), reset)?;
    Ok(json!({ "request": id, "statements": statements }))
}

/// SQLite: a schema change the driver runs as one guarded step (preview, confirmation and
/// result like [`run_ddl`]).
fn run_change(
    s: &mut Session,
    conn: ConnId,
    db: &str,
    p: &Json,
    change: SchemaChange,
    statements: Vec<String>,
    always: bool,
) -> Result<Json> {
    if opt_bool(p, "preview", false) {
        return Ok(json!({ "statements": statements }));
    }
    if statements.is_empty() {
        return err(tr("No changes"));
    }
    confirm(s, conn, p, always)?;
    let kind = ReqKind::Execute {
        db: db.to_string(),
        purpose: Purpose::Ddl,
    };
    let job = Job::Change {
        change,
        statements: statements.clone(),
    };
    let id = s.submit_to(conn, 0, kind, job)?;
    Ok(json!({ "request": id, "statements": statements }))
}

fn problems_or_err(design: &TableDesign, d: Dialect) -> Result<()> {
    let list = ddl::problems(design, d);
    if list.is_empty() {
        Ok(())
    } else {
        err(list.iter().map(problem_text).collect::<Vec<_>>().join("\n"))
    }
}

/// Why a SQLite table cannot be rebuilt, in the user's language (the parser and the catalog
/// write it in English).
pub fn blocked_text(why: &str) -> String {
    if let Some(near) = why
        .strip_prefix("its definition uses something DBCraft cannot keep (near \"")
        .and_then(|s| s.strip_suffix("\")"))
    {
        return trf(
            "its definition uses something DBCraft cannot keep (near \"{near}\")",
            &[("near", near)],
        );
    }
    if let Some(column) = why
        .strip_prefix("the expression of column ")
        .and_then(|s| s.strip_suffix(" is not understood"))
    {
        return trf(
            "the expression of column {column} is not understood",
            &[("column", column)],
        );
    }
    match why {
        "its definition is not understood" => tr("its definition is not understood").into(),
        "its definition has comments, which would be lost" => {
            tr("its definition has comments, which would be lost").into()
        }
        other => other.into(),
    }
}

fn table_alter(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let old = described(s, conn, &path(p)?)?;
    let design = design_param(p)?;
    let d = dialect(s, conn);
    let mut found = ddl::problems(&design, d);
    found.extend(ddl::alter_problems(&old, &design, d));
    let mut problems: Vec<String> = found.iter().map(problem_text).collect();
    let plan = (d == Dialect::Sqlite).then(|| dbcraft_sql::sqlite::plan(&old, &design));
    if plan.as_ref().is_some_and(|p| p.rebuild.is_some()) && !old.rebuild_blocked.is_empty() {
        problems.push(trf(
            "This change needs the table rebuilt, which is not safe here: {why}",
            &[("why", &blocked_text(&old.rebuild_blocked))],
        ));
    }
    let statements = match &plan {
        Some(p) => p.statements.clone(),
        None => ddl::alter(&old, &design, d),
    };
    // Removing columns deletes data: confirmed like dropping a table.
    let dropped = ddl::dropped_columns(&old, &design);
    if opt_bool(p, "preview", false) {
        let rebuild = plan.as_ref().is_some_and(|p| p.rebuild.is_some());
        return Ok(json!({
            "statements": statements, "problems": problems, "dropped": dropped, "rebuild": rebuild,
        }));
    }
    if !problems.is_empty() {
        return err(problems.join("\n"));
    }
    match plan {
        Some(plan) => {
            let db = old.path.db.clone();
            let change = SchemaChange::Alter {
                expected: Box::new(old),
                plan,
            };
            run_change(s, conn, &db, p, change, statements, !dropped.is_empty())
        }
        None => run_ddl(s, conn, &old.path.db, p, statements, !dropped.is_empty()),
    }
}

fn table_create(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let design = design_param(p)?;
    let d = dialect(s, conn);
    let problems: Vec<String> = ddl::problems(&design, d).iter().map(problem_text).collect();
    let statements = ddl::create_design(&design, dialect(s, conn));
    if opt_bool(p, "preview", false) {
        return Ok(json!({ "statements": statements, "problems": problems }));
    }
    problems_or_err(&design, d)?;
    run_ddl(s, conn, &design.path.db, p, statements, false)
}

fn table_rename(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    let name = req_str(p, "name")?.trim();
    if name.is_empty() || name.len() > 64 {
        return err(tr("The table needs a name"));
    }
    let sql = ddl::rename_table(&path, name, dialect(s, conn));
    run_ddl(s, conn, &path.db, p, vec![sql], false)
}

fn table_truncate(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    let d = dialect(s, conn);
    let sql = ddl::truncate_table(&path, d);
    remove(s, conn, &path, p, d, sql, true)
}

fn table_drop(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let path = path(p)?;
    let d = dialect(s, conn);
    let sql = ddl::drop_table(&path, d);
    remove(s, conn, &path, p, d, sql, false)
}

/// Drop or empty a table. SQLite would delete rows of referencing tables along: its driver
/// refuses then.
fn remove(
    s: &mut Session,
    conn: ConnId,
    path: &ObjectPath,
    p: &Json,
    d: Dialect,
    sql: String,
    keep_table: bool,
) -> Result<Json> {
    if d != Dialect::Sqlite {
        return run_ddl(s, conn, &path.db, p, vec![sql], true);
    }
    let change = SchemaChange::Remove {
        table: path.table.clone(),
        keep_table,
    };
    run_change(s, conn, &path.db, p, change, vec![sql], true)
}

fn one_database(d: Dialect) -> Result<()> {
    if d == Dialect::Sqlite {
        return err(tr(
            "A SQLite connection is one file: it has no databases to create or drop",
        ));
    }
    Ok(())
}

fn db_name(p: &Json) -> Result<&str> {
    let name = req_str(p, "name")?.trim();
    if name.is_empty() || name.len() > 64 {
        return err(tr("The database needs a name"));
    }
    Ok(name)
}

fn db_create(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    one_database(dialect(s, conn))?;
    let sql = ddl::create_database(
        db_name(p)?,
        opt_str(p, "charset"),
        opt_str(p, "collation"),
        dialect(s, conn),
    );
    run_ddl(s, conn, "", p, vec![sql], false)
}

fn db_drop(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let d = dialect(s, conn);
    one_database(d)?;
    let sql = ddl::drop_database(db_name(p)?, d);
    // SQL Server refuses to drop the database the connection is in: step out first.
    let from = match d {
        Dialect::MsSql => "master",
        Dialect::MySql | Dialect::Sqlite => "",
    };
    run_ddl(s, conn, from, p, vec![sql], true)
}

// ---- queries -------------------------------------------------------------------------------

/// May this statement change something when `query.run` sends it (`explain`: as a plan only)?
pub fn writes(st: &str, d: Dialect, explain: bool) -> bool {
    if explain {
        dbcraft_sql::explain_runs(st, d)
    } else {
        !dbcraft_sql::is_read_only(st, d)
    }
}

/// The statements `query.run` sends: all of `sql` (`all`), else the one at `cursor`.
pub fn query_statements(sql: &str, d: Dialect, all: bool, cursor: usize) -> Vec<String> {
    if all {
        dbcraft_sql::split_statements(sql, d)
            .iter()
            .filter_map(|st| sql.get(st.range.clone()).map(str::to_string))
            .collect()
    } else {
        dbcraft_sql::statement_at(sql, d, cursor)
            .and_then(|st| sql.get(st.range).map(str::to_string))
            .into_iter()
            .collect()
    }
}

fn query_run(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let sql = req_str(p, "sql")?;
    if sql.len() > 10 * 1024 * 1024 {
        return err(tr("The SQL text is too large (at most 10 MB)"));
    }
    let db = match opt_str(p, "db") {
        "" => s.conn(conn).map(|c| c.database.clone()).unwrap_or_default(),
        db => db.to_string(),
    };
    let d = dialect(s, conn);
    let cursor = p.get("cursor").and_then(Json::as_u64).unwrap_or(0) as usize;
    let picked = query_statements(sql, d, opt_bool(p, "all", true), cursor);
    if picked.is_empty() {
        return err(tr("Nothing to run"));
    }
    // Production (KONZEPT 4.7): statements that are not clearly read only need a confirmation.
    // EXPLAIN / SHOWPLAN does not run the statement, unless ANALYZE or SET is in it.
    let production = s.conn(conn).is_some_and(|c| c.production);
    if production && !opt_bool(p, "confirmed", false) {
        let writing = picked
            .iter()
            .filter(|st| writes(st, d, opt_bool(p, "explain", false)))
            .count();
        if writing > 0 {
            return err(trf(
                "Production connection: {n} statement(s) may change data or structure; confirm them first (confirmed: true)",
                &[("n", &writing.to_string())],
            ));
        }
    }
    let session = session_param(p);
    let mut list: Vec<(String, Vec<Value>)> = Vec::new();
    let begins = !opt_bool(p, "autocommit", true) && !s.open_tx.get(&(conn, session)).copied().unwrap_or(false);
    if begins {
        list.push((tx_words(d).0.to_string(), Vec::new()));
    }
    for st in picked {
        if opt_bool(p, "explain", false) {
            match d {
                Dialect::MySql => list.push((format!("EXPLAIN {st}"), Vec::new())),
                Dialect::Sqlite => list.push((format!("EXPLAIN QUERY PLAN {st}"), Vec::new())),
                Dialect::MsSql => {
                    list.push(("SET SHOWPLAN_ALL ON".into(), Vec::new()));
                    list.push((st, Vec::new()));
                    list.push(("SET SHOWPLAN_ALL OFF".into(), Vec::new()));
                }
            }
        } else {
            list.push((st, Vec::new()));
        }
    }
    let max_rows = p
        .get("maxRows")
        .and_then(Json::as_u64)
        .map_or(1000, |n| n.clamp(1, 100_000) as usize);
    let limits = Limits {
        max_rows,
        ..Limits::default()
    };
    let statements: Vec<String> = list.iter().map(|(s, _)| s.clone()).collect();
    // The worker stops at the first error. Plan mode must end even then, or every later query
    // of this session would only return plans.
    let on_error = (opt_bool(p, "explain", false) && d == Dialect::MsSql).then(|| "SET SHOWPLAN_ALL OFF".to_string());
    let id = run_statements(s, (conn, session), &db, Purpose::Query, list, limits, on_error);
    // Marked open after queueing: the BEGIN itself is not part of an earlier transaction.
    if begins {
        s.open_tx.insert((conn, session), true);
    }
    Ok(json!({ "request": id?, "statements": statements }))
}

fn query_cancel(s: &mut Session, p: &Json) -> Result<Json> {
    let req = p
        .get("request")
        .and_then(Json::as_u64)
        .ok_or_else(|| missing("request"))?;
    Ok(json!({ "cancelled": s.cancel(req) }))
}

fn tx_end(s: &mut Session, p: &Json, commit: bool) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let session = session_param(p);
    if !s.open_tx.get(&(conn, session)).copied().unwrap_or(false) {
        return err(tr("No open transaction"));
    }
    let (_, c, r) = tx_words(dialect(s, conn));
    let db = s.conn(conn).map(|c| c.database.clone()).unwrap_or_default();
    let db = match opt_str(p, "db") {
        "" => db,
        x => x.to_string(),
    };
    let sql = if commit { c } else { r };
    // Queued while still marked open: after a lost connection COMMIT must fail, not run empty.
    let id = run_statements(
        s,
        (conn, session),
        &db,
        Purpose::Query,
        vec![(sql.to_string(), Vec::new())],
        Limits::default(),
        None,
    );
    s.open_tx.insert((conn, session), false);
    id.map(request)
}

/// `session` parameter: 0 (the main connection) when missing.
fn session_param(p: &Json) -> SessionId {
    p.get("session")
        .and_then(Json::as_u64)
        .and_then(|v| SessionId::try_from(v).ok())
        .unwrap_or(0)
}

fn session_new(s: &mut Session, p: &Json) -> Result<Json> {
    req_conn(s, p)?;
    Ok(json!({ "session": s.new_session() }))
}

fn session_close(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let session = session_param(p);
    if session == 0 {
        return err(tr("Session 0 is the main connection; use conn.disconnect"));
    }
    s.close_session(conn, session);
    Ok(json!({}))
}

fn tx_commit(s: &mut Session, p: &Json) -> Result<Json> {
    tx_end(s, p, true)
}

fn tx_rollback(s: &mut Session, p: &Json) -> Result<Json> {
    tx_end(s, p, false)
}

// ---- requests, history, log ----------------------------------------------------------------

pub fn reply_json(r: &Reply) -> Result<Json> {
    Ok(match r {
        Reply::Databases(v) => json!({ "databases": v }),
        Reply::Schemas(v) => json!({ "schemas": v }),
        Reply::Objects(o) => to_json(o)?,
        Reply::Table(t) => to_json(t)?,
        Reply::Diagram(d) => to_json(d.as_ref())?,
        Reply::DiagramView(d) => to_json(d.as_ref())?,
        Reply::Ddl(d) => json!({ "ddl": d }),
        Reply::Tested(info) => json!({ "server": to_json(info)? }),
        Reply::Statements(list) => {
            let items = list
                .iter()
                .map(|st| {
                    Ok(match &st.outcome {
                        Ok(o) => json!({ "sql": st.sql, "ms": st.ms, "outcome": to_json::<Outcome>(o)? }),
                        Err(e) => json!({ "sql": st.sql, "ms": st.ms, "error": e.message }),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            json!({ "statements": items })
        }
    })
}

fn request_get(s: &mut Session, p: &Json) -> Result<Json> {
    let req = p
        .get("request")
        .and_then(Json::as_u64)
        .ok_or_else(|| missing("request"))?;
    let Some(r) = s.request(req) else {
        return err(tr("Unknown request"));
    };
    let demo = s.server(r.conn).is_some_and(|i| i.demo);
    Ok(match &r.state {
        ReqState::Pending => json!({ "state": "pending" }),
        ReqState::Failed(e) => json!({ "state": "failed", "error": e }),
        ReqState::Done(reply) => json!({ "state": "done", "demo": demo, "result": reply_json(reply)? }),
    })
}

fn limit(p: &Json) -> usize {
    p.get("limit")
        .and_then(Json::as_u64)
        .map_or(100, |n| n.min(2000) as usize)
}

fn history_clear(s: &mut Session, _: &Json) -> Result<Json> {
    s.history.clear();
    s.delete_history_files();
    Ok(json!({}))
}

fn saved_list(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = p.get("conn").and_then(Json::as_u64);
    let list: Vec<&crate::store::SavedQuery> = s
        .saved
        .iter()
        .filter(|q| conn.is_none_or(|c| u64::from(q.conn) == c))
        .collect();
    to_json(&list)
}

fn persist_saved(s: &mut Session) -> Result<()> {
    let saved = std::mem::take(&mut s.saved);
    let written = s.write_private_list(&saved);
    s.saved = saved;
    written.map_err(|e| EngineError(e.to_string()))
}

fn saved_save(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let name = req_str(p, "name")?.trim().to_string();
    let sql = req_str(p, "sql")?.to_string();
    if name.is_empty() {
        return err(tr("The query needs a name"));
    }
    if name.len() > 200 || sql.len() > 1024 * 1024 {
        return err(tr("Name or SQL text is too long"));
    }
    let db = opt_str(p, "db").to_string();
    let before = s.saved.clone();
    let id = match p.get("id").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()) {
        Some(id) if id != 0 => {
            let Some(q) = s.saved.iter_mut().find(|q| q.id == id) else {
                return err(tr("Unknown saved query"));
            };
            q.name = name;
            q.sql = sql;
            q.db = db;
            q.conn = conn;
            id
        }
        _ => {
            if s.saved.len() >= 5000 {
                return err(tr("Too many saved queries (at most 5,000)"));
            }
            let id = s.saved.iter().map(|q| q.id).max().unwrap_or(0) + 1;
            s.saved.push(crate::store::SavedQuery {
                id,
                conn,
                name,
                db,
                sql,
            });
            id
        }
    };
    if let Err(e) = persist_saved(s) {
        s.saved = before;
        return Err(e);
    }
    Ok(json!({ "id": id }))
}

fn saved_delete(s: &mut Session, p: &Json) -> Result<Json> {
    let id = p.get("id").and_then(Json::as_u64).ok_or_else(|| missing("id"))?;
    let before = s.saved.clone();
    s.saved.retain(|q| u64::from(q.id) != id);
    if let Err(e) = persist_saved(s) {
        s.saved = before;
        return Err(e);
    }
    Ok(json!({}))
}

fn history_list(s: &mut Session, p: &Json) -> Result<Json> {
    let items: Vec<Json> = s
        .history
        .iter()
        .rev()
        .take(limit(p))
        .map(|h| json!({ "at": h.at.to_string(), "conn": h.conn, "db": h.db, "sql": h.sql, "ms": h.ms, "result": h.result }))
        .collect();
    Ok(Json::Array(items))
}

fn log_list(s: &mut Session, p: &Json) -> Result<Json> {
    let items: Vec<Json> = s
        .log
        .iter()
        .rev()
        .take(limit(p))
        .map(|l| {
            let kind = match l.kind {
                LogKind::Sent => "sent",
                LogKind::Info => "info",
                LogKind::Error => "error",
            };
            json!({ "at": l.at.to_string(), "conn": l.conn, "kind": kind, "text": l.text })
        })
        .collect();
    Ok(Json::Array(items))
}

// ---- jobs: export, import, dump, SQL file -----------------------------------------------------

fn job_list(s: &mut Session, _: &Json) -> Result<Json> {
    to_json(&s.jobs.list)
}

fn job_id(p: &Json) -> Result<crate::jobs::JobId> {
    p.get("job").and_then(Json::as_u64).ok_or_else(|| missing("job"))
}

fn job_get(s: &mut Session, p: &Json) -> Result<Json> {
    let id = job_id(p)?;
    match s.jobs.get(id) {
        Some(j) => to_json(j),
        None => err(tr("Unknown job")),
    }
}

fn job_cancel(s: &mut Session, p: &Json) -> Result<Json> {
    let id = job_id(p)?;
    Ok(json!({ "cancelled": s.jobs.cancel(id) }))
}

fn job_remove(s: &mut Session, p: &Json) -> Result<Json> {
    let id = job_id(p)?;
    Ok(json!({ "removed": s.jobs.remove(id) }))
}

fn job_clear(s: &mut Session, _: &Json) -> Result<Json> {
    s.jobs.clear_finished();
    Ok(json!({}))
}

fn delimiter(p: &Json) -> Result<char> {
    match p.get("delimiter").and_then(Json::as_str).unwrap_or(",") {
        "," => Ok(','),
        ";" => Ok(';'),
        "\t" | "tab" => Ok('\t'),
        "|" => Ok('|'),
        other => err(trf("Unknown delimiter: {value}", &[("value", other)])),
    }
}

/// Writing a file over an SQLite database (or its journal) in use would destroy it.
fn not_a_database(s: &Session, target: &std::path::Path) -> Result<()> {
    let real = |p: &std::path::Path| {
        // The target may not exist yet: resolve its folder.
        p.canonicalize().ok().or_else(|| {
            let folder = p.parent()?.canonicalize().ok()?;
            Some(folder.join(p.file_name()?))
        })
    };
    let Some(target) = real(target) else { return Ok(()) };
    for c in s.conns.iter().filter(|c| c.kind == DbKind::Sqlite) {
        let taken = ["", "-wal", "-shm", "-journal"]
            .iter()
            .any(|end| real(std::path::Path::new(&format!("{}{end}", c.file))) == Some(target.clone()));
        if taken {
            return err(trf("This file is the database of {name}", &[("name", &c.name)]));
        }
    }
    Ok(())
}

fn export_run(s: &mut Session, p: &Json) -> Result<Json> {
    use crate::export::{ExportSpec, FileFormat, Source};
    let conn = req_conn(s, p)?;
    let d = dialect(s, conn);
    let file = std::path::PathBuf::from(req_str(p, "path")?);
    let overwrite = opt_bool(p, "overwrite", false);
    if file.exists() && !overwrite && !file.is_dir() {
        // The caller asks the user, then sends overwrite: true.
        return Ok(json!({ "exists": true, "path": file.display().to_string() }));
    }
    not_a_database(s, &file)?;
    crate::export::check_path(&file, overwrite).map_err(EngineError)?;
    let format = match req_str(p, "format")? {
        "csv" => FileFormat::Csv {
            delimiter: delimiter(p)?,
            header: opt_bool(p, "header", true),
            bom: opt_bool(p, "bom", false),
            raw: opt_bool(p, "raw", false),
        },
        "json" => FileFormat::Json,
        "sql" => FileFormat::Sql {
            rows_per_statement: p
                .get("rowsPerStatement")
                .and_then(Json::as_u64)
                .map_or(100, |n| n.clamp(1, 1000) as usize),
            table: opt_str(p, "insertTable").to_string(),
        },
        other => return err(trf("Unknown format: {value}", &[("value", other)])),
    };
    let (source, label, total_rows) = if let Some(sql) = p.get("sql").and_then(Json::as_str) {
        if !dbcraft_sql::is_read_only(sql, d) {
            return err(tr(
                "Only read-only queries (SELECT, SHOW …) can be exported; run changes in the editor",
            ));
        }
        let db = opt_str(p, "db").to_string();
        (
            Source::Query {
                db,
                sql: sql.to_string(),
            },
            tr("Export query result").to_string(),
            None,
        )
    } else {
        let path = path(p)?;
        let total = s
            .cache
            .objects
            .get(&(conn, path.db.clone(), path.schema.clone()))
            .and_then(|o| o.tables.iter().find(|(n, _)| *n == path.table).map(|(_, r)| *r))
            .filter(|n| *n > 0);
        let label = trf("Export {table}", &[("table", &path.qualified())]);
        let order = p
            .get("orderBy")
            .and_then(Json::as_str)
            .map(|c| (c.to_string(), opt_bool(p, "desc", false)));
        (
            Source::Table {
                path,
                filter: opt_str(p, "where").to_string(),
                order,
            },
            label.to_string(),
            total,
        )
    };
    let spec = ExportSpec {
        source,
        format,
        path: file.clone(),
        overwrite,
        dialect: d,
        total_rows,
    };
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "export",
            label,
            path: file.display().to_string(),
            work: crate::export::work(spec),
        },
    )?;
    Ok(json!({ "job": id }))
}

fn dump_run(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let d = dialect(s, conn);
    let file = std::path::PathBuf::from(req_str(p, "path")?.trim());
    let overwrite = opt_bool(p, "overwrite", false);
    if file.exists() && !overwrite && !file.is_dir() {
        return Ok(json!({ "exists": true, "path": file.display().to_string() }));
    }
    not_a_database(s, &file)?;
    crate::export::check_path(&file, overwrite).map_err(EngineError)?;
    let db = req_str(p, "db")?.trim().to_string();
    if db.is_empty() {
        return err(tr("No database given"));
    }
    let schema = opt_str(p, "schema").trim().to_string();
    let mut tables: Vec<String> = match p.get("tables").filter(|v| !v.is_null()) {
        Some(Json::Array(list)) => list
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(|| missing("tables")))
            .collect::<Result<_>>()?,
        Some(_) => return err(tr("tables must be a list of table names")),
        None => Vec::new(),
    };
    if let Some(t) = p.get("table").and_then(Json::as_str) {
        tables.push(t.to_string());
    }
    // SQL Server: named tables live in one schema.
    let schema = if schema.is_empty() && !tables.is_empty() && d == Dialect::MsSql {
        "dbo".to_string()
    } else {
        schema
    };
    let structure = opt_bool(p, "structure", true);
    let data = opt_bool(p, "data", true);
    if !structure && !data {
        return err(tr("Choose structure, data or both"));
    }
    // Rows expected: the tree's estimates, when the tree has listed them.
    let total: u64 = s
        .cache
        .objects
        .iter()
        .filter(|((c, cdb, cschema), _)| *c == conn && *cdb == db && (schema.is_empty() || *cschema == schema))
        .flat_map(|(_, o)| o.tables.iter())
        .filter(|(n, _)| tables.is_empty() || tables.contains(n))
        .map(|(_, r)| *r)
        .sum();
    let label = if tables.len() == 1 {
        trf("SQL dump of {db}", &[("db", &format!("{db}.{}", tables[0]))])
    } else {
        trf("SQL dump of {db}", &[("db", &db)])
    };
    let spec = crate::dump::DumpSpec {
        db,
        schema,
        tables,
        structure,
        data,
        drop: opt_bool(p, "drop", false),
        rows_per_statement: p
            .get("rowsPerStatement")
            .and_then(Json::as_u64)
            .map_or(100, |n| n.clamp(1, 1000) as usize),
        path: file.clone(),
        overwrite,
        dialect: d,
        total_rows: Some(total).filter(|n| data && *n > 0),
    };
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "dump",
            label: label.to_string(),
            path: file.display().to_string(),
            work: crate::dump::work(spec),
        },
    )?;
    Ok(json!({ "job": id }))
}

/// The cell a `blob.*` command means, as a job spec.
fn blob_spec(s: &mut Session, p: &Json, conn: ConnId) -> Result<crate::blob::BlobSpec> {
    let table = path(p)?;
    let t = described(s, conn, &table)?;
    let column = req_str(p, "column")?;
    let Some(col) = t.columns.iter().find(|c| c.name == column) else {
        return err(trf("Unknown column {name}", &[("name", column)]));
    };
    Ok(crate::blob::BlobSpec {
        column: col.name.clone(),
        ty: col.ty.clone(),
        key: row_key(&t, p)?,
        table,
        path: std::path::PathBuf::from(req_str(p, "path")?.trim()),
        overwrite: opt_bool(p, "overwrite", false),
        dialect: dialect(s, conn),
    })
}

fn blob_save(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let spec = blob_spec(s, p, conn)?;
    let file = spec.path.clone();
    if file.exists() && !spec.overwrite && !file.is_dir() {
        return Ok(json!({ "exists": true, "path": file.display().to_string() }));
    }
    not_a_database(s, &file)?;
    crate::export::check_path(&file, spec.overwrite).map_err(EngineError)?;
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "blob",
            label: trf("Save {column} to a file", &[("column", &spec.column)]),
            path: file.display().to_string(),
            work: crate::blob::save_work(spec),
        },
    )?;
    Ok(json!({ "job": id }))
}

fn blob_load(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let spec = blob_spec(s, p, conn)?;
    let t = described(s, conn, &spec.table)?;
    if t.columns
        .iter()
        .any(|c| c.name == spec.column && !crate::csvimport::writable(c, spec.dialect))
    {
        return err(trf("Column {name} cannot be written", &[("name", &spec.column)]));
    }
    if !spec.path.is_file() {
        return err(trf(
            "{path} is not a file",
            &[("path", &spec.path.display().to_string())],
        ));
    }
    // Checked here too, so the dialog can say it before anything runs.
    let size = std::fs::metadata(&spec.path).map(|m| m.len()).unwrap_or(0);
    let preview = crate::blob::preview(&spec, size);
    if opt_bool(p, "preview", false) {
        crate::blob::file_value(&spec.path, &spec.ty, dialect(s, conn)).map_err(EngineError)?;
        return Ok(json!({ "statement": preview, "size": size }));
    }
    if s.conn(conn).is_some_and(|c| c.production) && !opt_bool(p, "confirmed", false) {
        return err(tr(
            "Production connection: confirm the statements first (confirmed: true)",
        ));
    }
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "blob",
            label: trf("Load a file into {column}", &[("column", &spec.column)]),
            path: spec.path.display().to_string(),
            work: crate::blob::load_work(spec),
        },
    )?;
    Ok(json!({ "job": id, "statement": preview }))
}

fn sqlfile_run(s: &mut Session, p: &Json) -> Result<Json> {
    let conn = req_conn(s, p)?;
    let file = std::path::PathBuf::from(req_str(p, "path")?.trim());
    if !file.is_file() {
        return err(trf("{path} is not a file", &[("path", &file.display().to_string())]));
    }
    // The statements of a file are not known before it runs: production asks once for all.
    if s.conn(conn).is_some_and(|c| c.production) && !opt_bool(p, "confirmed", false) {
        return err(tr(
            "Production connection: the file may change data or structure; confirm it first (confirmed: true)",
        ));
    }
    let db = match opt_str(p, "db").trim() {
        "" => s.conn(conn).map(|c| c.database.clone()).unwrap_or_default(),
        db => db.to_string(),
    };
    let spec = crate::sqlfile::SqlFileSpec {
        path: file.clone(),
        db,
        dialect: dialect(s, conn),
        continue_on_error: opt_bool(p, "continueOnError", false),
    };
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "sqlfile",
            label: trf("Run {file}", &[("file", &name)]),
            path: file.display().to_string(),
            work: crate::sqlfile::work(spec),
        },
    )?;
    Ok(json!({ "job": id }))
}

/// CSV import delimiter: `auto` (default) guesses from the first line.
fn import_delimiter(p: &Json) -> Result<Option<u8>> {
    match p.get("delimiter").and_then(Json::as_str).unwrap_or("auto") {
        "auto" | "" => Ok(None),
        "," => Ok(Some(b',')),
        ";" => Ok(Some(b';')),
        "\t" | "tab" => Ok(Some(b'\t')),
        "|" => Ok(Some(b'|')),
        other => err(trf("Unknown delimiter: {value}", &[("value", other)])),
    }
}

/// `columns`: target column per file column (`null` = skip).
fn import_columns(p: &Json) -> Result<Option<Vec<Option<String>>>> {
    let Some(v) = p.get("columns").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(list) = v.as_array() else {
        return err(tr("columns must be a list of column names (null = skip)"));
    };
    list.iter()
        .map(|c| match c {
            Json::Null => Ok(None),
            Json::String(s) => Ok(Some(s.clone())),
            _ => err(tr("columns must be a list of column names (null = skip)")),
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn import_file(p: &Json) -> Result<std::path::PathBuf> {
    let file = std::path::PathBuf::from(req_str(p, "path")?.trim());
    if !file.is_file() {
        return err(trf("{path} is not a file", &[("path", &file.display().to_string())]));
    }
    Ok(file)
}

/// The start of a CSV file: delimiter, header names (empty strings without a header), data rows,
/// whether more rows follow.
struct FileStart {
    delimiter: u8,
    names: Vec<String>,
    rows: Vec<Vec<String>>,
    more: bool,
}

fn import_head(p: &Json, file: &std::path::Path, rows: usize) -> Result<FileStart> {
    let header = opt_bool(p, "header", true);
    let head =
        crate::csvimport::read_head(file, import_delimiter(p)?, rows + usize::from(header)).map_err(EngineError)?;
    let mut records = head
        .records
        .into_iter()
        .map(|r| r.fields.into_iter().map(|f| f.text).collect::<Vec<_>>());
    let Some(first) = records.next() else {
        return err(tr("The file is empty"));
    };
    let (names, data) = if header {
        (first.iter().map(|n| n.trim().to_string()).collect(), records.collect())
    } else {
        let mut data = vec![first];
        data.extend(records);
        (vec![String::new(); data.first().map_or(0, Vec::len)], data)
    };
    Ok(FileStart {
        delimiter: head.delimiter,
        names,
        rows: data,
        more: head.more,
    })
}

fn import_preview(s: &mut Session, p: &Json) -> Result<Json> {
    use crate::csvimport::{PREVIEW_ROWS, identity_column, resolve_mapping, writable};
    let conn = req_conn(s, p)?;
    let t = described(s, conn, &path(p)?)?;
    let d = dialect(s, conn);
    let file = import_file(p)?;
    let FileStart {
        delimiter,
        names,
        rows,
        more,
    } = import_head(p, &file, PREVIEW_ROWS)?;
    let source: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            if n.is_empty() {
                trf("Column {n}", &[("n", &(i + 1).to_string())])
            } else {
                n.clone()
            }
        })
        .collect();
    let explicit = import_columns(p)?;
    let (columns, identity, error) = match resolve_mapping(&t, d, &names, explicit.as_deref()) {
        Ok(map) => (
            map.iter()
                .map(|m| m.and_then(|i| t.columns.get(i)).map(|c| c.name.clone()))
                .collect(),
            identity_column(&t, d, &map).map(str::to_string),
            None,
        ),
        Err(e) => (vec![None; names.len()], None, Some(e)),
    };
    Ok(json!({
        "delimiter": (delimiter as char).to_string(),
        "source": source,
        "columns": columns,
        "tableColumns": t.columns.iter().filter(|c| writable(c, d)).map(|c| c.name.clone()).collect::<Vec<_>>(),
        "identity": identity,
        "rows": rows,
        "more": more,
        "error": error,
    }))
}

fn import_run(s: &mut Session, p: &Json) -> Result<Json> {
    use crate::csvimport::{ImportSpec, identity_column, resolve_mapping};
    let conn = req_conn(s, p)?;
    if s.conn(conn).is_some_and(|c| c.production) && !opt_bool(p, "confirmed", false) {
        return err(tr(
            "Production connection: the import writes rows; confirm it first (confirmed: true)",
        ));
    }
    let table = path(p)?;
    let file = import_file(p)?;
    let d = dialect(s, conn);
    let columns = import_columns(p)?;
    let identity_insert = opt_bool(p, "identityInsert", false);
    // Check the mapping early when the table is known (the job checks again on its connection).
    if let Some(t) = s.table(conn, &table).cloned() {
        let names = import_head(p, &file, 1)?.names;
        let map = resolve_mapping(&t, d, &names, columns.as_deref()).map_err(EngineError)?;
        if let Some(c) = identity_column(&t, d, &map)
            && !identity_insert
        {
            // The caller asks the user, then sends identityInsert: true.
            return Ok(json!({ "identity": c }));
        }
    }
    let spec = ImportSpec {
        path: file.clone(),
        table: table.clone(),
        dialect: d,
        delimiter: import_delimiter(p)?,
        header: opt_bool(p, "header", true),
        columns,
        empty_is_null: opt_bool(p, "emptyIsNull", true),
        blocks: opt_bool(p, "blocks", false),
        identity_insert,
    };
    let id = s.start_job(
        conn,
        crate::jobs::NewJob {
            kind: "import",
            label: trf("Import into {table}", &[("table", &table.qualified())]),
            path: file.display().to_string(),
            work: crate::csvimport::work(spec),
        },
    )?;
    Ok(json!({ "job": id }))
}

macro_rules! spec {
    ($id:literal, $label:literal, $params:literal, $run:path) => {
        CommandSpec {
            id: $id,
            label: $label,
            params: $params,
            enabled: always,
            run: $run,
        }
    };
}

/// A command (also from the CLI or an agent) asks GitHub only if the user said yes to automatic
/// checks. The window's "Check now" does not go through here.
fn can_check_updates(s: &Session, _: &Json) -> std::result::Result<(), String> {
    if s.store.is_none() {
        Err(tr("Not available in the demo").into())
    } else if s.update.prefs.consent.is_none() {
        Err(tr("First answer the update question in the DBCraft window").into())
    } else if s.update.prefs.consent != Some(true) {
        Err(tr("Automatic checks are off; use Check now in the DBCraft window").into())
    } else if s.update_running() {
        Err(tr("Already checking").into())
    } else if s.update_installing() {
        Err(tr("An update is being installed").into())
    } else {
        Ok(())
    }
}

fn update_found(s: &Session, _: &Json) -> std::result::Result<(), String> {
    match s.update.status {
        crate::UpdateStatus::Available { .. } => Ok(()),
        _ => Err(tr("No update was found").into()),
    }
}

fn update_check(s: &mut Session, p: &Json) -> Result<Json> {
    s.update_start(true);
    update_status(s, p)
}

fn update_status(s: &mut Session, _: &Json) -> Result<Json> {
    Ok(json!({"current": Session::VERSION, "status": s.update.status, "automatic": s.update.prefs.consent}))
}

fn update_skip(s: &mut Session, _: &Json) -> Result<Json> {
    s.update_reload_prefs();
    if let crate::UpdateStatus::Available { version, .. } = &s.update.status {
        s.update.prefs.skipped = Some(version.clone());
        s.save_update_prefs();
    }
    Ok(json!({}))
}

// Deliberately no command to answer the update question or to install (window only).
pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: "update.check",
        label: "Check for updates",
        params: "{}",
        enabled: can_check_updates,
        run: update_check,
    },
    spec!("update.status", "Update status", "{}", update_status),
    CommandSpec {
        id: "update.skip",
        label: "Skip this version",
        params: "{}",
        enabled: update_found,
        run: update_skip,
    },
    spec!("conn.list", "List connections", "{}", conn_list),
    spec!("conn.get", "Show connection", "{conn}", conn_get),
    spec!(
        "conn.save",
        "Save connection",
        "{config: ConnConfig (id 0 = new), password?, savePassword? (default true), sshSecret?, saveSshSecret? (default true)}",
        conn_save
    ),
    spec!("conn.delete", "Delete connection", "{conn}", conn_delete),
    spec!(
        "conn.connect",
        "Connect",
        "{conn, password?, savePassword? (default false), sshSecret? (SSH password or key passphrase), saveSshSecret? (default false)}",
        conn_connect
    ),
    spec!(
        "ssh.trust",
        "Trust SSH host key",
        "{host, port, fingerprint (as shown by the server in this session), replace? (key changed)}",
        ssh_trust
    ),
    spec!("ssh.forget", "Forget SSH host key", "{host, port}", ssh_forget),
    spec!(
        "conn.setPassword",
        "Set password",
        "{conn, password, save? (default true)}",
        conn_set_password
    ),
    spec!(
        "conn.forgetPassword",
        "Forget saved password",
        "{conn}",
        conn_forget_password
    ),
    spec!(
        "conn.test",
        "Test connection settings",
        "{config: ConnConfig, password?, sshSecret?}",
        conn_test
    ),
    spec!("vault.status", "Password vault status", "{}", vault_status),
    spec!("vault.create", "Create password vault", "{master}", vault_create),
    spec!("vault.unlock", "Unlock password vault", "{master}", vault_unlock),
    spec!("vault.lock", "Lock password vault", "{}", vault_lock),
    spec!("settings.get", "Show settings", "{}", settings_get),
    spec!(
        "settings.set",
        "Change settings",
        "{passwordStore?: \"keychain\"|\"vault\"}",
        settings_set
    ),
    spec!("conn.disconnect", "Disconnect", "{conn}", conn_disconnect),
    spec!(
        "conn.reconnect",
        "Reconnect",
        "{conn} (refused while a transaction is open)",
        conn_reconnect
    ),
    spec!("schema.databases", "List databases", "{conn}", schema_databases),
    spec!("schema.schemas", "List schemas", "{conn, db}", schema_schemas),
    spec!(
        "schema.objects",
        "List tables and other objects",
        "{conn, db, schema?}",
        schema_objects
    ),
    spec!(
        "schema.diagram",
        "Tables with their keys (for an ER diagram)",
        "{conn, db, schema? (else all), complete? (up to 2000 tables instead of 200)}",
        schema_diagram
    ),
    spec!(
        "diagram.load",
        "Read an ER diagram",
        "{conn, db, schema? (else all)}",
        diagram_load
    ),
    spec!(
        "diagram.layout",
        "Keep the box positions of an ER diagram",
        "{conn, db, schema?, places: [{schema, table, x, y}] (empty = arrange again)}",
        diagram_layout
    ),
    spec!(
        "schema.apply",
        "Run the statements of a structure comparison",
        "{conn, db, statements: [sql], preview?, confirmed (required)}",
        schema_apply
    ),
    spec!(
        "data.compare",
        "Compare the data of two databases",
        "{source: {conn, db}, target: {conn, db}, ignore?: {table: [column]}}",
        data_compare
    ),
    spec!(
        "data.sync",
        "Apply a data comparison",
        "{job (of data.compare), tables: [{table, insert?, update?, delete?}], confirmed (required)}",
        data_sync
    ),
    spec!(
        "table.describe",
        "Describe table",
        "{conn, db, schema?, table}",
        table_describe
    ),
    spec!(
        "table.ddl",
        "Show CREATE statement",
        "{conn, db, schema?, table}",
        table_ddl
    ),
    spec!(
        "data.cell",
        "The full value of one cell (pages cut long values)",
        "{conn, db, schema?, table, key: {column: value}, column}",
        data_cell
    ),
    spec!(
        "table.alter",
        "Change a table (designer)",
        "{conn, db, schema?, table, design: TableDesign, preview?, confirmed? (required on production and when columns are removed)}",
        table_alter
    ),
    spec!(
        "table.create",
        "Create a table (designer)",
        "{conn, design: TableDesign (path = db, schema, table), preview?, confirmed? (required on production)}",
        table_create
    ),
    spec!(
        "table.rename",
        "Rename a table",
        "{conn, db, schema?, table, name, preview?, confirmed? (required on production)}",
        table_rename
    ),
    spec!(
        "table.truncate",
        "Empty a table (deletes all rows)",
        "{conn, db, schema?, table, preview?, confirmed (required)}",
        table_truncate
    ),
    spec!(
        "table.drop",
        "Drop a table",
        "{conn, db, schema?, table, preview?, confirmed (required)}",
        table_drop
    ),
    spec!(
        "db.create",
        "Create a database",
        "{conn, name, charset?, collation?, preview?, confirmed? (required on production)}",
        db_create
    ),
    spec!(
        "db.drop",
        "Drop a database",
        "{conn, name, preview?, confirmed (required)}",
        db_drop
    ),
    spec!(
        "data.page",
        "Load a page of table data",
        "{conn, db, schema?, table, page?, pageSize?, where?, orderBy?, desc?}",
        data_page
    ),
    spec!(
        "data.preview",
        "Preview changes as SQL",
        "{conn, db, schema?, table, changes: {updates: [{key, set}], inserts: [{col: value}], deletes: [{key}]}}",
        data_preview
    ),
    spec!(
        "data.apply",
        "Apply changes in one transaction",
        "{conn, db, schema?, table, changes, confirmed? (required on production)}",
        data_apply
    ),
    spec!(
        "query.run",
        "Run SQL",
        "{conn, sql, session?, db?, all? (default true), cursor?, explain?, autocommit? (default true), maxRows?, confirmed? (required on production for statements that are not read only)}",
        query_run
    ),
    spec!("query.cancel", "Cancel a running request", "{request}", query_cancel),
    spec!(
        "tx.commit",
        "Commit the open transaction",
        "{conn, session?, db?}",
        tx_commit
    ),
    spec!(
        "tx.rollback",
        "Roll back the open transaction",
        "{conn, session?, db?}",
        tx_rollback
    ),
    spec!(
        "session.new",
        "New query session (own server connection)",
        "{conn}",
        session_new
    ),
    spec!(
        "session.close",
        "Close a query session",
        "{conn, session}",
        session_close
    ),
    spec!("request.get", "Result of a request", "{request}", request_get),
    spec!("history.list", "Query history", "{limit?}", history_list),
    spec!("history.clear", "Clear the query history", "{}", history_clear),
    spec!("saved.list", "Saved queries", "{conn?}", saved_list),
    spec!(
        "saved.save",
        "Save a query",
        "{conn, name, sql, db?, id? (update)}",
        saved_save
    ),
    spec!("saved.delete", "Delete a saved query", "{id}", saved_delete),
    spec!("log.list", "Protocol log", "{limit?}", log_list),
    spec!(
        "export.run",
        "Export a table or query result to a file (job)",
        "{conn, path, format: csv|json|sql, overwrite? (else answers {exists: true}), db, schema?, table, where?, orderBy?, desc? | db?, sql (read only); csv: delimiter? (, ; tab |), header? (default true), bom?, raw? (keep text that looks like a spreadsheet formula); sql: rowsPerStatement? (100), insertTable? (query results)}",
        export_run
    ),
    spec!(
        "blob.save",
        "Save one cell's value (binary or text) to a file (job)",
        "{conn, db, schema?, table, key: {column: value}, column, path, overwrite? (else answers {exists: true})}",
        blob_save
    ),
    spec!(
        "blob.load",
        "Load a file (at most 64 MB) into one cell: one UPDATE of that row (job)",
        "{conn, db, schema?, table, key: {column: value}, column, path, preview? (only check and answer {statement, size}), confirmed? (required on production)}",
        blob_load
    ),
    spec!(
        "dump.run",
        "SQL dump of a database or some tables (job)",
        "{conn, path, db, schema? (SQL Server: one schema; default all), tables? ([names]; default the whole database with views, routines, triggers) or table?, structure? (default true), data? (default true), drop? (default false: DROP … IF EXISTS before each CREATE), rowsPerStatement? (100), overwrite? (else answers {exists: true})}",
        dump_run
    ),
    spec!(
        "sqlfile.run",
        "Run an SQL file (job)",
        "{conn, path, db? (to start in; default: the connection's), continueOnError? (default false: stop at the first error; true: go on, errors in <file>.errors.log), confirmed? (required on production)}",
        sqlfile_run
    ),
    spec!(
        "import.preview",
        "Preview a CSV import: columns, mapping, first rows (describe the table first)",
        "{conn, db, schema?, table, path, delimiter? (auto , ; tab |), header? (default true), columns? ([table column | null] per file column)}",
        import_preview
    ),
    spec!(
        "import.run",
        "Import a CSV file into an existing table (job)",
        "{conn, db, schema?, table, path, delimiter? (auto , ; tab |), header? (default true: map by name, else by position), columns? ([table column | null] per file column), emptyIsNull? (default true: unquoted empty field = NULL; non-text columns always), blocks? (default false: one transaction, any error rolls back all; true: commit every 1000 rows, failed blocks rolled back and logged in <file>.errors.log), identityInsert? (SQL Server identity column; else answers {identity: column}), confirmed? (required on production)}",
        import_run
    ),
    spec!("job.list", "Jobs (export, import, dump, SQL file)", "{}", job_list),
    spec!("job.get", "Show a job", "{job}", job_get),
    spec!("job.cancel", "Cancel a job", "{job}", job_cancel),
    spec!("job.remove", "Remove a finished job from the list", "{job}", job_remove),
    spec!("job.clear", "Remove finished jobs from the list", "{}", job_clear),
];
