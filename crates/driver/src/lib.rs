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

pub use tunnel::{SshAccess, SshProblem};

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dbcraft_core::{ConnConfig, Limits, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo, Value};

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

/// An open connection. Every call blocks until the server has answered.
pub trait Connection: Send {
    fn info(&self) -> &ServerInfo;
    fn databases(&mut self) -> Result<Vec<String>>;
    /// Schemas of a database; MySQL answers `[""]` (the database is the schema).
    fn schemas(&mut self, db: &str) -> Result<Vec<String>>;
    fn objects(&mut self, db: &str, schema: &str) -> Result<ObjectList>;
    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo>;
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

    /// Is the connection still alive? A short round trip; `Err` = gone (connect again).
    fn ping(&mut self) -> Result<()> {
        Ok(())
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
    let Some(sc) = &cfg.ssh else {
        return direct(cfg, secret, None);
    };
    let tunnel = tunnel::shared(cfg, sc, ssh)?;
    match direct(cfg, secret, Some(tunnel.local())) {
        Ok(inner) => Ok(Box::new(Tunneled { inner, _tunnel: tunnel })),
        Err(e) => Err(tunnel.explain(e)),
    }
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
    fn ping(&mut self) -> Result<()> {
        if !self._tunnel.is_alive() {
            return Err(DriverError::new(ErrorKind::Connect, "SSH tunnel closed"));
        }
        self.inner.ping()
    }
}
