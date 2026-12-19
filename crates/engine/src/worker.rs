//! One thread per open connection. Jobs go in through a channel, replies come back through
//! another; `Session::tick` collects them, so the GUI never waits for a server.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Instant;

use dbcraft_core::{ConnConfig, Limits, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo, Value};
use dbcraft_driver::{CancelToken, Connection, DriverError, ErrorKind, SshAccess};

pub(crate) enum Job {
    Databases,
    Schemas(String),
    Objects(String, String),
    Describe(ObjectPath),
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
}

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
    Ddl(String),
    Statements(Vec<StmtResult>),
    Failed(DriverError),
}

pub(crate) struct Worker {
    jobs: Sender<(u64, Job)>,
    answers: Receiver<(u64, Answer)>,
}

impl Worker {
    /// Connect in a new thread; the first answer (request 0) says whether it worked.
    pub(crate) fn start(cfg: ConnConfig, secret: Option<String>, ssh: SshAccess) -> Self {
        let (jobs, job_rx) = mpsc::channel::<(u64, Job)>();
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

    pub(crate) fn send(&self, req: u64, job: Job) -> bool {
        self.jobs.send((req, job)).is_ok()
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

fn run(
    cfg: ConnConfig,
    secret: Option<String>,
    ssh: SshAccess,
    jobs: Receiver<(u64, Job)>,
    answers: Sender<(u64, Answer)>,
) {
    let mut conn: Box<dyn Connection> = match dbcraft_driver::connect_with(&cfg, secret.as_deref(), &ssh) {
        Ok(c) => c,
        Err(e) => {
            let _ = answers.send((0, Answer::ConnectFailed(e)));
            return;
        }
    };
    drop(secret);
    drop(ssh);
    if answers.send((0, Answer::Connected(conn.info().clone()))).is_err() {
        return;
    }
    // Ends when the session drops its sender (disconnect) or stops listening.
    while let Ok((req, job)) = jobs.recv() {
        let answer = handle(conn.as_mut(), job);
        if answers.send((req, answer)).is_err() {
            return;
        }
    }
}

fn handle(conn: &mut dyn Connection, job: Job) -> Answer {
    let r = match job {
        Job::Databases => conn.databases().map(Answer::Databases),
        Job::Schemas(db) => conn.schemas(&db).map(Answer::Schemas),
        Job::Objects(db, schema) => conn.objects(&db, &schema).map(Answer::Objects),
        Job::Describe(p) => conn.describe(&p).map(Answer::Table),
        Job::Ddl(p) => conn.ddl(&p).map(Answer::Ddl),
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
}
