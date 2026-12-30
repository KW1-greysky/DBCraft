//! Data comparison and synchronisation as jobs: two connections of one type, one database each.
//!
//! Comparing: the target's rows are indexed (key and a hash of the compared columns), then the
//! source's rows are streamed against the index. No ordering or collation is assumed.
//!
//! Applying: first new and changed rows (referenced tables first), then deletions (referencing
//! tables first). Each table and step is one transaction on the target: it locks and reads the
//! table again, reads the source again, writes, and commits only if the changes are exactly the
//! ones the comparison showed. The first error stops everything.
//!
//! Row values are never logged and never part of a job's error text.

use std::collections::HashMap;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use dbcraft_core::{ConnConfig, ConnId, Limits, ObjectPath, Outcome, TableInfo, Value};
use dbcraft_driver::{CancelToken, Connection, DriverError, ErrorKind, RowSink, SshAccess};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::datasync::{self as rows, Note, Plan, Reference, Skip};
use dbcraft_sql::{Dialect, quote_ident};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::jobs::{Finished, JobCtx, Work};

/// Most tables one comparison reads.
const MAX_TABLES: usize = 2000;
/// Memory for one table's index; bigger tables are not compared.
const MAX_INDEX_BYTES: usize = 512 * 1024 * 1024;
/// Example rows kept per table and kind.
const SAMPLES: usize = 50;
const SAMPLE_CHARS: usize = 120;

pub const INSERT: usize = 0;
pub const UPDATE: usize = 1;
pub const DELETE: usize = 2;

/// Why a table is not compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Plan(Skip),
    /// MySQL: the target's storage engine cannot roll back.
    Engine(String),
    /// SQL Server: a trigger replaces writes to the target.
    InsteadOfTrigger,
    /// SQL Server: data masking or row-level security hides what is really there.
    Restricted,
    /// Reading it failed; the message may name values and stays in the window.
    Failed(String),
}

/// One column of an example row (`None`: the row is not there on that side).
#[derive(Clone, Debug, Default)]
pub struct Cell {
    pub target: Option<String>,
    pub source: Option<String>,
    pub changed: bool,
}

/// An example row.
#[derive(Clone, Debug)]
pub struct Sample {
    pub kind: usize,
    pub cells: Vec<Cell>,
    /// The statement that would be run, with values written out.
    pub sql: String,
}

#[derive(Clone, Debug)]
pub struct Diff {
    pub plan: Plan,
    /// Inserted, updated, deleted.
    pub counts: [u64; 3],
    pub same: u64,
    /// Order-independent digest of the changes per kind.
    pub fingerprint: [u128; 3],
    pub samples: Vec<Sample>,
}

#[derive(Clone, Debug)]
pub struct TableResult {
    pub schema: String,
    pub name: String,
    pub result: Result<Diff, Reason>,
}

impl TableResult {
    pub fn title(&self) -> String {
        title(&self.schema, &self.name)
    }
}

fn title(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        name.to_string()
    } else {
        format!("{schema}.{name}")
    }
}

#[derive(Clone, Debug)]
pub struct Comparison {
    pub source: (ConnId, String),
    pub target: (ConnId, String),
    pub dialect: Dialect,
    /// Where source and target were when compared: a changed connection is not written to.
    pub endpoints: [String; 2],
    /// Columns left out, per table title.
    pub ignored: HashMap<String, Vec<String>>,
    pub tables: Vec<TableResult>,
}

/// Which changes of one table to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// [`TableResult::title`].
    pub table: String,
    pub take: [bool; 3],
}

/// How far the synchronisation got; rows are counted once their transaction is committed.
#[derive(Clone, Debug, Default)]
pub struct SyncReport {
    pub changed: [u64; 3],
    /// Table and what went wrong.
    pub failed: Option<(String, String)>,
    /// Everything chosen was applied.
    pub finished: bool,
}

pub type CompareSlot = Arc<Mutex<Option<Arc<Comparison>>>>;
pub type SyncSlot = Arc<Mutex<SyncReport>>;

/// Where a connection leads.
pub(crate) fn endpoint(c: &ConnConfig) -> String {
    format!("{:?}|{}|{}|{}|{:?}", c.kind, c.host, c.port, c.user, c.ssh)
}

/// How to reach the source from inside a job.
pub(crate) struct Login {
    pub cfg: ConnConfig,
    pub secret: Option<Zeroizing<String>>,
    pub ssh: SshAccess,
}

impl Login {
    fn connect(&self) -> Result<Box<dyn Connection>, String> {
        dbcraft_driver::connect_with(&self.cfg, self.secret.as_ref().map(|s| s.as_str()), &self.ssh)
            .map_err(|e| trf("Could not connect: {error}", &[("error", &e.message)]))
    }
}

// ---- statements ------------------------------------------------------------------------------

const DEF_LIMITS: Limits = Limits {
    max_rows: 200_000,
    max_cell_bytes: 64 * 1024,
    timeout_ms: 0,
};

/// Run one statement; every result must be fine. Returns the last row count.
fn exec(conn: &mut dyn Connection, db: &str, sql: &str, params: &[Value], cancel: &CancelToken) -> Result<u64, String> {
    let mut affected = 0;
    for outcome in conn.execute_all(db, sql, params, &DEF_LIMITS, cancel) {
        if let Outcome::Affected { rows } = outcome.map_err(|e| e.message)? {
            affected = rows;
        }
    }
    Ok(affected)
}

fn query(conn: &mut dyn Connection, db: &str, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>, String> {
    match conn.execute(db, sql, params, &DEF_LIMITS, &CancelToken::new()) {
        Ok(Outcome::Rows(rs)) if rs.truncated => Err("The catalog answer is too large".into()),
        Ok(Outcome::Rows(rs)) => Ok(rs.rows),
        Ok(_) => Ok(Vec::new()),
        Err(e) => Err(e.message),
    }
}

fn text(row: &[Value], i: usize) -> String {
    match row.get(i) {
        Some(Value::Bytes { head, .. }) => String::from_utf8_lossy(head).into_owned(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.display(),
    }
}

/// Settings both connections need: equal rows read equally, and nobody waits for ever for a
/// lock while the target is locked.
fn reading(conn: &mut dyn Connection, db: &str, d: Dialect) -> Result<(), String> {
    let list: &[&str] = match d {
        Dialect::MySql => &[
            "SET SESSION time_zone = '+00:00'",
            "SET SESSION lock_wait_timeout = 8",
            "SET SESSION innodb_lock_wait_timeout = 8",
            // Server-wide settings must not cut the rows or switch off the keys.
            "SET SESSION sql_select_limit = DEFAULT",
            "SET SESSION foreign_key_checks = 1",
        ],
        // Dates are sent as `yyyy-mm-dd`; a German login would read day and month swapped.
        Dialect::MsSql => &["SET DATEFORMAT ymd", "SET LOCK_TIMEOUT 8000"],
        Dialect::Sqlite => &[],
    };
    for sql in list {
        exec(conn, db, sql, &[], &CancelToken::new())?;
    }
    Ok(())
}

/// Settings of the writing connection: values that do not fit fail instead of being changed.
fn writing(conn: &mut dyn Connection, db: &str, d: Dialect) -> Result<(), String> {
    let list: &[&str] = match d {
        Dialect::MySql => &[
            "SET SESSION sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,ALLOW_INVALID_DATES'",
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        ],
        Dialect::MsSql => &["SET XACT_ABORT ON"],
        Dialect::Sqlite => &[],
    };
    for sql in list {
        exec(conn, db, sql, &[], &CancelToken::new())?;
    }
    Ok(())
}

// ---- catalog ---------------------------------------------------------------------------------

struct Catalog {
    tables: Vec<TableInfo>,
}

fn catalog(conn: &mut dyn Connection, db: &str, ctx: &JobCtx) -> Result<Catalog, String> {
    let mut tables = Vec::new();
    for schema in conn.schemas(db).map_err(|e| e.message)? {
        for (name, _) in conn.objects(db, &schema).map_err(|e| e.message)?.tables {
            ctx.cancel.check().map_err(|e| e.message)?;
            if tables.len() >= MAX_TABLES {
                return Err(tr("Too many tables to compare (more than 2000)").into());
            }
            tables.push(
                conn.describe(&ObjectPath::new(db, &schema, &name))
                    .map_err(|e| e.message)?,
            );
        }
    }
    Ok(Catalog { tables })
}

impl Catalog {
    fn find(&self, schema: &str, name: &str) -> Option<&TableInfo> {
        let exact = |t: &&TableInfo| t.path.schema == schema && t.path.table == name;
        self.tables.iter().find(exact).or_else(|| {
            self.tables
                .iter()
                .find(|t| t.path.schema.eq_ignore_ascii_case(schema) && t.path.table.eq_ignore_ascii_case(name))
        })
    }
}

/// The foreign keys pointing into the target database.
fn references(conn: &mut dyn Connection, db: &str, d: Dialect) -> Result<Vec<Reference>, String> {
    let (sql, params) = match d {
        Dialect::MySql => (
            "SELECT k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, '', k.REFERENCED_TABLE_NAME, \
                    k.REFERENCED_COLUMN_NAME, rc.DELETE_RULE, rc.UPDATE_RULE \
             FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.REFERENTIAL_CONSTRAINTS rc ON rc.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA \
              AND rc.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND rc.TABLE_NAME = k.TABLE_NAME \
             WHERE k.REFERENCED_TABLE_SCHEMA = ? \
             ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
            vec![Value::Text(db.to_string())],
        ),
        _ => (
            "SELECT SCHEMA_NAME(c.schema_id), c.name, f.name, cc.name, SCHEMA_NAME(p.schema_id), p.name, pc.name, \
                    f.delete_referential_action_desc, f.update_referential_action_desc \
             FROM sys.foreign_keys f \
             JOIN sys.tables c ON c.object_id = f.parent_object_id \
             JOIN sys.tables p ON p.object_id = f.referenced_object_id \
             JOIN sys.foreign_key_columns k ON k.constraint_object_id = f.object_id \
             JOIN sys.columns cc ON cc.object_id = k.parent_object_id AND cc.column_id = k.parent_column_id \
             JOIN sys.columns pc ON pc.object_id = k.referenced_object_id AND pc.column_id = k.referenced_column_id \
             WHERE f.is_disabled = 0 ORDER BY f.object_id, k.constraint_column_id",
            Vec::new(),
        ),
    };
    let mut out: Vec<Reference> = Vec::new();
    let mut last = None;
    for r in query(conn, db, sql, &params)? {
        let id = (text(&r, 0), text(&r, 1), text(&r, 2));
        if last.as_ref() == Some(&id)
            && let Some(reference) = out.last_mut()
        {
            reference.child_columns.push(text(&r, 3));
            reference.parent_columns.push(text(&r, 6));
            continue;
        }
        // MySQL: the child may live in another database.
        let child = match d {
            Dialect::MySql => ObjectPath::new(&id.0, "", &id.1),
            _ => ObjectPath::new(db, &id.0, &id.1),
        };
        out.push(Reference {
            child,
            child_columns: vec![text(&r, 3)],
            parent_schema: text(&r, 4),
            parent_table: text(&r, 5),
            parent_columns: vec![text(&r, 6)],
            on_delete: text(&r, 7),
            on_update: text(&r, 8),
        });
        last = Some(id);
    }
    Ok(out)
}

/// SQL Server: tables whose rows this login does not see as they are (masked values would be
/// written as real ones, hidden rows would look deletable).
fn restricted(conn: &mut dyn Connection, db: &str, d: Dialect) -> Result<HashMap<String, Reason>, String> {
    let mut out = HashMap::new();
    if d != Dialect::MsSql {
        return Ok(out);
    }
    let sql = "SELECT SCHEMA_NAME(t.schema_id), t.name FROM sys.masked_columns m \
               JOIN sys.tables t ON t.object_id = m.object_id \
               WHERE m.is_masked = 1 AND ISNULL(HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'UNMASK'), 0) = 0 \
               UNION SELECT SCHEMA_NAME(t.schema_id), t.name FROM sys.security_predicates p \
               JOIN sys.security_policies s ON s.object_id = p.object_id \
               JOIN sys.tables t ON t.object_id = p.target_object_id WHERE s.is_enabled = 1";
    for r in query(conn, db, sql, &[])? {
        out.insert(title(&text(&r, 0), &text(&r, 1)), Reason::Restricted);
    }
    Ok(out)
}

/// Target tables that cannot take part, with the reason.
fn unfit(conn: &mut dyn Connection, db: &str, d: Dialect) -> Result<HashMap<String, Reason>, String> {
    let mut out = HashMap::new();
    match d {
        Dialect::MySql => {
            let sql = "SELECT TABLE_NAME, ENGINE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?";
            for r in query(conn, db, sql, &[Value::Text(db.to_string())])? {
                let engine = text(&r, 1);
                if !engine.is_empty() && !engine.eq_ignore_ascii_case("InnoDB") {
                    out.insert(text(&r, 0), Reason::Engine(engine));
                }
            }
        }
        _ => {
            let sql = "SELECT SCHEMA_NAME(t.schema_id), t.name FROM sys.triggers g \
                       JOIN sys.tables t ON t.object_id = g.parent_id \
                       WHERE g.is_instead_of_trigger = 1 AND g.is_disabled = 0";
            for r in query(conn, db, sql, &[])? {
                out.insert(title(&text(&r, 0), &text(&r, 1)), Reason::InsteadOfTrigger);
            }
        }
    }
    Ok(out)
}

// ---- rows ------------------------------------------------------------------------------------

/// Unambiguous bytes of values: tag, length, content.
fn encode<'a>(values: impl Iterator<Item = &'a Value>) -> Vec<u8> {
    let mut out = Vec::new();
    for v in values {
        let (tag, bytes): (u8, std::borrow::Cow<'_, [u8]>) = match v {
            Value::Null => (0, [].as_slice().into()),
            Value::Int(i) => (1, i.to_string().into_bytes().into()),
            // The same number must not differ by the way it was stored here.
            Value::UInt(u) => (1, u.to_string().into_bytes().into()),
            Value::Float(f) => (2, f.to_bits().to_le_bytes().to_vec().into()),
            Value::Dec(s) => (3, s.as_bytes().into()),
            Value::Text(s) => (4, s.as_bytes().into()),
            Value::DateTime(s) => (5, s.as_bytes().into()),
            Value::Bool(b) => (6, vec![u8::from(*b)].into()),
            Value::Bytes { head, .. } => (7, head.as_slice().into()),
        };
        out.push(tag);
        out.extend((bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&bytes);
    }
    out
}

fn hash(parts: &[&[u8]]) -> u128 {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    let digest = h.finalize();
    let mut out = [0u8; 16];
    for (o, b) in out.iter_mut().zip(digest.iter()) {
        *o = *b;
    }
    u128::from_le_bytes(out)
}

/// A value the driver could not read faithfully must not be written anywhere.
fn check_values(row: &[Value]) -> Result<(), String> {
    let broken = row.iter().any(|v| match v {
        Value::Text(s) => s == "(invalid value)" || s.contains('\u{FFFD}'),
        _ => false,
    });
    if broken {
        Err(tr("A value cannot be read correctly (invalid text or date)").into())
    } else {
        Ok(())
    }
}

fn sink_error(message: &str) -> DriverError {
    DriverError::new(ErrorKind::Unsupported, message)
}

struct Entry {
    hash: u128,
    key: Vec<Value>,
    seen: bool,
}

fn key_of<'a>(plan: &'a Plan, row: &'a [Value]) -> impl Iterator<Item = &'a Value> {
    plan.columns.iter().zip(row).filter(|(c, _)| c.key).map(|(_, v)| v)
}

fn compared<'a>(plan: &'a Plan, row: &'a [Value]) -> impl Iterator<Item = &'a Value> {
    plan.columns.iter().zip(row).filter(|(c, _)| c.compare).map(|(_, v)| v)
}

struct IndexSink<'a> {
    plan: &'a Plan,
    map: HashMap<Vec<u8>, Entry>,
    bytes: usize,
    error: Option<String>,
}

impl RowSink for IndexSink<'_> {
    fn columns(&mut self, _: &[String], _: &[String]) -> dbcraft_driver::Result<()> {
        Ok(())
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        if let Err(e) = check_values(&row) {
            self.error = Some(e);
            return Err(sink_error("value"));
        }
        let key: Vec<Value> = key_of(self.plan, &row).cloned().collect();
        let bytes = encode(key.iter());
        // Key twice (bytes and values), hash and the map's own cost.
        self.bytes += 2 * bytes.len() + 120;
        let entry = Entry {
            hash: hash(&[&encode(compared(self.plan, &row))]),
            key,
            seen: false,
        };
        let error = if self.bytes > MAX_INDEX_BYTES {
            tr("The table is too large to compare")
        } else if self.map.insert(bytes, entry).is_some() {
            tr("Two rows have the same key")
        } else {
            return Ok(());
        };
        self.error = Some(error.into());
        Err(sink_error("index"))
    }
}

/// The target table's rows by key.
fn index(
    conn: &mut dyn Connection,
    db: &str,
    sql: &str,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<HashMap<Vec<u8>, Entry>, String> {
    let mut sink = IndexSink {
        plan,
        map: HashMap::new(),
        bytes: 0,
        error: None,
    };
    let result = conn.stream(db, sql, &[], cancel, &mut sink);
    if let Some(e) = sink.error {
        return Err(e);
    }
    result.map_err(|e| e.message)?;
    Ok(sink.map)
}

enum Message {
    Row(Vec<Value>),
    End(Result<u64, String>),
}

struct Forward {
    to: std::sync::mpsc::SyncSender<Message>,
    started: bool,
}

impl RowSink for Forward {
    fn columns(&mut self, _: &[String], _: &[String]) -> dbcraft_driver::Result<()> {
        self.started = true;
        Ok(())
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        self.to.send(Message::Row(row)).map_err(|_| sink_error("stopped"))
    }
}

/// Stream the source in its own thread and hand every row to `on_row` here, where the target
/// can be written. Succeeds only when the source says it sent everything.
fn source_rows(
    source: &mut dyn Connection,
    db: &str,
    sql: &str,
    cancel: &CancelToken,
    mut on_row: impl FnMut(Vec<Value>) -> Result<(), String>,
) -> Result<(), String> {
    std::thread::scope(|scope| {
        // Dropped when this returns, which stops the sending thread.
        let (to, from) = sync_channel(16);
        scope.spawn(move || {
            let mut sink = Forward { to, started: false };
            let result = source.stream(db, sql, &[], cancel, &mut sink);
            let end = match result {
                Ok(n) if sink.started => Ok(n),
                Ok(_) => Err(tr("Unexpected answer").to_string()),
                Err(e) => Err(e.message),
            };
            let _ = sink.to.send(Message::End(end));
        });
        let mut count = 0;
        loop {
            match from.recv() {
                Ok(Message::Row(row)) => {
                    count += 1;
                    check_values(&row)?;
                    on_row(row)?;
                }
                Ok(Message::End(Ok(n))) if n == count => return Ok(()),
                Ok(Message::End(Err(e))) => return Err(e),
                _ => return Err(tr("The source did not send all rows").into()),
            }
        }
    })
}

/// What [`walk`] found.
struct Found {
    counts: [u64; 3],
    same: u64,
    fingerprint: [u128; 3],
    /// Keys of rows only the target has.
    deletions: Vec<Vec<Value>>,
}

enum Change<'a> {
    Insert(&'a [Value]),
    Update(&'a [Value]),
}

/// Match the source's rows against the target's index.
fn walk(
    source: &mut dyn Connection,
    db: &str,
    sql: &str,
    plan: &Plan,
    mut target: HashMap<Vec<u8>, Entry>,
    cancel: &CancelToken,
    mut on_change: impl FnMut(Change<'_>) -> Result<(), String>,
) -> Result<Found, String> {
    let mut found = Found {
        counts: [0; 3],
        same: 0,
        fingerprint: [0; 3],
        deletions: Vec::new(),
    };
    // Keys only the source has: twice the same one is an error, too.
    let mut new_keys = std::collections::HashSet::new();
    let mut new_bytes = 0;
    source_rows(source, db, sql, cancel, |row| {
        let key = encode(key_of(plan, &row));
        let values = encode(compared(plan, &row));
        let new = hash(&[&values]);
        let (kind, old) = match target.get_mut(&key) {
            Some(e) if e.seen => return Err(tr("Two rows have the same key").into()),
            Some(e) => {
                e.seen = true;
                if e.hash == new {
                    found.same += 1;
                    return Ok(());
                }
                (UPDATE, e.hash)
            }
            None => {
                new_bytes += key.len() + 80;
                if new_bytes > MAX_INDEX_BYTES {
                    return Err(tr("The table is too large to compare").into());
                }
                if !new_keys.insert(key.clone()) {
                    return Err(tr("Two rows have the same key").into());
                }
                (INSERT, 0)
            }
        };
        // For new rows the whole row counts, ignored columns included: it is what gets written.
        let written = if kind == INSERT { encode(row.iter()) } else { values };
        let print = hash(&[&key, &written, &old.to_le_bytes()]);
        add(&mut found, kind, print);
        on_change(if kind == INSERT {
            Change::Insert(&row)
        } else {
            Change::Update(&row)
        })
    })?;
    for (key, entry) in target {
        if !entry.seen {
            add(&mut found, DELETE, hash(&[&key, &entry.hash.to_le_bytes()]));
            found.deletions.push(entry.key);
        }
    }
    Ok(found)
}

fn add(found: &mut Found, kind: usize, print: u128) {
    if let Some(n) = found.counts.get_mut(kind) {
        *n += 1;
    }
    if let Some(f) = found.fingerprint.get_mut(kind) {
        *f = f.wrapping_add(print);
    }
}

// ---- comparing -------------------------------------------------------------------------------

/// The two sides of one table.
struct Paths {
    source: ObjectPath,
    target: ObjectPath,
}

fn shown(v: &Value) -> String {
    let s = match v {
        // Not to be mistaken for no value.
        Value::Text(s) if s == "NULL" => "'NULL'".to_string(),
        v => v.display(),
    };
    match s.char_indices().nth(SAMPLE_CHARS) {
        Some((i, _)) => format!("{}…", s.get(..i).unwrap_or("")),
        None => s,
    }
}

struct Examples {
    insert: Vec<Vec<Value>>,
    update: Vec<Vec<Value>>,
}

#[derive(Default)]
struct FirstRow(Vec<Value>);

impl RowSink for FirstRow {
    fn columns(&mut self, _: &[String], _: &[String]) -> dbcraft_driver::Result<()> {
        Ok(())
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        if self.0.is_empty() {
            self.0 = row;
        }
        Ok(())
    }
}

fn samples(
    target: &mut dyn Connection,
    plan: &Plan,
    paths: &Paths,
    d: Dialect,
    examples: &Examples,
    deletions: &[Vec<Value>],
) -> Result<Vec<Sample>, String> {
    let db = &paths.target.db;
    let mut out = Vec::new();
    for row in &examples.insert {
        out.push(Sample {
            kind: INSERT,
            cells: row
                .iter()
                .map(|v| Cell {
                    target: None,
                    source: Some(shown(v)),
                    changed: false,
                })
                .collect(),
            sql: rows::insert(plan, &paths.target, d, row).display,
        });
    }
    // Streamed like the source, so that equal values are written the same way.
    let mut today = |key: &[Value]| -> Result<Vec<Value>, String> {
        let (sql, params) = rows::select_row(plan, &paths.target, d, key);
        let mut row = FirstRow::default();
        target
            .stream(db, &sql, &params, &CancelToken::new(), &mut row)
            .map_err(|e| e.message)?;
        Ok(row.0)
    };
    for row in &examples.update {
        let key: Vec<Value> = key_of(plan, row).cloned().collect();
        let old = today(&key)?;
        out.push(Sample {
            kind: UPDATE,
            cells: plan
                .columns
                .iter()
                .zip(row)
                .enumerate()
                .map(|(i, (column, v))| Cell {
                    target: old.get(i).map(shown),
                    source: Some(shown(v)),
                    changed: column.compare
                        && old
                            .get(i)
                            .is_none_or(|o| encode(std::iter::once(o)) != encode(std::iter::once(v))),
                })
                .collect(),
            sql: rows::update(plan, &paths.target, d, row)
                .map(|s| s.display)
                .unwrap_or_default(),
        });
    }
    for key in deletions.iter().take(SAMPLES) {
        let old = today(key)?;
        out.push(Sample {
            kind: DELETE,
            cells: old
                .iter()
                .map(|v| Cell {
                    target: Some(shown(v)),
                    source: None,
                    changed: false,
                })
                .collect(),
            sql: rows::delete(plan, &paths.target, d, key).display,
        });
    }
    Ok(out)
}

fn compare_table(
    source: &mut dyn Connection,
    target: &mut dyn Connection,
    plan: &Plan,
    paths: &Paths,
    d: Dialect,
    ctx: &JobCtx,
) -> Result<Diff, String> {
    let sql = rows::select(plan, &paths.target, d, false, false);
    let map = index(target, &paths.target.db, &sql, plan, &ctx.cancel)?;
    let sql = rows::select(plan, &paths.source, d, true, false);
    let mut examples = Examples {
        insert: Vec::new(),
        update: Vec::new(),
    };
    let found = walk(source, &paths.source.db, &sql, plan, map, &ctx.cancel, |change| {
        let (list, row) = match change {
            Change::Insert(row) => (&mut examples.insert, row),
            Change::Update(row) => (&mut examples.update, row),
        };
        if list.len() < SAMPLES {
            list.push(row.to_vec());
        }
        ctx.update(|p| p.rows += 1);
        Ok(())
    })?;
    Ok(Diff {
        plan: plan.clone(),
        counts: found.counts,
        same: found.same,
        fingerprint: found.fingerprint,
        samples: samples(target, plan, paths, d, &examples, &found.deletions)?,
    })
}

/// What both databases look like, read once per job.
struct Setup {
    source: Catalog,
    target: Catalog,
    references: Vec<Reference>,
    unfit: HashMap<String, Reason>,
}

impl Setup {
    fn read(
        source: &mut dyn Connection,
        target: &mut dyn Connection,
        from: &str,
        to: &str,
        d: Dialect,
        ctx: &JobCtx,
    ) -> Result<Self, String> {
        let mut reasons = unfit(target, to, d)?;
        reasons.extend(restricted(target, to, d)?);
        reasons.extend(restricted(source, from, d)?);
        Ok(Self {
            source: catalog(source, from, ctx)?,
            target: catalog(target, to, ctx)?,
            references: references(target, to, d)?,
            unfit: reasons,
        })
    }

    fn plan(&self, schema: &str, name: &str, ignored: &[String], d: Dialect) -> Result<(Plan, Paths), Reason> {
        let Some(target) = self.target.find(schema, name) else {
            return Err(Reason::Plan(Skip::Missing));
        };
        let source = self.source.find(schema, name);
        let key = title(&target.path.schema, &target.path.table);
        if let Some(reason) = self.unfit.get(&key) {
            return Err(reason.clone());
        }
        let plan = rows::plan(source, target, &self.references, ignored, d).map_err(Reason::Plan)?;
        let source = source.ok_or(Reason::Plan(Skip::Missing))?;
        Ok((
            plan,
            Paths {
                source: source.path.clone(),
                target: target.path.clone(),
            },
        ))
    }
}

pub(crate) struct CompareSpec {
    pub source: Login,
    pub from: (ConnId, String),
    pub to: (ConnId, String),
    pub dialect: Dialect,
    pub ignored: HashMap<String, Vec<String>>,
    /// The target's connection, to remember where it leads.
    pub target: ConnConfig,
}

pub(crate) fn compare_work(spec: CompareSpec, slot: CompareSlot) -> Work {
    Box::new(move |target, ctx| {
        let d = spec.dialect;
        let mut source = spec.source.connect()?;
        let source = source.as_mut();
        reading(source, &spec.from.1, d)?;
        reading(target, &spec.to.1, d)?;
        let setup = Setup::read(source, target, &spec.from.1, &spec.to.1, d, ctx)?;
        // Every table of either side, by schema and name.
        let mut names: Vec<(String, String)> = setup
            .target
            .tables
            .iter()
            .map(|t| (t.path.schema.clone(), t.path.table.clone()))
            .collect();
        for t in &setup.source.tables {
            if setup.target.find(&t.path.schema, &t.path.table).is_none() {
                names.push((t.path.schema.clone(), t.path.table.clone()));
            }
        }
        names.sort();
        let mut tables = Vec::new();
        for (schema, name) in names {
            ctx.cancel.check().map_err(|e| e.message)?;
            let label = title(&schema, &name);
            ctx.update(|p| p.step = label.clone());
            let ignored = spec.ignored.get(&label).cloned().unwrap_or_default();
            let result = match setup.plan(&schema, &name, &ignored, d) {
                Err(reason) => Err(reason),
                Ok((plan, paths)) => compare_table(source, target, &plan, &paths, d, ctx).map_err(Reason::Failed),
            };
            ctx.cancel.check().map_err(|e| e.message)?;
            tables.push(TableResult { schema, name, result });
        }
        let summary = trf("{n} tables compared", &[("n", &tables.len().to_string())]);
        let comparison = Comparison {
            source: spec.from,
            target: spec.to,
            dialect: d,
            endpoints: [endpoint(&spec.source.cfg), endpoint(&spec.target)],
            ignored: spec.ignored,
            tables,
        };
        if let Ok(mut s) = slot.lock() {
            *s = Some(Arc::new(comparison));
        }
        Ok(Finished {
            summary,
            error_log: String::new(),
        })
    })
}

// ---- applying --------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Write,
    Delete,
}

struct Apply<'a> {
    source: &'a mut dyn Connection,
    target: &'a mut dyn Connection,
    ctx: &'a JobCtx,
    d: Dialect,
}

fn one_row(n: u64) -> Result<(), String> {
    if n == 1 {
        Ok(())
    } else {
        Err(trf(
            "A statement changed {n} rows instead of one",
            &[("n", &n.to_string())],
        ))
    }
}

impl Apply<'_> {
    fn run(&mut self, sql: &str) -> Result<(), String> {
        let db = String::new();
        exec(self.target, &db, sql, &[], &CancelToken::new()).map(|_| ())
    }

    /// The statements of one table and step, inside the open transaction.
    fn changes(&mut self, plan: &Plan, paths: &Paths, step: Step, take: [bool; 3]) -> Result<Found, String> {
        let (d, cancel) = (self.d, &self.ctx.cancel);
        let sql = rows::select(plan, &paths.target, d, false, true);
        let map = index(self.target, &paths.target.db, &sql, plan, cancel)?;
        let sql = rows::select(plan, &paths.source, d, true, false);
        let [insert, update, delete] = take;
        let target = &mut *self.target;
        let db = paths.target.db.as_str();
        let mut found = walk(self.source, &paths.source.db, &sql, plan, map, cancel, |change| {
            if step == Step::Delete {
                return Ok(());
            }
            let required =
                |row: &[Value], written: fn(&rows::Column) -> bool| match rows::null_violation(plan, row, written) {
                    Some(column) => Err(trf(
                        "The source has NULL in {column}, which the target does not allow",
                        &[("column", column)],
                    )),
                    None => Ok(()),
                };
            let st = match change {
                Change::Insert(row) if insert => {
                    required(row, |c| c.insert || c.key)?;
                    Some(rows::insert(plan, &paths.target, d, row))
                }
                Change::Update(row) if update => {
                    required(row, |c| c.update)?;
                    rows::update(plan, &paths.target, d, row)
                }
                _ => None,
            };
            if let Some(st) = st {
                one_row(exec(target, db, &st.sql, &st.params, cancel)?)?;
                self.ctx.update(|p| p.rows += 1);
            }
            Ok(())
        })?;
        if step == Step::Delete && delete {
            if plan.self_referencing {
                // Rows reference each other: the later keys first.
                found
                    .deletions
                    .sort_by_cached_key(|k| k.iter().map(sort_key).collect::<Vec<_>>());
                found.deletions.reverse();
            }
            for key in &found.deletions {
                cancel.check().map_err(|e| e.message)?;
                let st = rows::delete(plan, &paths.target, d, key);
                let n = exec(self.target, db, &st.sql, &st.params, cancel)?;
                if n == 0 && !plan.guards.is_empty() {
                    let children: Vec<&str> = plan.guards.iter().map(|g| g.child.table.as_str()).collect();
                    return Err(trf(
                        "Rows in {tables} still belong to a row that would be deleted; deleting it would change them",
                        &[("tables", &children.join(", "))],
                    ));
                }
                one_row(n)?;
                self.ctx.update(|p| p.rows += 1);
            }
        }
        Ok(found)
    }

    /// One transaction: change, verify against the comparison, commit; else roll back.
    fn table(&mut self, expected: &Diff, paths: &Paths, step: Step, take: [bool; 3]) -> Result<(), String> {
        let (begin, commit, rollback) = match self.d {
            Dialect::MsSql => (
                "BEGIN TRANSACTION",
                "COMMIT TRANSACTION",
                "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
            ),
            _ => ("START TRANSACTION", "COMMIT", "ROLLBACK"),
        };
        let plan = &expected.plan;
        let identity = (self.d == Dialect::MsSql && plan.identity && step == Step::Write && take[INSERT]).then(|| {
            format!(
                "SET IDENTITY_INSERT {}.{}.{}",
                quote_ident(&paths.target.db, self.d),
                quote_ident(&paths.target.schema, self.d),
                quote_ident(&paths.target.table, self.d)
            )
        });
        if let Some(sql) = &identity {
            self.run(&format!("{sql} ON"))?;
        }
        let done = self.transaction(expected, paths, step, take, (begin, commit, rollback));
        if let Some(sql) = &identity {
            // Saved is saved: should this fail, the next table's ON fails and says so.
            let _ = self.run(&format!("{sql} OFF"));
        }
        done
    }

    fn transaction(
        &mut self,
        expected: &Diff,
        paths: &Paths,
        step: Step,
        take: [bool; 3],
        (begin, commit, rollback): (&str, &str, &str),
    ) -> Result<(), String> {
        self.run(begin)?;
        let checked = self.changes(&expected.plan, paths, step, take).and_then(|found| {
            let kinds: &[usize] = match step {
                Step::Write => &[INSERT, UPDATE],
                Step::Delete => &[DELETE],
            };
            let changed = kinds.iter().any(|k| {
                take.get(*k) == Some(&true)
                    && (found.counts.get(*k) != expected.counts.get(*k)
                        || found.fingerprint.get(*k) != expected.fingerprint.get(*k))
            });
            if changed {
                return Err(tr("The rows changed since the comparison. Compare again.").to_string());
            }
            if self.d == Dialect::MsSql {
                // A trigger may have ended the transaction.
                let n = query(self.target, &paths.target.db, "SELECT @@TRANCOUNT", &[])?;
                if !matches!(n.first().and_then(|r| r.first()), Some(Value::Int(1))) {
                    return Err(tr("A trigger ended the transaction; check the table").to_string());
                }
            }
            Ok(())
        });
        match checked {
            Ok(()) => self.run(commit).map_err(|e| {
                trf(
                    "It is not known whether the changes were saved. Compare again. ({error})",
                    &[("error", &e)],
                )
            }),
            Err(e) => {
                let _ = self.run(rollback);
                Err(e)
            }
        }
    }
}

/// Numbers by value, everything else by its text.
fn sort_key(v: &Value) -> (i128, String) {
    match v {
        Value::Int(i) => (i128::from(*i), String::new()),
        Value::UInt(u) => (i128::from(*u), String::new()),
        other => (0, other.display()),
    }
}

pub(crate) struct SyncSpec {
    pub source: Login,
    pub comparison: Arc<Comparison>,
    pub selection: Vec<Selection>,
}

pub(crate) fn sync_work(spec: SyncSpec, slot: SyncSlot) -> Work {
    Box::new(move |target, ctx| {
        let c = &spec.comparison;
        let d = c.dialect;
        let mut source = spec.source.connect()?;
        let source = source.as_mut();
        let (from, to) = (&c.source.1, &c.target.1);
        reading(source, from, d)?;
        reading(target, to, d)?;
        writing(target, to, d)?;
        let setup = Setup::read(source, target, from, to, d, ctx)?;
        let fail = |table: &str, why: String| {
            if let Ok(mut r) = slot.lock() {
                r.failed = Some((table.to_string(), why));
            }
            // The details may name values: they stay in the report.
            trf("Stopped at table {table}", &[("table", table)])
        };
        // Everything is checked before anything is written.
        let mut work = Vec::new();
        for s in &spec.selection {
            let Some(table) = c.tables.iter().find(|t| t.title() == s.table) else {
                return Err(fail(&s.table, tr("Unknown table").into()));
            };
            let Ok(diff) = &table.result else {
                return Err(fail(&s.table, tr("This table was not compared").into()));
            };
            let ignored = c.ignored.get(&s.table).cloned().unwrap_or_default();
            match setup.plan(&table.schema, &table.name, &ignored, d) {
                Ok((plan, paths)) if plan == diff.plan => work.push((s, diff, paths)),
                _ => {
                    return Err(fail(
                        &s.table,
                        tr("The structure changed since the comparison. Compare again.").into(),
                    ));
                }
            }
        }
        let plans: Vec<&Plan> = work.iter().map(|w| &w.1.plan).collect();
        let order = rows::parents_first(&plans, &setup.references);
        let steps = order
            .iter()
            .map(|i| (*i, Step::Write))
            .chain(order.iter().rev().map(|i| (*i, Step::Delete)));
        let mut apply = Apply { source, target, ctx, d };
        for (i, step) in steps {
            let Some((s, diff, paths)) = work.get(i) else { continue };
            let wanted: &[usize] = match step {
                Step::Write => &[INSERT, UPDATE],
                Step::Delete => &[DELETE],
            };
            let mut take = s.take;
            take[INSERT] &= !diff.plan.no_insert;
            take[DELETE] &= !diff.plan.no_delete;
            let n = |k: &usize| {
                if take.get(*k) == Some(&true) {
                    diff.counts.get(*k).copied().unwrap_or(0)
                } else {
                    0
                }
            };
            if wanted.iter().map(n).sum::<u64>() == 0 {
                continue;
            }
            ctx.cancel.check().map_err(|e| e.message)?;
            ctx.update(|p| p.step = s.table.clone());
            apply.table(diff, paths, step, take).map_err(|e| fail(&s.table, e))?;
            if let Ok(mut r) = slot.lock() {
                for k in wanted {
                    let add = n(k);
                    if let Some(total) = r.changed.get_mut(*k) {
                        *total += add;
                    }
                }
            }
        }
        let done = slot
            .lock()
            .map(|mut r| {
                r.finished = true;
                r.changed
            })
            .unwrap_or_default();
        Ok(Finished {
            summary: trf(
                "{i} rows inserted, {u} updated, {d} deleted",
                &[
                    ("i", &done[INSERT].to_string()),
                    ("u", &done[UPDATE].to_string()),
                    ("d", &done[DELETE].to_string()),
                ],
            ),
            error_log: String::new(),
        })
    })
}

/// Which note a column left out carries, in the user's language.
pub fn note_text(n: Note) -> &'static str {
    match n {
        Note::Ignored => tr("left out by you"),
        Note::Unsupported => tr("type cannot be copied safely"),
        Note::Identity => tr("identity cannot be updated"),
        Note::Cascades => tr("changing it would change other tables"),
    }
}
