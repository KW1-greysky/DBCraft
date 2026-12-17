//! Session state and command registry shared by the GUI, the CLI and (from M8) MCP.
//!
//! Everything that touches a database goes through a [`worker`] thread per connection and
//! comes back as a request result in [`Session::tick`]. Commands (`cmd.rs`) are the only way
//! to change the state, so every client can do the same things.

pub mod cmd;
pub mod demo;
mod worker;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::{Duration, Instant};

use dbcraft_core::{ConnConfig, ConnId, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo};
use dbcraft_driver::CancelToken;
use jiff::Timestamp;

pub use cmd::{COMMANDS, CommandInfo, CommandSpec, find};
pub use worker::StmtResult;
use worker::{Answer, Job, Worker};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineError(pub String);

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(EngineError(msg.into()))
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnState {
    Closed,
    Connecting,
    Open(ServerInfo),
    Failed(String),
}

/// What a request asked for (to file the answer in the cache).
#[derive(Clone, Debug, PartialEq)]
pub enum ReqKind {
    Databases,
    Schemas(String),
    Objects(String, String),
    Describe(ObjectPath),
    Ddl(ObjectPath),
    /// SQL from the user, a data page or applied changes.
    Execute {
        db: String,
        purpose: Purpose,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Query,
    Page,
    Apply,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Databases(Vec<String>),
    Schemas(Vec<String>),
    Objects(ObjectList),
    Table(TableInfo),
    Ddl(String),
    Statements(Vec<StmtResult>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReqState {
    Pending,
    Done(Reply),
    Failed(String),
}

pub struct Request {
    pub id: u64,
    pub conn: ConnId,
    pub kind: ReqKind,
    pub state: ReqState,
    pub started: Instant,
    cancel: Option<CancelToken>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected(ConnId),
    ConnectFailed(ConnId, String),
    Disconnected(ConnId),
    RequestDone(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    /// A statement sent to the server (placeholders only, never parameter values).
    Sent,
    Info,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub at: Timestamp,
    pub conn: ConnId,
    pub kind: LogKind,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub at: Timestamp,
    pub conn: ConnId,
    pub db: String,
    pub sql: String,
    pub ms: u64,
    pub result: String,
}

/// Schema information per connection, filled lazily (when a tree node opens).
#[derive(Default)]
pub struct Cache {
    pub databases: HashMap<ConnId, Vec<String>>,
    pub schemas: HashMap<(ConnId, String), Vec<String>>,
    pub objects: HashMap<(ConnId, String, String), ObjectList>,
    pub tables: HashMap<(ConnId, ObjectPath), TableInfo>,
}

impl Cache {
    fn forget(&mut self, c: ConnId) {
        self.databases.remove(&c);
        self.schemas.retain(|k, _| k.0 != c);
        self.objects.retain(|k, _| k.0 != c);
        self.tables.retain(|k, _| k.0 != c);
    }
}

/// Log and history keep this many entries.
const KEEP: usize = 2000;

pub struct Session {
    pub conns: Vec<ConnConfig>,
    pub state: HashMap<ConnId, ConnState>,
    workers: HashMap<ConnId, Worker>,
    pub cache: Cache,
    pub requests: BTreeMap<u64, Request>,
    pub events: Vec<Event>,
    pub log: Vec<LogLine>,
    pub history: Vec<HistoryEntry>,
    /// Open transaction per connection (manual commit mode).
    pub open_tx: HashMap<ConnId, bool>,
    next_req: u64,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    /// An empty session. Saved connections are loaded from disk from M2 on.
    pub fn new() -> Self {
        Self {
            conns: Vec::new(),
            state: HashMap::new(),
            workers: HashMap::new(),
            cache: Cache::default(),
            requests: BTreeMap::new(),
            events: Vec::new(),
            log: Vec::new(),
            history: Vec::new(),
            open_tx: HashMap::new(),
            next_req: 1,
        }
    }

    pub fn conn(&self, id: ConnId) -> Option<&ConnConfig> {
        self.conns.iter().find(|c| c.id == id)
    }

    pub fn conn_state(&self, id: ConnId) -> &ConnState {
        self.state.get(&id).unwrap_or(&ConnState::Closed)
    }

    pub fn is_open(&self, id: ConnId) -> bool {
        matches!(self.conn_state(id), ConnState::Open(_))
    }

    pub fn server(&self, id: ConnId) -> Option<&ServerInfo> {
        match self.conn_state(id) {
            ConnState::Open(info) => Some(info),
            _ => None,
        }
    }

    pub fn table(&self, conn: ConnId, path: &ObjectPath) -> Option<&TableInfo> {
        self.cache.tables.get(&(conn, path.clone()))
    }

    pub fn request(&self, id: u64) -> Option<&Request> {
        self.requests.get(&id)
    }

    pub fn pending(&self) -> usize {
        self.requests.values().filter(|r| r.state == ReqState::Pending).count()
    }

    pub(crate) fn log(&mut self, conn: ConnId, kind: LogKind, text: impl Into<String>) {
        self.log.push(LogLine {
            at: Timestamp::now(),
            conn,
            kind,
            text: text.into(),
        });
        if self.log.len() > KEEP {
            self.log.drain(..self.log.len() - KEEP);
        }
    }

    pub(crate) fn open(&mut self, id: ConnId) -> Result<()> {
        let Some(cfg) = self.conn(id).cloned() else {
            return err(dbcraft_i18n::trf("Unknown connection {id}", &[("id", &id.to_string())]));
        };
        if matches!(self.conn_state(id), ConnState::Open(_) | ConnState::Connecting) {
            return Ok(());
        }
        self.log(
            id,
            LogKind::Info,
            format!("Connecting to {}:{} as {}", cfg.host, cfg.port, cfg.user),
        );
        self.state.insert(id, ConnState::Connecting);
        // Passwords come from the keychain or vault in M2.
        self.workers.insert(id, Worker::start(cfg, None));
        Ok(())
    }

    pub(crate) fn close(&mut self, id: ConnId) {
        // Dropping the worker closes its channel; the thread ends after its current job.
        if self.workers.remove(&id).is_some() {
            self.log(id, LogKind::Info, "Disconnected");
            self.events.push(Event::Disconnected(id));
        }
        self.state.insert(id, ConnState::Closed);
        self.cache.forget(id);
        self.open_tx.remove(&id);
        for r in self
            .requests
            .values_mut()
            .filter(|r| r.conn == id && r.state == ReqState::Pending)
        {
            r.state = ReqState::Failed(dbcraft_i18n::tr("Disconnected").into());
        }
    }

    /// Queue a job on an open (or opening) connection and return the request id.
    pub(crate) fn submit(&mut self, conn: ConnId, kind: ReqKind, job: Job) -> Result<u64> {
        if matches!(self.conn_state(conn), ConnState::Closed | ConnState::Failed(_)) {
            self.open(conn)?;
        }
        let cancel = match &job {
            Job::Execute { cancel, .. } => Some(cancel.clone()),
            _ => None,
        };
        let id = self.next_req;
        self.next_req += 1;
        let sent = self.workers.get(&conn).is_some_and(|w| w.send(id, job));
        let state = if sent {
            ReqState::Pending
        } else {
            ReqState::Failed(dbcraft_i18n::tr("The connection is not available").into())
        };
        self.requests.insert(
            id,
            Request {
                id,
                conn,
                kind,
                state,
                started: Instant::now(),
                cancel,
            },
        );
        // Keep the request table bounded: forget the oldest finished ones.
        while self.requests.len() > 500 {
            let Some(old) = self
                .requests
                .iter()
                .find(|(_, r)| r.state != ReqState::Pending)
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.requests.remove(&old);
        }
        Ok(id)
    }

    pub(crate) fn cancel(&mut self, req: u64) -> bool {
        match self.requests.get(&req) {
            Some(r) if r.state == ReqState::Pending => {
                if let Some(c) = &r.cancel {
                    c.cancel();
                }
                true
            }
            _ => false,
        }
    }

    /// Collect answers from the workers. Returns whether anything is still running.
    pub fn tick(&mut self) -> bool {
        let ids: Vec<ConnId> = self.workers.keys().copied().collect();
        for id in ids {
            let Some(w) = self.workers.get(&id) else { continue };
            let (answers, alive) = w.drain();
            for (req, a) in answers {
                self.answer(id, req, a);
            }
            if !alive {
                self.workers.remove(&id);
                if matches!(self.conn_state(id), ConnState::Open(_) | ConnState::Connecting) {
                    let msg = dbcraft_i18n::tr("Connection lost").to_string();
                    self.log(id, LogKind::Error, msg.clone());
                    self.state.insert(id, ConnState::Failed(msg.clone()));
                    self.events.push(Event::ConnectFailed(id, msg));
                }
                for r in self
                    .requests
                    .values_mut()
                    .filter(|r| r.conn == id && r.state == ReqState::Pending)
                {
                    r.state = ReqState::Failed(dbcraft_i18n::tr("Connection lost").into());
                }
            }
        }
        self.pending() > 0 || self.state.values().any(|s| *s == ConnState::Connecting)
    }

    fn answer(&mut self, conn: ConnId, req: u64, a: Answer) {
        let reply = match a {
            Answer::Connected(info) => {
                self.log(
                    conn,
                    LogKind::Info,
                    format!(
                        "Connected: {}{}{}",
                        info.version,
                        info.tls.as_deref().map(|t| format!(", {t}")).unwrap_or_default(),
                        if info.demo { " (demo database)" } else { "" }
                    ),
                );
                self.state.insert(conn, ConnState::Open(info));
                self.events.push(Event::Connected(conn));
                return;
            }
            Answer::ConnectFailed(e) => {
                self.log(conn, LogKind::Error, e.message.clone());
                self.state.insert(conn, ConnState::Failed(e.message.clone()));
                self.events.push(Event::ConnectFailed(conn, e.message));
                self.workers.remove(&conn);
                return;
            }
            Answer::Databases(v) => Reply::Databases(v),
            Answer::Schemas(v) => Reply::Schemas(v),
            Answer::Objects(v) => Reply::Objects(v),
            Answer::Table(v) => Reply::Table(v),
            Answer::Ddl(v) => Reply::Ddl(v),
            Answer::Statements(v) => Reply::Statements(v),
            Answer::Failed(e) => {
                self.log(conn, LogKind::Error, e.message.clone());
                self.finish(req, ReqState::Failed(e.message));
                return;
            }
        };
        let kind = self.requests.get(&req).map(|r| r.kind.clone());
        match (&reply, &kind) {
            (Reply::Databases(v), _) => {
                self.cache.databases.insert(conn, v.clone());
            }
            (Reply::Schemas(v), Some(ReqKind::Schemas(db))) => {
                self.cache.schemas.insert((conn, db.clone()), v.clone());
            }
            (Reply::Objects(v), Some(ReqKind::Objects(db, s))) => {
                self.cache.objects.insert((conn, db.clone(), s.clone()), v.clone());
            }
            (Reply::Table(t), _) => {
                self.cache.tables.insert((conn, t.path.clone()), t.clone());
            }
            (Reply::Statements(list), Some(ReqKind::Execute { db, purpose })) => {
                for s in list {
                    if let Err(e) = &s.outcome {
                        self.log(conn, LogKind::Error, e.message.clone());
                    }
                    if *purpose == Purpose::Query {
                        self.history.push(HistoryEntry {
                            at: Timestamp::now(),
                            conn,
                            db: db.clone(),
                            sql: s.sql.clone(),
                            ms: s.ms,
                            result: summary(&s.outcome),
                        });
                    }
                }
                if self.history.len() > KEEP {
                    self.history.drain(..self.history.len() - KEEP);
                }
            }
            _ => {}
        }
        self.finish(req, ReqState::Done(reply));
    }

    fn finish(&mut self, req: u64, state: ReqState) {
        if let Some(r) = self.requests.get_mut(&req) {
            r.state = state;
            self.events.push(Event::RequestDone(req));
        }
    }

    /// Tick until the request is finished (CLI, tests, scenes). The GUI never calls this.
    pub fn wait(&mut self, req: u64, timeout: Duration) -> Result<&ReqState> {
        let start = Instant::now();
        loop {
            self.tick();
            match self.requests.get(&req).map(|r| &r.state) {
                None => return err(dbcraft_i18n::tr("Unknown request")),
                Some(ReqState::Pending) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(2)),
                Some(ReqState::Pending) => return err(dbcraft_i18n::tr("Timed out")),
                Some(_) => break,
            }
        }
        match self.requests.get(&req) {
            Some(r) => Ok(&r.state),
            None => err(dbcraft_i18n::tr("Unknown request")),
        }
    }

    /// Tick until no connection is connecting and no request is pending.
    pub fn settle(&mut self, timeout: Duration) {
        let start = Instant::now();
        while self.tick() && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Run a command (the only way to change state).
    pub fn execute(&mut self, id: &str, params: &serde_json::Value) -> Result<serde_json::Value> {
        let Some(spec) = cmd::find(id) else {
            return err(dbcraft_i18n::trf("Unknown command: {id}", &[("id", id)]));
        };
        (spec.enabled)(self, params).map_err(EngineError)?;
        (spec.run)(self, params)
    }
}

/// One-line result text for history and messages.
pub fn summary(o: &std::result::Result<Outcome, dbcraft_driver::DriverError>) -> String {
    match o {
        Ok(Outcome::Rows(r)) => {
            let n = r.rows.len();
            if r.truncated {
                format!("{n} rows (limited)")
            } else {
                format!("{n} rows")
            }
        }
        Ok(Outcome::Affected { rows }) => format!("{rows} rows affected"),
        Ok(Outcome::Ok) => "OK".into(),
        Err(e) => format!("Error: {}", e.message),
    }
}
