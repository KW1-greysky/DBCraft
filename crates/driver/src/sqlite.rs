//! SQLite through `rusqlite` (bundled library): one database file, no server.
//!
//! The file must exist: nothing is created by a mistyped path. Extensions are never loaded, the
//! schema of the file is not trusted (a foreign file cannot call functions from its views or
//! triggers that could do harm) and the file cannot be corrupted through `PRAGMA writable_schema`.
//!
//! Agents get a connection of their own that opens the file read only. While their statement is
//! prepared an authorizer allows reading and nothing else, and refuses redacted columns wherever
//! they are read from: the check of the text cannot see that `u.'password'` or a column of a
//! view is one.
//!
//! Schema changes that `ALTER TABLE` cannot do build the table anew ([`Connection::change_schema`]):
//! foreign keys off, one transaction, row counts, foreign keys and views checked before the commit.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use dbcraft_core::{
    ColumnInfo, ConnConfig, ForeignKeyInfo, IndexInfo, Limits, ObjectList, ObjectPath, Outcome, ResultSet, ServerInfo,
    TableInfo, Value,
};
use dbcraft_sql::sqlite::{SPECIAL_INDEX, UNIQUE_CONSTRAINT, parse_table};
use dbcraft_sql::{Dialect, TokenKind, quote_ident, split_statements, tokenize};
use rusqlite::config::DbConfig;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{OpenFlags, Statement};

use crate::{
    CATALOG_ROWS, CATALOG_TOO_MUCH, CancelToken, Connection, DriverError, ErrorKind, Result, RowSink, SchemaChange,
};

/// Binary values: how many leading bytes are kept for the hex preview.
const BYTES_HEAD: usize = 64;
/// Largest value SQLite handles at all; bigger ones end in an error.
const HARD_MAX: i32 = 256 * 1024 * 1024;
const AGENT_MAX: i32 = 16 * 1024 * 1024;
/// Waiting for a lock another program holds. Not cancellable, so short.
const BUSY: Duration = Duration::from_secs(6);
const D: Dialect = Dialect::Sqlite;

const STOP_CANCEL: u8 = 1;
const STOP_TIME: u8 = 2;

fn err(kind: ErrorKind, msg: impl Into<String>) -> DriverError {
    DriverError::new(kind, msg)
}

fn map_err(e: rusqlite::Error) -> DriverError {
    use rusqlite::ffi::ErrorCode as C;
    match &e {
        rusqlite::Error::SqliteFailure(f, msg) => {
            let text = msg.clone().unwrap_or_else(|| f.to_string());
            match f.code {
                C::OperationInterrupted => err(ErrorKind::Cancelled, "cancelled"),
                C::DatabaseBusy | C::DatabaseLocked => err(
                    ErrorKind::Query,
                    format!("{text} (another program or tab is writing to the database)"),
                ),
                C::CannotOpen | C::NotADatabase => err(ErrorKind::Connect, text),
                C::AuthorizationForStatementDenied => err(ErrorKind::Query, format!("not allowed: {text}")),
                _ => err(ErrorKind::Query, text),
            }
        }
        rusqlite::Error::SqlInputError { msg, .. } => err(ErrorKind::Query, msg.clone()),
        _ => err(ErrorKind::Query, e.to_string()),
    }
}

/// What identifies the file behind a path, to notice that it was replaced.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn identity(path: &Path) -> Option<(u64, u64)> {
    path.exists().then_some((0, 0))
}

pub struct SqliteConn {
    conn: rusqlite::Connection,
    info: ServerInfo,
    path: PathBuf,
    identity: Option<(u64, u64)>,
    /// Column patterns an agent must not read; `None` = not an agent's connection.
    agent: Option<Vec<String>>,
}

impl SqliteConn {
    pub fn open(cfg: &ConnConfig) -> Result<Self> {
        Self::open_as(cfg, false)
    }

    /// Read only, with the authorizer around agent statements.
    pub fn open_agent(cfg: &ConnConfig) -> Result<Self> {
        Self::open_as(cfg, true)
    }

    fn open_as(cfg: &ConnConfig, agent: bool) -> Result<Self> {
        let path = PathBuf::from(cfg.file.trim());
        if cfg.file.trim().is_empty() {
            return Err(err(ErrorKind::Connect, "No database file chosen"));
        }
        // An absolute path can never be read as a `file:` URI or `:memory:`.
        if !path.is_absolute() {
            return Err(err(ErrorKind::Connect, "The database file needs its full path"));
        }
        if !path.is_file() {
            return Err(err(
                ErrorKind::Connect,
                format!("The file {} does not exist", path.display()),
            ));
        }
        let access = if agent {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let conn =
            rusqlite::Connection::open_with_flags(&path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(map_err)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
            .map_err(map_err)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
            .map_err(map_err)?;
        conn.busy_timeout(BUSY).map_err(map_err)?;
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, if agent { AGENT_MAX } else { HARD_MAX })
            .map_err(map_err)?;
        conn.execute_batch("PRAGMA foreign_keys = ON").map_err(map_err)?;
        if agent {
            conn.execute_batch("PRAGMA query_only = ON").map_err(map_err)?;
        }
        // Opening reads nothing yet; this fails for a file that is no database.
        conn.query_row("PRAGMA schema_version", [], |_| Ok(()))
            .map_err(map_err)?;
        Ok(Self {
            conn,
            info: ServerInfo {
                version: format!("SQLite {}", rusqlite::version()),
                tls: None,
                tls_verified: false,
                demo: false,
            },
            identity: identity(&path),
            path,
            agent: agent.then(|| cfg.redact.clone()),
        })
    }

    /// All rows of a small internal query.
    fn rows(&self, sql: &str, params: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        let mut st = self.conn.prepare(sql).map_err(map_err)?;
        let n = st.column_count();
        for (i, p) in params.iter().enumerate() {
            st.raw_bind_parameter(i + 1, p).map_err(map_err)?;
        }
        let mut rows = st.raw_query();
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(map_err)? {
            if out.len() >= CATALOG_ROWS {
                return Err(err(ErrorKind::Query, CATALOG_TOO_MUCH));
            }
            let mut cells = Vec::with_capacity(n);
            for i in 0..n {
                cells.push(match row.get_ref(i).map_err(map_err)? {
                    ValueRef::Null => None,
                    ValueRef::Integer(v) => Some(v.to_string()),
                    ValueRef::Real(v) => Some(v.to_string()),
                    ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
                });
            }
            out.push(cells);
        }
        Ok(out)
    }

    fn number(&self, sql: &str, params: &[&str]) -> Result<u64> {
        Ok(self
            .rows(sql, params)?
            .first()
            .and_then(|r| r.first())
            .and_then(|c| c.as_deref())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0))
    }

    /// The `CREATE` text of a table or view.
    fn definition(&self, name: &str) -> Result<(String, String)> {
        self.rows(
            "SELECT type, sql FROM main.sqlite_schema WHERE name = ?1 AND type IN ('table', 'view')",
            &[name],
        )?
        .into_iter()
        .next()
        .map(|r| (cell(&r, 0), cell(&r, 1)))
        .ok_or_else(|| err(ErrorKind::NotFound, format!("No table or view {name}")))
    }

    /// Rows as `ANALYZE` counted them; 0 = not known (never a `COUNT(*)`).
    fn estimate(&self, table: &str) -> u64 {
        self.rows("SELECT stat FROM main.sqlite_stat1 WHERE tbl = ?1 LIMIT 1", &[table])
            .ok()
            .and_then(|r| r.first().and_then(|r| r.first().cloned().flatten()))
            .and_then(|s| s.split_whitespace().next().and_then(|n| n.parse().ok()))
            .unwrap_or(0)
    }

    fn primary_key(&self, table: &str) -> Result<Vec<String>> {
        Ok(self
            .rows(
                "SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE pk > 0 ORDER BY pk",
                &[table],
            )?
            .iter()
            .map(|r| cell(r, 0))
            .collect())
    }

    fn table(&self, path: &ObjectPath) -> Result<TableInfo> {
        let name = path.table.as_str();
        let (kind, sql) = self.definition(name)?;
        let view = kind == "view";
        let mut parsed = if view { Default::default() } else { parse_table(&sql) };
        let raw = self.rows(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, 'main')",
            &[name],
        )?;
        let keys = raw.iter().filter(|r| cell(r, 4) != "0").count();
        let mut columns = Vec::with_capacity(raw.len());
        for r in &raw {
            // 1: hidden column of a virtual table; 2 and 3: generated.
            let hidden = cell(r, 5);
            if hidden == "1" {
                continue;
            }
            let column = cell(r, 0);
            let ty = cell(r, 1);
            let pk = cell(r, 4) != "0";
            let rowid = pk && keys == 1 && ty.eq_ignore_ascii_case("INTEGER");
            let generated = parsed.generated.iter().find(|g| g.0 == column);
            if matches!(hidden.as_str(), "2" | "3") && generated.is_none() && parsed.blocked.is_empty() {
                parsed.blocked = format!("the expression of column {column} is not understood");
            }
            columns.push(ColumnInfo {
                nullable: cell(r, 2) == "0" && !rowid,
                default: r.get(3).cloned().flatten().unwrap_or_default(),
                pk,
                auto: rowid && parsed.autoincrement,
                generated: generated.map_or_else(
                    || if hidden == "0" { String::new() } else { "…".into() },
                    |g| g.1.clone(),
                ),
                stored: hidden == "3",
                collation: parsed
                    .collations
                    .iter()
                    .find(|c| c.0 == column)
                    .map_or_else(String::new, |c| c.1.clone()),
                name: column,
                ty,
                ..ColumnInfo::default()
            });
        }
        let mut indexes = Vec::new();
        let pk = self.primary_key(name)?;
        if !pk.is_empty() {
            indexes.push(IndexInfo {
                options: Vec::new(),
                tail: String::new(),
                name: "PRIMARY".into(),
                columns: pk,
                unique: true,
                primary: true,
                kind: String::new(),
            });
        }
        for r in self.rows(
            "SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1, 'main') ORDER BY seq DESC",
            &[name],
        )? {
            let (index, origin) = (cell(&r, 0), cell(&r, 2));
            if origin == "pk" {
                continue;
            }
            let mut special = cell(&r, 3) != "0";
            let mut list = Vec::new();
            for c in self.rows(
                "SELECT name, \"desc\", coll FROM pragma_index_xinfo(?1, 'main') WHERE \"key\" = 1 ORDER BY seqno",
                &[&index],
            )? {
                match c.first().cloned().flatten() {
                    Some(column) => {
                        let wanted = columns
                            .iter()
                            .find(|x| x.name == column)
                            .map(|x| x.collation.clone())
                            .filter(|c| !c.is_empty())
                            .unwrap_or_else(|| "BINARY".into());
                        special |= cell(&c, 1) != "0" || !cell(&c, 2).eq_ignore_ascii_case(&wanted);
                        list.push(column);
                    }
                    // An expression.
                    None => special = true,
                }
            }
            indexes.push(IndexInfo {
                options: Vec::new(),
                tail: String::new(),
                unique: cell(&r, 1) != "0",
                primary: false,
                kind: if origin == "u" {
                    UNIQUE_CONSTRAINT.into()
                } else if special {
                    SPECIAL_INDEX.into()
                } else {
                    String::new()
                },
                name: index,
                columns: list,
            });
        }
        let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
        let mut last_id = String::new();
        for r in self.rows(
            "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete FROM pragma_foreign_key_list(?1, 'main') \
             ORDER BY id, seq",
            &[name],
        )? {
            let (id, target, from) = (cell(&r, 0), cell(&r, 1), cell(&r, 2));
            let to = r.get(3).cloned().flatten();
            if id != last_id || foreign_keys.is_empty() {
                // SQLite keeps no names; these are for the designer only.
                foreign_keys.push(ForeignKeyInfo {
                    name: format!("fk_{name}_{id}"),
                    ref_table: target,
                    on_update: cell(&r, 4),
                    on_delete: cell(&r, 5),
                    ..ForeignKeyInfo::default()
                });
                last_id = id;
            }
            if let Some(f) = foreign_keys.last_mut() {
                f.columns.push(from);
                if let Some(to) = to {
                    f.ref_columns.push(to);
                }
            }
        }
        // `REFERENCES parent` without columns means its primary key.
        for f in &mut foreign_keys {
            if f.ref_columns.is_empty() {
                f.ref_columns = self.primary_key(&f.ref_table)?;
            }
        }
        Ok(TableInfo {
            path: path.clone(),
            rows_estimate: self.estimate(name),
            columns,
            indexes,
            foreign_keys,
            checks: parsed.checks,
            comment: String::new(),
            rebuild_blocked: parsed.blocked,
        })
    }

    /// Stop the statement when cancelled or out of time; the flag says which it was.
    fn watch(&mut self, cancel: &CancelToken, timeout_ms: u64) -> Result<Arc<AtomicU8>> {
        let why = Arc::new(AtomicU8::new(0));
        let (flag, cancel) = (why.clone(), cancel.clone());
        let end = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
        self.conn
            .progress_handler(
                1000,
                Some(move || {
                    let stop = if cancel.is_cancelled() {
                        STOP_CANCEL
                    } else if end.is_some_and(|e| Instant::now() >= e) {
                        STOP_TIME
                    } else {
                        return false;
                    };
                    flag.store(stop, Ordering::SeqCst);
                    true
                }),
            )
            .map_err(map_err)?;
        Ok(why)
    }

    fn unwatch(&mut self) {
        // Removing a handler cannot fail in a way that matters: the next statement sets its own.
        let _ = self.conn.progress_handler(0, None::<fn() -> bool>);
    }

    fn run(&mut self, sql: &str, params: &[Value], limits: &Limits, cancel: &CancelToken) -> Result<Outcome> {
        cancel.check()?;
        single(sql)?;
        let why = self.watch(cancel, limits.timeout_ms)?;
        let result = run_statement(&self.conn, sql, params, limits, cancel);
        self.unwatch();
        result.map_err(|e| {
            if e.kind == ErrorKind::Cancelled && why.load(Ordering::SeqCst) == STOP_TIME {
                err(
                    ErrorKind::Cancelled,
                    format!("Stopped after the time limit of {} s", limits.timeout_ms / 1000),
                )
            } else {
                e
            }
        })
    }

    /// Columns an agent may not read: redacted ones and generated ones next to them (their
    /// expression may show the value). And whether the file has columns to protect at all.
    fn secrets(&self, patterns: &[String]) -> Result<Secrets> {
        let mut out = Secrets {
            patterns: patterns.to_vec(),
            ..Secrets::default()
        };
        if patterns.is_empty() {
            return Ok(out);
        }
        for r in self.rows(
            "SELECT m.name, x.name, x.hidden FROM main.sqlite_schema m, pragma_table_xinfo(m.name, 'main') x \
             WHERE m.type = 'table'",
            &[],
        )? {
            let (table, column) = (cell(&r, 0).to_ascii_lowercase(), cell(&r, 1));
            if out.is_redacted(&column) {
                out.tables.insert(table.clone());
            }
            if matches!(cell(&r, 2).as_str(), "2" | "3") {
                out.generated.insert((table, column.to_ascii_lowercase()));
            }
        }
        // Full-text and other virtual tables keep copies under other names.
        for r in self.rows(
            "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type IN ('virtual', 'shadow')",
            &[],
        )? {
            out.opaque.insert(cell(&r, 0).to_ascii_lowercase());
        }
        Ok(out)
    }

    fn views_that_work(&self) -> Result<BTreeSet<String>> {
        Ok(self
            .rows("SELECT name FROM main.sqlite_schema WHERE type = 'view'", &[])?
            .iter()
            .map(|r| cell(r, 0))
            .filter(|v| {
                self.conn
                    .prepare(&format!("SELECT * FROM main.{}", quote_ident(v, D)))
                    .is_ok()
            })
            .collect())
    }

    fn foreign_key_breaks(&self) -> Result<u64> {
        self.number("SELECT count(*) FROM pragma_foreign_key_check", &[])
    }

    fn batch(&self, sql: &str) -> Result<()> {
        self.conn.execute_batch(sql).map_err(map_err)
    }

    fn one(&self, sql: &str) -> Result<()> {
        single(sql)?;
        let mut st = self.conn.prepare(sql).map_err(map_err)?;
        st.raw_execute().map_err(map_err)?;
        Ok(())
    }

    /// The statements of a change, inside the open transaction.
    fn apply(&mut self, expected: &TableInfo, plan: &dbcraft_sql::sqlite::Plan) -> Result<()> {
        let now = self.table(&expected.path)?;
        let comparable = |t: &TableInfo| TableInfo {
            rows_estimate: 0,
            ..t.clone()
        };
        if comparable(&now) != comparable(expected) {
            return Err(err(
                ErrorKind::Query,
                "The table changed since the designer read it: reload and try again",
            ));
        }
        let Some(rebuild) = &plan.rebuild else {
            for sql in &plan.statements {
                self.one(sql)?;
            }
            return Ok(());
        };
        if !now.rebuild_blocked.is_empty() {
            return Err(err(
                ErrorKind::Unsupported,
                format!("This table cannot be rebuilt: {}", now.rebuild_blocked),
            ));
        }
        let count = format!("SELECT count(*) FROM main.{}", quote_ident(&rebuild.table, D));
        let rows_before = self.number(&count, &[])?;
        let breaks_before = self.foreign_key_breaks()?;
        let views_before = self.views_that_work()?;
        let (renames, rest) = plan.statements.split_at(rebuild.renames.min(plan.statements.len()));
        // With the legacy behaviour off, renaming also rewrites views, triggers and indexes.
        for sql in renames {
            self.one(sql)?;
        }
        let table = rebuild.new_table.as_str();
        let mut replay = Vec::new();
        for r in self.rows(
            "SELECT type, name, sql FROM main.sqlite_schema WHERE tbl_name = ?1 AND sql IS NOT NULL \
             AND type IN ('index', 'trigger')",
            &[table],
        )? {
            if cell(&r, 0) == "trigger" || rebuild.keep_indexes.contains(&cell(&r, 1)) {
                replay.push(cell(&r, 2));
            }
        }
        let has_sequence = self.number(
            "SELECT count(*) FROM main.sqlite_schema WHERE name = 'sqlite_sequence'",
            &[],
        )? > 0;
        let sequence = if has_sequence {
            self.number("SELECT max(seq) FROM main.sqlite_sequence WHERE name = ?1", &[table])?
        } else {
            0
        };
        // Now views naming the table stay as they are while it is swapped.
        self.batch("PRAGMA legacy_alter_table = ON")?;
        for sql in rest.iter().chain(&replay) {
            self.one(sql)?;
        }
        // Deleted ids must not be handed out again.
        if sequence > 0 && parse_table(&self.definition(table)?.1).autoincrement {
            let seq = sequence.to_string();
            self.rows(
                "UPDATE main.sqlite_sequence SET seq = max(seq, CAST(?2 AS INTEGER)) WHERE name = ?1",
                &[table, &seq],
            )?;
            self.rows(
                "INSERT INTO main.sqlite_sequence (name, seq) SELECT ?1, CAST(?2 AS INTEGER) \
                 WHERE NOT EXISTS (SELECT 1 FROM main.sqlite_sequence WHERE name = ?1)",
                &[table, &seq],
            )?;
        }
        let rows_after = self.number(&format!("SELECT count(*) FROM main.{}", quote_ident(table, D)), &[])?;
        if rows_after != rows_before {
            return Err(err(
                ErrorKind::Query,
                format!("The rebuilt table has {rows_after} rows instead of {rows_before}; nothing was changed"),
            ));
        }
        if self.foreign_key_breaks()? > breaks_before {
            return Err(err(
                ErrorKind::Query,
                "The change would break foreign keys; nothing was changed",
            ));
        }
        let views_after = self.views_that_work()?;
        if let Some(v) = views_before.iter().find(|v| !views_after.contains(*v)) {
            return Err(err(
                ErrorKind::Query,
                format!("The view {v} would stop working; nothing was changed"),
            ));
        }
        Ok(())
    }

    /// Tables with a foreign key to `name` (not itself).
    fn referrers(&self, name: &str) -> Result<Vec<String>> {
        Ok(self
            .rows(
                "SELECT DISTINCT m.name FROM main.sqlite_schema m, pragma_foreign_key_list(m.name, 'main') f \
                 WHERE m.type = 'table' AND lower(f.\"table\") = lower(?1) AND lower(m.name) <> lower(?1)",
                &[name],
            )?
            .iter()
            .map(|r| cell(r, 0))
            .collect())
    }
}

fn cell(row: &[Option<String>], i: usize) -> String {
    row.get(i).cloned().flatten().unwrap_or_default()
}

/// Preparing a text with two statements prepares the second one too, and a `PRAGMA` there
/// already takes effect: refuse before SQLite sees it.
fn single(sql: &str) -> Result<()> {
    if split_statements(sql, D).len() > 1 {
        return Err(err(ErrorKind::Query, "Only one statement at a time"));
    }
    Ok(())
}

fn bind(st: &mut Statement, params: &[Value]) -> Result<()> {
    if st.parameter_count() != params.len() {
        return Err(err(ErrorKind::Query, "The statement has parameters that have no value"));
    }
    for (i, v) in params.iter().enumerate() {
        let i = i + 1;
        match v {
            Value::Null => st.raw_bind_parameter(i, rusqlite::types::Null),
            Value::Int(n) => st.raw_bind_parameter(i, n),
            Value::UInt(n) => {
                let n = i64::try_from(*n).map_err(|_| err(ErrorKind::Query, "The number is too large for SQLite"))?;
                st.raw_bind_parameter(i, n)
            }
            Value::Float(f) => st.raw_bind_parameter(i, f),
            Value::Bool(b) => st.raw_bind_parameter(i, b),
            Value::Dec(s) | Value::Text(s) | Value::DateTime(s) => st.raw_bind_parameter(i, s),
            Value::Bytes { len, head } if *len == head.len() as u64 => st.raw_bind_parameter(i, head),
            Value::Bytes { .. } => {
                return Err(err(
                    ErrorKind::Unsupported,
                    "Binary values can only be written when they were read completely",
                ));
            }
        }
        .map_err(map_err)?;
    }
    Ok(())
}

/// A cell; `max` cuts text and binary values without copying them first. The flag: was cut.
fn value(v: ValueRef, date: bool, head: usize, max: usize) -> (Value, bool) {
    match v {
        ValueRef::Null => (Value::Null, false),
        ValueRef::Integer(n) => (Value::Int(n), false),
        ValueRef::Real(f) => (Value::Float(f), false),
        ValueRef::Blob(b) => (
            Value::Bytes {
                len: b.len() as u64,
                head: b.get(..head.min(b.len())).unwrap_or_default().to_vec(),
            },
            false,
        ),
        ValueRef::Text(t) => {
            let cut = t.len() > max;
            let mut part = t.get(..max.min(t.len())).unwrap_or_default();
            if cut {
                // Not in the middle of a character.
                while let Err(e) = std::str::from_utf8(part) {
                    if e.error_len().is_some() || part.is_empty() {
                        break;
                    }
                    part = part.get(..part.len() - 1).unwrap_or_default();
                }
            }
            match std::str::from_utf8(part) {
                Ok(s) => {
                    let mut s = s.to_string();
                    if cut {
                        s.push('…');
                    }
                    let v = if date { Value::DateTime(s) } else { Value::Text(s) };
                    (v, cut)
                }
                // Text that is no UTF-8 stays bytes: never changed silently.
                Err(_) => (
                    Value::Bytes {
                        len: t.len() as u64,
                        head: t.get(..head.min(t.len())).unwrap_or_default().to_vec(),
                    },
                    false,
                ),
            }
        }
    }
}

fn header(st: &Statement) -> (Vec<String>, Vec<String>) {
    st.columns()
        .map(|c| {
            (
                c.name().to_string(),
                c.decl_type().unwrap_or_default().to_ascii_lowercase(),
            )
        })
        .unzip()
}

fn is_date(ty: &str) -> bool {
    ty.contains("date") || ty.contains("time")
}

/// Does the statement change rows (then `changes()` counts them)?
fn changes_rows(sql: &str) -> bool {
    let first = tokenize(sql, D)
        .into_iter()
        .find(|t| matches!(t.kind, TokenKind::Keyword | TokenKind::Ident))
        .and_then(|t| sql.get(t.range))
        .map(str::to_ascii_uppercase);
    matches!(
        first.as_deref(),
        Some("INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "WITH")
    )
}

fn run_statement(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[Value],
    limits: &Limits,
    cancel: &CancelToken,
) -> Result<Outcome> {
    // Only comments or nothing.
    if split_statements(sql, D).is_empty() {
        return Ok(Outcome::Ok);
    }
    let mut st = conn.prepare(sql).map_err(map_err)?;
    bind(&mut st, params)?;
    if st.column_count() == 0 {
        st.raw_execute().map_err(map_err)?;
        return Ok(if changes_rows(sql) {
            Outcome::Affected { rows: conn.changes() }
        } else {
            Outcome::Ok
        });
    }
    let (columns, types) = header(&st);
    let mut rs = ResultSet {
        columns,
        types,
        ..Default::default()
    };
    let mut rows = st.raw_query();
    while let Some(row) = rows.next().map_err(map_err)? {
        cancel.check()?;
        if rs.rows.len() >= limits.max_rows {
            rs.truncated = true;
            // `… RETURNING` has written everything by its first row, so stopping is safe.
            break;
        }
        let mut out = Vec::with_capacity(rs.columns.len());
        for (i, ty) in rs.types.iter().enumerate() {
            let (v, cut) = value(
                row.get_ref(i).map_err(map_err)?,
                is_date(ty),
                BYTES_HEAD.min(limits.max_cell_bytes),
                limits.max_cell_bytes,
            );
            rs.cells_cut |= cut;
            out.push(v);
        }
        rs.rows.push(out);
    }
    Ok(Outcome::Rows(rs))
}

/// What an agent's statement must not reach.
#[derive(Clone, Debug, Default)]
struct Secrets {
    patterns: Vec<String>,
    /// Tables with a redacted column (lower case).
    tables: HashSet<String>,
    /// Generated columns (table, column), lower case.
    generated: HashSet<(String, String)>,
    opaque: HashSet<String>,
}

impl Secrets {
    fn is_redacted(&self, column: &str) -> bool {
        self.patterns.iter().any(|p| dbcraft_core::glob_match(p, column))
    }

    /// Reading and nothing else; everything unknown is refused.
    fn allow(&self, ctx: &AuthContext) -> Authorization {
        match ctx.action {
            AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
            AuthAction::Function { function_name } => {
                if function_name.eq_ignore_ascii_case("load_extension") {
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }
            AuthAction::Read {
                table_name,
                column_name,
            } => {
                let table = table_name.to_ascii_lowercase();
                let column = column_name.to_ascii_lowercase();
                let own = table.starts_with("sqlite_") || table.starts_with("pragma_") || table == "dbstat";
                let hidden = !self.patterns.is_empty()
                    && (self.is_redacted(&column)
                        || (self.tables.contains(&table) && self.generated.contains(&(table.clone(), column)))
                        || self.opaque.contains(&table));
                if own || hidden {
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }
            _ => Authorization::Deny,
        }
    }
}

impl Connection for SqliteConn {
    fn info(&self) -> &ServerInfo {
        &self.info
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["main".into()])
    }

    fn schemas(&mut self, _db: &str) -> Result<Vec<String>> {
        Ok(vec![String::new()])
    }

    fn objects(&mut self, _db: &str, _schema: &str) -> Result<ObjectList> {
        let mut list = ObjectList::default();
        let shadow: BTreeMap<String, String> = self
            .rows("SELECT name, type FROM pragma_table_list WHERE schema = 'main'", &[])?
            .iter()
            .map(|r| (cell(r, 0), cell(r, 1)))
            .collect();
        for r in self.rows(
            "SELECT type, name FROM main.sqlite_schema WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
            &[],
        )? {
            let name = cell(&r, 1);
            match cell(&r, 0).as_str() {
                "table" if shadow.get(&name).is_none_or(|t| t != "shadow") => {
                    let rows = self.estimate(&name);
                    list.tables.push((name, rows));
                }
                "view" => list.views.push(name),
                "trigger" => list.triggers.push(name),
                _ => {}
            }
        }
        Ok(list)
    }

    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo> {
        self.table(path)
    }

    fn ddl(&mut self, path: &ObjectPath) -> Result<String> {
        let rows = self.rows(
            "SELECT sql FROM main.sqlite_schema WHERE (name = ?1 OR tbl_name = ?1) AND sql IS NOT NULL \
             ORDER BY (name <> ?1), type, name",
            &[&path.table],
        )?;
        if rows.is_empty() {
            return Err(err(ErrorKind::NotFound, format!("No object {}", path.table)));
        }
        Ok(rows
            .iter()
            .map(|r| format!("{};", cell(r, 0)))
            .collect::<Vec<_>>()
            .join("\n\n"))
    }

    fn execute(
        &mut self,
        _db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome> {
        self.run(sql, params, limits, cancel)
    }

    fn execute_single(&mut self, _db: &str, sql: &str, limits: &Limits, cancel: &CancelToken) -> Result<Outcome> {
        let Some(patterns) = self.agent.clone() else {
            return self.run(sql, &[], limits, cancel);
        };
        let secrets = self.secrets(&patterns)?;
        self.conn
            .authorizer(Some(move |ctx: AuthContext<'_>| secrets.allow(&ctx)))
            .map_err(map_err)?;
        let result = self.run(sql, &[], limits, cancel);
        self.conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .map_err(map_err)?;
        result
    }

    fn stream(
        &mut self,
        _db: &str,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
        sink: &mut dyn RowSink,
    ) -> Result<u64> {
        cancel.check()?;
        single(sql)?;
        self.watch(cancel, 0)?;
        let result = stream_statement(&self.conn, sql, params, cancel, sink);
        self.unwatch();
        result
    }

    fn ping(&mut self) -> Result<()> {
        // SQLite goes on writing into a file that was replaced or deleted.
        if identity(&self.path) != self.identity {
            return Err(err(
                ErrorKind::Connect,
                "The database file was moved, replaced or deleted",
            ));
        }
        Ok(())
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(!self.conn.is_autocommit())
    }

    fn change_schema(&mut self, change: &SchemaChange) -> Result<()> {
        if !self.conn.is_autocommit() {
            return Err(err(ErrorKind::Query, "A transaction is open: end it first"));
        }
        let result = match change {
            SchemaChange::Alter { expected, plan } => {
                if plan.rebuild.is_some() {
                    // Must be set outside a transaction, else dropping the old table would
                    // delete the rows that reference it.
                    self.batch("PRAGMA foreign_keys = OFF")?;
                    if self.number("PRAGMA foreign_keys", &[])? != 0 {
                        return Err(err(ErrorKind::Query, "Foreign keys could not be switched off"));
                    }
                }
                self.batch("BEGIN IMMEDIATE")
                    .and_then(|()| self.apply(expected, plan))
                    .and_then(|()| self.batch("COMMIT"))
            }
            SchemaChange::Remove { table, keep_table } => self.batch("BEGIN IMMEDIATE").and_then(|()| {
                let others = self.referrers(table)?;
                if !others.is_empty() {
                    return Err(err(
                        ErrorKind::Query,
                        format!("Other tables reference this one: {}", others.join(", ")),
                    ));
                }
                let name = quote_ident(table, D);
                self.one(&if *keep_table {
                    format!("DELETE FROM main.{name}")
                } else {
                    format!("DROP TABLE main.{name}")
                })?;
                self.batch("COMMIT")
            }),
        };
        if result.is_err() && !self.conn.is_autocommit() {
            let _ = self.batch("ROLLBACK");
        }
        // The connection stays usable only in its normal state.
        self.batch("PRAGMA legacy_alter_table = OFF; PRAGMA foreign_keys = ON")
            .map_err(|e| err(ErrorKind::Connect, e.message))?;
        result
    }
}

fn stream_statement(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[Value],
    cancel: &CancelToken,
    sink: &mut dyn RowSink,
) -> Result<u64> {
    let mut st = conn.prepare(sql).map_err(map_err)?;
    bind(&mut st, params)?;
    if st.column_count() == 0 {
        st.raw_execute().map_err(map_err)?;
        return Ok(0);
    }
    let (columns, types) = header(&st);
    sink.columns(&columns, &types)?;
    let mut rows = st.raw_query();
    let mut n = 0;
    while let Some(row) = rows.next().map_err(map_err)? {
        cancel.check()?;
        let mut out = Vec::with_capacity(columns.len());
        for (i, ty) in types.iter().enumerate() {
            let cell = row.get_ref(i).map_err(map_err)?;
            if let ValueRef::Text(b) | ValueRef::Blob(b) = cell
                && b.len() > crate::STREAM_CELL_MAX
            {
                return Err(crate::cell_too_large(
                    columns.get(i).map_or("", String::as_str),
                    b.len(),
                ));
            }
            out.push(value(cell, is_date(ty), usize::MAX, usize::MAX).0);
        }
        sink.row(out)?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
#[path = "sqlite_tests.rs"]
mod tests;
