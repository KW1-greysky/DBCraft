//! One thread per open connection. Jobs go in through a channel, replies come back through
//! another; `Session::tick` collects them, so the GUI never waits for a server.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use dbcraft_core::{
    ConnConfig, Diagram, DiagramData, Limits, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo, Value,
};
use dbcraft_driver::{CancelToken, Connection, DriverError, ErrorKind, SchemaChange, SshAccess};

pub(crate) enum Job {
    Databases,
    Schemas(String),
    Objects(String, String),
    Describe(ObjectPath),
    /// Database, schema (empty = all).
    /// Database, schema (empty = all), most tables to read.
    Diagram(String, String, usize),
    DiagramView(String, String),
    Ddl(ObjectPath),
    /// Statements run in order; the first error stops the rest and runs `on_error`
    /// (ROLLBACK for changes applied in one transaction).
    Execute {
        db: String,
        statements: Vec<(String, Vec<Value>)>,
        limits: Limits,
        cancel: CancelToken,
        on_error: Option<String>,
    },
    /// A schema change the driver performs as one step; `statements` are what it shows.
    Change {
        change: SchemaChange,
        statements: Vec<String>,
    },
}

/// A job and whether a transaction of its session was open when it was queued (set by the
/// engine for every job; COMMIT/ROLLBACK count as inside).
type Queued = (u64, Job, bool);

/// Result of one statement.
#[derive(Clone, Debug, PartialEq)]
pub struct StmtResult {
    pub sql: String,
    pub ms: u64,
    pub outcome: Result<Outcome, DriverError>,
}

pub(crate) enum Answer {
    Connected(ServerInfo),
    ConnectFailed(DriverError),
    Databases(Vec<String>),
    Schemas(Vec<String>),
    Objects(ObjectList),
    Table(TableInfo),
    Diagram(Diagram),
    DiagramView(DiagramData),
    Ddl(String),
    Statements(Vec<StmtResult>),
    Failed(DriverError),
    /// The session's transaction is over although the engine did not end it (request `after`
    /// was the job that did).
    TxEnded {
        after: u64,
    },
    /// The connection was lost and is open again (`tx_lost`: with an open transaction).
    Reconnected {
        info: ServerInfo,
        tx_lost: bool,
    },
}

pub(crate) struct Worker {
    jobs: Sender<Queued>,
    answers: Receiver<(u64, Answer)>,
}

impl Worker {
    /// Connect in a new thread; the first answer (request 0) says whether it worked.
    pub(crate) fn start(cfg: ConnConfig, secret: Option<String>, ssh: SshAccess) -> Self {
        let (jobs, job_rx) = mpsc::channel::<Queued>();
        let (answer_tx, answers) = mpsc::channel();
        let name = format!("db-{}", cfg.id);
        let spawned = thread::Builder::new()
            .name(name)
            .spawn(move || run(cfg, secret, ssh, job_rx, answer_tx.clone()));
        if let Err(e) = spawned {
            // Without a thread the receiver gets nothing; report the failure through a
            // channel of our own so tick() sees it like any other answer.
            let (tx, rx) = mpsc::channel();
            let _ = tx.send((
                0,
                Answer::ConnectFailed(DriverError::new(ErrorKind::Connect, e.to_string())),
            ));
            return Self { jobs, answers: rx };
        }
        Self { jobs, answers }
    }

    pub(crate) fn send(&self, req: u64, job: Job, in_tx: bool) -> bool {
        self.jobs.send((req, job, in_tx)).is_ok()
    }

    /// Answers received so far; `Err(())` once the thread is gone.
    pub(crate) fn drain(&self) -> (Vec<(u64, Answer)>, bool) {
        let mut out = Vec::new();
        loop {
            match self.answers.try_recv() {
                Ok(a) => out.push(a),
                Err(TryRecvError::Empty) => return (out, true),
                Err(TryRecvError::Disconnected) => return (out, false),
            }
        }
    }
}

/// Before a job after this much idle time the connection is checked with a ping: servers,
/// firewalls and NAT drop idle connections. A dead one is replaced before anything is sent.
pub(crate) const IDLE_CHECK: Duration = Duration::from_secs(60);

fn run(
    cfg: ConnConfig,
    secret: Option<String>,
    ssh: SshAccess,
    jobs: Receiver<Queued>,
    answers: Sender<(u64, Answer)>,
) {
    // The secrets stay in this thread to connect again after the connection was lost.
    let secret = Zeroizing::new(secret.unwrap_or_default());
    let has_secret = !secret.is_empty();
    let connect = || {
        let pw = if has_secret { Some(secret.as_str()) } else { None };
        dbcraft_driver::connect_with(&cfg, pw, &ssh)
    };
    serve(connect, IDLE_CHECK, &jobs, &answers);
}

/// The worker loop. Rules for a lost connection (KONZEPT 4.1): never run a statement twice.
/// - Found dead before a job (ping after idle time, or lost during the previous job): connect
///   again, then run the job, because nothing of it was sent yet. If the job belongs to a
///   transaction opened earlier, that transaction is gone: the job is not run.
/// - Lost during a job: the job's error says so; whether the server ran the statement is not
///   known. The next job connects again.
/// - Connecting again fails: the job fails, the worker ends (the engine shows "connection
///   lost"; the next action connects anew).
fn serve(
    mut connect: impl FnMut() -> dbcraft_driver::Result<Box<dyn Connection>>,
    idle_check: Duration,
    jobs: &Receiver<Queued>,
    answers: &Sender<(u64, Answer)>,
) {
    let mut conn = match connect() {
        Ok(c) => c,
        Err(e) => {
            let _ = answers.send((0, Answer::ConnectFailed(e)));
            return;
        }
    };
    if answers.send((0, Answer::Connected(conn.info().clone()))).is_err() {
        return;
    }
    let mut last = Instant::now();
    let mut broken = false;
    // A transaction was lost with a connection: every job still queued inside it is refused
    // until the engine has noticed (its next jobs come without `in_tx`).
    let mut tx_gone = false;
    // SQLite ended the transaction (a cancelled statement, a typed COMMIT): jobs queued inside
    // it must not run in autocommit.
    let mut tx_ended = false;
    // Ends when the session drops its sender (disconnect) or stops listening.
    while let Ok((req, job, in_tx)) = jobs.recv() {
        if !in_tx {
            tx_gone = false;
            tx_ended = false;
        }
        if !broken && last.elapsed() >= idle_check && conn.ping().is_err() {
            broken = true;
        }
        if broken {
            match connect() {
                Ok(c) => {
                    conn = c;
                    broken = false;
                    tx_gone = in_tx;
                    let info = conn.info().clone();
                    if answers.send((0, Answer::Reconnected { info, tx_lost: in_tx })).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = answers.send((req, Answer::Failed(e.clone())));
                    let _ = answers.send((0, Answer::ConnectFailed(e)));
                    return;
                }
            }
        }
        if tx_gone {
            let e = DriverError::new(
                ErrorKind::Connect,
                dbcraft_i18n::tr(
                    "The connection was lost and the open transaction with it (the server rolled it back). Nothing was run; DBCraft is connected again.",
                ),
            );
            if answers.send((req, Answer::Failed(e))).is_err() {
                return;
            }
            last = Instant::now();
            continue;
        }
        if tx_ended {
            let e = DriverError::new(
                ErrorKind::Query,
                dbcraft_i18n::tr(
                    "The transaction has already ended (a cancelled statement, or COMMIT/ROLLBACK). Nothing was run.",
                ),
            );
            if answers.send((req, Answer::Failed(e))).is_err() {
                return;
            }
            continue;
        }
        let was_open = in_tx || conn.in_transaction() == Some(true);
        let mut answer = handle(conn.as_mut(), job);
        let ended = was_open && conn.in_transaction() == Some(false);
        if lost_connection(&answer) && conn.ping().is_err() {
            broken = true;
            mark_lost(&mut answer);
        }
        last = Instant::now();
        if answers.send((req, answer)).is_err() {
            return;
        }
        if ended {
            tx_ended = true;
            if answers.send((0, Answer::TxEnded { after: req })).is_err() {
                return;
            }
        }
    }
}

/// An error that may mean the connection is gone (checked with a ping afterwards).
fn lost_connection(a: &Answer) -> bool {
    match a {
        Answer::Failed(e) => e.kind == ErrorKind::Connect,
        Answer::Statements(list) => list
            .iter()
            .any(|s| s.outcome.as_ref().is_err_and(|e| e.kind == ErrorKind::Connect)),
        _ => false,
    }
}

/// Say in the error that the connection was lost and what that means.
fn mark_lost(a: &mut Answer) {
    let note = dbcraft_i18n::tr(
        "Connection lost: whether the server ran the statement is unknown. DBCraft connects again for the next action and repeats nothing.",
    );
    let add = |e: &mut DriverError| {
        if e.kind == ErrorKind::Connect {
            e.message = format!("{} — {note}", e.message);
        }
    };
    match a {
        Answer::Failed(e) => add(e),
        Answer::Statements(list) => {
            for s in list {
                if let Err(e) = &mut s.outcome {
                    add(e);
                }
            }
        }
        _ => {}
    }
}

/// Above this a diagram is unreadable, and each table costs several catalog queries.
pub(crate) const DIAGRAM_TABLES: usize = 200;
/// A structure comparison must see every table: more than this and it refuses.
pub(crate) const COMPARE_TABLES: usize = 2000;

fn diagram(conn: &mut dyn Connection, db: &str, schema: &str, limit: usize) -> dbcraft_driver::Result<Diagram> {
    let schemas = if schema.is_empty() {
        conn.schemas(db)?
    } else {
        vec![schema.to_string()]
    };
    let mut out = Diagram::default();
    for schema in schemas {
        for (name, _) in conn.objects(db, &schema)?.tables {
            if out.tables.len() < limit {
                out.tables.push(conn.describe(&ObjectPath::new(db, &schema, &name))?);
            } else {
                out.omitted += 1;
            }
        }
    }
    Ok(out)
}

/// The same tables as [`diagram`], but only what the ER diagram draws, read in bulk.
fn diagram_view(conn: &mut dyn Connection, db: &str, schema: &str) -> dbcraft_driver::Result<DiagramData> {
    let schemas = if schema.is_empty() {
        conn.schemas(db)?
    } else {
        vec![schema.to_string()]
    };
    let mut out = DiagramData::default();
    for schema in schemas {
        let mut names: Vec<String> = conn
            .objects(db, &schema)?
            .tables
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let room = DIAGRAM_TABLES.saturating_sub(out.tables.len());
        out.omitted += names.len().saturating_sub(room);
        names.truncate(room);
        out.tables.extend(conn.diagram_tables(db, &schema, &names)?);
    }
    Ok(out)
}

fn handle(conn: &mut dyn Connection, job: Job) -> Answer {
    let r = match job {
        Job::Databases => conn.databases().map(Answer::Databases),
        Job::Schemas(db) => conn.schemas(&db).map(Answer::Schemas),
        Job::Objects(db, schema) => conn.objects(&db, &schema).map(Answer::Objects),
        Job::Describe(p) => conn.describe(&p).map(Answer::Table),
        Job::Diagram(db, schema, limit) => diagram(conn, &db, &schema, limit).map(Answer::Diagram),
        Job::DiagramView(db, schema) => diagram_view(conn, &db, &schema).map(Answer::DiagramView),
        Job::Ddl(p) => conn.ddl(&p).map(Answer::Ddl),
        Job::Change { change, statements } => {
            let t = Instant::now();
            let result = conn.change_schema(&change);
            let ms = t.elapsed().as_millis() as u64;
            // One guarded step: either all statements took effect or none.
            let out = match result {
                Ok(()) => statements
                    .into_iter()
                    .map(|sql| StmtResult {
                        sql,
                        ms,
                        outcome: Ok(Outcome::Ok),
                    })
                    .collect(),
                Err(e) => vec![StmtResult {
                    sql: statements.join(";\n"),
                    ms,
                    outcome: Err(e),
                }],
            };
            Ok(Answer::Statements(out))
        }
        Job::Execute {
            db,
            statements,
            limits,
            cancel,
            on_error,
        } => {
            let mut out = Vec::new();
            for (sql, params) in statements {
                let t = Instant::now();
                // A T-SQL batch can give several results: one entry each, same statement text.
                let outcomes = conn.execute_all(&db, &sql, &params, &limits, &cancel);
                let ms = t.elapsed().as_millis() as u64;
                let failed = outcomes.iter().any(Result::is_err);
                for outcome in outcomes {
                    out.push(StmtResult {
                        sql: sql.clone(),
                        ms,
                        outcome,
                    });
                }
                if failed {
                    if let Some(undo) = &on_error {
                        // Not cancellable: the transaction must end either way.
                        let t = Instant::now();
                        let outcome = conn.execute(&db, undo, &[], &limits, &CancelToken::new());
                        out.push(StmtResult {
                            sql: undo.clone(),
                            ms: t.elapsed().as_millis() as u64,
                            outcome,
                        });
                    }
                    break;
                }
            }
            Ok(Answer::Statements(out))
        }
    };
    r.unwrap_or_else(Answer::Failed)
}

#[cfg(test)]
mod tests {
    use dbcraft_core::{ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo};
    use dbcraft_driver::{Connection, DriverError, ErrorKind, Result};

    use super::*;

    /// Fails every UPDATE; everything else is fine.
    struct Failing(ServerInfo);

    impl Connection for Failing {
        fn info(&self) -> &ServerInfo {
            &self.0
        }
        fn databases(&mut self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn schemas(&mut self, _: &str) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn objects(&mut self, _: &str, _: &str) -> Result<ObjectList> {
            Ok(ObjectList::default())
        }
        fn describe(&mut self, p: &ObjectPath) -> Result<TableInfo> {
            Err(DriverError::new(ErrorKind::NotFound, p.qualified()))
        }
        fn ddl(&mut self, p: &ObjectPath) -> Result<String> {
            Err(DriverError::new(ErrorKind::NotFound, p.qualified()))
        }
        fn execute(&mut self, _: &str, sql: &str, _: &[Value], _: &Limits, _: &CancelToken) -> Result<Outcome> {
            if sql.starts_with("UPDATE") {
                Err(DriverError::new(ErrorKind::Query, "constraint violated"))
            } else {
                Ok(Outcome::Ok)
            }
        }
    }

    #[test]
    fn the_first_error_stops_and_rolls_back() {
        let mut c = Failing(ServerInfo {
            version: "test".into(),
            tls: None,
            tls_verified: false,
            demo: true,
        });
        let job = Job::Execute {
            db: "d".into(),
            statements: ["START TRANSACTION", "DELETE x", "UPDATE y", "DELETE z", "COMMIT"]
                .iter()
                .map(|s| (s.to_string(), Vec::new()))
                .collect(),
            limits: Limits::default(),
            cancel: CancelToken::new(),
            on_error: Some("ROLLBACK".into()),
        };
        let sqls: Vec<String> = match handle(&mut c, job) {
            Answer::Statements(list) => list.into_iter().map(|s| s.sql).collect(),
            _ => Vec::new(),
        };
        assert_eq!(sqls, vec!["START TRANSACTION", "DELETE x", "UPDATE y", "ROLLBACK"]);
    }

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A connection that can be "cut": then every call fails like a dead socket.
    struct Cuttable {
        info: ServerInfo,
        cut: Arc<AtomicBool>,
        /// Statements the "server" received.
        ran: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Cuttable {
        fn check(&self) -> Result<()> {
            if self.cut.load(Ordering::SeqCst) {
                Err(DriverError::new(ErrorKind::Connect, "broken pipe"))
            } else {
                Ok(())
            }
        }
    }

    impl Connection for Cuttable {
        fn info(&self) -> &ServerInfo {
            &self.info
        }
        fn databases(&mut self) -> Result<Vec<String>> {
            self.check().map(|()| vec!["d".into()])
        }
        fn schemas(&mut self, _: &str) -> Result<Vec<String>> {
            self.check().map(|()| vec![])
        }
        fn objects(&mut self, _: &str, _: &str) -> Result<ObjectList> {
            self.check().map(|()| ObjectList::default())
        }
        fn describe(&mut self, p: &ObjectPath) -> Result<TableInfo> {
            Err(DriverError::new(ErrorKind::NotFound, p.qualified()))
        }
        fn ddl(&mut self, p: &ObjectPath) -> Result<String> {
            Err(DriverError::new(ErrorKind::NotFound, p.qualified()))
        }
        fn execute(&mut self, _: &str, sql: &str, _: &[Value], _: &Limits, _: &CancelToken) -> Result<Outcome> {
            self.check()?;
            // The connection dies while this statement runs.
            if sql.starts_with("CUT") {
                self.cut.store(true, Ordering::SeqCst);
                return Err(DriverError::new(ErrorKind::Connect, "connection reset"));
            }
            if let Ok(mut r) = self.ran.lock() {
                r.push(sql.to_string());
            }
            Ok(Outcome::Ok)
        }
        fn ping(&mut self) -> Result<()> {
            self.check()
        }
    }

    fn exec_job(sql: &str) -> Job {
        Job::Execute {
            db: "d".into(),
            statements: vec![(sql.to_string(), Vec::new())],
            limits: Limits::default(),
            cancel: CancelToken::new(),
            on_error: None,
        }
    }

    /// Lost connections: reconnect before the next job, never repeat, never run a statement of
    /// a lost transaction on the new connection.
    #[test]
    fn lost_connections_are_replaced_without_repeating_anything() {
        let connects = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cut = Arc::new(AtomicBool::new(false));
        let (job_tx, job_rx) = mpsc::channel();
        let (ans_tx, ans_rx) = mpsc::channel();
        let (c2, r2, cut2) = (connects.clone(), ran.clone(), cut.clone());
        let t = std::thread::spawn(move || {
            let connect = || -> Result<Box<dyn Connection>> {
                c2.fetch_add(1, Ordering::SeqCst);
                // Each new connection works again.
                cut2.store(false, Ordering::SeqCst);
                Ok(Box::new(Cuttable {
                    info: ServerInfo {
                        version: "test".into(),
                        tls: None,
                        tls_verified: false,
                        demo: true,
                    },
                    cut: cut2.clone(),
                    ran: r2.clone(),
                }))
            };
            // Idle check at once: every job pings first.
            serve(connect, Duration::ZERO, &job_rx, &ans_tx);
        });
        let next = || ans_rx.recv_timeout(Duration::from_secs(5)).ok();
        assert!(matches!(next(), Some((0, Answer::Connected(_)))));

        // 1: dead while idle: the ping notices, reconnect, then the job runs once.
        cut.store(true, Ordering::SeqCst);
        let _ = job_tx.send((1, exec_job("UPDATE a"), false));
        assert!(matches!(next(), Some((0, Answer::Reconnected { tx_lost: false, .. }))));
        assert!(matches!(next(), Some((1, Answer::Statements(_)))));
        // 1b: lost while the statement runs: the error says so; not repeated.
        let _ = job_tx.send((11, exec_job("CUT b"), false));
        let noted = matches!(next(), Some((11, Answer::Statements(list)))
            if list.iter().any(|s| s.outcome.as_ref().is_err_and(|e| e.message.contains("repeats nothing"))));
        assert!(noted, "the error must say that the connection was lost");
        // The next job reconnects first.
        let _ = job_tx.send((12, exec_job("SELECT 0"), false));
        assert!(matches!(next(), Some((0, Answer::Reconnected { tx_lost: false, .. }))));
        assert!(matches!(next(), Some((12, Answer::Statements(_)))));
        // 2: dead while idle, job inside a transaction: reconnect, job not run.
        cut.store(true, Ordering::SeqCst);
        let _ = job_tx.send((2, exec_job("COMMIT"), true));
        assert!(matches!(next(), Some((0, Answer::Reconnected { tx_lost: true, .. }))));
        assert!(matches!(next(), Some((2, Answer::Failed(e))) if e.message.contains("transaction")));
        // 3: a normal job afterwards runs on the new connection.
        let _ = job_tx.send((3, exec_job("SELECT 1"), false));
        assert!(matches!(next(), Some((3, Answer::Statements(_)))));
        // 4: several jobs of the lost transaction already queued: all refused, until the first
        // job from outside it.
        cut.store(true, Ordering::SeqCst);
        let _ = job_tx.send((20, exec_job("UPDATE q"), true));
        let _ = job_tx.send((21, exec_job("COMMIT"), true));
        let _ = job_tx.send((22, exec_job("SELECT 2"), false));
        assert!(matches!(next(), Some((0, Answer::Reconnected { tx_lost: true, .. }))));
        assert!(matches!(next(), Some((20, Answer::Failed(_)))));
        assert!(matches!(next(), Some((21, Answer::Failed(_)))));
        assert!(matches!(next(), Some((22, Answer::Statements(_)))));
        // 5: a schema job of that session notices first: the transaction is still reported lost
        // and the COMMIT behind it is refused.
        cut.store(true, Ordering::SeqCst);
        let _ = job_tx.send((30, Job::Databases, true));
        let _ = job_tx.send((31, exec_job("COMMIT"), true));
        assert!(matches!(next(), Some((0, Answer::Reconnected { tx_lost: true, .. }))));
        assert!(matches!(next(), Some((30, Answer::Failed(_)))));
        assert!(matches!(next(), Some((31, Answer::Failed(_)))));
        drop(job_tx);
        let _ = t.join();
        let ran = ran.lock().map(|r| r.clone()).unwrap_or_default();
        assert_eq!(
            ran,
            vec![
                "UPDATE a".to_string(),
                "SELECT 0".into(),
                "SELECT 1".into(),
                "SELECT 2".into()
            ],
            "UPDATE once, CUT never arrived, no statement of a lost transaction ran"
        );
        assert_eq!(connects.load(Ordering::SeqCst), 6);
    }
}
