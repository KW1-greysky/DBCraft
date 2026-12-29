//! One cell's content to or from a file (value editor: BLOBs and long text), as a job on its own
//! connection (KONZEPT 9.12): at most [`MAX_FILE`] bytes; MySQL checks `max_allowed_packet`
//! first. Loading writes the row at once with one parametrized UPDATE (the dialog showed it).

use std::path::PathBuf;

use dbcraft_core::{Limits, ObjectPath, Outcome, Value};
use dbcraft_driver::{Connection, DriverError, ErrorKind, RowSink, STREAM_CELL_MAX};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::{Dialect, generate};

use crate::csvimport::{Kind, kind};
use crate::export::{Target, human_bytes};
use crate::jobs::{Finished, JobCtx, Work};

/// Largest file loaded into a cell (the same cap as a streamed value).
pub const MAX_FILE: u64 = STREAM_CELL_MAX as u64;

#[derive(Clone, Debug)]
pub struct BlobSpec {
    pub table: ObjectPath,
    pub column: String,
    /// Column type as described (decides binary or text).
    pub ty: String,
    /// The row: key columns and values.
    pub key: Vec<(String, Value)>,
    pub path: PathBuf,
    /// Save: replace an existing file.
    pub overwrite: bool,
    pub dialect: Dialect,
}

pub fn save_work(spec: BlobSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| save(conn, ctx, &spec))
}

pub fn load_work(spec: BlobSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| load(conn, ctx, &spec))
}

fn key_refs(key: &[(String, Value)]) -> Vec<(&str, &Value)> {
    key.iter().map(|(c, v)| (c.as_str(), v)).collect()
}

/// The first value of the first row; counts the rows.
#[derive(Default)]
struct CellSink {
    value: Option<Value>,
    rows: u64,
}

impl RowSink for CellSink {
    fn columns(&mut self, _: &[String], _: &[String]) -> dbcraft_driver::Result<()> {
        Ok(())
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        self.rows += 1;
        if self.rows > 1 {
            return Err(DriverError::new(
                ErrorKind::Unsupported,
                tr("The key matches more than one row"),
            ));
        }
        self.value = row.into_iter().next();
        Ok(())
    }
}

fn save(conn: &mut dyn Connection, ctx: &JobCtx, spec: &BlobSpec) -> Result<Finished, String> {
    let st = generate::select_cell(&spec.table, spec.dialect, &spec.column, &key_refs(&spec.key));
    let mut sink = CellSink::default();
    conn.stream(&spec.table.db, &st.sql, &st.params, &ctx.cancel, &mut sink)
        .map_err(|e| e.message)?;
    let bytes: Vec<u8> = match sink.value {
        None => return Err(tr("The row was not found (changed or deleted meanwhile?)").into()),
        Some(Value::Null) => return Err(tr("The value is NULL: there is nothing to save").into()),
        Some(Value::Bytes { len, head }) if head.len() as u64 == len => head,
        Some(Value::Bytes { .. }) => return Err(tr("The value was not read completely").into()),
        Some(Value::Text(s) | Value::Dec(s) | Value::DateTime(s)) => s.into_bytes(),
        Some(other) => other.display().into_bytes(),
    };
    let mut out = Target::create(&spec.path, spec.overwrite)?;
    out.write_bytes(&bytes)?;
    let n = out.bytes;
    out.commit()?;
    ctx.update(|p| p.bytes = n);
    Ok(Finished {
        summary: trf("{size} saved", &[("size", &human_bytes(n))]),
        error_log: String::new(),
    })
}

/// Bytes (binary) or characters (text) the column type takes; `None` = no limit known.
pub fn capacity(ty: &str) -> Option<u64> {
    let t = ty.trim().to_ascii_lowercase();
    let base = t.split(['(', ' ']).next().unwrap_or("");
    let n = t
        .split_once('(')
        .and_then(|(_, r)| r.split([')', ',']).next())
        .and_then(|n| n.trim().parse::<u64>().ok());
    match base {
        "tinyblob" | "tinytext" => Some(255),
        "blob" | "text" => Some(65_535),
        "mediumblob" | "mediumtext" => Some(16_777_215),
        "binary" | "varbinary" | "char" | "varchar" | "nchar" | "nvarchar" => n,
        _ => None,
    }
}

/// Read the file and turn it into the value for the column.
pub fn file_value(path: &std::path::Path, ty: &str, d: Dialect) -> Result<Value, String> {
    let shown = path.display().to_string();
    let size = std::fs::metadata(path)
        .map_err(|e| {
            trf(
                "Cannot read {path}: {error}",
                &[("path", &shown), ("error", &e.to_string())],
            )
        })?
        .len();
    if size > MAX_FILE {
        return Err(trf(
            "{path} has {size}; at most {max} can be loaded into a cell",
            &[
                ("path", &shown),
                ("size", &human_bytes(size)),
                ("max", &human_bytes(MAX_FILE)),
            ],
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| {
        trf(
            "Cannot read {path}: {error}",
            &[("path", &shown), ("error", &e.to_string())],
        )
    })?;
    // SQLite ignores declared lengths.
    let cap = if d == Dialect::Sqlite { None } else { capacity(ty) };
    match kind(ty) {
        Kind::Binary => {
            if let Some(c) = cap.filter(|c| bytes.len() as u64 > *c) {
                return Err(trf(
                    "The file has {size}; the column ({type}) takes at most {n} bytes",
                    &[
                        ("size", &human_bytes(bytes.len() as u64)),
                        ("type", ty),
                        ("n", &c.to_string()),
                    ],
                ));
            }
            Ok(Value::Bytes {
                len: bytes.len() as u64,
                head: bytes,
            })
        }
        Kind::Text => {
            let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
            let text = String::from_utf8(body.to_vec())
                .map_err(|_| tr("The file is not UTF-8 text; a text column takes only UTF-8 files"))?;
            let n = text.chars().count() as u64;
            // TEXT types count bytes, (N)CHAR/(N)VARCHAR characters.
            let used = if ty.to_ascii_lowercase().contains("text") {
                text.len() as u64
            } else {
                n
            };
            if let Some(c) = cap.filter(|c| used > *c) {
                return Err(trf(
                    "The file has {n} characters; the column ({type}) takes at most {max}",
                    &[("n", &used.to_string()), ("type", ty), ("max", &c.to_string())],
                ));
            }
            Ok(Value::Text(text))
        }
        _ => Err(tr("Only binary and text columns can be loaded from a file").into()),
    }
}

fn load(conn: &mut dyn Connection, ctx: &JobCtx, spec: &BlobSpec) -> Result<Finished, String> {
    let d = spec.dialect;
    let db = spec.table.db.as_str();
    let value = file_value(&spec.path, &spec.ty, d)?;
    let size = match &value {
        Value::Bytes { len, .. } => *len,
        Value::Text(s) => s.len() as u64,
        _ => 0,
    };
    ctx.update(|p| p.total_bytes = Some(size));
    let limits = Limits {
        max_rows: 2,
        max_cell_bytes: 16,
        timeout_ms: 0,
    };
    let run = |conn: &mut dyn Connection, sql: &str, params: &[Value]| {
        ctx.cancel.check().map_err(|e| e.message)?;
        conn.execute(db, sql, params, &limits, &ctx.cancel)
            .map_err(|e| e.message)
    };
    if d == Dialect::MySql {
        let packet = match run(conn, "SELECT @@max_allowed_packet", &[])? {
            Outcome::Rows(rs) => rs
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(|v| v.display().parse::<u64>().ok()),
            _ => None,
        };
        // The statement around the value needs a little room as well.
        if let Some(p) = packet.filter(|p| size + 4096 > *p) {
            return Err(trf(
                "The file has {size}; the server takes at most {max} per statement (max_allowed_packet). Raise it on the server or choose a smaller file",
                &[("size", &human_bytes(size)), ("max", &human_bytes(p))],
            ));
        }
        // Too long values fail instead of being cut.
        run(
            conn,
            "SET SESSION sql_mode = IF(FIND_IN_SET('STRICT_ALL_TABLES', @@SESSION.sql_mode) > 0, @@SESSION.sql_mode, CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), 'STRICT_ALL_TABLES'))",
            &[],
        )?;
    }
    // Exactly one row: the key may be stale.
    let keys = key_refs(&spec.key);
    let probe = generate::select_cell(&spec.table, d, &spec.column, &keys);
    match run(conn, &probe.sql, &probe.params)? {
        Outcome::Rows(rs) if rs.rows.len() == 1 && !rs.truncated => {}
        Outcome::Rows(rs) if rs.rows.is_empty() => {
            return Err(tr("The row was not found (changed or deleted meanwhile?)").into());
        }
        _ => return Err(tr("The key matches more than one row").into()),
    }
    let st = generate::update(&spec.table, d, &[(spec.column.as_str(), &value)], &keys);
    run(conn, &st.sql, &st.params)?;
    ctx.update(|p| p.bytes = size);
    Ok(Finished {
        summary: trf(
            "{size} loaded into {column}",
            &[("size", &human_bytes(size)), ("column", &spec.column)],
        ),
        error_log: String::new(),
    })
}

/// The UPDATE as the dialog shows it: the file stands for the value (never sent like this).
pub fn preview(spec: &BlobSpec, size: u64) -> String {
    let name = spec
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let shown = Value::Dec(format!("<{name}, {}>", human_bytes(size)));
    generate::update(
        &spec.table,
        spec.dialect,
        &[(spec.column.as_str(), &shown)],
        &key_refs(&spec.key),
    )
    .display
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacities() {
        assert_eq!(capacity("blob"), Some(65_535));
        assert_eq!(capacity("varbinary(16)"), Some(16));
        assert_eq!(capacity("VARBINARY(MAX)"), None);
        assert_eq!(capacity("nvarchar(100)"), Some(100));
        assert_eq!(capacity("longblob"), None);
        assert_eq!(capacity("int"), None);
    }
}
