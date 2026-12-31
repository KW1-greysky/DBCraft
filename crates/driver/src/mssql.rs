//! Microsoft SQL Server (and Azure SQL with SQL logins) through `tiberius`, behind the blocking
//! [`Connection`] interface.
//!
//! Each connection owns a single-threaded tokio runtime (it lives in the engine's worker thread).
//! Statements without parameters go as a plain batch (`USE`, `SET …` stay in effect for the
//! session); with parameters they go through `sp_executesql`. Cancelling and the time limit race
//! the result stream against a watcher; the stream is then dropped and an Attention packet asks
//! the server to stop (`Client::cancel_query`, KONZEPT section 10).
//!
//! TLS (KONZEPT 4.1/9.8): Verify = encrypted, certificate checked against the system store or the
//! CA file, host name checked; Required = encrypted, not checked; Preferred = encrypted when the
//! server can, not checked; Off = only the login is encrypted (SQL Server always protects the
//! password), the data goes in plain text.
//!
//! Row counts: tiberius does not hand out the DONE counts of a plain batch, so a statement that
//! starts with INSERT/UPDATE/DELETE/MERGE gets `SELECT @@ROWCOUNT` appended (a result set with a
//! marker name that becomes [`Outcome::Affected`]).

use std::borrow::Cow;
use std::net::SocketAddr;
use std::time::Duration;

use dbcraft_core::{
    CheckInfo, ColumnInfo, ConnConfig, DbKind, DiagramColumn, DiagramTable, ForeignKeyInfo, IndexInfo, Limits,
    ObjectList, ObjectPath, Outcome, ResultSet, ServerInfo, TableInfo, TlsMode, Value,
};
use dbcraft_sql::{Dialect, TokenKind, quote_ident, tokenize};
use futures_util::StreamExt;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, Query, QueryItem, Row};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::{
    CATALOG_BYTES, CATALOG_ROWS, CATALOG_TIME, CATALOG_TOO_MUCH, CancelToken, Connection, DriverError, ErrorKind,
    Result, RowSink,
};

/// Binary values: how many leading bytes are kept for the hex preview.
const BYTES_HEAD: usize = 64;
/// Name of the result column that carries the row count of a data change.
const ROWCOUNT_MARK: &str = "__dbcraft_rowcount__";
/// At most this many result sets are kept from one batch (hostile procedures).
const MAX_RESULTS: usize = 64;

type Cl = Client<Compat<TcpStream>>;

pub struct MsSqlConn {
    rt: tokio::runtime::Runtime,
    client: Option<Cl>,
    info: ServerInfo,
    current_db: String,
    /// Why the connection was given up (a cancel the server did not confirm).
    broken: Option<String>,
}

fn err(kind: ErrorKind, msg: impl Into<String>) -> DriverError {
    DriverError::new(kind, msg)
}

/// Map driver errors; server messages are passed on as the server wrote them.
fn map_err(e: tiberius::error::Error) -> DriverError {
    match e {
        tiberius::error::Error::Server(t) => {
            let kind = match t.code() {
                // Login failed, cannot open database, password expired.
                18456 | 4060 | 18487 | 18488 => ErrorKind::Connect,
                // Invalid object name, cannot drop (does not exist).
                208 | 3701 => ErrorKind::NotFound,
                _ => ErrorKind::Query,
            };
            err(kind, format!("{} ({})", t.message(), t.code()))
        }
        tiberius::error::Error::Tls(text) => {
            let lower = text.to_lowercase();
            if lower.contains("unknownissuer") || lower.contains("certificate") {
                err(
                    ErrorKind::Connect,
                    format!(
                        "The server's certificate could not be checked ({text}). For a self-signed certificate \
                         choose TLS \"Required\" (encrypted, not checked) or give the CA file."
                    ),
                )
            } else {
                err(ErrorKind::Connect, format!("TLS: {text}"))
            }
        }
        tiberius::error::Error::Io { message, .. } => err(ErrorKind::Connect, message),
        tiberius::error::Error::Routing { host, port } => err(
            ErrorKind::Connect,
            format!("The server redirects to {host}:{port}, which did not answer"),
        ),
        other => err(ErrorKind::Query, other.to_string()),
    }
}

fn config(cfg: &ConnConfig, secret: Option<&str>, host: &str, port: u16) -> Config {
    let mut c = Config::new();
    c.host(host);
    c.port(port);
    c.authentication(AuthMethod::sql_server(cfg.user.trim(), secret.unwrap_or("")));
    c.application_name("DBCraft");
    let db = cfg.database.trim();
    if !db.is_empty() {
        c.database(db);
    }
    // No per-round-trip limit: a timed-out tiberius connection is unusable. The engine's time
    // limit and cancelling go through the Attention packet instead.
    c.command_timeout(None);
    match cfg.tls {
        TlsMode::Verify => {
            c.encryption(EncryptionLevel::Required);
            if !cfg.ca_file.trim().is_empty() {
                c.trust_cert_ca(cfg.ca_file.trim());
            }
        }
        TlsMode::Required => {
            c.encryption(EncryptionLevel::Required);
            c.trust_cert();
        }
        TlsMode::Preferred => {
            c.encryption(EncryptionLevel::On);
            c.trust_cert();
        }
        TlsMode::Off => {
            // Only the login is encrypted; the certificate is not checked for it.
            c.encryption(EncryptionLevel::Off);
            c.trust_cert();
        }
    }
    c
}

/// `via` = local end of an SSH tunnel; the config keeps the real host for the TLS check.
async fn open(c: Config, via: Option<SocketAddr>) -> std::result::Result<Cl, tiberius::error::Error> {
    let tcp = match via {
        Some(a) => TcpStream::connect(a).await?,
        None => TcpStream::connect(c.get_addr()).await?,
    };
    tcp.set_nodelay(true)?;
    Client::connect(c, tcp.compat_write()).await
}

impl MsSqlConn {
    pub fn connect(cfg: &ConnConfig, secret: Option<&str>) -> Result<Self> {
        Self::connect_via(cfg, secret, None)
    }

    /// Like [`MsSqlConn::connect`]; `via` = local end of an SSH tunnel to connect to instead.
    pub fn connect_via(cfg: &ConnConfig, secret: Option<&str>, via: Option<SocketAddr>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| err(ErrorKind::Connect, e.to_string()))?;
        let host = cfg.host.trim().to_string();
        let mut target = (host.clone(), cfg.port);
        // Azure SQL may redirect once to the node that serves the database.
        let mut client = None;
        for _ in 0..2 {
            let c = config(cfg, secret, &target.0, target.1);
            let r = rt.block_on(async { tokio::time::timeout(cfg.connect_wait(), open(c, via)).await });
            match r {
                Err(_) => {
                    return Err(err(
                        ErrorKind::Connect,
                        format!(
                            "No answer from {}:{} within {} s",
                            target.0,
                            target.1,
                            cfg.connect_wait().as_secs()
                        ),
                    ));
                }
                Ok(Ok(cl)) => {
                    client = Some(cl);
                    break;
                }
                // Through a tunnel only the configured host is reachable: no redirect.
                Ok(Err(tiberius::error::Error::Routing { host, port }))
                    if via.is_none() && target.0 == cfg.host.trim() =>
                {
                    target = (host, port);
                }
                Ok(Err(e)) => return Err(map_err(e)),
            }
        }
        let Some(client) = client else {
            return Err(err(ErrorKind::Connect, "The server redirected more than once"));
        };
        let mut me = Self {
            rt,
            client: Some(client),
            info: ServerInfo {
                version: String::new(),
                tls: None,
                tls_verified: false,
                demo: false,
            },
            current_db: String::new(),
            broken: None,
        };
        me.current_db = me
            .rows("SELECT DB_NAME()", vec![])?
            .first()
            .map(|r| text(r, 0))
            .unwrap_or_default();
        me.info = me.server_info(cfg.tls)?;
        Ok(me)
    }

    /// All rows of the first result of a small internal query (catalog information).
    fn rows(&mut self, sql: &str, params: Vec<ColumnData<'static>>) -> Result<Vec<Row>> {
        let rt = &self.rt;
        let client = self.client.as_mut().ok_or_else(|| closed(&self.broken))?;
        let read = async {
            let mut stream = if params.is_empty() {
                client.simple_query(sql).await?
            } else {
                let mut q = Query::new(sql);
                for p in params {
                    q.bind(p);
                }
                q.query(client).await?
            };
            let (mut rows, mut bytes, mut results) = (Vec::new(), 0, 0);
            while let Some(item) = stream.next().await {
                match item? {
                    QueryItem::Metadata(_) => results += 1,
                    // Only the first result counts; the others are read to the end.
                    QueryItem::Row(row) if results <= 1 => {
                        bytes += row_bytes(&row);
                        if rows.len() >= CATALOG_ROWS || bytes > CATALOG_BYTES {
                            return Ok(None);
                        }
                        rows.push(row);
                    }
                    QueryItem::Row(_) => {}
                }
            }
            Ok::<_, tiberius::error::Error>(Some(rows))
        };
        match rt.block_on(async { tokio::time::timeout(CATALOG_TIME, read).await }) {
            Ok(Ok(Some(rows))) => Ok(rows),
            Ok(Err(e)) => Err(map_err(e)),
            // The rest of the answer is still on the wire: the connection cannot be used on.
            Ok(Ok(None)) | Err(_) => {
                self.client = None;
                self.broken = Some(CATALOG_TOO_MUCH.into());
                Err(closed(&self.broken))
            }
        }
    }

    fn server_info(&mut self, mode: TlsMode) -> Result<ServerInfo> {
        let rows = self.rows(
            "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), \
                    CAST(SERVERPROPERTY('EngineEdition') AS int)",
            vec![],
        )?;
        let (number, engine) = rows.first().map(|r| (text(r, 0), int(r, 1))).unwrap_or_default();
        let version = if engine == 5 || engine == 8 {
            format!("Azure SQL {number}")
        } else {
            match number.split('.').next().and_then(|m| m.parse::<u32>().ok()) {
                Some(14) => format!("SQL Server 2017 ({number})"),
                Some(15) => format!("SQL Server 2019 ({number})"),
                Some(16) => format!("SQL Server 2022 ({number})"),
                Some(17) => format!("SQL Server 2025 ({number})"),
                _ => format!("SQL Server {number}"),
            }
        };
        // The server knows whether this connection is encrypted; reading it needs VIEW SERVER
        // STATE on some versions. Without the answer: encrypted only where it was required (the
        // driver fails otherwise); never claim more than is known.
        let encrypted = self
            .rows(
                "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID",
                vec![],
            )
            .ok()
            .and_then(|r| r.first().map(|r| text(r, 0).eq_ignore_ascii_case("TRUE")))
            .unwrap_or(matches!(mode, TlsMode::Verify | TlsMode::Required));
        let tls = encrypted.then(|| "TLS".to_string());
        Ok(ServerInfo {
            tls_verified: encrypted && mode == TlsMode::Verify,
            tls,
            version,
            demo: false,
        })
    }

    fn use_db(&mut self, db: &str) -> Result<()> {
        if db.is_empty() || db == self.current_db {
            return Ok(());
        }
        let sql = format!("USE {}", quote_ident(db, Dialect::MsSql));
        let rt = &self.rt;
        let client = self.client.as_mut().ok_or_else(|| closed(&self.broken))?;
        rt.block_on(async { client.simple_query(sql).await?.into_results().await })
            .map_err(map_err)?;
        self.current_db = db.to_string();
        Ok(())
    }

    /// `[db].sys.` for catalog queries in another database (no `USE` needed).
    fn sys(db: &str) -> String {
        format!("{}.sys.", quote_ident(db, Dialect::MsSql))
    }

    /// Object id and type of `path` (schema empty = dbo).
    fn object(&mut self, path: &ObjectPath) -> Result<(i32, String, String)> {
        let sys = Self::sys(&path.db);
        let rows = self.rows(
            &format!(
                "SELECT o.object_id, o.type, CAST(ep.value AS nvarchar(4000)) \
                 FROM {sys}objects o JOIN {sys}schemas s ON s.schema_id = o.schema_id \
                 LEFT JOIN {sys}extended_properties ep ON ep.class = 1 AND ep.major_id = o.object_id \
                   AND ep.minor_id = 0 AND ep.name = N'MS_Description' \
                 WHERE s.name = @P1 AND o.name = @P2"
            ),
            vec![nvarchar(schema_or_dbo(&path.schema)), nvarchar(&path.table)],
        )?;
        let Some(r) = rows.first() else {
            return Err(err(
                ErrorKind::NotFound,
                format!("Unknown object '{}'", path.qualified()),
            ));
        };
        Ok((int(r, 0) as i32, text(r, 1).trim().to_string(), text(r, 2)))
    }
}

fn closed(why: &Option<String>) -> DriverError {
    match why {
        Some(w) => err(
            ErrorKind::Connect,
            format!("The connection was closed after a cancel ({w}); connect again"),
        ),
        None => err(ErrorKind::Connect, "The connection is closed"),
    }
}

fn schema_or_dbo(s: &str) -> &str {
    if s.is_empty() { "dbo" } else { s }
}

fn nvarchar(s: &str) -> ColumnData<'static> {
    ColumnData::String(Some(Cow::Owned(s.to_string())))
}

/// Text of a cell in a catalog query (NULL = empty).
fn text(row: &Row, i: usize) -> String {
    match row.cells().nth(i).map(|(c, d)| cell(d, c.column_type())) {
        Some(Value::Null) | None => String::new(),
        Some(v) => v.display(),
    }
}

fn int(row: &Row, i: usize) -> i64 {
    match row.cells().nth(i).map(|(c, d)| cell(d, c.column_type())) {
        Some(Value::Int(n)) => n,
        Some(Value::Bool(b)) => i64::from(b),
        Some(v) => v.display().parse().unwrap_or(0),
        None => 0,
    }
}

fn bool_at(row: &Row, i: usize) -> bool {
    int(row, i) != 0
}

fn is_null(row: &Row, i: usize) -> bool {
    row.cells().nth(i).is_none_or(|(_, d)| column_is_null(d))
}

fn column_is_null(d: &ColumnData<'_>) -> bool {
    matches!(
        d,
        ColumnData::U8(None)
            | ColumnData::I16(None)
            | ColumnData::I32(None)
            | ColumnData::I64(None)
            | ColumnData::F32(None)
            | ColumnData::F64(None)
            | ColumnData::Bit(None)
            | ColumnData::String(None)
            | ColumnData::Guid(None)
            | ColumnData::Binary(None)
            | ColumnData::Numeric(None)
            | ColumnData::Xml(None)
            | ColumnData::DateTime(None)
            | ColumnData::SmallDateTime(None)
            | ColumnData::Time(None)
            | ColumnData::Date(None)
            | ColumnData::DateTime2(None)
            | ColumnData::DateTimeOffset(None)
    )
}

/// An exact decimal from the integer value and its scale (no float on the way).
fn decimal_text(value: i128, scale: u8) -> String {
    let neg = value < 0;
    let digits = value.unsigned_abs().to_string();
    let scale = usize::from(scale.min(38));
    let s = if scale == 0 {
        digits
    } else if digits.len() > scale {
        let (a, b) = digits.split_at(digits.len() - scale);
        format!("{a}.{b}")
    } else {
        format!("0.{}{digits}", "0".repeat(scale - digits.len()))
    };
    if neg { format!("-{s}") } else { s }
}

/// `date` days count from 0001-01-01.
fn date_from(base: jiff::civil::Date, days: i64) -> Option<jiff::civil::Date> {
    base.checked_add(jiff::Span::new().try_days(days).ok()?).ok()
}

fn ymd(d: jiff::civil::Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
}

/// Time of day from 10^-scale second increments since midnight.
fn time_text(increments: u64, scale: u8) -> String {
    let scale = u32::from(scale.min(9));
    let unit = 10u64.pow(scale);
    let secs = increments / unit;
    let frac = increments % unit;
    let (h, m, s) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if scale == 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}.{frac:0width$}", width = scale as usize)
    }
}

fn day_one() -> jiff::civil::Date {
    jiff::civil::Date::constant(1, 1, 1)
}

fn day_1900() -> jiff::civil::Date {
    jiff::civil::Date::constant(1900, 1, 1)
}

/// Convert a cell. Exact numbers stay text; money arrives from tiberius as f64 (four decimals,
/// exact up to about 900 billion) and is shown with its four decimals.
fn cell(d: &ColumnData<'_>, ty: ColumnType) -> Value {
    cell_with(d, ty, BYTES_HEAD)
}

/// [`cell`] keeping up to `head` bytes of binary values (`usize::MAX` = all, for streams).
fn cell_with(d: &ColumnData<'_>, ty: ColumnType, head: usize) -> Value {
    let bad = || Value::Text("(invalid value)".into());
    match d {
        ColumnData::U8(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I16(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I32(Some(v)) => Value::Int(i64::from(*v)),
        ColumnData::I64(Some(v)) => Value::Int(*v),
        ColumnData::F32(Some(v)) => Value::Float(f64::from(*v)),
        ColumnData::F64(Some(v)) if matches!(ty, ColumnType::Money | ColumnType::Money4) => {
            Value::Dec(format!("{v:.4}"))
        }
        ColumnData::F64(Some(v)) => Value::Float(*v),
        ColumnData::Bit(Some(b)) => Value::Bool(*b),
        ColumnData::String(Some(s)) => Value::Text(s.to_string()),
        ColumnData::Guid(Some(g)) => Value::Text(g.to_string().to_uppercase()),
        ColumnData::Binary(Some(b)) => Value::Bytes {
            len: b.len() as u64,
            head: b.iter().take(head).copied().collect(),
        },
        ColumnData::Numeric(Some(n)) => Value::Dec(decimal_text(n.value(), n.scale())),
        ColumnData::Xml(Some(x)) => Value::Text(x.to_string()),
        ColumnData::DateTime(Some(dt)) => {
            let Some(date) = date_from(day_1900(), i64::from(dt.days())) else {
                return bad();
            };
            // 1/300 s since midnight, shown in milliseconds as SQL Server does.
            let ms = (u64::from(dt.seconds_fragments()) * 1000 + 150) / 300;
            let (secs, ms) = (ms / 1000, ms % 1000);
            Value::DateTime(format!(
                "{} {:02}:{:02}:{:02}.{ms:03}",
                ymd(date),
                secs / 3600 % 24,
                secs / 60 % 60,
                secs % 60
            ))
        }
        ColumnData::SmallDateTime(Some(dt)) => {
            let Some(date) = date_from(day_1900(), i64::from(dt.days())) else {
                return bad();
            };
            let m = u32::from(dt.seconds_fragments());
            Value::DateTime(format!("{} {:02}:{:02}:00", ymd(date), m / 60 % 24, m % 60))
        }
        ColumnData::Date(Some(d)) => match date_from(day_one(), i64::from(d.days())) {
            Some(date) => Value::DateTime(ymd(date)),
            None => bad(),
        },
        ColumnData::Time(Some(t)) => Value::DateTime(time_text(t.increments(), t.scale())),
        ColumnData::DateTime2(Some(dt)) => match date_from(day_one(), i64::from(dt.date().days())) {
            Some(date) => Value::DateTime(format!(
                "{} {}",
                ymd(date),
                time_text(dt.time().increments(), dt.time().scale())
            )),
            None => bad(),
        },
        ColumnData::DateTimeOffset(Some(dto)) => {
            // Stored as UTC plus the offset in minutes; shown in the offset's local time.
            let dt2 = dto.datetime2();
            let t = dt2.time();
            let scale = u32::from(t.scale().min(9));
            let unit = 10u64.pow(scale);
            let secs = t.increments() / unit;
            let frac = t.increments() % unit;
            let Some(date) = date_from(day_one(), i64::from(dt2.date().days())) else {
                return bad();
            };
            let total_min = i64::try_from(secs / 60).unwrap_or(0) + i64::from(dto.offset());
            let day_shift = total_min.div_euclid(24 * 60);
            let min_of_day = total_min.rem_euclid(24 * 60);
            let Some(date) = date_from(date, day_shift) else {
                return bad();
            };
            let off = dto.offset();
            let sign = if off < 0 { '-' } else { '+' };
            let off = off.unsigned_abs();
            let fraction = if scale == 0 {
                String::new()
            } else {
                format!(".{frac:0width$}", width = scale as usize)
            };
            Value::DateTime(format!(
                "{} {:02}:{:02}:{:02}{fraction} {sign}{:02}:{:02}",
                ymd(date),
                min_of_day / 60,
                min_of_day % 60,
                secs % 60,
                off / 60,
                off % 60
            ))
        }
        _ => Value::Null,
    }
}

fn param(v: &Value) -> Result<ColumnData<'static>> {
    Ok(match v {
        Value::Null => ColumnData::String(None),
        Value::Int(i) => ColumnData::I64(Some(*i)),
        Value::UInt(u) => match i64::try_from(*u) {
            Ok(i) => ColumnData::I64(Some(i)),
            Err(_) => ColumnData::String(Some(Cow::Owned(u.to_string()))),
        },
        Value::Float(f) => ColumnData::F64(Some(*f)),
        Value::Bool(b) => ColumnData::Bit(Some(*b)),
        Value::Dec(s) | Value::Text(s) | Value::DateTime(s) => ColumnData::String(Some(Cow::Owned(s.clone()))),
        Value::Bytes { len, head } if *len == head.len() as u64 => ColumnData::Binary(Some(Cow::Owned(head.clone()))),
        Value::Bytes { .. } => {
            return Err(err(
                ErrorKind::Unsupported,
                "Binary values can only be written when they were read completely",
            ));
        }
    })
}

fn type_name(ty: ColumnType) -> &'static str {
    use ColumnType as C;
    match ty {
        C::Null => "",
        C::Bit | C::Bitn => "bit",
        C::Int1 => "tinyint",
        C::Int2 => "smallint",
        C::Int4 => "int",
        C::Int8 => "bigint",
        C::Intn => "int",
        C::Datetime4 => "smalldatetime",
        C::Float4 => "real",
        C::Float8 | C::Floatn => "float",
        C::Money => "money",
        C::Money4 => "smallmoney",
        C::Datetime | C::Datetimen => "datetime",
        C::Guid => "uniqueidentifier",
        C::Decimaln => "decimal",
        C::Numericn => "numeric",
        C::Daten => "date",
        C::Timen => "time",
        C::Datetime2 => "datetime2",
        C::DatetimeOffsetn => "datetimeoffset",
        C::BigVarBin => "varbinary",
        C::BigVarChar => "varchar",
        C::BigBinary => "binary",
        C::BigChar => "char",
        C::NVarchar => "nvarchar",
        C::NChar => "nchar",
        C::Xml => "xml",
        C::Udt => "udt",
        C::Text => "text",
        C::Image => "image",
        C::NText => "ntext",
        C::SSVariant => "sql_variant",
    }
}

/// Does this statement change rows (so it gets a row count appended)? First word INSERT,
/// UPDATE, DELETE or MERGE, or a WITH that leads to one of them.
pub fn counts_rows(sql: &str) -> bool {
    const DML: [&str; 4] = ["INSERT", "UPDATE", "DELETE", "MERGE"];
    let words: Vec<String> = tokenize(sql, Dialect::MsSql)
        .into_iter()
        .filter(|t| matches!(t.kind, TokenKind::Keyword | TokenKind::Ident))
        .filter_map(|t| sql.get(t.range).map(str::to_uppercase))
        .collect();
    match words.first().map(String::as_str) {
        Some(w) if DML.contains(&w) => true,
        Some("WITH") => words.iter().any(|w| DML.contains(&w.as_str())),
        _ => false,
    }
}

/// Why reading stopped early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Cancelled,
    TimedOut,
    RowLimit,
}

/// Read every result set of a stream within the limits. Returns the outcomes so far, an error
/// if the server sent one, and why reading stopped early (the caller then sends Attention).
async fn read_stream(
    stream: &mut tiberius::QueryStream<'_>,
    limits: &Limits,
    cancel: &CancelToken,
    mut watch: std::pin::Pin<&mut impl std::future::Future<Output = Stop>>,
) -> (Vec<Outcome>, Option<DriverError>, Option<Stop>) {
    let mut out: Vec<Outcome> = Vec::new();
    let mut current: Option<(ResultSet, Vec<ColumnType>)> = None;
    let finish = |out: &mut Vec<Outcome>, cur: Option<(ResultSet, Vec<ColumnType>)>| {
        if let Some((rs, _)) = cur {
            if rs.columns.len() == 1 && rs.columns.first().is_some_and(|c| c == ROWCOUNT_MARK) {
                let n = rs.rows.first().and_then(|r| r.first()).map_or(0, |v| match v {
                    Value::Int(n) => u64::try_from(*n).unwrap_or(0),
                    _ => 0,
                });
                out.push(Outcome::Affected { rows: n });
            } else {
                out.push(Outcome::Rows(rs));
            }
        }
    };
    let mut stop = None;
    let mut error = None;
    loop {
        let item = tokio::select! {
            biased;
            s = watch.as_mut() => { stop = Some(s); break; }
            item = stream.next() => item,
        };
        match item {
            None => break,
            Some(Err(e)) => {
                error = Some(map_err(e));
                break;
            }
            Some(Ok(QueryItem::Metadata(meta))) => {
                finish(&mut out, current.take());
                if out.len() >= MAX_RESULTS {
                    stop = Some(Stop::RowLimit);
                    break;
                }
                let types: Vec<ColumnType> = meta.columns().iter().map(|c| c.column_type()).collect();
                let rs = ResultSet {
                    columns: meta.columns().iter().map(|c| c.name().to_string()).collect(),
                    types: types.iter().map(|t| type_name(*t).to_string()).collect(),
                    ..Default::default()
                };
                current = Some((rs, types));
            }
            Some(Ok(QueryItem::Row(row))) => {
                if cancel.is_cancelled() {
                    stop = Some(Stop::Cancelled);
                    break;
                }
                let Some((rs, types)) = current.as_mut() else { continue };
                if rs.rows.len() >= limits.max_rows {
                    rs.truncated = true;
                    stop = Some(Stop::RowLimit);
                    break;
                }
                let mut vals = Vec::with_capacity(types.len());
                for ((_, d), ty) in row.cells().zip(types.iter()) {
                    let mut v = cell(d, *ty);
                    rs.cells_cut |= v.truncate(limits.max_cell_bytes);
                    vals.push(v);
                }
                rs.rows.push(vals);
            }
        }
    }
    finish(&mut out, current.take());
    (out, error, stop)
}

/// Send a plain batch (no parameters) or `sp_executesql` and read what comes back.
async fn send(
    client: &mut Cl,
    text: &str,
    params: Vec<ColumnData<'static>>,
    limits: &Limits,
    cancel: &CancelToken,
) -> (Vec<Outcome>, Option<DriverError>, Option<Stop>) {
    // Watches the whole statement: also while the server has not answered yet (WAITFOR, locks).
    let start = tokio::time::Instant::now();
    let timeout = (limits.timeout_ms > 0).then(|| Duration::from_millis(limits.timeout_ms));
    let watch = async {
        loop {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if cancel.is_cancelled() {
                return Stop::Cancelled;
            }
            if timeout.is_some_and(|t| start.elapsed() >= t) {
                return Stop::TimedOut;
            }
        }
    };
    tokio::pin!(watch);
    let request = async {
        if params.is_empty() {
            client.simple_query(text).await
        } else {
            let mut q = Query::new(text);
            for p in params {
                q.bind(p);
            }
            q.query(client).await
        }
    };
    let started = tokio::select! {
        biased;
        s = watch.as_mut() => return (Vec::new(), None, Some(s)),
        r = request => r,
    };
    match started {
        Ok(mut stream) => read_stream(&mut stream, limits, cancel, watch).await,
        Err(e) => (Vec::new(), Some(map_err(e)), None),
    }
}

impl MsSqlConn {
    /// Run one batch (or one parameterised statement) and collect its results.
    fn run(&mut self, sql: &str, params: &[Value], limits: &Limits, cancel: &CancelToken) -> Vec<Result<Outcome>> {
        let params: Vec<ColumnData<'static>> = match params.iter().map(param).collect::<Result<_>>() {
            Ok(p) => p,
            Err(e) => return vec![Err(e)],
        };
        let text = if counts_rows(sql) {
            format!("{sql}\n;SELECT CAST(@@ROWCOUNT AS bigint) AS [{ROWCOUNT_MARK}]")
        } else {
            sql.to_string()
        };
        let rt = &self.rt;
        let Some(client) = self.client.as_mut() else {
            return vec![Err(closed(&self.broken))];
        };
        let (outcomes, error, stop, broken) = rt.block_on(async {
            let (outcomes, error, stop) = send(client, &text, params, limits, cancel).await;
            // The stream borrowed the client; it is gone now. Ask the server to stop the rest.
            let mut broken = None;
            if stop.is_some() {
                match tokio::time::timeout(Duration::from_secs(10), client.cancel_query()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => broken = Some(e.to_string()),
                    Err(_) => broken = Some("no answer to the cancel request within 10 s".into()),
                }
            }
            (outcomes, error, stop, broken)
        });
        if let Some(why) = broken {
            // Out of sync with the server: never reuse it.
            self.client = None;
            self.broken = Some(why);
        }
        let mut list: Vec<Result<Outcome>> = outcomes.into_iter().map(Ok).collect();
        match stop {
            Some(Stop::Cancelled) => list.push(Err(err(ErrorKind::Cancelled, "cancelled"))),
            Some(Stop::TimedOut) => list.push(Err(err(
                ErrorKind::Cancelled,
                format!("Stopped after the time limit of {} s", limits.timeout_ms / 1000),
            ))),
            Some(Stop::RowLimit) | None => {}
        }
        if let Some(e) = error {
            list.push(Err(e));
        }
        if list.is_empty() {
            list.push(Ok(Outcome::Ok));
        }
        list
    }
}

/// `((0))` → `0`, `(getdate())` → `getdate()`: SQL Server stores defaults, checks and computed
/// columns in parentheses.
pub fn strip_parens(s: &str) -> String {
    let mut s = s.trim();
    while s.starts_with('(') && s.ends_with(')') && wraps_all(s) {
        s = s.get(1..s.len() - 1).unwrap_or(s).trim();
    }
    s.to_string()
}

/// The first `(` closes only at the last character (strings and brackets respected).
fn wraps_all(s: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let n = s.chars().count();
    for (i, c) in s.chars().enumerate() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' => quote = Some('\''),
                '[' => quote = Some(']'),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && i + 1 < n {
                        return false;
                    }
                }
                _ => {}
            },
        }
    }
    depth == 0
}

/// A user-defined type name goes into DDL; anything but a plain word is quoted.
fn user_type(name: String) -> String {
    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        name
    } else {
        dbcraft_sql::quote_ident(&name, dbcraft_sql::Dialect::MsSql)
    }
}

/// Rough size of a catalog row: its texts are what can be large.
fn row_bytes(row: &Row) -> usize {
    row.cells()
        .map(|(_, data)| match data {
            ColumnData::String(Some(s)) => s.len(),
            ColumnData::Binary(Some(b)) => b.len(),
            _ => 8,
        })
        .sum()
}

/// Type as written in DDL: `nvarchar(50)`, `decimal(10,2)`, `varbinary(max)`, `datetime2(7)`.
pub fn full_type(name: &str, max_length: i64, precision: i64, scale: i64) -> String {
    let len = |n: i64| if n < 0 { "max".to_string() } else { n.to_string() };
    match name.to_lowercase().as_str() {
        "varchar" | "char" | "varbinary" | "binary" => format!("{name}({})", len(max_length)),
        "nvarchar" | "nchar" => format!(
            "{name}({})",
            if max_length < 0 {
                "max".into()
            } else {
                (max_length / 2).to_string()
            }
        ),
        "decimal" | "numeric" => format!("{name}({precision},{scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{name}({scale})"),
        "float" if precision != 53 => format!("float({precision})"),
        _ => name.to_string(),
    }
}

impl Connection for MsSqlConn {
    fn ping(&mut self) -> Result<()> {
        let rt = &self.rt;
        let client = self.client.as_mut().ok_or_else(|| closed(&self.broken))?;
        let r = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                client.simple_query("SELECT 1").await?.into_results().await
            })
            .await
        });
        match r {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(map_err(e)),
            Err(_) => {
                // No answer: the connection is in an unknown state, give it up.
                self.client = None;
                self.broken = Some("No answer to a ping within 10 s".into());
                Err(err(ErrorKind::Connect, "No answer to a ping within 10 s"))
            }
        }
    }

    fn info(&self) -> &ServerInfo {
        &self.info
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(self
            .rows(
                "SELECT name FROM sys.databases WHERE HAS_DBACCESS(name) = 1 AND state = 0 ORDER BY name",
                vec![],
            )?
            .iter()
            .map(|r| text(r, 0))
            .collect())
    }

    fn schemas(&mut self, db: &str) -> Result<Vec<String>> {
        let sys = Self::sys(db);
        Ok(self
            .rows(
                &format!(
                    "SELECT name FROM {sys}schemas WHERE schema_id < 16384 \
                     AND name NOT IN (N'sys', N'INFORMATION_SCHEMA', N'guest') \
                     ORDER BY CASE WHEN name = N'dbo' THEN 0 ELSE 1 END, name"
                ),
                vec![],
            )?
            .iter()
            .map(|r| text(r, 0))
            .collect())
    }

    fn objects(&mut self, db: &str, schema: &str) -> Result<ObjectList> {
        let sys = Self::sys(db);
        let mut out = ObjectList::default();
        for r in self.rows(
            &format!(
                "SELECT o.name, o.type, (SELECT SUM(p.rows) FROM {sys}partitions p \
                   WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) \
                 FROM {sys}objects o JOIN {sys}schemas s ON s.schema_id = o.schema_id \
                 WHERE s.name = @P1 AND o.is_ms_shipped = 0 \
                   AND o.type IN ('U', 'V', 'P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'TR') \
                 ORDER BY o.name"
            ),
            vec![nvarchar(schema_or_dbo(schema))],
        )? {
            let name = text(&r, 0);
            match text(&r, 1).trim() {
                "U" => out.tables.push((name, u64::try_from(int(&r, 2)).unwrap_or(0))),
                "V" => out.views.push(name),
                "P" | "PC" => out.procedures.push(name),
                "TR" => out.triggers.push(name),
                _ => out.functions.push(name),
            }
        }
        Ok(out)
    }

    fn diagram_tables(&mut self, db: &str, schema: &str, names: &[String]) -> Result<Vec<DiagramTable>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let sys = Self::sys(db);
        let marks: Vec<String> = (0..names.len()).map(|i| format!("@P{}", i + 2)).collect();
        let marks = marks.join(", ");
        let own = schema_or_dbo(schema);
        let params = || {
            std::iter::once(nvarchar(own))
                .chain(names.iter().map(|n| nvarchar(n)))
                .collect::<Vec<_>>()
        };
        let mut tables: Vec<DiagramTable> = names
            .iter()
            .map(|name| DiagramTable {
                schema: schema.to_string(),
                name: name.clone(),
                ..Default::default()
            })
            .collect();
        for r in self.rows(
            &format!(
                "SELECT o.name, c.name, t.name, c.max_length, c.precision, c.scale, c.is_nullable, \
                        t.is_user_defined, \
                        CASE WHEN EXISTS (SELECT 1 FROM {sys}indexes i \
                          JOIN {sys}index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                          WHERE i.object_id = c.object_id AND i.is_primary_key = 1 \
                            AND ic.column_id = c.column_id) THEN 1 ELSE 0 END \
                 FROM {sys}objects o JOIN {sys}schemas s ON s.schema_id = o.schema_id \
                 JOIN {sys}columns c ON c.object_id = o.object_id \
                 JOIN {sys}types t ON t.user_type_id = c.user_type_id \
                 WHERE s.name = @P1 AND o.name IN ({marks}) ORDER BY o.name, c.column_id"
            ),
            params(),
        )? {
            let table = text(&r, 0);
            let type_name = text(&r, 2);
            let ty = if bool_at(&r, 7) {
                user_type(type_name)
            } else {
                full_type(&type_name, int(&r, 3), int(&r, 4), int(&r, 5))
            };
            if let Some(t) = tables.iter_mut().find(|t| t.name == table) {
                t.columns.push(DiagramColumn {
                    name: text(&r, 1),
                    ty,
                    nullable: bool_at(&r, 6),
                    pk: int(&r, 8) == 1,
                });
            }
        }
        for r in self.rows(
            &format!(
                "SELECT o.name, fk.name, pc.name, rt.name, rc.name, fk.delete_referential_action_desc, \
                        fk.update_referential_action_desc, rs.name \
                 FROM {sys}foreign_keys fk \
                 JOIN {sys}objects o ON o.object_id = fk.parent_object_id \
                 JOIN {sys}schemas s ON s.schema_id = o.schema_id \
                 JOIN {sys}foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
                 JOIN {sys}columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
                 JOIN {sys}objects rt ON rt.object_id = fkc.referenced_object_id \
                 JOIN {sys}schemas rs ON rs.schema_id = rt.schema_id \
                 JOIN {sys}columns rc ON rc.object_id = fkc.referenced_object_id \
                   AND rc.column_id = fkc.referenced_column_id \
                 WHERE s.name = @P1 AND o.name IN ({marks}) \
                 ORDER BY o.name, fk.name, fkc.constraint_column_id"
            ),
            params(),
        )? {
            let (table, name) = (text(&r, 0), text(&r, 1));
            let Some(t) = tables.iter_mut().find(|t| t.name == table) else {
                continue;
            };
            match t.foreign_keys.iter_mut().find(|f| f.name == name) {
                Some(f) => {
                    f.columns.push(text(&r, 2));
                    f.ref_columns.push(text(&r, 4));
                }
                None => t.foreign_keys.push(ForeignKeyInfo {
                    name,
                    columns: vec![text(&r, 2)],
                    ref_table: text(&r, 3),
                    ref_columns: vec![text(&r, 4)],
                    on_delete: text(&r, 5).replace('_', " "),
                    on_update: text(&r, 6).replace('_', " "),
                    ref_schema: Some(text(&r, 7)).filter(|s| s != own).unwrap_or_default(),
                }),
            }
        }
        Ok(tables)
    }

    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo> {
        let (id, ty, comment) = self.object(path)?;
        if ty != "U" && ty != "V" {
            return Err(err(
                ErrorKind::NotFound,
                format!("'{}' is not a table or view", path.qualified()),
            ));
        }
        let sys = Self::sys(&path.db);
        let p = || vec![ColumnData::I32(Some(id))];
        let rows_estimate = self
            .rows(
                &format!("SELECT SUM(rows) FROM {sys}partitions WHERE object_id = @P1 AND index_id IN (0, 1)"),
                p(),
            )?
            .first()
            .map_or(0, |r| u64::try_from(int(r, 0)).unwrap_or(0));
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for r in self.rows(
            &format!(
                "SELECT i.name, i.is_unique, i.is_primary_key, c.name, i.type_desc, i.is_unique_constraint, \
                        ic.is_descending_key, i.filter_definition \
                 FROM {sys}indexes i \
                 JOIN {sys}index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 JOIN {sys}columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 WHERE i.object_id = @P1 AND i.type > 0 AND i.is_hypothetical = 0 AND ic.is_included_column = 0 \
                 ORDER BY i.is_primary_key DESC, i.name, ic.key_ordinal"
            ),
            p(),
        )? {
            let name = text(&r, 0);
            let col = text(&r, 3);
            let kind = text(&r, 4).to_uppercase();
            let options = bool_at(&r, 6).then(|| (col.clone(), " DESC".to_string()));
            let filter = text(&r, 7);
            match indexes.iter_mut().find(|i| i.name == name) {
                Some(ix) => {
                    ix.columns.push(col);
                    ix.options.extend(options);
                }
                None => indexes.push(IndexInfo {
                    unique: bool_at(&r, 1),
                    primary: bool_at(&r, 2),
                    name,
                    columns: vec![col],
                    // A unique key is dropped as a constraint; a non-primary clustered index
                    // keeps its kind when created again.
                    kind: if bool_at(&r, 2) {
                        String::new()
                    } else if bool_at(&r, 5) {
                        "UNIQUE CONSTRAINT".into()
                    } else if kind == "NONCLUSTERED" {
                        String::new()
                    } else {
                        kind.replace('_', " ")
                    },
                    options: options.into_iter().collect(),
                    tail: if filter.is_empty() {
                        String::new()
                    } else {
                        format!(" WHERE {filter}")
                    },
                }),
            }
        }
        let mut included: Vec<(String, Vec<String>)> = Vec::new();
        for r in self.rows(
            &format!(
                "SELECT i.name, c.name FROM {sys}indexes i \
                 JOIN {sys}index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 JOIN {sys}columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 WHERE i.object_id = @P1 AND i.type = 2 AND ic.is_included_column = 1 \
                 ORDER BY i.name, c.name"
            ),
            p(),
        )? {
            let (name, column) = (text(&r, 0), format!("[{}]", text(&r, 1).replace(']', "]]")));
            match included.iter_mut().find(|i| i.0 == name) {
                Some(i) => i.1.push(column),
                None => included.push((name, vec![column])),
            }
        }
        for (name, columns) in included {
            if let Some(ix) = indexes.iter_mut().find(|i| i.name == name) {
                ix.tail = format!(" INCLUDE ({}){}", columns.join(", "), ix.tail);
            }
        }
        let pk_cols: Vec<String> = indexes
            .iter()
            .find(|i| i.primary)
            .map(|i| i.columns.clone())
            .unwrap_or_default();
        let mut columns = Vec::new();
        for r in self.rows(
            &format!(
                "SELECT c.name, t.name, c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, \
                        dc.definition, cc.definition, cc.is_persisted, c.collation_name, \
                        CAST(ep.value AS nvarchar(4000)), t.is_user_defined, dc.name \
                 FROM {sys}columns c \
                 JOIN {sys}types t ON t.user_type_id = c.user_type_id \
                 LEFT JOIN {sys}default_constraints dc ON dc.parent_object_id = c.object_id \
                   AND dc.parent_column_id = c.column_id \
                 LEFT JOIN {sys}computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
                 LEFT JOIN {sys}extended_properties ep ON ep.class = 1 AND ep.major_id = c.object_id \
                   AND ep.minor_id = c.column_id AND ep.name = N'MS_Description' \
                 WHERE c.object_id = @P1 ORDER BY c.column_id"
            ),
            p(),
        )? {
            let name = text(&r, 0);
            let type_name = text(&r, 1);
            let ty = if bool_at(&r, 12) {
                user_type(type_name)
            } else {
                full_type(&type_name, int(&r, 2), int(&r, 3), int(&r, 4))
            };
            let generated = if is_null(&r, 8) {
                String::new()
            } else {
                strip_parens(&text(&r, 8))
            };
            columns.push(ColumnInfo {
                pk: pk_cols.contains(&name),
                name,
                ty,
                nullable: bool_at(&r, 5),
                default: if is_null(&r, 7) {
                    String::new()
                } else {
                    strip_parens(&text(&r, 7))
                },
                auto: bool_at(&r, 6),
                comment: text(&r, 11),
                on_update: String::new(),
                stored: !generated.is_empty() && bool_at(&r, 9),
                generated,
                collation: text(&r, 10),
                default_name: text(&r, 13),
            });
        }
        let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
        for r in self.rows(
            &format!(
                "SELECT fk.name, pc.name, rt.name, rc.name, fk.delete_referential_action_desc, \
                        fk.update_referential_action_desc, rs.name \
                 FROM {sys}foreign_keys fk \
                 JOIN {sys}foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
                 JOIN {sys}columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
                 JOIN {sys}objects rt ON rt.object_id = fkc.referenced_object_id \
                 JOIN {sys}schemas rs ON rs.schema_id = rt.schema_id \
                 JOIN {sys}columns rc ON rc.object_id = fkc.referenced_object_id \
                   AND rc.column_id = fkc.referenced_column_id \
                 WHERE fk.parent_object_id = @P1 ORDER BY fk.name, fkc.constraint_column_id"
            ),
            p(),
        )? {
            let name = text(&r, 0);
            match foreign_keys.iter_mut().find(|f| f.name == name) {
                Some(f) => {
                    f.columns.push(text(&r, 1));
                    f.ref_columns.push(text(&r, 3));
                }
                None => foreign_keys.push(ForeignKeyInfo {
                    name,
                    columns: vec![text(&r, 1)],
                    ref_table: text(&r, 2),
                    ref_columns: vec![text(&r, 3)],
                    on_delete: text(&r, 4).replace('_', " "),
                    on_update: text(&r, 5).replace('_', " "),
                    // Empty = the table's own schema (what the designer's table list offers).
                    ref_schema: Some(text(&r, 6))
                        .filter(|s| s != schema_or_dbo(&path.schema))
                        .unwrap_or_default(),
                }),
            }
        }
        let checks = self
            .rows(
                &format!(
                    "SELECT name, definition FROM {sys}check_constraints WHERE parent_object_id = @P1 ORDER BY name"
                ),
                p(),
            )?
            .iter()
            .map(|r| CheckInfo {
                column: false,
                name: text(r, 0),
                expr: strip_parens(&text(r, 1)),
            })
            .collect();
        Ok(TableInfo {
            path: ObjectPath::new(&path.db, schema_or_dbo(&path.schema), &path.table),
            rows_estimate,
            columns,
            indexes,
            foreign_keys,
            checks,
            comment,
            rebuild_blocked: String::new(),
        })
    }

    fn ddl(&mut self, path: &ObjectPath) -> Result<String> {
        let (id, ty, _) = self.object(path)?;
        if ty == "U" {
            let t = self.describe(path)?;
            return Ok(dbcraft_sql::ddl::create_table(&t, Dialect::MsSql));
        }
        // Views, procedures, functions, triggers: the module text as written (NULL without the
        // VIEW DEFINITION permission).
        let sys = Self::sys(&path.db);
        let rows = self.rows(
            &format!("SELECT definition FROM {sys}sql_modules WHERE object_id = @P1"),
            vec![ColumnData::I32(Some(id))],
        )?;
        match rows.first() {
            Some(r) if !is_null(r, 0) => Ok(text(r, 0)),
            _ => Err(err(
                ErrorKind::Unsupported,
                "The server does not show this definition (VIEW DEFINITION permission missing?)",
            )),
        }
    }

    fn execute(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome> {
        // The first result (the editor gets all of them through execute_all).
        self.execute_all(db, sql, params, limits, cancel)
            .into_iter()
            .next()
            .unwrap_or(Ok(Outcome::Ok))
    }

    fn execute_all(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Vec<Result<Outcome>> {
        if let Err(e) = cancel.check() {
            return vec![Err(e)];
        }
        if let Err(e) = self.use_db(db) {
            return vec![Err(e)];
        }
        let list = self.run(sql, params, limits, cancel);
        // A batch may switch the database itself (USE): ask which one is current now.
        if self.client.is_some()
            && let Ok(rows) = self.rows("SELECT DB_NAME()", vec![])
            && let Some(r) = rows.first()
        {
            self.current_db = text(r, 0);
        }
        list
    }

    fn stream(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
        sink: &mut dyn RowSink,
    ) -> Result<u64> {
        cancel.check()?;
        self.use_db(db)?;
        let params: Vec<ColumnData<'static>> = params.iter().map(param).collect::<Result<_>>()?;
        let rt = &self.rt;
        let Some(client) = self.client.as_mut() else {
            return Err(closed(&self.broken));
        };
        let (result, broken) = rt.block_on(async {
            let (result, attention) = stream_send(client, sql, params, cancel, sink).await;
            let mut broken = None;
            if attention {
                match tokio::time::timeout(Duration::from_secs(10), client.cancel_query()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => broken = Some(e.to_string()),
                    Err(_) => broken = Some("no answer to the cancel request within 10 s".into()),
                }
            }
            (result, broken)
        });
        if let Some(why) = broken {
            self.client = None;
            self.broken = Some(why);
        }
        result
    }
}

/// Send a query and hand its first result set to `sink`. Returns the result and whether the
/// server must be asked to stop the rest (cancel, sink error, further result sets).
async fn stream_send(
    client: &mut Cl,
    text: &str,
    params: Vec<ColumnData<'static>>,
    cancel: &CancelToken,
    sink: &mut dyn RowSink,
) -> (Result<u64>, bool) {
    let cancelled = || err(ErrorKind::Cancelled, "cancelled");
    let watch = async {
        loop {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if cancel.is_cancelled() {
                return;
            }
        }
    };
    tokio::pin!(watch);
    let request = async {
        if params.is_empty() {
            client.simple_query(text).await
        } else {
            let mut q = Query::new(text);
            for p in params {
                q.bind(p);
            }
            q.query(client).await
        }
    };
    let started = tokio::select! {
        biased;
        () = watch.as_mut() => return (Err(cancelled()), true),
        r = request => r,
    };
    let mut stream = match started {
        Ok(s) => s,
        Err(e) => return (Err(map_err(e)), false),
    };
    let mut current: Option<(Vec<String>, Vec<ColumnType>)> = None;
    let mut n = 0u64;
    loop {
        let item = tokio::select! {
            biased;
            () = watch.as_mut() => return (Err(cancelled()), true),
            item = stream.next() => item,
        };
        match item {
            None => return (Ok(n), false),
            Some(Err(e)) => return (Err(map_err(e)), false),
            Some(Ok(QueryItem::Metadata(meta))) => {
                if current.is_some() {
                    // Only the first result set is wanted.
                    return (Ok(n), true);
                }
                let names: Vec<String> = meta.columns().iter().map(|c| c.name().to_string()).collect();
                let types: Vec<ColumnType> = meta.columns().iter().map(|c| c.column_type()).collect();
                let type_names: Vec<String> = types.iter().map(|t| type_name(*t).to_string()).collect();
                if let Err(e) = sink.columns(&names, &type_names) {
                    return (Err(e), true);
                }
                current = Some((names, types));
            }
            Some(Ok(QueryItem::Row(row))) => {
                let Some((names, types)) = current.as_ref() else {
                    continue;
                };
                let mut vals = Vec::with_capacity(types.len());
                for (i, ((_, d), ty)) in row.cells().zip(types.iter()).enumerate() {
                    let v = cell_with(d, *ty, usize::MAX);
                    let size = crate::value_size(&v);
                    if size > crate::STREAM_CELL_MAX {
                        let name = names.get(i).map_or("", String::as_str);
                        return (Err(crate::cell_too_large(name, size)), true);
                    }
                    vals.push(v);
                }
                if let Err(e) = sink.row(vals) {
                    return (Err(e), true);
                }
                n += 1;
            }
        }
    }
}

impl Drop for MsSqlConn {
    fn drop(&mut self) {
        if let Some(c) = self.client.take() {
            let _ = self
                .rt
                .block_on(async { tokio::time::timeout(Duration::from_secs(2), c.close()).await });
        }
    }
}

/// Is this kind handled here?
pub fn handles(kind: DbKind) -> bool {
    kind == DbKind::MsSql
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parentheses_around_defaults_go() {
        assert_eq!(strip_parens("((0))"), "0");
        assert_eq!(strip_parens("(getdate())"), "getdate()");
        assert_eq!(strip_parens("(N'(a)')"), "N'(a)'");
        assert_eq!(strip_parens("([a]>(0) AND [b]<(5))"), "[a]>(0) AND [b]<(5)");
        assert_eq!(strip_parens("(1)+(2)"), "(1)+(2)");
        assert_eq!(strip_parens("('a)b')"), "'a)b'");
    }

    #[test]
    fn types_are_rebuilt_from_the_catalog() {
        assert_eq!(full_type("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(full_type("nvarchar", -1, 0, 0), "nvarchar(max)");
        assert_eq!(full_type("varbinary", -1, 0, 0), "varbinary(max)");
        assert_eq!(full_type("decimal", 9, 10, 2), "decimal(10,2)");
        assert_eq!(full_type("datetime2", 8, 27, 7), "datetime2(7)");
        assert_eq!(full_type("float", 8, 53, 0), "float");
        assert_eq!(full_type("int", 4, 10, 0), "int");
    }

    #[test]
    fn decimals_stay_exact() {
        assert_eq!(decimal_text(12345, 2), "123.45");
        assert_eq!(decimal_text(-5, 3), "-0.005");
        assert_eq!(decimal_text(7, 0), "7");
        assert!(decimal_text(i128::MIN, 38).starts_with("-1.70141"));
        assert_eq!(
            decimal_text(99_999_999_999_999_999_999_999_999_999_999_999_999, 0),
            "99999999999999999999999999999999999999"
        );
    }

    #[test]
    fn dates_and_times_come_out_as_sql_server_shows_them() {
        use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
        // 2024-02-29 = day 738944 since 0001-01-01.
        let d = Date::new(738_944);
        assert_eq!(
            cell(&ColumnData::Date(Some(d)), ColumnType::Daten).display(),
            "2024-02-29"
        );
        let t = Time::new(452_961_234_567, 7);
        assert_eq!(
            cell(&ColumnData::Time(Some(t)), ColumnType::Timen).display(),
            "12:34:56.1234567"
        );
        let dt2 = DateTime2::new(d, Time::new(3_600, 0));
        assert_eq!(
            cell(&ColumnData::DateTime2(Some(dt2)), ColumnType::Datetime2).display(),
            "2024-02-29 01:00:00"
        );
        // 1900-01-02 00:00:01 and 299/300 s.
        let dt = DateTime::new(1, 599);
        assert_eq!(
            cell(&ColumnData::DateTime(Some(dt)), ColumnType::Datetimen).display(),
            "1900-01-02 00:00:01.997"
        );
        let sdt = SmallDateTime::new(0, 61);
        assert_eq!(
            cell(&ColumnData::SmallDateTime(Some(sdt)), ColumnType::Datetime4).display(),
            "1900-01-01 01:01:00"
        );
        // 23:30 UTC with +02:00 is 01:30 on the next day.
        let utc = DateTime2::new(d, Time::new(23 * 3600 + 30 * 60, 0));
        let dto = DateTimeOffset::new(utc, 120);
        assert_eq!(
            cell(&ColumnData::DateTimeOffset(Some(dto)), ColumnType::DatetimeOffsetn).display(),
            "2024-03-01 01:30:00 +02:00"
        );
        let dto = DateTimeOffset::new(DateTime2::new(d, Time::new(30 * 60, 0)), -90);
        assert_eq!(
            cell(&ColumnData::DateTimeOffset(Some(dto)), ColumnType::DatetimeOffsetn).display(),
            "2024-02-28 23:00:00 -01:30"
        );
    }

    #[test]
    fn money_keeps_four_decimals() {
        assert_eq!(
            cell(&ColumnData::F64(Some(12.5)), ColumnType::Money),
            Value::Dec("12.5000".into())
        );
        assert_eq!(
            cell(&ColumnData::F64(Some(12.5)), ColumnType::Float8),
            Value::Float(12.5)
        );
    }

    #[test]
    fn data_changes_get_a_row_count() {
        assert!(counts_rows("UPDATE t SET a = 1"));
        assert!(counts_rows("  insert into t values (1)"));
        assert!(counts_rows(
            "WITH x AS (SELECT 1 a) DELETE FROM t WHERE a IN (SELECT a FROM x)"
        ));
        assert!(!counts_rows("SELECT * FROM t"));
        assert!(!counts_rows("WITH x AS (SELECT 1 a) SELECT * FROM x"));
        assert!(!counts_rows("-- UPDATE\nSELECT 1"));
        assert!(!counts_rows("CREATE PROCEDURE p AS UPDATE t SET a = 1"));
    }
}
