//! Export of a table or a query result to a file (CSV, JSON, SQL INSERT), streamed row by row
//! on the job's own connection. Files are written as `<name>.part` and renamed at the end, so a
//! failed or cancelled export leaves no half file (KONZEPT 9.12).

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use dbcraft_core::{ObjectPath, Value};
use dbcraft_driver::{CancelToken, Connection, DriverError, ErrorKind, RowSink};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::export::{Encoder, Format};
use dbcraft_sql::{Dialect, generate, quote_ident};

use crate::jobs::{Finished, JobCtx, Work};

/// Default folder for files: `~/Downloads` when it exists, else the home folder.
pub fn default_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

/// "1.5 MB" etc.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = UNITS[0];
    for u in UNITS.iter().skip(1) {
        if v < 1024.0 {
            break;
        }
        v /= 1024.0;
        unit = u;
    }
    format!("{v:.1} {unit}")
}

/// A new file only the user can read. A left-over of the same name is removed first, so that a
/// link planted there is never followed.
fn new_private_file(path: &Path) -> std::io::Result<File> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// A file being written: `<path>.part` until [`Target::commit`].
pub struct Target {
    path: PathBuf,
    part: PathBuf,
    out: Option<BufWriter<File>>,
    pub bytes: u64,
}

impl Target {
    /// Check the path and create the `.part` file. `overwrite = false` refuses an existing file.
    pub fn create(path: &Path, overwrite: bool) -> Result<Self, String> {
        check_path(path, overwrite)?;
        let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(".part");
        let part = path.with_file_name(name);
        let file = new_private_file(&part).map_err(|e| {
            trf(
                "Cannot write {path}: {error}",
                &[("path", &part.display().to_string()), ("error", &e.to_string())],
            )
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            part,
            out: Some(BufWriter::with_capacity(256 * 1024, file)),
            bytes: 0,
        })
    }

    pub fn write(&mut self, s: &str) -> Result<(), String> {
        self.write_bytes(s.as_bytes())
    }

    pub fn write_bytes(&mut self, b: &[u8]) -> Result<(), String> {
        let Some(out) = self.out.as_mut() else {
            return Err(tr("The file is closed").into());
        };
        out.write_all(b).map_err(|e| {
            trf(
                "Cannot write {path}: {error}",
                &[("path", &self.part.display().to_string()), ("error", &e.to_string())],
            )
        })?;
        self.bytes += b.len() as u64;
        Ok(())
    }

    /// Flush and rename to the final name.
    pub fn commit(mut self) -> Result<(), String> {
        let fail = |e: std::io::Error| {
            trf(
                "Cannot write {path}: {error}",
                &[("path", &self.path.display().to_string()), ("error", &e.to_string())],
            )
        };
        if let Some(out) = self.out.take() {
            let file = out.into_inner().map_err(|e| fail(e.into_error()))?;
            file.sync_all().map_err(fail)?;
        }
        fs::rename(&self.part, &self.path).map_err(fail)
    }
}

impl Drop for Target {
    /// Not committed: the half file goes.
    fn drop(&mut self) {
        if self.out.take().is_some() {
            let _ = fs::remove_file(&self.part);
        }
    }
}

/// The folder must exist; an existing file only with `overwrite`; never a folder.
pub fn check_path(path: &Path, overwrite: bool) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(tr("No file given").into());
    }
    if path.is_dir() {
        return Err(trf("{path} is a folder", &[("path", &path.display().to_string())]));
    }
    if path.exists() && !overwrite {
        return Err(trf("{path} exists already", &[("path", &path.display().to_string())]));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(p) = parent
        && !p.is_dir()
    {
        return Err(trf(
            "The folder {path} does not exist",
            &[("path", &p.display().to_string())],
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum FileFormat {
    Csv {
        delimiter: char,
        header: bool,
        bom: bool,
        /// Keep text that a spreadsheet would run as a formula unchanged.
        raw: bool,
    },
    Json,
    /// INSERT statements; `table` = target table name (query results; tables use their own).
    Sql {
        rows_per_statement: usize,
        table: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A whole table, optionally filtered (`where` text as in the grid) and sorted.
    Table {
        path: ObjectPath,
        filter: String,
        order: Option<(String, bool)>,
    },
    /// A read-only query.
    Query { db: String, sql: String },
}

#[derive(Clone, Debug)]
pub struct ExportSpec {
    pub source: Source,
    pub format: FileFormat,
    pub path: PathBuf,
    pub overwrite: bool,
    pub dialect: Dialect,
    /// Rows expected (table estimate) for the progress bar.
    pub total_rows: Option<u64>,
}

/// Writes streamed rows through an [`Encoder`] into a [`Target`].
struct FileSink<'a> {
    enc: Encoder,
    target: &'a mut Target,
    ctx: &'a JobCtx,
    rows: u64,
    has_columns: bool,
}

fn write_err(e: String) -> DriverError {
    DriverError::new(ErrorKind::Unsupported, e)
}

impl RowSink for FileSink<'_> {
    fn columns(&mut self, columns: &[String], _types: &[String]) -> dbcraft_driver::Result<()> {
        self.has_columns = true;
        let s = self.enc.begin(columns);
        self.target.write(&s).map_err(write_err)
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        self.ctx.cancel.check()?;
        let s = self.enc.row(row);
        self.target.write(&s).map_err(write_err)?;
        self.rows += 1;
        if self.rows.is_multiple_of(500) {
            let (rows, bytes) = (self.rows, self.target.bytes);
            self.ctx.update(|p| {
                p.rows = rows;
                p.bytes = bytes;
            });
        }
        Ok(())
    }
}

/// SELECT for a table export; for SQL INSERT only columns that can be written (no generated
/// columns, no SQL Server rowversion). Returns the SQL, the target path and whether the
/// INSERTs need IDENTITY_INSERT.
pub(crate) fn table_select(
    conn: &mut dyn Connection,
    path: &ObjectPath,
    filter: &str,
    order: Option<&(String, bool)>,
    d: Dialect,
    for_insert: bool,
) -> Result<(String, bool), String> {
    let t = conn.describe(path).map_err(|e| e.message)?;
    let cols: Vec<&dbcraft_core::ColumnInfo> = t
        .columns
        .iter()
        .filter(|c| {
            let ty = c.ty.to_ascii_lowercase();
            !for_insert
                || (c.generated.is_empty() && !(d == Dialect::MsSql && (ty == "timestamp" || ty == "rowversion")))
        })
        .collect();
    if cols.is_empty() {
        return Err(tr("The table has no columns that can be exported").into());
    }
    let identity = for_insert && d == Dialect::MsSql && cols.iter().any(|c| c.auto);
    let list: Vec<String> = cols.iter().map(|c| quote_ident(&c.name, d)).collect();
    let mut sql = format!("SELECT {} FROM {}", list.join(", "), generate::table_name(path, d));
    if !filter.trim().is_empty() {
        sql.push_str(&format!(" WHERE {}", filter.trim()));
    }
    if let Some((col, desc)) = order {
        sql.push_str(&format!(
            " ORDER BY {}{}",
            quote_ident(col, d),
            if *desc { " DESC" } else { "" }
        ));
    }
    Ok((sql, identity))
}

/// The job's work.
pub fn work(spec: ExportSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| run(conn, ctx, &spec))
}

fn run(conn: &mut dyn Connection, ctx: &JobCtx, spec: &ExportSpec) -> Result<Finished, String> {
    let d = spec.dialect;
    let for_insert = matches!(spec.format, FileFormat::Sql { .. });
    ctx.update(|p| p.total_rows = spec.total_rows);
    let (db, sql, identity, insert_into) = match &spec.source {
        Source::Table { path, filter, order } => {
            let (sql, identity) = table_select(conn, path, filter, order.as_ref(), d, for_insert)?;
            let mut target = path.clone();
            target.db.clear();
            (path.db.clone(), sql, identity, target)
        }
        Source::Query { db, sql } => {
            let table = match &spec.format {
                FileFormat::Sql { table, .. } if !table.trim().is_empty() => table.trim().to_string(),
                _ => "export".to_string(),
            };
            (db.clone(), sql.clone(), false, ObjectPath::new("", "", &table))
        }
    };
    let format = match &spec.format {
        FileFormat::Csv {
            delimiter, header, raw, ..
        } => Format::Csv {
            delimiter: *delimiter,
            header: *header,
            guard: !*raw,
        },
        FileFormat::Json => Format::Json,
        FileFormat::Sql { rows_per_statement, .. } => Format::Insert {
            table: insert_into,
            dialect: d,
            rows_per_statement: *rows_per_statement,
            identity_insert: identity,
        },
    };
    let mut target = Target::create(&spec.path, spec.overwrite)?;
    if let FileFormat::Csv { bom: true, .. } = spec.format {
        target.write("\u{FEFF}")?;
    }
    let mut sink = FileSink {
        enc: Encoder::new(format),
        target: &mut target,
        ctx,
        rows: 0,
        has_columns: false,
    };
    let cancel: CancelToken = ctx.cancel.clone();
    conn.stream(&db, &sql, &[], &cancel, &mut sink).map_err(|e| e.message)?;
    if !sink.has_columns {
        return Err(tr("The statement returned no result to export").into());
    }
    let rows = sink.rows;
    let tail = sink.enc.finish();
    target.write(&tail)?;
    let bytes = target.bytes;
    target.commit()?;
    ctx.update(|p| {
        p.rows = rows;
        p.bytes = bytes;
    });
    Ok(Finished {
        summary: trf(
            "{rows} rows, {size}",
            &[("rows", &rows.to_string()), ("size", &human_bytes(bytes))],
        ),
        error_log: String::new(),
    })
}
