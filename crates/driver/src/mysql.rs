//! MySQL and MariaDB through `mysql_async`, behind the blocking [`Connection`] interface.
//!
//! Each connection owns a single-threaded tokio runtime (it lives in the engine's worker
//! thread). Cancelling and the time limit work through a watcher task that sends
//! `KILL QUERY <id>` on a second, short-lived connection; the server then ends the running
//! statement and the result stream stops with error 1317.
//!
//! TLS (KONZEPT 9.8): Verify = public CA or CA file with host name check; Required/Preferred =
//! encrypted without certificate check (reported as unverified); Off.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dbcraft_core::{
    CheckInfo, ColumnInfo, ConnConfig, DbKind, DiagramColumn, DiagramTable, ForeignKeyInfo, IndexInfo, Limits,
    ObjectList, ObjectPath, Outcome, ResultSet, ServerInfo, TableInfo, TlsMode, Value,
};
use dbcraft_sql::{Dialect, quote_ident};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Column, Conn, Opts, OptsBuilder, Params, Row, SslOpts};
use tokio::sync::Notify;

use crate::{
    CATALOG_BYTES, CATALOG_ROWS, CATALOG_TIME, CATALOG_TOO_MUCH, CancelToken, Connection, DriverError, ErrorKind,
    Result, RowSink,
};

/// Binary values: how many leading bytes are kept for the hex preview.
const BYTES_HEAD: usize = 64;
/// Server error for a statement ended by KILL QUERY.
const ER_QUERY_INTERRUPTED: u16 = 1317;

pub struct MySqlConn {
    rt: tokio::runtime::Runtime,
    conn: Option<Conn>,
    opts: Opts,
    info: ServerInfo,
    current_db: String,
}

fn err(kind: ErrorKind, msg: impl Into<String>) -> DriverError {
    DriverError::new(kind, msg)
}

/// Map driver errors; server messages are passed on as the server wrote them.
fn map_err(e: mysql_async::Error) -> DriverError {
    match e {
        mysql_async::Error::Server(s) if s.code == ER_QUERY_INTERRUPTED => err(ErrorKind::Cancelled, "cancelled"),
        mysql_async::Error::Server(s) => {
            let kind = match s.code {
                1044 | 1045 | 1049 | 1698 => ErrorKind::Connect,
                1051 | 1146 => ErrorKind::NotFound,
                _ => ErrorKind::Query,
            };
            err(kind, format!("{} ({})", s.message, s.code))
        }
        mysql_async::Error::Io(io) => {
            let text = io.to_string();
            if text.contains("UnknownIssuer") || text.contains("invalid peer certificate") {
                err(
                    ErrorKind::Connect,
                    format!(
                        "The server's certificate could not be checked ({text}). For a self-signed certificate \
                         choose TLS \"Required\" (encrypted, not checked) or give the CA file."
                    ),
                )
            } else {
                err(ErrorKind::Connect, text)
            }
        }
        other => err(ErrorKind::Query, other.to_string()),
    }
}

fn ssl_opts(cfg: &ConnConfig, checked: bool, via: Option<SocketAddr>) -> SslOpts {
    let opts = SslOpts::default();
    if checked {
        let mut o = opts;
        if !cfg.ca_file.trim().is_empty() {
            o = o.with_root_certs(vec![std::path::PathBuf::from(cfg.ca_file.trim()).into()]);
        }
        // Through a tunnel the TCP target is 127.0.0.1; the certificate is still checked
        // against the database host name.
        if via.is_some() {
            o = o.with_danger_tls_hostname_override(Some(cfg.host.trim().to_string()));
        }
        o
    } else {
        opts.with_danger_accept_invalid_certs(true)
            .with_danger_skip_domain_validation(true)
    }
}

fn opts(cfg: &ConnConfig, secret: Option<&str>, tls: Option<SslOpts>, via: Option<SocketAddr>) -> Opts {
    let db = Some(cfg.database.trim().to_string()).filter(|d| !d.is_empty());
    let (host, port) = match via {
        Some(a) => (a.ip().to_string(), a.port()),
        None => (cfg.host.trim().to_string(), cfg.port),
    };
    OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(cfg.user.clone()))
        .pass(secret.map(str::to_string))
        .db_name(db)
        .prefer_socket(false)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .stmt_cache_size(Some(16))
        .ssl_opts(tls)
        .into()
}

fn is_tls_unsupported(e: &mysql_async::Error) -> bool {
    let t = e.to_string().to_lowercase();
    t.contains("tls") && (t.contains("not supported") || t.contains("doesn't support") || t.contains("not available"))
}

impl MySqlConn {
    pub fn connect(cfg: &ConnConfig, secret: Option<&str>) -> Result<Self> {
        Self::connect_via(cfg, secret, None)
    }

    /// Like [`MySqlConn::connect`]; `via` = local end of an SSH tunnel to connect to instead.
    pub fn connect_via(cfg: &ConnConfig, secret: Option<&str>, via: Option<SocketAddr>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| err(ErrorKind::Connect, e.to_string()))?;
        let attempts: Vec<(Option<SslOpts>, bool)> = match cfg.tls {
            TlsMode::Off => vec![(None, false)],
            TlsMode::Verify => vec![(Some(ssl_opts(cfg, true, via)), true)],
            TlsMode::Required => vec![(Some(ssl_opts(cfg, false, via)), false)],
            TlsMode::Preferred => vec![(Some(ssl_opts(cfg, false, via)), false), (None, false)],
        };
        let mut last = None;
        for (i, (tls, checked)) in attempts.iter().enumerate() {
            let o = opts(cfg, secret, tls.clone(), via);
            let r = rt.block_on(async { tokio::time::timeout(cfg.connect_wait(), Conn::new(o.clone())).await });
            match r {
                Err(_) => {
                    return Err(err(
                        ErrorKind::Connect,
                        match via {
                            Some(_) => format!(
                                "No answer from {}:{} through the SSH tunnel within {} s",
                                cfg.host,
                                cfg.port,
                                cfg.connect_wait().as_secs()
                            ),
                            None => format!(
                                "No answer from {}:{} within {} s",
                                cfg.host,
                                cfg.port,
                                cfg.connect_wait().as_secs()
                            ),
                        },
                    ));
                }
                Ok(Ok(conn)) => {
                    let mut me = Self {
                        rt,
                        conn: Some(conn),
                        opts: o,
                        info: ServerInfo {
                            version: String::new(),
                            tls: None,
                            tls_verified: false,
                            demo: false,
                        },
                        current_db: cfg.database.trim().to_string(),
                    };
                    me.info = me.server_info(tls.is_some() && *checked)?;
                    return Ok(me);
                }
                // Preferred: a server without TLS is fine, try plain.
                Ok(Err(e)) if i + 1 < attempts.len() && is_tls_unsupported(&e) => last = Some(e),
                Ok(Err(e)) => return Err(map_err(e)),
            }
        }
        Err(last.map_or_else(|| err(ErrorKind::Connect, "could not connect"), map_err))
    }

    /// All rows of a small internal query (schema information), with parameters.
    fn rows(&mut self, sql: &str, params: Vec<mysql_async::Value>) -> Result<Vec<Row>> {
        let p = if params.is_empty() {
            Params::Empty
        } else {
            Params::Positional(params)
        };
        let rt = &self.rt;
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| err(ErrorKind::Connect, "The connection is closed"))?;
        let read = async {
            let mut result = conn.exec_iter(sql, p).await?;
            let mut rows = Vec::new();
            let mut bytes = 0;
            while let Some(row) = result.next().await? {
                bytes += (0..row.len())
                    .map(|i| match row.as_ref(i) {
                        Some(mysql_async::Value::Bytes(b)) => b.len(),
                        _ => 8,
                    })
                    .sum::<usize>();
                if rows.len() >= CATALOG_ROWS || bytes > CATALOG_BYTES {
                    return Ok(None);
                }
                rows.push(row);
            }
            Ok::<_, mysql_async::Error>(Some(rows))
        };
        match rt.block_on(async { tokio::time::timeout(CATALOG_TIME, read).await }) {
            Ok(Ok(Some(rows))) => Ok(rows),
            Ok(Err(e)) => Err(map_err(e)),
            // The rest of the answer is still on the wire: the connection cannot be used on.
            Ok(Ok(None)) | Err(_) => {
                self.conn = None;
                Err(err(ErrorKind::Connect, CATALOG_TOO_MUCH))
            }
        }
    }

    fn server_info(&mut self, verified: bool) -> Result<ServerInfo> {
        let rows = self.rows("SELECT VERSION()", vec![])?;
        let raw = rows.first().map(|r| text(r, 0)).unwrap_or_default();
        let number = raw.split('-').next().unwrap_or(&raw).to_string();
        let version = if raw.to_lowercase().contains("mariadb") {
            format!("MariaDB {number}")
        } else {
            format!("MySQL {number}")
        };
        let tls = self
            .rows("SHOW SESSION STATUS LIKE 'Ssl_version'", vec![])?
            .first()
            .map(|r| text(r, 1))
            .filter(|v| !v.is_empty())
            .map(|v| v.replace("TLSv", "TLS "));
        Ok(ServerInfo {
            tls_verified: verified && tls.is_some(),
            tls,
            version,
            demo: false,
        })
    }

    fn use_db(&mut self, db: &str) -> Result<()> {
        if db.is_empty() || db == self.current_db {
            return Ok(());
        }
        let sql = format!("USE {}", quote_ident(db, Dialect::MySql));
        let rt = &self.rt;
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| err(ErrorKind::Connect, "The connection is closed"))?;
        rt.block_on(conn.query_drop(sql)).map_err(map_err)?;
        self.current_db = db.to_string();
        Ok(())
    }
}

/// Text of a cell in a schema query (lossy UTF-8; NULL = empty).
fn text(row: &Row, i: usize) -> String {
    match row.as_ref(i) {
        Some(mysql_async::Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        Some(mysql_async::Value::NULL) | None => String::new(),
        Some(v) => v.as_sql(true).trim_matches('\'').to_string(),
    }
}

fn number(row: &Row, i: usize) -> u64 {
    match row.as_ref(i) {
        Some(mysql_async::Value::UInt(u)) => *u,
        Some(mysql_async::Value::Int(n)) => u64::try_from(*n).unwrap_or(0),
        _ => text(row, i).parse().unwrap_or(0),
    }
}

fn is_null(row: &Row, i: usize) -> bool {
    matches!(row.as_ref(i), Some(mysql_async::Value::NULL) | None)
}

/// Convert a result cell; text-protocol values arrive as bytes and are typed by the column.
fn cell(v: mysql_async::Value, col: &Column) -> Value {
    cell_with(v, col, BYTES_HEAD)
}

/// [`cell`] keeping up to `head` bytes of binary values (`usize::MAX` = all, for streams).
fn cell_with(v: mysql_async::Value, col: &Column, head: usize) -> Value {
    use mysql_async::Value as M;
    let ty = col.column_type();
    let unsigned = col.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    let binary = col.character_set() == 63;
    match v {
        M::NULL => Value::Null,
        M::Int(i) => Value::Int(i),
        M::UInt(u) => i64::try_from(u).map_or(Value::UInt(u), Value::Int),
        M::Float(f) => Value::Float(f64::from(f)),
        M::Double(f) => Value::Float(f),
        M::Date(y, mo, d, h, mi, s, us) => Value::DateTime(
            if matches!(ty, ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE) {
                format!("{y:04}-{mo:02}-{d:02}")
            } else if us == 0 {
                format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
            } else {
                format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}")
            },
        ),
        M::Time(neg, days, h, mi, s, us) => {
            let hours = u64::from(days) * 24 + u64::from(h);
            let sign = if neg { "-" } else { "" };
            Value::DateTime(if us == 0 {
                format!("{sign}{hours:02}:{mi:02}:{s:02}")
            } else {
                format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}")
            })
        }
        M::Bytes(b) => {
            let as_text = || String::from_utf8_lossy(&b).into_owned();
            match ty {
                ColumnType::MYSQL_TYPE_TINY
                | ColumnType::MYSQL_TYPE_SHORT
                | ColumnType::MYSQL_TYPE_LONG
                | ColumnType::MYSQL_TYPE_INT24
                | ColumnType::MYSQL_TYPE_LONGLONG
                | ColumnType::MYSQL_TYPE_YEAR => {
                    let t = as_text();
                    if unsigned {
                        t.parse::<u64>()
                            .map(|u| i64::try_from(u).map_or(Value::UInt(u), Value::Int))
                            .unwrap_or(Value::Text(t))
                    } else {
                        t.parse::<i64>().map(Value::Int).unwrap_or(Value::Text(t))
                    }
                }
                ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => Value::Dec(as_text()),
                ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => {
                    let t = as_text();
                    t.parse::<f64>().map(Value::Float).unwrap_or(Value::Text(t))
                }
                ColumnType::MYSQL_TYPE_DATE
                | ColumnType::MYSQL_TYPE_NEWDATE
                | ColumnType::MYSQL_TYPE_DATETIME
                | ColumnType::MYSQL_TYPE_DATETIME2
                | ColumnType::MYSQL_TYPE_TIMESTAMP
                | ColumnType::MYSQL_TYPE_TIMESTAMP2
                | ColumnType::MYSQL_TYPE_TIME
                | ColumnType::MYSQL_TYPE_TIME2 => Value::DateTime(as_text()),
                ColumnType::MYSQL_TYPE_BIT => {
                    // BIT(n) arrives as big-endian bytes.
                    let n = b.iter().take(8).fold(0u64, |acc, x| (acc << 8) | u64::from(*x));
                    i64::try_from(n).map_or(Value::UInt(n), Value::Int)
                }
                ColumnType::MYSQL_TYPE_JSON => Value::Text(as_text()),
                _ if binary => {
                    let len = b.len() as u64;
                    let mut b = b;
                    b.truncate(head);
                    Value::Bytes { len, head: b }
                }
                _ => Value::Text(as_text()),
            }
        }
    }
}

fn param(v: &Value) -> Result<mysql_async::Value> {
    use mysql_async::Value as M;
    Ok(match v {
        Value::Null => M::NULL,
        Value::Int(i) => M::Int(*i),
        Value::UInt(u) => M::UInt(*u),
        Value::Float(f) => M::Double(*f),
        Value::Bool(b) => M::Int(i64::from(*b)),
        Value::Dec(s) | Value::Text(s) | Value::DateTime(s) => M::Bytes(s.as_bytes().to_vec()),
        Value::Bytes { len, head } if *len == head.len() as u64 => M::Bytes(head.clone()),
        Value::Bytes { .. } => {
            return Err(err(
                ErrorKind::Unsupported,
                "Binary values can only be written when they were read completely",
            ));
        }
    })
}

fn type_name(col: &Column) -> String {
    use ColumnType as C;
    let unsigned = col.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    let base = match col.column_type() {
        C::MYSQL_TYPE_TINY => "tinyint",
        C::MYSQL_TYPE_SHORT => "smallint",
        C::MYSQL_TYPE_INT24 => "mediumint",
        C::MYSQL_TYPE_LONG => "int",
        C::MYSQL_TYPE_LONGLONG => "bigint",
        C::MYSQL_TYPE_DECIMAL | C::MYSQL_TYPE_NEWDECIMAL => "decimal",
        C::MYSQL_TYPE_FLOAT => "float",
        C::MYSQL_TYPE_DOUBLE => "double",
        C::MYSQL_TYPE_DATE | C::MYSQL_TYPE_NEWDATE => "date",
        C::MYSQL_TYPE_DATETIME | C::MYSQL_TYPE_DATETIME2 => "datetime",
        C::MYSQL_TYPE_TIMESTAMP | C::MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        C::MYSQL_TYPE_TIME | C::MYSQL_TYPE_TIME2 => "time",
        C::MYSQL_TYPE_YEAR => "year",
        C::MYSQL_TYPE_BIT => "bit",
        C::MYSQL_TYPE_JSON => "json",
        C::MYSQL_TYPE_TINY_BLOB | C::MYSQL_TYPE_BLOB | C::MYSQL_TYPE_MEDIUM_BLOB | C::MYSQL_TYPE_LONG_BLOB => {
            if col.character_set() == 63 { "blob" } else { "text" }
        }
        C::MYSQL_TYPE_VAR_STRING | C::MYSQL_TYPE_VARCHAR => {
            if col.character_set() == 63 {
                "varbinary"
            } else {
                "varchar"
            }
        }
        C::MYSQL_TYPE_STRING => {
            if col.character_set() == 63 {
                "binary"
            } else {
                "char"
            }
        }
        _ => "",
    };
    if unsigned && !base.is_empty() {
        format!("{base} unsigned")
    } else {
        base.to_string()
    }
}

/// Read the first result set within the limits; further result sets (procedures) are dropped.
async fn read_result<P: mysql_async::prelude::Protocol>(
    mut res: mysql_async::QueryResult<'_, '_, P>,
    max_rows: usize,
    max_cell: usize,
    stop: &AtomicBool,
) -> std::result::Result<Outcome, mysql_async::Error> {
    let Some(cols) = res.columns().filter(|c| !c.is_empty()) else {
        let n = res.affected_rows();
        res.drop_result().await?;
        return Ok(Outcome::Affected { rows: n });
    };
    let mut rs = ResultSet {
        columns: cols.iter().map(|c| c.name_str().into_owned()).collect(),
        types: cols.iter().map(type_name).collect(),
        ..Default::default()
    };
    loop {
        let next = match res.next().await {
            Ok(r) => r,
            // After we asked the server to stop (row limit), its error ends the stream.
            Err(_) if stop.load(Ordering::SeqCst) => break,
            Err(e) => return Err(e),
        };
        let Some(row) = next else { break };
        if rs.rows.len() >= max_rows {
            rs.truncated = true;
            stop.store(true, Ordering::SeqCst);
            continue; // drain until the server stops
        }
        let mut out: Vec<Value> = Vec::with_capacity(cols.len());
        for (v, c) in row.unwrap().into_iter().zip(cols.iter()) {
            let mut v = cell(v, c);
            rs.cells_cut |= v.truncate(max_cell);
            out.push(v);
        }
        rs.rows.push(out);
    }
    let _ = res.drop_result().await;
    Ok(Outcome::Rows(rs))
}

/// Hand the first result set to `sink` row by row (complete values). A sink error or a value
/// above [`crate::STREAM_CELL_MAX`] sets `stop` (the watcher sends KILL QUERY), the rest is
/// drained and that error returned. Further result sets are dropped.
async fn stream_result<P: mysql_async::prelude::Protocol>(
    mut res: mysql_async::QueryResult<'_, '_, P>,
    stop: &AtomicBool,
    sink: &mut dyn RowSink,
) -> Result<u64> {
    let Some(cols) = res.columns().filter(|c| !c.is_empty()) else {
        res.drop_result().await.map_err(map_err)?;
        return Ok(0);
    };
    let names: Vec<String> = cols.iter().map(|c| c.name_str().into_owned()).collect();
    let types: Vec<String> = cols.iter().map(type_name).collect();
    let mut failed: Option<DriverError> = sink.columns(&names, &types).err();
    if failed.is_some() {
        stop.store(true, Ordering::SeqCst);
    }
    let mut n = 0u64;
    loop {
        let next = match res.next().await {
            Ok(r) => r,
            Err(_) if stop.load(Ordering::SeqCst) && failed.is_some() => break,
            Err(e) => return Err(map_err(e)),
        };
        let Some(row) = next else { break };
        if failed.is_some() {
            continue; // drain until the server stops
        }
        let mut out: Vec<Value> = Vec::with_capacity(cols.len());
        for (i, (v, c)) in row.unwrap().into_iter().zip(cols.iter()).enumerate() {
            let v = cell_with(v, c, usize::MAX);
            let size = crate::value_size(&v);
            if size > crate::STREAM_CELL_MAX {
                failed = Some(crate::cell_too_large(names.get(i).map_or("", String::as_str), size));
                break;
            }
            out.push(v);
        }
        if failed.is_none() {
            match sink.row(out) {
                Ok(()) => n += 1,
                Err(e) => failed = Some(e),
            }
        }
        if failed.is_some() {
            stop.store(true, Ordering::SeqCst);
        }
    }
    let _ = res.drop_result().await;
    match failed {
        Some(e) => Err(e),
        None => Ok(n),
    }
}

/// Watches a running statement: on cancel or time-out it sends KILL QUERY on a second
/// connection. Ends as soon as `done` is notified (waiting for the next tick would add up to 40 ms
/// to every statement).
async fn watch(opts: Opts, id: u32, cancel: CancelToken, stop: Arc<AtomicBool>, done: Arc<Notify>, timeout_ms: u64) {
    let start = tokio::time::Instant::now();
    loop {
        // `notify_one` keeps a permit, so a statement that ended before this line is not missed.
        tokio::select! {
            () = done.notified() => return,
            () = tokio::time::sleep(Duration::from_millis(40)) => {}
        }
        let timed_out = timeout_ms > 0 && start.elapsed() >= Duration::from_millis(timeout_ms);
        if cancel.is_cancelled() || stop.load(Ordering::SeqCst) || timed_out {
            if let Ok(Ok(mut c)) = tokio::time::timeout(Duration::from_secs(10), Conn::new(opts.clone())).await {
                let _ = c.query_drop(format!("KILL QUERY {id}")).await;
                let _ = c.disconnect().await;
            }
            return;
        }
    }
}

impl MySqlConn {
    /// `prepared`: use the binary protocol even without parameters. The server prepares only
    /// one statement, while the text protocol runs everything separated by `;`.
    fn run(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
        prepared: bool,
    ) -> Result<Outcome> {
        cancel.check()?;
        self.use_db(db)?;
        let params: Vec<mysql_async::Value> = params.iter().map(param).collect::<Result<_>>()?;
        let opts = self.opts.clone();
        let rt = &self.rt;
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| err(ErrorKind::Connect, "The connection is closed"))?;
        let id = conn.id();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Notify::new());
        let max_rows = limits.max_rows;
        let max_cell = limits.max_cell_bytes;
        let fut = async {
            let watcher = tokio::spawn(watch(
                opts,
                id,
                cancel.clone(),
                stop.clone(),
                done.clone(),
                limits.timeout_ms,
            ));
            // Text protocol without parameters (every statement works), binary with them.
            let result = if params.is_empty() && !prepared {
                match conn.query_iter(sql).await {
                    Ok(res) => read_result(res, max_rows, max_cell, &stop).await,
                    Err(e) => Err(e),
                }
            } else {
                match conn.exec_iter(sql, Params::Positional(params)).await {
                    Ok(res) => read_result(res, max_rows, max_cell, &stop).await,
                    Err(e) => Err(e),
                }
            };
            done.notify_one();
            let _ = watcher.await;
            result
        };
        let r = rt.block_on(fut);
        match r {
            Ok(o) => Ok(o),
            Err(e) => {
                let mapped = map_err(e);
                if mapped.kind == ErrorKind::Cancelled && !cancel.is_cancelled() {
                    Err(err(
                        ErrorKind::Cancelled,
                        format!("Stopped after the time limit of {} s", limits.timeout_ms / 1000),
                    ))
                } else {
                    Err(mapped)
                }
            }
        }
    }
}

impl Connection for MySqlConn {
    fn ping(&mut self) -> Result<()> {
        let rt = &self.rt;
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| err(ErrorKind::Connect, "The connection is closed"))?;
        match rt.block_on(async { tokio::time::timeout(Duration::from_secs(10), conn.ping()).await }) {
            Ok(r) => r.map_err(map_err),
            Err(_) => {
                // No answer: the connection is in an unknown state, give it up.
                self.conn = None;
                Err(err(ErrorKind::Connect, "No answer to a ping within 10 s"))
            }
        }
    }

    fn info(&self) -> &ServerInfo {
        &self.info
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(self
            .rows("SHOW DATABASES", vec![])?
            .iter()
            .map(|r| text(r, 0))
            .collect())
    }

    fn schemas(&mut self, _db: &str) -> Result<Vec<String>> {
        // In MySQL the database is the schema.
        Ok(vec![String::new()])
    }

    fn objects(&mut self, db: &str, _schema: &str) -> Result<ObjectList> {
        let p = || vec![mysql_async::Value::from(db)];
        let mut out = ObjectList::default();
        for r in self.rows(
            "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
            p(),
        )? {
            let (name, ty) = (text(&r, 0), text(&r, 1));
            if ty.contains("VIEW") {
                out.views.push(name);
            } else {
                out.tables.push((name, number(&r, 2)));
            }
        }
        for r in self.rows(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES \
             WHERE ROUTINE_SCHEMA = ? ORDER BY ROUTINE_NAME",
            p(),
        )? {
            if text(&r, 1) == "FUNCTION" {
                out.functions.push(text(&r, 0));
            } else {
                out.procedures.push(text(&r, 0));
            }
        }
        for r in self.rows(
            "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? ORDER BY TRIGGER_NAME",
            p(),
        )? {
            out.triggers.push(text(&r, 0));
        }
        Ok(out)
    }

    fn diagram_tables(&mut self, db: &str, schema: &str, names: &[String]) -> Result<Vec<DiagramTable>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; names.len()].join(", ");
        let params = |first: &[&str]| -> Vec<mysql_async::Value> {
            first
                .iter()
                .copied()
                .chain(names.iter().map(String::as_str))
                .map(mysql_async::Value::from)
                .collect()
        };
        let mut tables: Vec<DiagramTable> = names
            .iter()
            .map(|name| DiagramTable {
                schema: schema.to_string(),
                name: name.clone(),
                ..Default::default()
            })
            .collect();
        for r in self.rows(
            &format!(
                "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME IN ({marks}) \
                 ORDER BY TABLE_NAME, ORDINAL_POSITION"
            ),
            params(&[db]),
        )? {
            let table = text(&r, 0);
            if let Some(t) = tables.iter_mut().find(|t| t.name == table) {
                t.columns.push(DiagramColumn {
                    name: text(&r, 1),
                    ty: text(&r, 2),
                    nullable: text(&r, 3) == "YES",
                    pk: text(&r, 4) == "PRI",
                });
            }
        }
        // The schema as a constant on both sides: older servers are very slow otherwise.
        for r in self.rows(
            &format!(
                "SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_NAME, \
                        k.REFERENCED_COLUMN_NAME, rc.DELETE_RULE, rc.UPDATE_RULE \
                 FROM information_schema.KEY_COLUMN_USAGE k \
                 JOIN information_schema.REFERENTIAL_CONSTRAINTS rc \
                   ON rc.CONSTRAINT_SCHEMA = ? AND rc.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
                  AND rc.TABLE_NAME = k.TABLE_NAME \
                 WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME IN ({marks}) AND k.REFERENCED_TABLE_NAME IS NOT NULL \
                 ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
            ),
            params(&[db, db]),
        )? {
            let (table, name) = (text(&r, 0), text(&r, 1));
            let Some(t) = tables.iter_mut().find(|t| t.name == table) else {
                continue;
            };
            match t.foreign_keys.iter_mut().find(|f| f.name == name) {
                Some(f) => {
                    f.columns.push(text(&r, 2));
                    f.ref_columns.push(text(&r, 4));
                }
                None => t.foreign_keys.push(ForeignKeyInfo {
                    name,
                    columns: vec![text(&r, 2)],
                    ref_table: text(&r, 3),
                    ref_columns: vec![text(&r, 4)],
                    on_delete: text(&r, 5),
                    on_update: text(&r, 6),
                    ref_schema: String::new(),
                }),
            }
        }
        Ok(tables)
    }

    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo> {
        let p = || {
            vec![
                mysql_async::Value::from(path.db.as_str()),
                mysql_async::Value::from(path.table.as_str()),
            ]
        };
        let meta = self.rows(
            "SELECT TABLE_ROWS, TABLE_COMMENT, TABLE_TYPE FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            p(),
        )?;
        let Some(m) = meta.first() else {
            return Err(err(
                ErrorKind::NotFound,
                format!("Unknown table '{}'", path.qualified()),
            ));
        };
        let (rows_estimate, comment) = (number(m, 0), text(m, 1));
        let mariadb = self.info.version.starts_with("MariaDB");
        let mut columns = Vec::new();
        for r in self.rows(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA, COLUMN_COMMENT, DATA_TYPE, \
                    COLLATION_NAME, GENERATION_EXPRESSION \
             FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
            p(),
        )? {
            let nullable = text(&r, 2) == "YES";
            let extra = text(&r, 5).to_lowercase();
            // MariaDB shows defaults as SQL (quoted strings, NULL); MySQL shows the bare value.
            let default = if is_null(&r, 3) {
                String::new()
            } else if mariadb {
                text(&r, 3)
            } else {
                let d = text(&r, 3);
                let data_type = text(&r, 7).to_lowercase();
                let numeric = ["int", "decimal", "float", "double", "bit", "year"].iter().any(|k| data_type.contains(k));
                if numeric || extra.contains("default_generated") {
                    d
                } else {
                    format!("'{}'", d.replace('\'', "''"))
                }
            };
            // EXTRA: "auto_increment", "on update current_timestamp()", "DEFAULT_GENERATED on update …",
            // "VIRTUAL GENERATED" / "STORED GENERATED".
            let raw_extra = text(&r, 5);
            let on_update = raw_extra
                .to_lowercase()
                .find("on update ")
                .and_then(|i| raw_extra.get(i + "on update ".len()..))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let generated = if extra.contains("generated") && !extra.contains("default_generated") {
                text(&r, 9)
            } else {
                String::new()
            };
            columns.push(ColumnInfo {
                name: text(&r, 0),
                ty: text(&r, 1),
                nullable,
                // A generated column has no default of its own.
                default: if generated.is_empty() { default } else { String::new() },
                pk: text(&r, 4) == "PRI",
                auto: extra.contains("auto_increment"),
                comment: text(&r, 6),
                on_update,
                stored: !generated.is_empty() && extra.contains("stored"),
                generated,
                collation: text(&r, 8),
                default_name: String::new(),
            });
        }
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for r in self.rows(
            "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, INDEX_TYPE, SUB_PART, COLLATION FROM information_schema.STATISTICS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX",
            p(),
        )? {
            let name = text(&r, 0);
            let col = text(&r, 2);
            let kind = text(&r, 3).to_uppercase();
            let mut option = if is_null(&r, 4) {
                String::new()
            } else {
                format!("({})", number(&r, 4))
            };
            // FULLTEXT and SPATIAL keys take neither a length nor a direction.
            if kind == "FULLTEXT" || kind == "SPATIAL" {
                option.clear();
            } else if text(&r, 5) == "D" {
                option.push_str(" DESC");
            }
            let options = (!option.is_empty()).then(|| (col.clone(), option));
            match indexes.iter_mut().find(|i| i.name == name) {
                Some(ix) => {
                    ix.columns.push(col);
                    ix.options.extend(options);
                }
                None => indexes.push(IndexInfo {
                    primary: name == "PRIMARY",
                    unique: number(&r, 1) == 0,
                    name,
                    columns: vec![col],
                    kind: if kind == "FULLTEXT" || kind == "SPATIAL" {
                        kind
                    } else {
                        String::new()
                    },
                    options: options.into_iter().collect(),
                    tail: String::new(),
                }),
            }
        }
        // Foreign keys, one row per column (several columns share the constraint name).
        let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
        for r in self.rows(
            "SELECT k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, \
                    rc.DELETE_RULE, rc.UPDATE_RULE \
             FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.REFERENTIAL_CONSTRAINTS rc \
               ON rc.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND rc.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
              AND rc.TABLE_NAME = k.TABLE_NAME \
             WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL \
             ORDER BY k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
            p(),
        )? {
            let name = text(&r, 0);
            match foreign_keys.iter_mut().find(|f| f.name == name) {
                Some(f) => {
                    f.columns.push(text(&r, 1));
                    f.ref_columns.push(text(&r, 3));
                }
                None => foreign_keys.push(ForeignKeyInfo {
                    name,
                    columns: vec![text(&r, 1)],
                    ref_table: text(&r, 2),
                    ref_columns: vec![text(&r, 3)],
                    on_delete: text(&r, 4),
                    on_update: text(&r, 5),
                    ref_schema: String::new(),
                }),
            }
        }
        // CHECK constraints (MySQL ≥ 8.0.16, MariaDB ≥ 10.2). MariaDB adds one per JSON column
        // (`json_valid`, named after the column); those come back and are kept as they are.
        // MariaDB check names are unique per table only (MySQL: per schema), and only MariaDB
        // has CHECK_CONSTRAINTS.TABLE_NAME: match on it there, or two tables with a JSON column
        // `data` would show each other's check.
        let check_sql = if mariadb {
            "SELECT CONSTRAINT_NAME, CHECK_CLAUSE, LEVEL FROM information_schema.CHECK_CONSTRAINTS \
             WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ? ORDER BY CONSTRAINT_NAME"
        } else {
            "SELECT cc.CONSTRAINT_NAME, cc.CHECK_CLAUSE \
             FROM information_schema.TABLE_CONSTRAINTS tc \
             JOIN information_schema.CHECK_CONSTRAINTS cc \
               ON cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME \
             WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? AND tc.CONSTRAINT_TYPE = 'CHECK' \
             ORDER BY cc.CONSTRAINT_NAME"
        };
        // MariaDB without the LEVEL column: the same list without it.
        let checks = self
            .rows(check_sql, p())
            .or_else(|_| self.rows(&check_sql.replace(", LEVEL", ""), p()))
            // Older servers have no CHECK_CONSTRAINTS table: no checks then.
            .unwrap_or_default()
            .iter()
            .map(|r| CheckInfo {
                name: text(r, 0),
                expr: text(r, 1),
                column: mariadb && r.len() > 2 && text(r, 2) == "Column",
            })
            .collect();
        Ok(TableInfo {
            path: path.clone(),
            rows_estimate,
            columns,
            indexes,
            foreign_keys,
            checks,
            comment,
            rebuild_blocked: String::new(),
        })
    }

    fn ddl(&mut self, path: &ObjectPath) -> Result<String> {
        let sql = format!(
            "SHOW CREATE TABLE {}.{}",
            quote_ident(&path.db, Dialect::MySql),
            quote_ident(&path.table, Dialect::MySql)
        );
        let rows = self.rows(&sql, vec![])?;
        let ddl = rows.first().map(|r| text(r, 1)).unwrap_or_default();
        Ok(if ddl.ends_with(';') { ddl } else { format!("{ddl};") })
    }

    fn execute(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome> {
        self.run(db, sql, params, limits, cancel, false)
    }

    fn execute_single(&mut self, db: &str, sql: &str, limits: &Limits, cancel: &CancelToken) -> Result<Outcome> {
        self.run(db, sql, &[], limits, cancel, true)
    }

    fn stream(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
        sink: &mut dyn RowSink,
    ) -> Result<u64> {
        cancel.check()?;
        self.use_db(db)?;
        let params: Vec<mysql_async::Value> = params.iter().map(param).collect::<Result<_>>()?;
        let opts = self.opts.clone();
        let rt = &self.rt;
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| err(ErrorKind::Connect, "The connection is closed"))?;
        let id = conn.id();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Notify::new());
        let fut = async {
            let watcher = tokio::spawn(watch(opts, id, cancel.clone(), stop.clone(), done.clone(), 0));
            let result = if params.is_empty() {
                match conn.query_iter(sql).await {
                    Ok(res) => stream_result(res, &stop, sink).await,
                    Err(e) => Err(map_err(e)),
                }
            } else {
                match conn.exec_iter(sql, Params::Positional(params)).await {
                    Ok(res) => stream_result(res, &stop, sink).await,
                    Err(e) => Err(map_err(e)),
                }
            };
            done.notify_one();
            let _ = watcher.await;
            result
        };
        rt.block_on(fut)
    }
}

impl Drop for MySqlConn {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = self
                .rt
                .block_on(async { tokio::time::timeout(Duration::from_secs(2), c.disconnect()).await });
        }
    }
}

/// Is this kind handled here?
pub fn handles(kind: DbKind) -> bool {
    matches!(kind, DbKind::MySql | DbKind::MariaDb)
}
