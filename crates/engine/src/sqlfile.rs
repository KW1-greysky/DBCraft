//! Run an SQL file as a job (KONZEPT 9.12): read in chunks, split piece by piece (any size of
//! file, one statement at a time in memory), each statement in autocommit on the job's own
//! connection. Stop at the first error (default) or go on and write the errors to a log.
//! Nothing is rolled back: what ran stays, unless the file has its own transaction.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use dbcraft_core::{Limits, Outcome};
use dbcraft_driver::{Connection, ErrorKind};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::Dialect;
use dbcraft_sql::script::{ScriptItem, SplitState, split_script};

use crate::export::Target;
use crate::jobs::{Finished, JobCtx, Work};
use crate::textfile::Decoder;

/// Bytes read at a time.
const CHUNK: usize = 1024 * 1024;
/// Largest single statement (or T-SQL batch). Splitting needs several times its size in memory.
pub const MAX_STATEMENT: usize = 16 * 1024 * 1024;
/// Errors written to the log; more are only counted.
const MAX_LOG_ENTRIES: usize = 10_000;
/// Characters of a failed statement in the log (statements may hold secrets: only the start).
const LOG_HEAD: usize = 200;

#[derive(Clone, Debug)]
pub struct SqlFileSpec {
    pub path: PathBuf,
    /// Database to start in; the file may switch with USE.
    pub db: String,
    pub dialect: Dialect,
    pub continue_on_error: bool,
}

pub fn work(spec: SqlFileSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| run(conn, ctx, &spec))
}

/// Where the error log goes: next to the file.
pub fn log_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".errors.log");
    path.with_file_name(name)
}

struct Runner<'a> {
    conn: &'a mut dyn Connection,
    ctx: &'a JobCtx,
    spec: &'a SqlFileSpec,
    limits: Limits,
    statements: u64,
    affected: u64,
    errors: u64,
    log: String,
    logged: usize,
    /// T-SQL: the statements of the current batch, for `GO n` (run n times in all).
    batch: Vec<(String, u64)>,
    batch_bytes: usize,
    /// The batch was too large to keep; `GO n` cannot repeat it.
    batch_dropped: bool,
}

/// Ends the job: cancelled, connection lost, or the first error when not going on.
struct Stop(String);

impl Runner<'_> {
    fn remember(&mut self, sql: &str, line: u64) {
        self.batch_bytes += sql.len();
        if self.batch_bytes > MAX_STATEMENT {
            self.batch.clear();
            self.batch_dropped = true;
        } else {
            self.batch.push((sql.to_string(), line));
        }
    }

    /// `GO n`: the batch ran once already; run it `repeat - 1` more times.
    fn batch_end(&mut self, repeat: u32) -> Result<(), Stop> {
        let batch = std::mem::take(&mut self.batch);
        let dropped = std::mem::replace(&mut self.batch_dropped, false);
        self.batch_bytes = 0;
        if repeat <= 1 {
            return Ok(());
        }
        if dropped {
            return Err(Stop(trf(
                "GO {n} after a batch larger than {mb} MB: it cannot be repeated. Split the file.",
                &[
                    ("n", &repeat.to_string()),
                    ("mb", &(MAX_STATEMENT / (1024 * 1024)).to_string()),
                ],
            )));
        }
        for _ in 1..repeat {
            for (sql, line) in &batch {
                self.statement(sql, *line)?;
            }
        }
        Ok(())
    }

    fn statement(&mut self, sql: &str, line: u64) -> Result<(), Stop> {
        if self.ctx.cancel.is_cancelled() {
            return Err(Stop(tr("cancelled").into()));
        }
        let mut failed = None;
        for r in self.conn.execute_all("", sql, &[], &self.limits, &self.ctx.cancel) {
            match r {
                Ok(Outcome::Affected { rows }) => self.affected += rows,
                Ok(_) => {}
                Err(e) if e.kind == ErrorKind::Cancelled => return Err(Stop(e.message)),
                Err(e) if e.kind == ErrorKind::Connect => {
                    return Err(Stop(trf(
                        "Connection lost at statement {n} (line {line}): {error}",
                        &[
                            ("n", &(self.statements + 1).to_string()),
                            ("line", &line.to_string()),
                            ("error", &e.message),
                        ],
                    )));
                }
                Err(e) => {
                    failed = Some(e.message);
                    break;
                }
            }
        }
        self.statements += 1;
        if let Some(error) = failed {
            self.errors += 1;
            if !self.spec.continue_on_error {
                let text = if self.conn.in_transaction() == Some(true) {
                    "Statement {n} (line {line}) failed: {error}. The {done} statements before it ran; what was not committed is rolled back."
                } else {
                    "Statement {n} (line {line}) failed: {error}. The {done} statements before it ran and stay (no rollback)."
                };
                return Err(Stop(trf(
                    text,
                    &[
                        ("n", &self.statements.to_string()),
                        ("line", &line.to_string()),
                        ("error", &error),
                        ("done", &(self.statements - 1).to_string()),
                    ],
                )));
            }
            if self.logged < MAX_LOG_ENTRIES {
                self.logged += 1;
                let head: String = sql
                    .chars()
                    .take(LOG_HEAD)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                let more = if sql.chars().count() > LOG_HEAD { " …" } else { "" };
                self.log.push_str(&format!(
                    "statement {}, line {line}: {error}\n    {head}{more}\n",
                    self.statements
                ));
            }
        }
        Ok(())
    }

    /// Write the log (if anything failed); returns its path, or a note why it is missing.
    fn write_log(&self) -> Result<String, String> {
        // Stopping at the first error: the job's message is the whole story.
        if self.errors == 0 || !self.spec.continue_on_error {
            return Ok(String::new());
        }
        let path = log_path(&self.spec.path);
        let mut text = format!(
            "DBCraft: errors running {} ({})\n\n",
            self.spec.path.display(),
            jiff::Timestamp::now()
        );
        text.push_str(&self.log);
        if self.errors > self.logged as u64 {
            text.push_str(&format!(
                "… {} more errors not listed\n",
                self.errors - self.logged as u64
            ));
        }
        let mut t = Target::create(&path, true)?;
        t.write(&text)?;
        t.commit()?;
        Ok(path.display().to_string())
    }
}

fn run(conn: &mut dyn Connection, ctx: &JobCtx, spec: &SqlFileSpec) -> Result<Finished, String> {
    let open_err = |e: std::io::Error| {
        trf(
            "Cannot read {path}: {error}",
            &[("path", &spec.path.display().to_string()), ("error", &e.to_string())],
        )
    };
    let mut file = File::open(&spec.path).map_err(open_err)?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    ctx.update(|p| p.total_bytes = Some(size));
    // Start in the chosen database; after that the file's own USE counts.
    if !spec.db.is_empty() {
        conn.execute(&spec.db, "SELECT 1", &[], &Limits::default(), &ctx.cancel)
            .map_err(|e| {
                trf(
                    "Cannot use database {db}: {error}",
                    &[("db", &spec.db), ("error", &e.message)],
                )
            })?;
    }
    let mut r = Runner {
        conn,
        ctx,
        spec,
        limits: Limits {
            max_rows: 10,
            max_cell_bytes: 1024,
            timeout_ms: 0,
        },
        statements: 0,
        affected: 0,
        errors: 0,
        log: String::new(),
        logged: 0,
        batch: Vec::new(),
        batch_bytes: 0,
        batch_dropped: false,
    };
    let result = read_and_run(&mut file, &mut r, size);
    let log = match r.write_log() {
        Ok(p) => p,
        Err(e) => trf("could not be written: {error}", &[("error", &e)]),
    };
    if let Err(Stop(msg)) = result {
        return Err(if log.is_empty() {
            msg
        } else {
            format!("{msg} · {}", trf("errors: {path}", &[("path", &log)]))
        });
    }
    let mut summary = trf(
        "{n} statements, {rows} rows changed",
        &[("n", &r.statements.to_string()), ("rows", &r.affected.to_string())],
    );
    if r.errors > 0 {
        summary = format!("{summary} · {}", trf("{n} failed", &[("n", &r.errors.to_string())]));
    }
    Ok(Finished {
        summary,
        error_log: log,
    })
}

fn read_and_run(file: &mut File, r: &mut Runner<'_>, size: u64) -> Result<(), Stop> {
    let d = r.spec.dialect;
    let mut decoder = Decoder::new();
    let mut buf = vec![0u8; CHUNK];
    let mut pending = String::new();
    let mut state = SplitState::default();
    let mut read_bytes = 0u64;
    // Line of the start of `pending` (1-based).
    let mut line = 1u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            Stop(trf(
                "Cannot read {path}: {error}",
                &[("path", &r.spec.path.display().to_string()), ("error", &e.to_string())],
            ))
        })?;
        read_bytes += n as u64;
        let eof = n == 0;
        decoder
            .decode(buf.get(..n).unwrap_or(&[]), eof, &mut pending)
            .map_err(Stop)?;
        let split = split_script(&pending, d, &state, eof);
        let mut pos = 0usize;
        for item in &split.items {
            let st = match item {
                ScriptItem::Statement(st) => st,
                ScriptItem::BatchEnd { repeat } => {
                    r.batch_end(*repeat)?;
                    continue;
                }
            };
            line += newlines(pending.get(pos..st.range.start).unwrap_or(""));
            pos = st.range.start;
            let sql = pending.get(st.range.clone()).unwrap_or("");
            if d == Dialect::MsSql {
                r.remember(sql, line);
            }
            r.statement(sql, line)?;
            let per = decoder.encoding().map_or(1, |e| e.bytes_per_text_byte());
            let left = (pending.len() - st.range.end) as u64 * per;
            let (done, errors) = (r.statements, r.errors);
            let at = line;
            r.ctx.update(|p| {
                p.rows = done;
                p.errors = errors;
                p.bytes = read_bytes.saturating_sub(left).min(size);
                p.step = trf("line {line}", &[("line", &at.to_string())]);
            });
        }
        line += newlines(pending.get(pos..split.consumed).unwrap_or(""));
        if eof {
            return Ok(());
        }
        pending.drain(..split.consumed.min(pending.len()));
        state = split.state;
        if pending.len() > MAX_STATEMENT {
            return Err(Stop(trf(
                "Line {line}: a statement larger than {mb} MB (T-SQL: a batch without GO). Split the file.",
                &[
                    ("line", &line.to_string()),
                    ("mb", &(MAX_STATEMENT / (1024 * 1024)).to_string()),
                ],
            )));
        }
    }
}

fn newlines(s: &str) -> u64 {
    s.bytes().filter(|b| *b == b'\n').count() as u64
}
