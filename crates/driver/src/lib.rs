//! Database drivers behind one blocking interface.
//!
//! The engine runs every connection in its own worker thread, so a blocking API is enough
//! and keeps drivers simple. Network drivers will run their own tokio runtime inside the
//! worker (as FTPCraft's protocol crate does).
//!
//! Cancelling: the engine keeps a clone of the [`CancelToken`] it passes to
//! [`Connection::execute`] and may trigger it from another thread. Drivers check it between
//! rows; the network drivers race it against the result stream and then ask the server to
//! stop (T-SQL: Attention packet via `Client::cancel_query`, MySQL: `KILL QUERY` on a second
//! connection). Findings of the M1 spike are in docs/KONZEPT.md.

pub mod keys;
pub mod memory;
pub mod mssql;
pub mod mysql;
pub mod sqlite;
pub mod tunnel;

#[cfg(test)]
mod mssql_tests;
#[cfg(test)]
mod mysql_tests;
/// In-process SSH server for tests (also for the engine's tests: feature `test-server`).
#[cfg(any(test, feature = "test-server"))]
pub mod testing;
#[cfg(test)]
mod tunnel_tests;

/// A [`RowSink`] for tests: keeps sizes, can fail or cancel after `n` rows.
#[cfg(test)]
pub(crate) struct TestSink {
    pub columns: Vec<String>,
    pub rows: u64,
    pub sizes: Vec<usize>,
    pub fail_after: Option<u64>,
    pub cancel_after: Option<(u64, CancelToken)>,
}

#[cfg(test)]
impl TestSink {
    pub fn new() -> Self {
        Self {
            columns: Vec::new(),
            rows: 0,
            sizes: Vec::new(),
            fail_after: None,
            cancel_after: None,
        }
    }
}

#[cfg(test)]
impl RowSink for TestSink {
    fn columns(&mut self, columns: &[String], _: &[String]) -> Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn row(&mut self, row: Vec<Value>) -> Result<()> {
        self.rows += 1;
        if self.sizes.len() < 10 {
            self.sizes.push(row.iter().map(value_size).sum());
        }
        if self.fail_after.is_some_and(|n| self.rows >= n) {
            return Err(DriverError::new(ErrorKind::Unsupported, "disk full"));
        }
        if let Some((n, c)) = &self.cancel_after
            && self.rows >= *n
        {
            c.cancel();
        }
        Ok(())
    }
}

pub use tunnel::{SshAccess, SshProblem};

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dbcraft_core::{ConnConfig, DiagramTable, Limits, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Could not connect or lost the connection.
    Connect,
    /// The server rejected a statement.
    Query,
    /// The object does not exist.
    NotFound,
    /// Not supported (by this driver or yet).
    Unsupported,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverError {
    pub kind: ErrorKind,
    pub message: String,
    /// SSH tunnel: something the user can resolve (host key, password, passphrase).
    pub ssh: Option<Box<SshProblem>>,
}

impl DriverError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            ssh: None,
        }
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DriverError {}

pub type Result<T> = std::result::Result<T, DriverError>;

/// Shared flag to cancel the running statement from another thread.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    /// `Err(Cancelled)` once cancelled; for checks between rows.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(DriverError::new(ErrorKind::Cancelled, "cancelled"))
        } else {
            Ok(())
        }
    }
}

/// Largest single value a streamed result may carry (export, dump, BLOB save); bigger ones end
/// the stream with an error instead of filling the memory (KONZEPT 9.12).
pub const STREAM_CELL_MAX: usize = 64 * 1024 * 1024;

/// Receives a streamed result ([`Connection::stream`]): the columns once, then every row with
/// complete values (nothing cut; binary values carry all their bytes in `head`). An `Err` from
/// the sink stops the statement on the server and is returned by `stream`.
/// Limits of the internal catalog queries: a hostile or broken server must not fill the memory
/// or keep the worker waiting for ever.
pub(crate) const CATALOG_ROWS: usize = 200_000;
pub(crate) const CATALOG_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const CATALOG_TIME: std::time::Duration = std::time::Duration::from_secs(60);
pub(crate) const CATALOG_TOO_MUCH: &str = "The server's schema information is too large or took too long";

pub trait RowSink {
    fn columns(&mut self, columns: &[String], types: &[String]) -> Result<()>;
    fn row(&mut self, row: Vec<Value>) -> Result<()>;
}

/// Size of a value in a stream (text bytes or binary length).
pub fn value_size(v: &Value) -> usize {
    match v {
        Value::Text(s) | Value::Dec(s) | Value::DateTime(s) => s.len(),
        Value::Bytes { len, .. } => usize::try_from(*len).unwrap_or(usize::MAX),
        _ => 8,
    }
}

/// The error for a value above [`STREAM_CELL_MAX`].
pub fn cell_too_large(column: &str, size: usize) -> DriverError {
    DriverError::new(
        ErrorKind::Unsupported,
        format!(
            "Column '{column}' has a value of {} MB; values above {} MB are not read (memory limit)",
            size / (1024 * 1024),
            STREAM_CELL_MAX / (1024 * 1024)
        ),
    )
}

/// A schema change that needs more than sending statements (SQLite).
#[derive(Clone, Debug)]
pub enum SchemaChange {
    /// The table as the designer read it and what to do with it.
    Alter {
        expected: Box<TableInfo>,
        plan: dbcraft_sql::sqlite::Plan,
    },
    /// Drop a table, or delete its rows (`keep_table`): refused while other tables reference
    /// it, else SQLite would delete their rows along.
    Remove { table: String, keep_table: bool },
}

/// An open connection. Every call blocks until the server has answered.
pub trait Connection: Send {
    fn info(&self) -> &ServerInfo;
    fn databases(&mut self) -> Result<Vec<String>>;
    /// Schemas of a database; MySQL answers `[""]` (the database is the schema).
    fn schemas(&mut self, db: &str) -> Result<Vec<String>>;
    fn objects(&mut self, db: &str, schema: &str) -> Result<ObjectList>;
    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo>;

    /// The tables `names` of one schema as an ER diagram shows them, in the order given.
    /// Server drivers read them all with a few queries instead of one table at a time.
    fn diagram_tables(&mut self, db: &str, schema: &str, names: &[String]) -> Result<Vec<DiagramTable>> {
        names
            .iter()
            .map(|name| {
                self.describe(&ObjectPath::new(db, schema, name))
                    .map(DiagramTable::from)
            })
            .collect()
    }
    /// CREATE statement as the server shows it (MySQL `SHOW CREATE TABLE`) or generated.
    fn ddl(&mut self, path: &ObjectPath) -> Result<String>;
    /// Run one statement in database `db`. Placeholders: `?` (MySQL), `@P1…` (T-SQL).
    fn execute(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome>;

    /// Run `sql` so that the server accepts exactly one statement (agent queries). Drivers
    /// whose plain path takes several statements per call (MySQL) must override this.
    fn execute_single(&mut self, db: &str, sql: &str, limits: &Limits, cancel: &CancelToken) -> Result<Outcome> {
        self.execute(db, sql, &[], limits, cancel)
    }

    /// Like [`Connection::execute`], with every result of the statement: a T-SQL batch can give
    /// several result sets and row counts. An error ends the list.
    fn execute_all(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Vec<Result<Outcome>> {
        vec![self.execute(db, sql, params, limits, cancel)]
    }

    /// Run one query and hand its first result to `sink` row by row, with complete values and
    /// no row limit (export, dump). No time limit; `cancel` stops it. Returns the row count.
    /// A statement without a result set never calls `sink.columns`.
    fn stream(
        &mut self,
        _db: &str,
        _sql: &str,
        _params: &[Value],
        _cancel: &CancelToken,
        _sink: &mut dyn RowSink,
    ) -> Result<u64> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "This connection cannot stream results",
        ))
    }

    /// Is the connection still alive? A short round trip; `Err` = gone (connect again).
    fn ping(&mut self) -> Result<()> {
        Ok(())
    }

    /// Whether a transaction is open, where the driver knows (SQLite ends one on its own when
    /// a statement in it is cancelled).
    fn in_transaction(&self) -> Option<bool> {
        None
    }

    fn change_schema(&mut self, _change: &SchemaChange) -> Result<()> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "This connection changes tables with statements",
        ))
    }
}

/// Open a connection without SSH secrets. `secret` is the password (never logged, never
/// stored here).
pub fn connect(cfg: &ConnConfig, secret: Option<&str>) -> Result<Box<dyn Connection>> {
    connect_with(cfg, secret, &SshAccess::default())
}

/// Open a connection, through the SSH tunnel when the connection has one.
pub fn connect_with(cfg: &ConnConfig, secret: Option<&str>, ssh: &SshAccess) -> Result<Box<dyn Connection>> {
    if let Some(set) = &cfg.demo {
        return memory::MemoryDb::open(set, cfg.kind).map(|c| Box::new(c) as Box<dyn Connection>);
    }
    if cfg.kind == dbcraft_core::DbKind::Sqlite {
        return sqlite::SqliteConn::open(cfg).map(|c| Box::new(c) as Box<dyn Connection>);
    }
    let Some(sc) = &cfg.ssh else {
        return direct(cfg, secret, None);
    };
    let tunnel = tunnel::shared(cfg, sc, ssh)?;
    match direct(cfg, secret, Some(tunnel.local())) {
        Ok(inner) => Ok(Box::new(Tunneled { inner, _tunnel: tunnel })),
        Err(e) => Err(tunnel.explain(e)),
    }
}

/// The connection an agent's statements run on. SQLite has no database login to limit them, so
/// its driver opens the file read only and guards redacted columns itself.
pub fn connect_agent(cfg: &ConnConfig, secret: Option<&str>, ssh: &SshAccess) -> Result<Box<dyn Connection>> {
    if cfg.demo.is_none() && cfg.kind == dbcraft_core::DbKind::Sqlite {
        return sqlite::SqliteConn::open_agent(cfg).map(|c| Box::new(c) as Box<dyn Connection>);
    }
    connect_with(cfg, secret, ssh)
}

/// Connect to the server, or to `via` (the tunnel's local end) in its place.
fn direct(cfg: &ConnConfig, secret: Option<&str>, via: Option<SocketAddr>) -> Result<Box<dyn Connection>> {
    if mysql::handles(cfg.kind) {
        return mysql::MySqlConn::connect_via(cfg, secret, via).map(|c| Box::new(c) as Box<dyn Connection>);
    }
    if mssql::handles(cfg.kind) {
        return mssql::MsSqlConn::connect_via(cfg, secret, via).map(|c| Box::new(c) as Box<dyn Connection>);
    }
    Err(DriverError::new(ErrorKind::Unsupported, "Unknown database kind"))
}

/// A connection through an SSH tunnel; keeps the tunnel open while it lives.
struct Tunneled {
    inner: Box<dyn Connection>,
    _tunnel: Arc<tunnel::Tunnel>,
}

impl Connection for Tunneled {
    fn info(&self) -> &ServerInfo {
        self.inner.info()
    }
    fn execute_single(&mut self, db: &str, sql: &str, limits: &Limits, cancel: &CancelToken) -> Result<Outcome> {
        self.inner.execute_single(db, sql, limits, cancel)
    }
    fn databases(&mut self) -> Result<Vec<String>> {
        self.inner.databases()
    }
    fn schemas(&mut self, db: &str) -> Result<Vec<String>> {
        self.inner.schemas(db)
    }
    fn objects(&mut self, db: &str, schema: &str) -> Result<ObjectList> {
        self.inner.objects(db, schema)
    }
    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo> {
        self.inner.describe(path)
    }
    fn diagram_tables(&mut self, db: &str, schema: &str, names: &[String]) -> Result<Vec<DiagramTable>> {
        self.inner.diagram_tables(db, schema, names)
    }
    fn ddl(&mut self, path: &ObjectPath) -> Result<String> {
        self.inner.ddl(path)
    }
    fn execute(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome> {
        self.inner.execute(db, sql, params, limits, cancel)
    }
    fn execute_all(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Vec<Result<Outcome>> {
        self.inner.execute_all(db, sql, params, limits, cancel)
    }
    fn stream(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
        sink: &mut dyn RowSink,
    ) -> Result<u64> {
        self.inner.stream(db, sql, params, cancel, sink)
    }
    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }
    fn change_schema(&mut self, change: &SchemaChange) -> Result<()> {
        self.inner.change_schema(change)
    }
    fn ping(&mut self) -> Result<()> {
        if !self._tunnel.is_alive() {
            return Err(DriverError::new(ErrorKind::Connect, "SSH tunnel closed"));
        }
        self.inner.ping()
    }
}
