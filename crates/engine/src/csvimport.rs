//! CSV import into an existing table (KONZEPT 9.12), as a job on its own connection. The file
//! is read in chunks (any size), file columns go to table columns by header name (or position,
//! or an explicit list), values are sent as parameters in multi-row INSERTs.
//!
//! Transactions: one for the whole file (default; any error rolls everything back), or blocks
//! of [`BLOCK_ROWS`] rows each committed on its own (a failed block is rolled back, its lines
//! go to `<file>.errors.log`, the job goes on). The log names lines and the server's message;
//! rows are not copied into it (the server's message may quote one value).
//!
//! Against silent garbage: an empty field goes in as NULL for every column that is not text
//! (SQL Server would make `''` a 0 or 1900-01-01), MySQL runs with `STRICT_ALL_TABLES`, SQL
//! Server reads dates as year-month-day, binary columns take `0x…` hex (as the export writes
//! them).

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use dbcraft_core::{ColumnInfo, Limits, ObjectPath, Outcome, TableInfo, Value};
use dbcraft_driver::{CancelToken, Connection, ErrorKind};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::csv::{self, CsvError, Field, Record};
use dbcraft_sql::{Dialect, generate};

use crate::export::Target;
use crate::jobs::{Finished, JobCtx, Work};
use crate::sqlfile::log_path;
use crate::textfile::Decoder;

/// Bytes read at a time.
const CHUNK: usize = 1024 * 1024;
/// Largest single record (one row of the file).
pub const MAX_RECORD: usize = 16 * 1024 * 1024;
/// Rows per transaction in block mode.
pub const BLOCK_ROWS: u64 = 1000;
/// Rows the preview shows.
pub const PREVIEW_ROWS: usize = 100;
/// The preview reads at most this much of the file.
const PREVIEW_BYTES: usize = 4 * 1024 * 1024;
/// Characters per cell in the preview.
const PREVIEW_CELL: usize = 200;
/// T-SQL: rows in one VALUES list, parameters in one request (2100, some kept for the driver).
const MSSQL_MAX_ROWS: usize = 1000;
const MSSQL_MAX_PARAMS: usize = 2000;
/// MySQL: placeholders in one prepared statement.
const MYSQL_MAX_PARAMS: usize = 65_535;
const SQLITE_MAX_PARAMS: usize = 32_766;
/// Bytes of values in one INSERT (MySQL: also at most half of `max_allowed_packet`).
const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_LOG_ENTRIES: usize = 10_000;

#[derive(Clone, Debug)]
pub struct ImportSpec {
    pub path: PathBuf,
    pub table: ObjectPath,
    pub dialect: Dialect,
    /// `None` = guess from the first line.
    pub delimiter: Option<u8>,
    /// The first record holds column names.
    pub header: bool,
    /// Target column per file column (`None` = skip); `None` = by header name, or by position
    /// without a header.
    pub columns: Option<Vec<Option<String>>>,
    /// An unquoted empty field is NULL (quoted `""` stays empty text).
    pub empty_is_null: bool,
    /// Blocks of [`BLOCK_ROWS`] rows, each committed; else one transaction.
    pub blocks: bool,
    /// T-SQL: values for an identity column are allowed (`SET IDENTITY_INSERT … ON`).
    pub identity_insert: bool,
}

pub fn work(spec: ImportSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| run(conn, ctx, &spec))
}

pub fn csv_error(e: CsvError) -> String {
    match e {
        CsvError::TextAfterQuote { line } => trf(
            "Line {line}: text after a closing quote. Quotes inside a quoted field are written twice (\"\").",
            &[("line", &line.to_string())],
        ),
        CsvError::Unterminated { line } => trf(
            "Line {line}: a quoted field is never closed (the file ends inside it).",
            &[("line", &line.to_string())],
        ),
    }
}

/// Columns an import can write: no generated columns, no SQL Server rowversion.
pub fn writable(c: &ColumnInfo, d: Dialect) -> bool {
    let ty = c.ty.to_ascii_lowercase();
    c.generated.is_empty() && !(d == Dialect::MsSql && (ty == "timestamp" || ty == "rowversion"))
}

/// How a column takes the text of a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Binary,
    Bit,
    Other,
    /// SQLite number column: it would take any text.
    Number,
}

/// SQLite column types by their affinity; declared date types stay as they are.
pub fn sqlite_kind(ty: &str) -> Kind {
    let t = ty.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["bool"]) {
        Kind::Bit
    } else if has(&["int", "real", "floa", "doub", "numeric", "decimal"]) && !has(&["point"]) {
        Kind::Number
    } else if has(&["char", "clob", "text"]) {
        Kind::Text
    } else if has(&["blob"]) {
        Kind::Binary
    } else {
        Kind::Other
    }
}

pub fn kind(ty: &str) -> Kind {
    let t = ty.trim().to_ascii_lowercase();
    if t.starts_with("tinyint(1)") {
        return Kind::Bit;
    }
    let base = t.split(['(', ' ']).next().unwrap_or("");
    match base {
        "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "image" => Kind::Binary,
        "bit" | "bool" | "boolean" => Kind::Bit,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "tinytext" | "mediumtext" | "longtext"
        | "enum" | "set" | "json" | "xml" | "sysname" => Kind::Text,
        _ => Kind::Other,
    }
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if !h.len().is_multiple_of(2) {
        return None;
    }
    (0..h.len())
        .step_by(2)
        .map(|i| h.get(i..i + 2).and_then(|p| u8::from_str_radix(p, 16).ok()))
        .collect()
}

/// The value sent for one field.
pub fn value(f: &Field, k: Kind, empty_is_null: bool) -> Value {
    if f.text.is_empty() && ((!f.quoted && empty_is_null) || k != Kind::Text) {
        return Value::Null;
    }
    match k {
        Kind::Binary => match hex_bytes(&f.text) {
            Some(b) => Value::Bytes {
                len: b.len() as u64,
                head: b,
            },
            None => Value::Text(f.text.clone()),
        },
        Kind::Bit => {
            let t = f.text.trim();
            if t.eq_ignore_ascii_case("true") {
                Value::Bool(true)
            } else if t.eq_ignore_ascii_case("false") {
                Value::Bool(false)
            } else if let Ok(u) = t.parse::<u64>() {
                Value::UInt(u)
            } else {
                Value::Text(f.text.clone())
            }
        }
        Kind::Text | Kind::Other | Kind::Number => Value::Text(f.text.clone()),
    }
}

/// Table column (index into `t.columns`) for each file column. `names` = the header (empty
/// strings without one), `explicit` = the caller's list.
pub fn resolve_mapping(
    t: &TableInfo,
    d: Dialect,
    names: &[String],
    explicit: Option<&[Option<String>]>,
) -> Result<Vec<Option<usize>>, String> {
    let find = |name: &str| -> Option<usize> {
        let name = name.trim();
        t.columns
            .iter()
            .position(|c| c.name == name)
            .or_else(|| t.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
    };
    let header = names.iter().any(|n| !n.is_empty());
    let map: Vec<Option<usize>> = match explicit {
        Some(list) => {
            if list.len() != names.len() {
                return Err(trf(
                    "The column list names {n} columns, the file has {m}",
                    &[("n", &list.len().to_string()), ("m", &names.len().to_string())],
                ));
            }
            let mut out = Vec::new();
            for name in list {
                match name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    None => out.push(None),
                    Some(n) => {
                        let Some(i) = find(n) else {
                            return Err(trf("Unknown column {name}", &[("name", n)]));
                        };
                        if t.columns.get(i).is_some_and(|c| !writable(c, d)) {
                            return Err(trf(
                                "Column {name} is computed by the server and cannot be imported",
                                &[("name", n)],
                            ));
                        }
                        out.push(Some(i));
                    }
                }
            }
            out
        }
        None if header => {
            for (i, n) in names.iter().enumerate() {
                let n = n.trim();
                if !n.is_empty() && names.iter().skip(i + 1).any(|m| m.trim().eq_ignore_ascii_case(n)) {
                    return Err(trf("The file has the column {name} twice", &[("name", n)]));
                }
            }
            names
                .iter()
                .map(|n| find(n).filter(|i| t.columns.get(*i).is_some_and(|c| writable(c, d))))
                .collect()
        }
        None => {
            let cols: Vec<usize> = (0..t.columns.len())
                .filter(|i| t.columns.get(*i).is_some_and(|c| writable(c, d)))
                .collect();
            (0..names.len()).map(|i| cols.get(i).copied()).collect()
        }
    };
    for (i, m) in map.iter().enumerate() {
        if let Some(m) = m
            && map.iter().skip(i + 1).any(|o| o == &Some(*m))
        {
            let name = t.columns.get(*m).map(|c| c.name.as_str()).unwrap_or("");
            return Err(trf("Column {name} is chosen twice", &[("name", name)]));
        }
    }
    if map.iter().all(Option::is_none) {
        return Err(tr("No file column matches a column of the table").into());
    }
    Ok(map)
}

/// T-SQL: the identity column the mapping writes to, if any (needs IDENTITY_INSERT).
pub fn identity_column<'a>(t: &'a TableInfo, d: Dialect, map: &[Option<usize>]) -> Option<&'a str> {
    if d != Dialect::MsSql {
        return None;
    }
    map.iter()
        .flatten()
        .filter_map(|i| t.columns.get(*i))
        .find(|c| c.auto)
        .map(|c| c.name.as_str())
}

/// The start of a file, for the preview.
#[derive(Debug)]
pub struct Head {
    pub delimiter: u8,
    /// Header (if any) and the first rows.
    pub records: Vec<Record>,
    /// The file has more rows than read.
    pub more: bool,
}

fn read_err(path: &Path, e: &std::io::Error) -> String {
    trf(
        "Cannot read {path}: {error}",
        &[("path", &path.display().to_string()), ("error", &e.to_string())],
    )
}

/// Read up to `max_records` records from the start of the file (at most a few MB).
pub fn read_head(path: &Path, delimiter: Option<u8>, max_records: usize) -> Result<Head, String> {
    let mut file = File::open(path).map_err(|e| read_err(path, &e))?;
    let mut decoder = Decoder::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut text = String::new();
    let mut read = 0usize;
    loop {
        let n = file.read(&mut buf).map_err(|e| read_err(path, &e))?;
        read += n;
        let eof = n == 0;
        decoder.decode(buf.get(..n).unwrap_or(&[]), eof, &mut text)?;
        let d = delimiter.unwrap_or_else(|| csv::guess_delimiter(&text));
        let p = csv::parse(&text, d, 1, eof).map_err(csv_error)?;
        if eof || p.records.len() > max_records || read >= PREVIEW_BYTES {
            if p.records.is_empty() && !eof {
                return Err(trf(
                    "The first row is larger than {mb} MB",
                    &[("mb", &(PREVIEW_BYTES / (1024 * 1024)).to_string())],
                ));
            }
            let more = !eof || p.records.len() > max_records;
            let mut records = p.records;
            records.truncate(max_records);
            for r in &mut records {
                for f in &mut r.fields {
                    if let Some((i, _)) = f.text.char_indices().nth(PREVIEW_CELL) {
                        f.text.truncate(i);
                        f.text.push('…');
                    }
                }
            }
            return Ok(Head {
                delimiter: d,
                records,
                more,
            });
        }
    }
}

/// Ends the job: cancelled, connection lost, or (one transaction) the first error.
struct Stop(String);

/// A statement failed on the server (the job may go on in block mode).
enum ExecError {
    Stop(Stop),
    Failed(String),
}

struct Importer<'a> {
    conn: &'a mut dyn Connection,
    ctx: &'a JobCtx,
    spec: &'a ImportSpec,
    /// Target columns in the order of the INSERT.
    columns: Vec<String>,
    /// Per file column: how its table column takes text; `None` = not imported.
    targets: Vec<Option<Kind>>,
    rows_per_stmt: usize,
    max_batch_bytes: usize,
    batch: Vec<Vec<Value>>,
    batch_bytes: usize,
    in_tx: bool,
    /// Rows in the open transaction (block mode: the block).
    block_rows: u64,
    block_line: u64,
    last_line: u64,
    imported: u64,
    failed: u64,
    log: String,
    logged: usize,
    limits: Limits,
}

impl Importer<'_> {
    fn tx_words(&self) -> (&'static str, &'static str, &'static str) {
        match self.spec.dialect {
            Dialect::MySql => ("START TRANSACTION", "COMMIT", "ROLLBACK"),
            Dialect::Sqlite => ("BEGIN IMMEDIATE", "COMMIT", "ROLLBACK"),
            Dialect::MsSql => (
                "BEGIN TRANSACTION",
                "COMMIT TRANSACTION",
                // Some errors end the transaction on the server already.
                "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
            ),
        }
    }

    fn exec(&mut self, sql: &str, params: &[Value]) -> Result<Outcome, ExecError> {
        let db = self.spec.table.db.clone();
        match self.conn.execute(&db, sql, params, &self.limits, &self.ctx.cancel) {
            Ok(o) => Ok(o),
            Err(e) if e.kind == ErrorKind::Cancelled || self.ctx.cancel.is_cancelled() => {
                Err(ExecError::Stop(Stop(tr("cancelled").into())))
            }
            Err(e) if e.kind == ErrorKind::Connect => Err(ExecError::Stop(Stop(self.lost(&e.message)))),
            Err(e) => Err(ExecError::Failed(e.message)),
        }
    }

    fn lost(&self, error: &str) -> String {
        let msg = trf(
            "Connection lost near line {line}: {error}",
            &[("line", &self.last_line.to_string()), ("error", error)],
        );
        if self.spec.blocks {
            format!(
                "{msg}. {}",
                trf(
                    "{n} rows were imported before (committed blocks stay).",
                    &[("n", &self.imported.to_string())]
                )
            )
        } else {
            format!("{msg}. {}", tr("Nothing was imported."))
        }
    }

    /// Roll back the open transaction; best effort (also after a cancel or a lost connection).
    fn rollback(&mut self) {
        if !self.in_tx {
            return;
        }
        self.in_tx = false;
        let db = self.spec.table.db.clone();
        let (_, _, rollback) = self.tx_words();
        let _ = self.conn.execute(&db, rollback, &[], &self.limits, &CancelToken::new());
    }

    fn write_log(&mut self, from: u64, to: u64, error: &str) {
        if self.logged >= MAX_LOG_ENTRIES {
            return;
        }
        self.logged += 1;
        let lines = if from == to {
            format!("line {from}")
        } else {
            format!("lines {from}-{to}")
        };
        let error: String = error.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.log.push_str(&format!("{lines}: {error}\n"));
    }

    /// A statement of the open transaction failed: roll back. One transaction: the job ends;
    /// blocks: the block's rows are counted as failed and the job goes on.
    fn fail(&mut self, error: &str) -> Result<(), Stop> {
        let (from, to) = (self.block_line, self.last_line);
        self.rollback();
        self.batch.clear();
        self.batch_bytes = 0;
        if !self.spec.blocks {
            let lines = if from == to {
                trf("Line {line}", &[("line", &from.to_string())])
            } else {
                trf(
                    "Lines {from}-{to}",
                    &[("from", &from.to_string()), ("to", &to.to_string())],
                )
            };
            return Err(Stop(format!(
                "{lines}: {error}. {}",
                tr("Nothing was imported (rolled back).")
            )));
        }
        self.failed += self.block_rows;
        self.block_rows = 0;
        self.write_log(from, to, error);
        Ok(())
    }

    fn run(&mut self, sql: &str, params: &[Value]) -> Result<bool, Stop> {
        match self.exec(sql, params) {
            Ok(_) => Ok(true),
            Err(ExecError::Stop(s)) => Err(s),
            Err(ExecError::Failed(e)) => self.fail(&e).map(|()| false),
        }
    }

    fn flush(&mut self) -> Result<(), Stop> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.batch);
        self.batch_bytes = 0;
        let (sql, params) = generate::insert_rows(&self.spec.table, self.spec.dialect, &self.columns, rows);
        self.run(&sql, &params).map(|_| ())
    }

    fn commit(&mut self) -> Result<(), Stop> {
        self.flush()?;
        if !self.in_tx {
            return Ok(());
        }
        let (_, commit, _) = self.tx_words();
        if self.run(commit, &[])? {
            self.in_tx = false;
            self.imported += self.block_rows;
            self.block_rows = 0;
        }
        Ok(())
    }

    /// A row the file gets wrong (field count): one transaction ends the job, blocks log it.
    fn bad_row(&mut self, line: u64, error: &str) -> Result<(), Stop> {
        if !self.spec.blocks {
            self.rollback();
            return Err(Stop(format!(
                "{}: {error}. {}",
                trf("Line {line}", &[("line", &line.to_string())]),
                tr("Nothing was imported (rolled back).")
            )));
        }
        self.failed += 1;
        self.write_log(line, line, error);
        Ok(())
    }

    fn row(&mut self, rec: Record) -> Result<(), Stop> {
        if self.ctx.cancel.is_cancelled() {
            return Err(Stop(tr("cancelled").into()));
        }
        if rec.fields.len() != self.targets.len() {
            return self.bad_row(
                rec.line,
                &trf(
                    "{n} fields, expected {m}",
                    &[
                        ("n", &rec.fields.len().to_string()),
                        ("m", &self.targets.len().to_string()),
                    ],
                ),
            );
        }
        if !self.in_tx {
            let (begin, _, _) = self.tx_words();
            match self.exec(begin, &[]) {
                Ok(_) => {}
                Err(ExecError::Stop(s)) => return Err(s),
                Err(ExecError::Failed(e)) => return Err(Stop(e)),
            }
            self.in_tx = true;
            self.block_line = rec.line;
            self.block_rows = 0;
        }
        // SQLite would store the text in a number column without a word.
        let wrong = rec.fields.iter().zip(&self.targets).find(|(f, k)| {
            let t = f.text.trim();
            **k == Some(Kind::Number) && !t.is_empty() && !t.parse::<f64>().is_ok_and(f64::is_finite)
        });
        if let Some((f, _)) = wrong {
            let shown: String = f.text.chars().take(40).collect();
            return self.bad_row(rec.line, &trf("\"{value}\" is not a number", &[("value", &shown)]));
        }
        let mut values = Vec::with_capacity(self.columns.len());
        for (f, k) in rec.fields.iter().zip(&self.targets) {
            if let Some(k) = k {
                let v = value(f, *k, self.spec.empty_is_null);
                self.batch_bytes += dbcraft_driver::value_size(&v);
                values.push(v);
            }
        }
        self.batch.push(values);
        self.block_rows += 1;
        self.last_line = rec.line;
        if self.batch.len() >= self.rows_per_stmt || self.batch_bytes >= self.max_batch_bytes {
            self.flush()?;
        }
        if self.spec.blocks && self.in_tx && self.block_rows >= BLOCK_ROWS {
            self.commit()?;
        }
        Ok(())
    }

    /// First record: columns, session settings. Returns whether it is the header (no data).
    fn setup(&mut self, t: &TableInfo, first: &Record) -> Result<bool, Stop> {
        let d = self.spec.dialect;
        let names: Vec<String> = if self.spec.header {
            first.fields.iter().map(|f| f.text.trim().to_string()).collect()
        } else {
            vec![String::new(); first.fields.len()]
        };
        let map = resolve_mapping(t, d, &names, self.spec.columns.as_deref()).map_err(Stop)?;
        if let Some(c) = identity_column(t, d, &map)
            && !self.spec.identity_insert
        {
            return Err(Stop(trf(
                "Column {name} is an identity column: allow IDENTITY_INSERT or leave the column out",
                &[("name", c)],
            )));
        }
        self.targets = map
            .iter()
            .map(|m| {
                m.and_then(|i| t.columns.get(i)).map(|c| {
                    if d == Dialect::Sqlite {
                        sqlite_kind(&c.ty)
                    } else {
                        kind(&c.ty)
                    }
                })
            })
            .collect();
        self.columns = map
            .iter()
            .flatten()
            .filter_map(|i| t.columns.get(*i).map(|c| c.name.clone()))
            .collect();
        let n = self.columns.len().max(1);
        let setup_err = |e: ExecError| match e {
            ExecError::Stop(s) => s,
            ExecError::Failed(e) => Stop(e),
        };
        match d {
            Dialect::Sqlite => {
                self.rows_per_stmt = (BLOCK_ROWS as usize).min(SQLITE_MAX_PARAMS / n).max(1);
                self.max_batch_bytes = MAX_BATCH_BYTES;
            }
            Dialect::MsSql => {
                self.rows_per_stmt = MSSQL_MAX_ROWS.min(MSSQL_MAX_PARAMS / n).max(1);
                self.max_batch_bytes = MAX_BATCH_BYTES;
                self.exec("SET DATEFORMAT ymd", &[]).map_err(setup_err)?;
                if self.spec.identity_insert && identity_column(t, d, &map).is_some() {
                    let sql = format!("SET IDENTITY_INSERT {} ON", generate::table_name(&self.spec.table, d));
                    self.exec(&sql, &[]).map_err(setup_err)?;
                }
            }
            Dialect::MySql => {
                self.rows_per_stmt = (BLOCK_ROWS as usize).min(MYSQL_MAX_PARAMS / n).max(1);
                let packet = match self.exec("SELECT @@max_allowed_packet", &[]) {
                    Ok(Outcome::Rows(rs)) => rs
                        .rows
                        .first()
                        .and_then(|r| r.first())
                        .and_then(|v| v.display().parse::<usize>().ok()),
                    Err(ExecError::Stop(s)) => return Err(s),
                    _ => None,
                };
                self.max_batch_bytes = packet.map_or(MAX_BATCH_BYTES, |p| (p / 2).clamp(64 * 1024, MAX_BATCH_BYTES));
                self.exec(
                    "SET SESSION sql_mode = IF(FIND_IN_SET('STRICT_ALL_TABLES', @@SESSION.sql_mode) > 0, @@SESSION.sql_mode, CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), 'STRICT_ALL_TABLES'))",
                    &[],
                )
                .map_err(setup_err)?;
            }
        }
        Ok(self.spec.header)
    }

    fn write_error_log(&self) -> Result<String, String> {
        if self.failed == 0 || !self.spec.blocks {
            return Ok(String::new());
        }
        let path = log_path(&self.spec.path);
        let mut text = format!(
            "DBCraft: rows not imported from {} into {} ({})\n\n",
            self.spec.path.display(),
            self.spec.table.qualified(),
            jiff::Timestamp::now()
        );
        text.push_str(&self.log);
        if self.logged >= MAX_LOG_ENTRIES {
            text.push_str("… more errors not listed\n");
        }
        let mut t = Target::create(&path, true)?;
        t.write(&text)?;
        t.commit()?;
        Ok(path.display().to_string())
    }
}

fn run(conn: &mut dyn Connection, ctx: &JobCtx, spec: &ImportSpec) -> Result<Finished, String> {
    let mut file = File::open(&spec.path).map_err(|e| read_err(&spec.path, &e))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    ctx.update(|p| p.total_bytes = Some(size));
    let t = conn.describe(&spec.table).map_err(|e| e.message)?;
    let mut imp = Importer {
        conn,
        ctx,
        spec,
        columns: Vec::new(),
        targets: Vec::new(),
        rows_per_stmt: 1,
        max_batch_bytes: MAX_BATCH_BYTES,
        batch: Vec::new(),
        batch_bytes: 0,
        in_tx: false,
        block_rows: 0,
        block_line: 0,
        last_line: 0,
        imported: 0,
        failed: 0,
        log: String::new(),
        logged: 0,
        limits: Limits {
            max_rows: 10,
            max_cell_bytes: 1024,
            timeout_ms: 0,
        },
    };
    let result = read_and_import(&mut file, &mut imp, &t, size);
    if result.is_err() {
        imp.rollback();
    }
    if spec.identity_insert && spec.dialect == Dialect::MsSql && imp.conn.ping().is_ok() {
        // The connection closes with the job anyway; switch it off for tidiness.
        let sql = format!(
            "SET IDENTITY_INSERT {} OFF",
            generate::table_name(&spec.table, spec.dialect)
        );
        let db = spec.table.db.clone();
        let _ = imp.conn.execute(&db, &sql, &[], &imp.limits, &CancelToken::new());
    }
    let log = match imp.write_error_log() {
        Ok(p) => p,
        Err(e) => trf("could not be written: {error}", &[("error", &e)]),
    };
    let (imported, failed) = (imp.imported, imp.failed);
    ctx.update(|p| {
        p.rows = imported + failed;
        p.errors = failed;
    });
    if let Err(Stop(msg)) = result {
        return Err(if log.is_empty() {
            msg
        } else {
            format!("{msg} · {}", trf("errors: {path}", &[("path", &log)]))
        });
    }
    let mut summary = trf("{n} rows imported", &[("n", &imported.to_string())]);
    if failed > 0 {
        summary = format!("{summary} · {}", trf("{n} rows failed", &[("n", &failed.to_string())]));
    }
    Ok(Finished {
        summary,
        error_log: log,
    })
}

fn read_and_import(file: &mut File, imp: &mut Importer<'_>, t: &TableInfo, size: u64) -> Result<(), Stop> {
    let path = imp.spec.path.clone();
    let mut decoder = Decoder::new();
    let mut buf = vec![0u8; CHUNK];
    let mut pending = String::new();
    let mut delimiter = imp.spec.delimiter;
    let mut line = 1u64;
    let mut read_bytes = 0u64;
    let mut started = false;
    let mut any = false;
    loop {
        let n = file.read(&mut buf).map_err(|e| Stop(read_err(&path, &e)))?;
        read_bytes += n as u64;
        let eof = n == 0;
        decoder
            .decode(buf.get(..n).unwrap_or(&[]), eof, &mut pending)
            .map_err(Stop)?;
        if delimiter.is_none() && (eof || pending.contains('\n')) {
            delimiter = Some(csv::guess_delimiter(&pending));
        }
        if let Some(d) = delimiter {
            let p = csv::parse(&pending, d, line, eof).map_err(|e| Stop(csv_error(e)))?;
            let per = decoder.encoding().map_or(1, |e| e.bytes_per_text_byte());
            let left = (pending.len() - p.consumed.min(pending.len())) as u64 * per;
            for rec in p.records {
                any = true;
                if !started {
                    started = true;
                    if imp.setup(t, &rec)? {
                        continue;
                    }
                }
                imp.row(rec)?;
                let (done, failed) = (imp.imported + imp.block_rows, imp.failed);
                if (done + failed).is_multiple_of(200) {
                    let at = imp.last_line;
                    imp.ctx.update(|p| {
                        p.rows = done + failed;
                        p.errors = failed;
                        p.bytes = read_bytes.saturating_sub(left).min(size);
                        p.step = trf("line {line}", &[("line", &at.to_string())]);
                    });
                }
            }
            line = p.next_line;
            pending.drain(..p.consumed.min(pending.len()));
        }
        if eof {
            break;
        }
        if pending.len() > MAX_RECORD {
            return Err(Stop(trf(
                "Line {line}: a row larger than {mb} MB (or a quote that is never closed)",
                &[
                    ("line", &line.to_string()),
                    ("mb", &(MAX_RECORD / (1024 * 1024)).to_string()),
                ],
            )));
        }
    }
    if !any {
        return Err(Stop(tr("The file is empty").into()));
    }
    imp.commit()?;
    imp.ctx.update(|p| p.bytes = size);
    Ok(())
}
