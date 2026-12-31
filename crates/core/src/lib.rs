//! Shared types of DBCraft: connection settings, cell values, schema objects and results.
//! No IO here; every layer above uses these types.

use serde::{Deserialize, Serialize};

/// Stable id of a saved connection (not its position in a list).
pub type ConnId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbKind {
    MySql,
    MariaDb,
    MsSql,
    /// A database file; no server, user or password.
    Sqlite,
}

impl DbKind {
    pub const ALL: [DbKind; 4] = [DbKind::MySql, DbKind::MariaDb, DbKind::MsSql, DbKind::Sqlite];

    pub fn label(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::MsSql => "SQL Server",
            Self::Sqlite => "SQLite",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::MySql | Self::MariaDb => 3306,
            Self::MsSql => 1433,
            Self::Sqlite => 0,
        }
    }

    /// T-SQL databases have schemas (dbo, sales …); in MySQL the database is the schema.
    pub fn has_schemas(self) -> bool {
        self == Self::MsSql
    }
}

/// Marker colour of a connection. Never the only signal: production also shows text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    #[default]
    None,
    Red,
    Amber,
    Green,
    Blue,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentAccess {
    #[default]
    None,
    ReadOnly,
    ReadWrite,
}

/// TLS like the mysql client's `--ssl-mode` (KONZEPT 9.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    Off,
    /// TLS if the server offers it, certificate not checked.
    Preferred,
    /// TLS or no connection; certificate not checked (not safe against interception).
    Required,
    /// TLS, certificate signed by a public authority or the configured CA file, host name checked.
    #[default]
    Verify,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshAuth {
    Password,
    #[default]
    Key,
    Agent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// Key file for [`SshAuth::Key`].
    #[serde(default)]
    pub key_file: String,
}

/// Seconds to wait when connecting, unless the connection says otherwise.
pub const DEFAULT_CONNECT_TIMEOUT: u32 = 20;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A saved connection. Holds no secrets: passwords live in the keychain or vault (M2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnConfig {
    pub id: ConnId,
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Database to open first (optional).
    #[serde(default)]
    pub database: String,
    /// SQLite: absolute path of the database file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub production: bool,
    #[serde(default)]
    pub mark: Mark,
    #[serde(default)]
    pub tls: TlsMode,
    /// CA certificate (PEM) for [`TlsMode::Verify`] with an own authority; empty = public CAs.
    #[serde(default)]
    pub ca_file: String,
    #[serde(default)]
    pub ssh: Option<SshConfig>,
    /// Seconds to wait when connecting (SSH and database each); 0 = default (20 s).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub connect_timeout: u32,
    #[serde(default)]
    pub agent: AgentAccess,
    /// Own database login for agents (recommended: read rights only).
    #[serde(default)]
    pub agent_login: String,
    /// Column name patterns agents see as `[redacted]`, e.g. `*password*`.
    #[serde(default = "default_redact")]
    pub redact: Vec<String>,
    /// Demo data set served by the in-memory driver instead of a real server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demo: Option<String>,
}

impl ConnConfig {
    pub fn new(id: ConnId, name: &str, kind: DbKind, host: &str, user: &str) -> Self {
        Self {
            id,
            name: name.into(),
            kind,
            host: host.into(),
            port: kind.default_port(),
            user: user.into(),
            database: String::new(),
            file: String::new(),
            folder: String::new(),
            production: false,
            mark: Mark::None,
            tls: TlsMode::Verify,
            ca_file: String::new(),
            ssh: None,
            connect_timeout: 0,
            agent: AgentAccess::None,
            agent_login: String::new(),
            redact: default_redact(),
            demo: None,
        }
    }

    /// Time limit for connecting: [`ConnConfig::connect_timeout`], 0 = 20 s, at most 300 s.
    pub fn connect_wait(&self) -> std::time::Duration {
        let s = match self.connect_timeout {
            0 => DEFAULT_CONNECT_TIMEOUT,
            n => n.min(300),
        };
        std::time::Duration::from_secs(u64::from(s))
    }

    /// What agents may do: production connections are read only, whatever is configured.
    pub fn agent_access(&self) -> AgentAccess {
        match self.agent {
            AgentAccess::ReadWrite if self.production => AgentAccess::ReadOnly,
            a => a,
        }
    }

    pub fn is_redacted(&self, column: &str) -> bool {
        self.redact.iter().any(|p| glob_match(p, column))
    }
}

pub fn default_redact() -> Vec<String> {
    [
        "*password*",
        "*passwd*",
        "*passwort*",
        "*kennwort*",
        "*pwd*",
        "*token*",
        "*secret*",
        "*api_key*",
        "*apikey*",
        "*hash*",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Case-insensitive glob with `*` (any run) and `?` (one character).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    // Iterative matcher with backtracking to the last star: linear memory, no recursion.
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(c) if *c == '?' || Some(c) == t.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    p.get(pi..).is_some_and(|rest| rest.iter().all(|c| *c == '*'))
}

/// One cell value. Exact numbers stay text (never through f64).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "lowercase")]
pub enum Value {
    Null,
    Int(i64),
    /// Unsigned values above `i64::MAX` (BIGINT UNSIGNED).
    UInt(u64),
    Float(f64),
    /// DECIMAL/NUMERIC/MONEY as text.
    Dec(String),
    Text(String),
    /// Date, time or date-time as the server sent it.
    DateTime(String),
    Bool(bool),
    /// Binary data: total size and the first bytes (for a hex preview).
    Bytes {
        len: u64,
        head: Vec<u8>,
    },
}

impl Value {
    /// Text for grids, CSV and the CLI.
    pub fn display(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Int(v) => v.to_string(),
            Self::UInt(v) => v.to_string(),
            Self::Float(v) => v.to_string(),
            Self::Dec(s) | Self::Text(s) | Self::DateTime(s) => s.clone(),
            Self::Bool(b) => if *b { "1" } else { "0" }.into(),
            Self::Bytes { len, .. } => format!("[BLOB {len} B]"),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Int(_) | Self::UInt(_) | Self::Float(_) | Self::Dec(_) | Self::Bool(_)
        )
    }

    /// Cut long text to `max` bytes (on a char boundary). Returns whether it was cut.
    pub fn truncate(&mut self, max: usize) -> bool {
        match self {
            Self::Text(s) | Self::Dec(s) | Self::DateTime(s) if s.len() > max => {
                let mut end = max;
                while end > 0 && !s.is_char_boundary(end) {
                    end -= 1;
                }
                s.truncate(end);
                s.push('…');
                true
            }
            Self::Bytes { head, .. } if head.len() > max => {
                head.truncate(max);
                true
            }
            _ => false,
        }
    }
}

/// `db.schema.table` (schema empty for MySQL).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectPath {
    pub db: String,
    #[serde(default)]
    pub schema: String,
    pub table: String,
}

impl ObjectPath {
    pub fn new(db: &str, schema: &str, table: &str) -> Self {
        Self {
            db: db.into(),
            schema: schema.into(),
            table: table.into(),
        }
    }

    pub fn qualified(&self) -> String {
        if self.schema.is_empty() {
            format!("{}.{}", self.db, self.table)
        } else {
            format!("{}.{}.{}", self.db, self.schema, self.table)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    /// Type as the server shows it, e.g. `decimal(10,2)`, `nvarchar(max)`.
    pub ty: String,
    pub nullable: bool,
    /// Default expression as SQL text; empty = none.
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub pk: bool,
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub comment: String,
    /// `ON UPDATE` expression (MySQL, e.g. `current_timestamp()`); empty = none.
    #[serde(default)]
    pub on_update: String,
    /// Expression of a generated (computed) column; empty = a normal column.
    #[serde(default)]
    pub generated: String,
    /// A generated column is stored (else virtual).
    #[serde(default)]
    pub stored: bool,
    /// Collation of a text column as the server reports it; empty = table default.
    #[serde(default)]
    pub collation: String,
    /// SQL Server: name of the column's DEFAULT constraint (it must be dropped by name before the
    /// default or the column changes); empty = none or MySQL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    #[serde(default)]
    pub primary: bool,
    /// Empty for a normal index, else `FULLTEXT` or `SPATIAL` (MySQL); SQL Server: `CLUSTERED`,
    /// `UNIQUE CONSTRAINT` (a unique key, dropped as a constraint), `XML`, `SPATIAL`, … .
    #[serde(default)]
    pub kind: String,
    /// What follows a column in the key, as SQL: prefix length (`(100)`, MySQL), ` DESC`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<(String, String)>,
    /// SQL Server: ` INCLUDE (…)` and ` WHERE …` after the key columns.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignKeyInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// `RESTRICT`, `CASCADE`, `SET NULL`, `NO ACTION`.
    pub on_delete: String,
    #[serde(default)]
    pub on_update: String,
    /// SQL Server: schema of the referenced table; empty = the table's own schema.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ref_schema: String,
}

/// A CHECK constraint; `expr` is SQL as the server shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckInfo {
    pub name: String,
    pub expr: String,
    /// MariaDB: written as part of the column of the same name, and lost when that column is
    /// redefined without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub column: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableInfo {
    pub path: ObjectPath,
    /// Estimate from the statistics (never a COUNT(*)).
    pub rows_estimate: u64,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
    #[serde(default)]
    pub checks: Vec<CheckInfo>,
    #[serde(default)]
    pub comment: String,
    /// SQLite: why the designer cannot rebuild the table; empty = it can.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rebuild_blocked: String,
}

/// The tables of a database (or schema) with their keys, for an entity relationship diagram.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagram {
    pub tables: Vec<TableInfo>,
    /// Tables left out because there are more than a diagram can show.
    #[serde(default)]
    pub omitted: usize,
}

/// A column as the ER diagram draws it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramColumn {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub pk: bool,
}

/// A table as the ER diagram draws it. Deliberately not a [`TableInfo`]: it has no indexes,
/// defaults, comments or checks and must never be used to build statements.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<DiagramColumn>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
}

impl From<TableInfo> for DiagramTable {
    fn from(t: TableInfo) -> Self {
        Self {
            schema: t.path.schema,
            name: t.path.table,
            columns: t
                .columns
                .into_iter()
                .map(|c| DiagramColumn {
                    name: c.name,
                    ty: c.ty,
                    nullable: c.nullable,
                    pk: c.pk,
                })
                .collect(),
            foreign_keys: t.foreign_keys,
        }
    }
}

/// What the ER diagram of a database (or schema) shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramData {
    pub tables: Vec<DiagramTable>,
    /// Tables left out because there are more than a diagram can show.
    #[serde(default)]
    pub omitted: usize,
}

/// A column in the table designer. `was` is its name on the server (None = new column), so
/// renames and moves are told apart from drops and adds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    #[serde(flatten)]
    pub column: ColumnInfo,
}

/// What the table designer edits: the wanted state of a table. The primary key is the
/// columns marked `pk` (in column order); `indexes` holds the other indexes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableDesign {
    /// The wanted name (a different table name renames the table).
    pub path: ObjectPath,
    pub columns: Vec<DesignColumn>,
    #[serde(default)]
    pub indexes: Vec<IndexInfo>,
    #[serde(default)]
    pub foreign_keys: Vec<ForeignKeyInfo>,
    #[serde(default)]
    pub checks: Vec<CheckInfo>,
    #[serde(default)]
    pub comment: String,
}

impl TableDesign {
    /// The design of an existing table (nothing changed yet).
    pub fn from_table(t: &TableInfo) -> Self {
        Self {
            path: t.path.clone(),
            columns: t
                .columns
                .iter()
                .map(|c| DesignColumn {
                    was: Some(c.name.clone()),
                    column: c.clone(),
                })
                .collect(),
            indexes: t.indexes.iter().filter(|i| !i.primary).cloned().collect(),
            foreign_keys: t.foreign_keys.clone(),
            checks: t.checks.clone(),
            comment: t.comment.clone(),
        }
    }

    /// An empty new table.
    pub fn new_table(path: ObjectPath) -> Self {
        Self {
            path,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            comment: String::new(),
        }
    }

    /// The table this design describes (primary key as an index named `PRIMARY`).
    pub fn to_table(&self) -> TableInfo {
        let pk: Vec<String> = self
            .columns
            .iter()
            .filter(|c| c.column.pk)
            .map(|c| c.column.name.clone())
            .collect();
        let mut indexes = Vec::new();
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
        indexes.extend(self.indexes.iter().filter(|i| !i.primary).cloned());
        TableInfo {
            path: self.path.clone(),
            rows_estimate: 0,
            columns: self.columns.iter().map(|c| c.column.clone()).collect(),
            indexes,
            foreign_keys: self.foreign_keys.clone(),
            checks: self.checks.clone(),
            comment: self.comment.clone(),
            rebuild_blocked: String::new(),
        }
    }
}

impl TableInfo {
    /// Columns that identify a row (primary key, else the first unique index).
    pub fn key_columns(&self) -> Vec<usize> {
        let pk: Vec<usize> = self
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.pk)
            .map(|(i, _)| i)
            .collect();
        if !pk.is_empty() {
            return pk;
        }
        self.indexes
            .iter()
            // A SQLite index over an expression or with a condition identifies no row.
            .find(|i| i.unique && i.kind != "SPECIAL")
            .map(|i| {
                i.columns
                    .iter()
                    .filter_map(|n| self.columns.iter().position(|c| &c.name == n))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Objects inside one schema (one MySQL database).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectList {
    /// Table name and estimated row count.
    pub tables: Vec<(String, u64)>,
    pub views: Vec<String>,
    pub procedures: Vec<String>,
    pub functions: Vec<String>,
    pub triggers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResultSet {
    pub columns: Vec<String>,
    /// Type names as reported (may be empty when the driver cannot tell).
    #[serde(default)]
    pub types: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// More rows existed than the limit allowed.
    #[serde(default)]
    pub truncated: bool,
    /// Some cells were cut to the size limit.
    #[serde(default)]
    pub cells_cut: bool,
}

/// What one statement produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Outcome {
    Rows(ResultSet),
    Affected { rows: u64 },
    Ok,
}

/// Guards against huge or hostile results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_rows: usize,
    pub max_cell_bytes: usize,
    pub timeout_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_rows: 1000,
            max_cell_bytes: 64 * 1024,
            timeout_ms: 0,
        }
    }
}

impl Limits {
    /// The fixed limits for agents (KONZEPT section 6).
    pub fn agent() -> Self {
        Self {
            max_rows: 500,
            max_cell_bytes: 4096,
            timeout_ms: 30_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// e.g. `MariaDB 11.4.4`.
    pub version: String,
    /// e.g. `TLS 1.3`; `None` = unencrypted.
    pub tls: Option<String>,
    /// The certificate was checked (public CA or CA file). Encrypted but unchecked is
    /// shown as a warning.
    #[serde(default)]
    pub tls_verified: bool,
    /// Served by the in-memory demo driver: nothing reaches a real database.
    #[serde(default)]
    pub demo: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_like_shell_patterns_case_insensitively() {
        assert!(glob_match("*password*", "password_hash"));
        assert!(glob_match("*password*", "User_PASSWORD"));
        assert!(glob_match("api_?ey", "api_key"));
        assert!(!glob_match("*token*", "tok"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("a*b", "acd"));
        // Many stars on a long text must stay fast (no exponential backtracking).
        let long = "a".repeat(10_000);
        assert!(!glob_match("*a*a*a*a*a*b", &long));
    }

    #[test]
    fn production_caps_agent_access_at_read_only() {
        let mut c = ConnConfig::new(1, "x", DbKind::MySql, "h", "u");
        c.agent = AgentAccess::ReadWrite;
        assert_eq!(c.agent_access(), AgentAccess::ReadWrite);
        c.production = true;
        assert_eq!(c.agent_access(), AgentAccess::ReadOnly);
    }

    #[test]
    fn truncate_keeps_char_boundaries() {
        let mut v = Value::Text("äöü".into());
        assert!(v.truncate(3));
        assert_eq!(v, Value::Text("ä…".into()));
    }

    #[test]
    fn key_columns_fall_back_to_a_unique_index() {
        let col = |n: &str| ColumnInfo {
            name: n.into(),
            ty: "int".into(),
            nullable: false,
            default: String::new(),
            ..ColumnInfo::default()
        };
        let mut t = TableInfo {
            path: ObjectPath::new("d", "", "t"),
            rows_estimate: 0,
            columns: vec![col("a"), col("b")],
            indexes: vec![IndexInfo {
                name: "u".into(),
                columns: vec!["b".into()],
                unique: true,
                ..IndexInfo::default()
            }],
            foreign_keys: vec![],
            checks: vec![],
            comment: String::new(),
            rebuild_blocked: String::new(),
        };
        assert_eq!(t.key_columns(), vec![1]);
        t.indexes.clear();
        assert!(t.key_columns().is_empty());
    }

    #[test]
    fn config_round_trips_through_json_without_secrets() -> Result<(), serde_json::Error> {
        let c = ConnConfig::new(7, "Shop", DbKind::MariaDb, "db", "u");
        let s = serde_json::to_string(&c)?;
        assert!(!s.to_lowercase().contains("password\""));
        let back: ConnConfig = serde_json::from_str(&s)?;
        assert_eq!(back, c);
        Ok(())
    }
}
