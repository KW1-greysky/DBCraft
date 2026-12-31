//! Session state and command registry shared by the GUI, the CLI and (from M8) MCP.
//!
//! Everything that touches a database goes through a [`worker`] thread per connection and
//! comes back as a request result in [`Session::tick`]. Commands (`cmd.rs`) are the only way
//! to change the state, so every client can do the same things.

pub mod agent;
pub mod blob;
pub mod cmd;
pub mod csvimport;
pub mod datasync;
pub mod demo;
pub mod diagram_cache;
pub mod dump;
pub mod export;
pub mod jobs;
pub mod known_hosts;
pub mod local_key;
mod passwords;
mod private_data;
pub mod sqlfile;
pub mod store;
pub mod textfile;
mod update;
pub mod vault;
mod worker;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_blob;
#[cfg(test)]
mod tests_compare;
#[cfg(test)]
mod tests_datasync;
#[cfg(test)]
mod tests_diagram;
#[cfg(test)]
mod tests_dump;
#[cfg(test)]
mod tests_import;
#[cfg(test)]
mod tests_jobs;
#[cfg(test)]
mod tests_sqlfile;
#[cfg(test)]
mod tests_sqlite;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::{Duration, Instant};

use dbcraft_core::{ConnConfig, ConnId, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo};
use dbcraft_driver::{CancelToken, DriverError, SshAccess, SshProblem};
use jiff::Timestamp;
use zeroize::Zeroizing;

pub use cmd::{COMMANDS, CommandInfo, CommandSpec, find, problem_text};
pub use dbcraft_update::DOWNLOAD_PAGE;
pub use dbcraft_update::install as selfupdate;
pub use update::{InstallStatus, UpdatePrefs, UpdateStatus, Updater};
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
    Diagram,
    /// The tables of the ER diagram; `server` tells which server and login were asked.
    DiagramView {
        server: Option<String>,
        db: String,
        schema: String,
    },
    Ddl(ObjectPath),
    /// SQL from the user, a data page or applied changes.
    Execute {
        db: String,
        purpose: Purpose,
    },
    /// "Test connection" with settings that are not saved yet.
    Test,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Query,
    Page,
    Apply,
    /// Structure changes (designer, tree): afterwards the cached schema of the connection is
    /// stale and loaded again.
    Ddl,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Databases(Vec<String>),
    Schemas(Vec<String>),
    Objects(ObjectList),
    Table(TableInfo),
    Diagram(std::sync::Arc<dbcraft_core::Diagram>),
    DiagramView(std::sync::Arc<dbcraft_core::DiagramData>),
    Ddl(String),
    Statements(Vec<StmtResult>),
    Tested(ServerInfo),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReqState {
    Pending,
    Done(Reply),
    Failed(String),
}

/// A server connection of its own for one query tab; 0 = the main connection (tree, data
/// pages, schema).
pub type SessionId = u32;

pub struct Request {
    pub id: u64,
    pub conn: ConnId,
    pub session: SessionId,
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
    /// A job (export, import, dump, SQL file) ended: see `Session::jobs`.
    JobDone(jobs::JobId),
    /// No saved password: ask the user, then `conn.connect` with `password`.
    NeedPassword(ConnId),
    /// The password is in the vault, which is locked: ask for the master password.
    VaultLocked(ConnId),
    /// Something the user should know (e.g. the keychain is missing).
    Notice(String),
    /// The SSH server's key is unknown (`expected: None`) or changed: show the fingerprint,
    /// then `ssh.trust` and connect again. `conn` 0 = a connection test.
    SshHostKey {
        conn: ConnId,
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
        expected: Option<String>,
    },
    /// SSH password (or key passphrase) missing or wrong: ask, then `conn.connect` with
    /// `sshSecret`.
    NeedSshSecret {
        conn: ConnId,
        passphrase: bool,
        wrong: bool,
    },
    /// A newer release was found: see `Session::update`.
    UpdateAvailable,
    /// The new version is downloaded and checked; restarting installs it.
    UpdateReady,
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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

    /// After DDL in `db`: its schemas, objects and tables load again, and the database list
    /// (a database may be new or gone). An empty `db` (CREATE/DROP DATABASE) forgets the list.
    fn forget_db(&mut self, c: ConnId, db: &str) {
        self.databases.remove(&c);
        if db.is_empty() {
            return;
        }
        self.schemas.retain(|k, _| !(k.0 == c && k.1 == db));
        self.objects.retain(|k, _| !(k.0 == c && k.1 == db));
        self.tables.retain(|k, _| !(k.0 == c && k.1.db == db));
    }
}

/// How a session on a config folder starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    Normal,
    Unconfirmed,
    Agent,
}

/// Log and history keep this many entries.
const KEEP: usize = 2000;

pub struct Session {
    pub conns: Vec<ConnConfig>,
    pub state: HashMap<ConnId, ConnState>,
    workers: HashMap<ConnId, Worker>,
    pub cache: Cache,
    /// Last state of the ER diagrams.
    pub(crate) diagrams: diagram_cache::DiagramCache,
    /// The key for what is kept encrypted on disk.
    pub(crate) local_key: local_key::LocalKey,
    /// Counts the structure changes made from here, per connection and database.
    schema_changes: HashMap<(ConnId, String), u64>,
    pub requests: BTreeMap<u64, Request>,
    pub events: Vec<Event>,
    pub log: Vec<LogLine>,
    pub history: Vec<HistoryEntry>,
    /// Open transaction per connection and session (manual commit mode).
    pub open_tx: HashMap<(ConnId, SessionId), bool>,
    /// Query sessions with their own server connection, started on first use.
    sides: HashMap<(ConnId, SessionId), Worker>,
    next_session: SessionId,
    /// Where connections and settings are saved; `None` = nothing is written (demo, tests).
    pub store: Option<store::Store>,
    /// `connections.json` could not be read: shown to the user, and nothing is saved over it.
    pub load_error: Option<String>,
    pub settings: store::Settings,
    pub vault: Option<vault::Vault>,
    /// Passwords typed in this session (also when they are not saved).
    session_passwords: HashMap<ConnId, Zeroizing<String>>,
    /// SSH passwords or key passphrases typed in this session.
    ssh_secrets: HashMap<ConnId, Zeroizing<String>>,
    /// Trusted SSH server keys (`known_hosts` in the config folder).
    pub known_hosts: known_hosts::KnownHosts,
    /// Host keys SSH servers presented and that are not trusted yet, by `host:port`:
    /// `ssh.trust` accepts only one of these.
    ssh_seen: HashMap<String, (String, String)>,
    /// Running "test connection" workers by request.
    testers: HashMap<u64, Worker>,
    /// Saved queries (queries.json).
    pub saved: Vec<store::SavedQuery>,
    /// Export, import, dump and SQL file jobs (job panel).
    pub jobs: jobs::Jobs,
    /// Results of data comparisons and synchronisations, by job.
    pub(crate) data_compares: std::collections::BTreeMap<jobs::JobId, datasync::CompareSlot>,
    pub(crate) data_syncs: std::collections::BTreeMap<jobs::JobId, datasync::SyncSlot>,
    /// Looking for and installing new releases.
    pub update: Updater,
    /// History changed since it was last written; written at most once a second.
    history_dirty: bool,
    history_failed: bool,
    /// Encrypted files that exist but could not be read: never written over.
    pub(crate) private_blocked: std::collections::HashSet<&'static str>,
    /// Plain files of an older version that were read and may go once encrypted.
    pub(crate) private_taken: std::collections::HashSet<&'static str>,
    /// Nothing of history and saved queries is written until [`Session::release_private_data`].
    pub(crate) private_hold: bool,
    history_saved: Instant,
    next_req: u64,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.flush_history(true);
    }
}

/// Does a statement carry a password or key as text (`IDENTIFIED BY 'x'`, `password = 'x'`)? Such
/// statements are not written to the history. Deliberately generous.
fn holds_password(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    ["IDENTIFIED", "PASSWORD", "PASSWD", "SECRET"]
        .iter()
        .any(|w| upper.contains(w))
        && (sql.contains(['\'', '"']) || upper.contains("0X"))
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
            sides: HashMap::new(),
            next_session: 1,
            store: None,
            load_error: None,
            settings: store::Settings::default(),
            vault: None,
            session_passwords: HashMap::new(),
            ssh_secrets: HashMap::new(),
            known_hosts: known_hosts::KnownHosts::default(),
            ssh_seen: HashMap::new(),
            testers: HashMap::new(),
            saved: Vec::new(),
            jobs: jobs::Jobs::default(),
            data_compares: Default::default(),
            data_syncs: Default::default(),
            update: Updater::default(),
            diagrams: Default::default(),
            local_key: Default::default(),
            schema_changes: HashMap::new(),
            history_dirty: false,
            history_failed: false,
            private_blocked: Default::default(),
            private_taken: Default::default(),
            private_hold: false,
            history_saved: Instant::now(),
            next_req: 1,
        }
    }

    /// The user's session: saved connections, settings and vault from the config folder.
    pub fn load() -> Self {
        Self::load_user(Opening::Normal)
    }

    /// [`Session::load`] right after an update: the files of the previous version stay as they
    /// are until [`Session::release_private_data`].
    pub fn load_unconfirmed() -> Self {
        Self::load_user(Opening::Unconfirmed)
    }

    /// The user's connections for an agent: history and saved queries are not touched, and the
    /// key for them is never asked for.
    pub(crate) fn load_for_agent() -> Self {
        Self::load_user(Opening::Agent)
    }

    fn load_user(opening: Opening) -> Self {
        let mut s = Self::new();
        let Some(dir) = store::config_dir() else {
            s.load_error = Some(dbcraft_i18n::tr("No config folder found (HOME/APPDATA is not set)").into());
            return s;
        };
        Self::load_with(store::Store::new(dir), local_key::KeySource::System, opening)
    }

    /// A session on a given config folder (tests, portable use).
    pub fn load_from(st: store::Store) -> Self {
        Self::load_with(st, local_key::KeySource::Off, Opening::Normal)
    }

    pub(crate) fn load_with(st: store::Store, key: local_key::KeySource, opening: Opening) -> Self {
        let mut s = Self::new();
        s.local_key.source = key;
        match st.load_connections() {
            Ok(c) => s.conns = c,
            Err(e) => s.load_error = Some(e),
        }
        s.settings = st.load_settings();
        s.update.prefs = st.load_update_prefs();
        s.vault = vault::Vault::load(&st.vault_path()).ok();
        s.known_hosts = known_hosts::KnownHosts::load(&st.dir().join("known_hosts"));
        s.store = Some(st);
        s.private_hold = opening == Opening::Unconfirmed;
        if opening == Opening::Agent {
            s.private_blocked.extend(["history", "queries"]);
            return s;
        }
        s.saved = s.read_private();
        if s.settings.keep_history {
            s.history = s.read_private();
        } else {
            // Another window may have written it again after it was turned off.
            s.delete_history_files();
        }
        s
    }

    /// Write the connections (no-op without a store; refused when the file was damaged).
    pub(crate) fn persist(&mut self) -> Result<()> {
        let Some(st) = &self.store else { return Ok(()) };
        if let Some(e) = &self.load_error {
            return err(dbcraft_i18n::trf(
                "Not saved: the connection file could not be read ({error}). Fix or move it first.",
                &[("error", e)],
            ));
        }
        st.save_connections(&self.conns).map_err(|e| EngineError(e.to_string()))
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
        let target = if cfg.kind == dbcraft_core::DbKind::Sqlite {
            format!("Opening {}", cfg.file)
        } else {
            format!("Connecting to {}:{} as {}", cfg.host, cfg.port, cfg.user)
        };
        self.log(id, LogKind::Info, target);
        let secrets = self.secret(&cfg).and_then(|s| self.ssh_access(&cfg).map(|a| (s, a)));
        let (secret, ssh) = match secrets {
            Ok(s) => s,
            Err(e) => {
                self.events.push(e);
                return Ok(());
            }
        };
        if let Some(sc) = &cfg.ssh {
            self.log(
                id,
                LogKind::Info,
                format!("SSH tunnel via {}@{}:{}", sc.user.trim(), sc.host.trim(), sc.port),
            );
        }
        self.state.insert(id, ConnState::Connecting);
        self.workers.insert(id, Worker::start(cfg, secret, ssh));
        Ok(())
    }

    /// What the SSH tunnel needs: trusted host key and the password or key passphrase typed in
    /// this session or saved. A missing password is not asked for here: the tunnel checks the
    /// host key first and then reports [`Event::NeedSshSecret`].
    fn ssh_access(&mut self, cfg: &ConnConfig) -> std::result::Result<SshAccess, Event> {
        let Some(sc) = &cfg.ssh else {
            return Ok(SshAccess::default());
        };
        if cfg.demo.is_some() {
            return Ok(SshAccess::default());
        }
        let known = self.known_hosts.fingerprint(&sc.host, sc.port).map(str::to_string);
        let secret = match self.ssh_secrets.get(&cfg.id) {
            Some(s) => Some(s.to_string()),
            None => match passwords::ssh_account(sc) {
                Some(account) => match self.saved_password(&account) {
                    Ok(p) => p,
                    Err(()) => return Err(Event::VaultLocked(cfg.id)),
                },
                None => None,
            },
        };
        Ok(SshAccess { secret, known })
    }

    /// Remember an SSH password or key passphrase for this session.
    pub(crate) fn remember_ssh_secret(&mut self, id: ConnId, secret: &str) {
        self.ssh_secrets.insert(id, Zeroizing::new(secret.to_string()));
    }

    pub(crate) fn ssh_secret_forget(&mut self, id: ConnId) {
        self.ssh_secrets.remove(&id);
    }

    /// Trust an SSH server key. If the server showed a key in this session, only that one is
    /// accepted; otherwise (CLI: connect and trust are two processes) the given `SHA256:…`
    /// fingerprint is taken as checked by the caller. `replace` is needed when another key is
    /// trusted for that server (the key changed).
    pub(crate) fn trust_host_key(&mut self, host: &str, port: u16, fingerprint: &str, replace: bool) -> Result<()> {
        let k = format!("{}:{port}", host.trim().to_ascii_lowercase());
        let fingerprint = fingerprint.trim();
        let (key_type, seen) = match self.ssh_seen.get(&k).cloned() {
            Some(s) => s,
            None if fingerprint.starts_with("SHA256:") && fingerprint.len() > 20 && !fingerprint.contains(' ') => {
                ("ssh".to_string(), fingerprint.to_string())
            }
            None => {
                return err(dbcraft_i18n::tr(
                    "Give the fingerprint as SHA256:… (connect once to see it)",
                ));
            }
        };
        if seen != fingerprint {
            return err(dbcraft_i18n::trf(
                "The fingerprint does not match the key the server showed ({fingerprint})",
                &[("fingerprint", &seen)],
            ));
        }
        if let Some(old) = self.known_hosts.fingerprint(host, port)
            && old != seen
            && !replace
        {
            return err(dbcraft_i18n::tr(
                "Another key is trusted for this server; confirm the change with replace: true",
            ));
        }
        self.known_hosts
            .trust(host, port, &key_type, &seen)
            .map_err(|e| EngineError(e.to_string()))?;
        self.ssh_seen.remove(&k);
        Ok(())
    }

    /// A worker lost its connection and opened a new one (nothing was repeated).
    fn reconnected(&mut self, conn: ConnId, session: SessionId, info: &ServerInfo, tx_lost: bool) {
        let name = self.conn(conn).map(|c| c.name.clone()).unwrap_or_default();
        let which = if session == 0 {
            String::new()
        } else {
            format!(" (query session {session})")
        };
        self.log(
            conn,
            LogKind::Info,
            format!("Connection lost and opened again{which}: {}", info.version),
        );
        let msg = if tx_lost {
            self.open_tx.insert((conn, session), false);
            dbcraft_i18n::trf(
                "{name}: the connection was lost; the open transaction was rolled back by the server. Connected again; session settings (SET, temporary tables, variables) start fresh.",
                &[("name", &name)],
            )
        } else {
            dbcraft_i18n::trf(
                "{name}: the connection was lost and has been opened again. Session settings (SET, temporary tables, variables) start fresh.",
                &[("name", &name)],
            )
        };
        self.events.push(Event::Notice(msg));
    }

    /// The transaction of a session ended on its own. A later job may already have begun the
    /// next one, then nothing changes.
    fn tx_ended(&mut self, conn: ConnId, session: SessionId, after: u64) {
        let later = self
            .requests
            .values()
            .any(|r| r.conn == conn && r.session == session && r.id > after && r.state == ReqState::Pending);
        if !later {
            self.open_tx.insert((conn, session), false);
        }
    }

    /// Close and open again (manual "Reconnect"). Refused while a transaction is open: it would
    /// be rolled back without asking.
    pub(crate) fn reconnect(&mut self, id: ConnId) -> Result<()> {
        if !self.open_transactions(id).is_empty() {
            return err(dbcraft_i18n::tr(
                "A transaction is open on this connection; commit or roll it back first",
            ));
        }
        self.close(id);
        self.open(id)
    }

    /// A connection failed on the SSH side with something the user can resolve: ask.
    fn ssh_problem(&mut self, conn: ConnId, e: &DriverError) {
        match e.ssh.as_deref() {
            Some(SshProblem::HostKeyUnknown {
                host,
                port,
                key_type,
                fingerprint,
            }) => {
                self.ssh_seen.insert(
                    format!("{}:{port}", host.to_ascii_lowercase()),
                    (key_type.clone(), fingerprint.clone()),
                );
                self.events.push(Event::SshHostKey {
                    conn,
                    host: host.clone(),
                    port: *port,
                    key_type: key_type.clone(),
                    fingerprint: fingerprint.clone(),
                    expected: None,
                });
            }
            Some(SshProblem::HostKeyChanged {
                host,
                port,
                key_type,
                expected,
                got,
            }) => {
                self.ssh_seen.insert(
                    format!("{}:{port}", host.to_ascii_lowercase()),
                    (key_type.clone(), got.clone()),
                );
                self.events.push(Event::SshHostKey {
                    conn,
                    host: host.clone(),
                    port: *port,
                    key_type: key_type.clone(),
                    fingerprint: got.clone(),
                    expected: Some(expected.clone()),
                });
            }
            Some(SshProblem::SecretNeeded { wrong }) if conn != 0 => {
                if *wrong {
                    self.ssh_secrets.remove(&conn);
                }
                let passphrase = self
                    .conn(conn)
                    .and_then(|c| c.ssh.as_ref())
                    .is_some_and(|s| s.auth == dbcraft_core::SshAuth::Key);
                self.events.push(Event::NeedSshSecret {
                    conn,
                    passphrase,
                    wrong: *wrong,
                });
            }
            _ => {}
        }
    }

    /// Password for a connection: none for demo connections, else the one typed in this
    /// session or the saved one. `Err` = the event that asks the user.
    fn secret(&mut self, cfg: &ConnConfig) -> std::result::Result<Option<String>, Event> {
        if cfg.demo.is_some() || cfg.kind == dbcraft_core::DbKind::Sqlite {
            return Ok(None);
        }
        if let Some(p) = self.session_passwords.get(&cfg.id) {
            return Ok(Some(p.to_string()));
        }
        match self.saved_password(&passwords::account(cfg)) {
            Ok(Some(p)) => Ok(Some(p)),
            Ok(None) => Err(Event::NeedPassword(cfg.id)),
            Err(()) => Err(Event::VaultLocked(cfg.id)),
        }
    }

    /// A new query session id for `conn` (its connection opens on first use).
    pub(crate) fn new_session(&mut self) -> SessionId {
        let id = self.next_session;
        self.next_session += 1;
        id
    }

    /// Close a query session; the server rolls back what was not committed.
    pub(crate) fn close_session(&mut self, conn: ConnId, session: SessionId) {
        if session == 0 {
            return;
        }
        if self.sides.remove(&(conn, session)).is_some() {
            self.log(conn, LogKind::Info, format!("Query session {session} closed"));
        }
        self.open_tx.remove(&(conn, session));
        for r in self
            .requests
            .values_mut()
            .filter(|r| r.conn == conn && r.session == session && r.state == ReqState::Pending)
        {
            r.state = ReqState::Failed(dbcraft_i18n::tr("Disconnected").into());
        }
    }

    /// Sessions of a connection with an open transaction (to ask before closing).
    pub fn open_transactions(&self, conn: ConnId) -> Vec<SessionId> {
        self.open_tx
            .iter()
            .filter(|((c, _), open)| *c == conn && **open)
            .map(|((_, s), _)| *s)
            .collect()
    }

    /// Remember a password for this session (used by the next connect).
    pub(crate) fn remember_password(&mut self, id: ConnId, password: &str) {
        self.session_passwords.insert(id, Zeroizing::new(password.to_string()));
    }

    pub(crate) fn session_password_forget(&mut self, id: ConnId) {
        self.session_passwords.remove(&id);
    }

    /// Start a test connection with unsaved settings; the answer is a request result.
    /// `ssh_secret` = typed SSH password or passphrase, else the saved one.
    pub(crate) fn test_connection(
        &mut self,
        cfg: ConnConfig,
        secret: Option<String>,
        ssh_secret: Option<String>,
    ) -> u64 {
        let id = self.next_req;
        self.next_req += 1;
        let ssh = match &cfg.ssh {
            Some(sc) => SshAccess {
                secret: ssh_secret
                    .or_else(|| passwords::ssh_account(sc).and_then(|a| self.saved_password(&a).ok().flatten())),
                known: self.known_hosts.fingerprint(&sc.host, sc.port).map(str::to_string),
            },
            None => SshAccess::default(),
        };
        self.testers.insert(id, Worker::start(cfg, secret, ssh));
        self.requests.insert(
            id,
            Request {
                id,
                conn: 0,
                session: 0,
                kind: ReqKind::Test,
                state: ReqState::Pending,
                started: Instant::now(),
                cancel: None,
            },
        );
        id
    }

    /// Goes up with every structure change made from here in `db`.
    pub fn schema_changes(&self, conn: ConnId, db: &str) -> u64 {
        self.schema_changes.get(&(conn, db.to_string())).copied().unwrap_or(0)
    }

    pub(crate) fn close(&mut self, id: ConnId) {
        // Dropping the worker closes its channel; the thread ends after its current job.
        if self.workers.remove(&id).is_some() {
            self.log(id, LogKind::Info, "Disconnected");
            self.events.push(Event::Disconnected(id));
        }
        self.state.insert(id, ConnState::Closed);
        self.cache.forget(id);
        let sessions: Vec<SessionId> = self.sides.keys().filter(|(c, _)| *c == id).map(|(_, s)| *s).collect();
        for s in sessions {
            self.close_session(id, s);
        }
        self.open_tx.retain(|(c, _), _| *c != id);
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
        self.submit_to(conn, 0, kind, job)
    }

    /// Queue a job in a session: 0 = the main connection, else the query session's own
    /// connection (opened here on first use, with the same password).
    pub(crate) fn submit_to(&mut self, conn: ConnId, session: SessionId, kind: ReqKind, job: Job) -> Result<u64> {
        if matches!(self.conn_state(conn), ConnState::Closed | ConnState::Failed(_)) {
            self.open(conn)?;
        }
        let mut refused = None;
        if session != 0 && !self.sides.contains_key(&(conn, session)) {
            match self.conn(conn).cloned() {
                Some(cfg) => match self.secret(&cfg).and_then(|s| self.ssh_access(&cfg).map(|a| (s, a))) {
                    Ok((secret, ssh)) => {
                        self.log(conn, LogKind::Info, format!("Query session {session}: connecting"));
                        self.sides.insert((conn, session), Worker::start(cfg, secret, ssh));
                    }
                    // The main connection's open() already asked the user.
                    Err(_) => refused = Some(dbcraft_i18n::tr("A password is needed first").to_string()),
                },
                None => refused = Some(dbcraft_i18n::tr("Unknown connection").to_string()),
            }
        }
        let cancel = match &job {
            Job::Execute { cancel, .. } => Some(cancel.clone()),
            _ => None,
        };
        let id = self.next_req;
        self.next_req += 1;
        let worker = if session == 0 {
            self.workers.get(&conn)
        } else {
            self.sides.get(&(conn, session))
        };
        // Part of a transaction opened earlier (also COMMIT/ROLLBACK, also schema jobs of that
        // session): after a lost connection the worker refuses it instead of running it on a new
        // connection outside the transaction.
        let in_tx = self.open_tx.get(&(conn, session)).copied().unwrap_or(false);
        let sent = refused.is_none() && worker.is_some_and(|w| w.send(id, job, in_tx));
        let state = match (sent, refused) {
            (true, _) => ReqState::Pending,
            (false, Some(why)) => ReqState::Failed(why),
            (false, None) => ReqState::Failed(dbcraft_i18n::tr("The connection is not available").into()),
        };
        self.requests.insert(
            id,
            Request {
                id,
                conn,
                session,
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
    /// Write the history if it changed (at most once a second unless `now`).
    pub fn flush_history(&mut self, now: bool) {
        if !self.history_dirty || (!now && self.history_saved.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.history_dirty = false;
        self.history_saved = Instant::now();
        if !self.settings.keep_history {
            return;
        }
        let history = std::mem::take(&mut self.history);
        let written = self.write_private_list(&history);
        self.history = history;
        match written {
            Ok(()) => self.history_failed = false,
            // Once, not after every query.
            Err(e) if !self.history_failed => {
                self.history_failed = true;
                self.events.push(Event::Notice(dbcraft_i18n::trf(
                    "The query history could not be saved: {error}",
                    &[("error", &e.to_string())],
                )));
            }
            Err(_) => {}
        }
    }

    /// What a job needs to open a further connection (the source of a data comparison).
    pub(crate) fn job_login(&mut self, conn: ConnId) -> Result<datasync::Login> {
        let Some(cfg) = self.conn(conn).cloned() else {
            return err(dbcraft_i18n::tr("Unknown connection"));
        };
        match self.secret(&cfg).and_then(|s| self.ssh_access(&cfg).map(|a| (s, a))) {
            Ok((secret, ssh)) => Ok(datasync::Login {
                cfg,
                secret: secret.map(zeroize::Zeroizing::new),
                ssh,
            }),
            Err(e) => {
                self.events.push(e);
                err(dbcraft_i18n::tr("A password is needed first"))
            }
        }
    }

    /// The result of a finished data comparison.
    pub fn data_comparison(&self, job: jobs::JobId) -> Option<std::sync::Arc<datasync::Comparison>> {
        self.data_compares.get(&job)?.lock().ok()?.clone()
    }

    /// How far a synchronisation got.
    pub fn data_report(&self, job: jobs::JobId) -> Option<datasync::SyncReport> {
        Some(self.data_syncs.get(&job)?.lock().ok()?.clone())
    }

    /// Queue a job on its own server connection (same password and SSH access as the main
    /// connection). Refused when a password would have to be asked first.
    pub(crate) fn start_job(&mut self, conn: ConnId, job: jobs::NewJob) -> Result<jobs::JobId> {
        let Some(cfg) = self.conn(conn).cloned() else {
            return err(dbcraft_i18n::tr("Unknown connection"));
        };
        let (secret, ssh) = match self.secret(&cfg).and_then(|s| self.ssh_access(&cfg).map(|a| (s, a))) {
            Ok(v) => v,
            Err(e) => {
                // Ask the user like a connect does; the job can be started again afterwards.
                self.events.push(e);
                return err(dbcraft_i18n::tr("A password is needed first"));
            }
        };
        self.log(conn, LogKind::Info, format!("Job queued: {} ({})", job.label, job.path));
        let id = self.jobs.add(&cfg, secret, ssh, job);
        self.tick_jobs();
        Ok(id)
    }

    fn tick_jobs(&mut self) {
        for id in self.jobs.tick() {
            if let Some(j) = self.jobs.get(id).cloned() {
                let (kind, text) = match &j.state {
                    // Done, but some statements or rows failed (logged, the job went on).
                    jobs::JobState::Done if j.progress.errors > 0 => (
                        LogKind::Error,
                        format!("Job done with errors: {} — {}", j.label, j.summary),
                    ),
                    jobs::JobState::Done => (LogKind::Info, format!("Job done: {} — {}", j.label, j.summary)),
                    jobs::JobState::Failed(e) => (LogKind::Error, format!("Job failed: {} — {e}", j.label)),
                    _ => (LogKind::Info, format!("Job cancelled: {}", j.label)),
                };
                self.log(j.conn, kind, text);
            }
            self.events.push(Event::JobDone(id));
        }
    }

    pub fn tick(&mut self) -> bool {
        self.flush_history(false);
        self.tick_jobs();
        self.poll_update();
        self.poll_download();
        let tests: Vec<u64> = self.testers.keys().copied().collect();
        for req in tests {
            let Some(w) = self.testers.get(&req) else { continue };
            let (answers, alive) = w.drain();
            let mut result = None;
            for (_, a) in answers {
                match a {
                    Answer::Connected(info) => result = Some(ReqState::Done(Reply::Tested(info))),
                    Answer::ConnectFailed(e) => {
                        self.ssh_problem(0, &e);
                        result = Some(ReqState::Failed(e.message));
                    }
                    _ => {}
                }
            }
            if result.is_none() && !alive {
                result = Some(ReqState::Failed(dbcraft_i18n::tr("Connection lost").into()));
            }
            if let Some(r) = result {
                // Dropping the worker closes the test connection.
                self.testers.remove(&req);
                self.finish(req, r);
            }
        }
        let sides: Vec<(ConnId, SessionId)> = self.sides.keys().copied().collect();
        for key in sides {
            let Some(w) = self.sides.get(&key) else { continue };
            let (answers, alive) = w.drain();
            let mut failed = None;
            for (req, a) in answers {
                match a {
                    // The session's own connection: its state does not change the tree's.
                    Answer::Connected(info) => self.log(
                        key.0,
                        LogKind::Info,
                        format!("Query session {}: connected ({})", key.1, info.version),
                    ),
                    Answer::ConnectFailed(e) => failed = Some(e.message),
                    Answer::Reconnected { info, tx_lost } => self.reconnected(key.0, key.1, &info, tx_lost),
                    Answer::TxEnded { after } => self.tx_ended(key.0, key.1, after),
                    other => self.answer(key.0, req, other),
                }
            }
            if failed.is_some() || !alive {
                let why = failed.unwrap_or_else(|| dbcraft_i18n::tr("Connection lost").into());
                self.log(key.0, LogKind::Error, why.clone());
                self.sides.remove(&key);
                self.open_tx.remove(&key);
                for r in self
                    .requests
                    .values_mut()
                    .filter(|r| r.conn == key.0 && r.session == key.1 && r.state == ReqState::Pending)
                {
                    r.state = ReqState::Failed(why.clone());
                }
            }
        }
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
                    .filter(|r| r.conn == id && r.session == 0 && r.state == ReqState::Pending)
                {
                    r.state = ReqState::Failed(dbcraft_i18n::tr("Connection lost").into());
                }
            }
        }
        self.pending() > 0
            || self.state.values().any(|s| *s == ConnState::Connecting)
            || !self.testers.is_empty()
            || self.jobs.busy()
            || self.update_running()
            || self.update_downloading()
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
                self.ssh_problem(conn, &e);
                self.state.insert(conn, ConnState::Failed(e.message.clone()));
                self.events.push(Event::ConnectFailed(conn, e.message));
                self.workers.remove(&conn);
                return;
            }
            Answer::Reconnected { info, tx_lost } => {
                self.reconnected(conn, 0, &info, tx_lost);
                self.state.insert(conn, ConnState::Open(info));
                return;
            }
            Answer::TxEnded { after } => {
                self.tx_ended(conn, 0, after);
                return;
            }
            Answer::Databases(v) => Reply::Databases(v),
            Answer::Schemas(v) => Reply::Schemas(v),
            Answer::Objects(v) => Reply::Objects(v),
            Answer::Table(v) => Reply::Table(v),
            Answer::Diagram(v) => Reply::Diagram(std::sync::Arc::new(v)),
            Answer::DiagramView(v) => Reply::DiagramView(std::sync::Arc::new(v)),
            Answer::Ddl(v) => Reply::Ddl(v),
            Answer::Statements(v) => Reply::Statements(v),
            Answer::Failed(e) => {
                self.log(conn, LogKind::Error, e.message.clone());
                self.finish(req, ReqState::Failed(e.message));
                return;
            }
        };
        let kind = self.requests.get(&req).map(|r| r.kind.clone());
        // DDL starts with the engine's own lock limit; callers see only their statements.
        let mut reply = reply;
        if let (
            Reply::Statements(list),
            Some(ReqKind::Execute {
                purpose: Purpose::Ddl, ..
            }),
        ) = (&mut reply, &kind)
            && list.first().is_some_and(|s| {
                s.outcome.is_ok()
                    && (s.sql == dbcraft_sql::ddl::LOCK_LIMIT_MYSQL || s.sql == dbcraft_sql::ddl::LOCK_LIMIT_MSSQL)
            })
        {
            list.remove(0);
            // …and on SQL Server ends with lifting it again (after success or an error).
            if list
                .last()
                .is_some_and(|s| s.outcome.is_ok() && s.sql == dbcraft_sql::ddl::LOCK_RESET_MSSQL)
            {
                list.pop();
            }
        }
        // The same for what surrounds the script of a structure comparison.
        if let (
            Reply::Statements(list),
            Some(ReqKind::Execute {
                purpose: Purpose::Ddl, ..
            }),
        ) = (&mut reply, &kind)
        {
            let ours = |s: &StmtResult| s.outcome.is_ok() && dbcraft_sql::ddl::is_guard(&s.sql);
            let start = list.iter().position(|s| !ours(s)).unwrap_or(list.len());
            list.drain(..start);
            while list.last().is_some_and(ours) {
                list.pop();
            }
        }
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
            (
                Reply::DiagramView(data),
                Some(ReqKind::DiagramView {
                    server: Some(server),
                    db,
                    schema,
                }),
            ) => {
                self.diagram_read(conn, server, db, schema, data.clone());
            }
            (Reply::Table(t), _) => {
                self.cache.tables.insert((conn, t.path.clone()), t.clone());
            }
            (Reply::Statements(list), Some(ReqKind::Execute { db, purpose })) => {
                for s in list {
                    if let Err(e) = &s.outcome {
                        self.log(conn, LogKind::Error, e.message.clone());
                    }
                    if *purpose == Purpose::Query && !holds_password(&s.sql) {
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
                if *purpose == Purpose::Query {
                    self.history_dirty = true;
                }
                // DDL is not transactional: even after an error, earlier statements took effect.
                if *purpose == Purpose::Ddl {
                    self.cache.forget_db(conn, db);
                    *self.schema_changes.entry((conn, db.clone())).or_default() += 1;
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
