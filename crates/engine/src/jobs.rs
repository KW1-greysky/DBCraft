//! Long-running jobs (export, import, dump, SQL file): each runs in a thread of its own with
//! its own server connection, so the tree and the query tabs stay usable (KONZEPT 9.12). At most
//! [`MAX_RUNNING`] run at once, the others wait in the queue. Progress is shared through a mutex
//! and read by `Session::tick`; a job ends with a summary line or an error.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use dbcraft_core::{ConnConfig, ConnId};
use dbcraft_driver::{CancelToken, Connection, ErrorKind, SshAccess};
use serde::Serialize;
use zeroize::Zeroizing;

pub type JobId = u64;

/// Jobs running at the same time; more wait in the queue.
pub const MAX_RUNNING: usize = 2;
/// Finished jobs kept in the list.
const KEEP_FINISHED: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "error", rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

impl JobState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub rows: u64,
    /// Bytes written (export, dump) or read (import, SQL file).
    pub bytes: u64,
    /// Expected rows or bytes (whatever `rows`/`bytes` counts towards); `None` = unknown.
    pub total_rows: Option<u64>,
    pub total_bytes: Option<u64>,
    /// Statements or rows that failed (logged, the job went on).
    pub errors: u64,
    /// What the job is doing right now, e.g. a table name.
    pub step: String,
}

impl Progress {
    /// 0..1 when a total is known.
    pub fn fraction(&self) -> Option<f32> {
        let f = |done: u64, total: u64| (done as f64 / total.max(1) as f64).min(1.0) as f32;
        match (self.total_bytes, self.total_rows) {
            (Some(t), _) if t > 0 => Some(f(self.bytes, t)),
            (_, Some(t)) if t > 0 => Some(f(self.rows, t)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub id: JobId,
    pub conn: ConnId,
    /// `export`, `import`, `dump`, `sqlfile`, `blob`.
    pub kind: &'static str,
    pub label: String,
    /// File written or read.
    pub path: String,
    #[serde(flatten)]
    pub state: JobState,
    pub progress: Progress,
    /// One line when done, e.g. "12 345 rows, 3.2 MB".
    pub summary: String,
    /// Error log written next to the file (import, SQL file), if any.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error_log: String,
    #[serde(skip)]
    pub started: Option<Instant>,
    #[serde(skip)]
    pub ended: Option<Instant>,
    pub ms: u64,
}

/// What a job hands back when it ends.
#[derive(Debug, Default)]
pub struct Finished {
    pub summary: String,
    pub error_log: String,
}

/// The job's view of itself: cancel flag and progress.
#[derive(Clone)]
pub struct JobCtx {
    pub cancel: CancelToken,
    progress: Arc<Mutex<Progress>>,
}

impl JobCtx {
    pub fn new() -> Self {
        Self {
            cancel: CancelToken::new(),
            progress: Arc::new(Mutex::new(Progress::default())),
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut Progress)) {
        if let Ok(mut p) = self.progress.lock() {
            f(&mut p);
        }
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }
}

impl Default for JobCtx {
    fn default() -> Self {
        Self::new()
    }
}

/// The work of a job; runs in the job's thread on its own connection. `Err` = failed (the
/// message is shown); a cancelled job's error is replaced by "cancelled".
pub type Work = Box<dyn FnOnce(&mut dyn Connection, &JobCtx) -> Result<Finished, String> + Send>;

/// A job to queue: what it is and its work.
pub struct NewJob {
    pub kind: &'static str,
    pub label: String,
    pub path: String,
    pub work: Work,
}

struct Waiting {
    cfg: ConnConfig,
    secret: Option<Zeroizing<String>>,
    ssh: SshAccess,
    work: Work,
}

struct Running {
    done: Receiver<Result<Finished, String>>,
}

pub struct Jobs {
    pub list: Vec<JobInfo>,
    ctx: HashMap<JobId, JobCtx>,
    waiting: HashMap<JobId, Waiting>,
    running: HashMap<JobId, Running>,
    next: JobId,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            ctx: HashMap::new(),
            waiting: HashMap::new(),
            running: HashMap::new(),
            next: 1,
        }
    }
}

impl Jobs {
    pub fn get(&self, id: JobId) -> Option<&JobInfo> {
        self.list.iter().find(|j| j.id == id)
    }

    pub fn active(&self) -> usize {
        self.list.iter().filter(|j| j.state.is_active()).count()
    }

    /// Queue a job; it starts in the next `tick` when a slot is free.
    pub(crate) fn add(&mut self, conn: &ConnConfig, secret: Option<String>, ssh: SshAccess, job: NewJob) -> JobId {
        let NewJob {
            kind,
            label,
            path,
            work,
        } = job;
        let id = self.next;
        self.next += 1;
        self.list.push(JobInfo {
            id,
            conn: conn.id,
            kind,
            label,
            path,
            state: JobState::Queued,
            progress: Progress::default(),
            summary: String::new(),
            error_log: String::new(),
            started: None,
            ended: None,
            ms: 0,
        });
        self.ctx.insert(id, JobCtx::new());
        self.waiting.insert(
            id,
            Waiting {
                cfg: conn.clone(),
                secret: secret.map(Zeroizing::new),
                ssh,
                work,
            },
        );
        self.trim();
        id
    }

    /// Cancel a queued or running job. Queued ones end at once.
    pub(crate) fn cancel(&mut self, id: JobId) -> bool {
        if self.waiting.remove(&id).is_some() {
            self.set(id, |j| {
                j.state = JobState::Cancelled;
                j.ended = Some(Instant::now());
            });
            return true;
        }
        match self.ctx.get(&id) {
            Some(c) if self.running.contains_key(&id) => {
                c.cancel.cancel();
                true
            }
            _ => false,
        }
    }

    /// Forget one finished job (running ones are cancelled first).
    pub(crate) fn remove(&mut self, id: JobId) -> bool {
        let before = self.list.len();
        self.list.retain(|j| j.id != id || j.state.is_active());
        let removed = self.list.len() < before;
        if removed {
            self.ctx.remove(&id);
        }
        removed
    }

    /// Forget finished jobs.
    pub(crate) fn clear_finished(&mut self) {
        self.list.retain(|j| j.state.is_active());
        let keep: Vec<JobId> = self.list.iter().map(|j| j.id).collect();
        self.ctx.retain(|id, _| keep.contains(id));
    }

    fn set(&mut self, id: JobId, f: impl FnOnce(&mut JobInfo)) {
        if let Some(j) = self.list.iter_mut().find(|j| j.id == id) {
            f(j);
        }
    }

    fn trim(&mut self) {
        let finished = self.list.iter().filter(|j| !j.state.is_active()).count();
        if finished > KEEP_FINISHED {
            let mut drop = finished - KEEP_FINISHED;
            self.list.retain(|j| {
                if drop > 0 && !j.state.is_active() {
                    drop -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    /// Collect progress and results, start queued jobs. Returns the ids that ended.
    pub(crate) fn tick(&mut self) -> Vec<JobId> {
        let mut ended = Vec::new();
        let ids: Vec<JobId> = self.running.keys().copied().collect();
        for id in ids {
            let result = match self.running.get(&id).map(|r| r.done.try_recv()) {
                Some(Ok(r)) => Some(r),
                Some(Err(TryRecvError::Disconnected)) => Some(Err("The job ended without a result".to_string())),
                Some(Err(TryRecvError::Empty)) | None => None,
            };
            // Read after the result: the job's last progress update comes before it.
            let progress = self.ctx.get(&id).map(JobCtx::progress).unwrap_or_default();
            let cancelled = self.ctx.get(&id).is_some_and(|c| c.cancel.is_cancelled());
            self.set(id, |j| {
                j.progress = progress;
                if let Some(s) = j.started {
                    j.ms = s.elapsed().as_millis() as u64;
                }
            });
            if let Some(r) = result {
                self.running.remove(&id);
                self.set(id, |j| {
                    j.ended = Some(Instant::now());
                    match r {
                        Ok(f) => {
                            j.state = JobState::Done;
                            j.summary = f.summary;
                            j.error_log = f.error_log;
                        }
                        Err(_) if cancelled => j.state = JobState::Cancelled,
                        Err(e) => j.state = JobState::Failed(e),
                    }
                });
                ended.push(id);
            }
        }
        // Start queued jobs in the order they were added.
        while self.running.len() < MAX_RUNNING {
            let Some(id) = self
                .list
                .iter()
                .find(|j| j.state == JobState::Queued && self.waiting.contains_key(&j.id))
                .map(|j| j.id)
            else {
                break;
            };
            let (Some(w), Some(ctx)) = (self.waiting.remove(&id), self.ctx.get(&id).cloned()) else {
                break;
            };
            let (tx, rx) = mpsc::channel();
            let spawned = thread::Builder::new().name(format!("job-{id}")).spawn(move || {
                let Waiting { cfg, secret, ssh, work } = w;
                let result = match dbcraft_driver::connect_with(&cfg, secret.as_ref().map(|s| s.as_str()), &ssh) {
                    Ok(mut conn) => work(conn.as_mut(), &ctx),
                    Err(e) if e.kind == ErrorKind::Cancelled => Err(e.message),
                    Err(e) => Err(dbcraft_i18n::trf(
                        "Could not connect: {error}",
                        &[("error", &e.message)],
                    )),
                };
                let _ = tx.send(result);
            });
            match spawned {
                Ok(_) => {
                    self.running.insert(id, Running { done: rx });
                    self.set(id, |j| {
                        j.state = JobState::Running;
                        j.started = Some(Instant::now());
                    });
                }
                Err(e) => {
                    self.set(id, |j| {
                        j.state = JobState::Failed(e.to_string());
                        j.ended = Some(Instant::now());
                    });
                    ended.push(id);
                }
            }
        }
        ended
    }

    /// Anything queued or running.
    pub fn busy(&self) -> bool {
        !self.running.is_empty() || !self.waiting.is_empty()
    }
}
