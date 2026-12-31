//! UI state and the UI command table.
//!
//! Like in FTPCraft, every menu entry, shortcut and palette entry is a command with an id and
//! runs through [`App::run`]. Anything that touches a database goes to the engine
//! (`Session::execute`); results come back through `bridge.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dbcraft_core::{
    AgentAccess, ColumnInfo, ConnConfig, ConnId, DbKind, Mark, ObjectPath, ResultSet, SshAuth, SshConfig, TableDesign,
    TableInfo, TlsMode, Value,
};
use dbcraft_engine::Session;
use dbcraft_i18n::{Lang, tr, trf};
use dbcraft_sql::Dialect;
use serde_json::{Value as Json, json};

use crate::theme::ThemeMode;

/// A table (or view) inside a connection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub conn: ConnId,
    pub db: String,
    /// Empty for MySQL.
    pub schema: String,
    pub table: String,
}

impl ObjRef {
    pub fn new(conn: ConnId, db: &str, schema: &str, table: &str) -> Self {
        Self {
            conn,
            db: db.into(),
            schema: schema.into(),
            table: table.into(),
        }
    }

    /// `shop.orders` or `ErpShop.dbo.orders`.
    pub fn qualified(&self) -> String {
        self.path().qualified()
    }

    pub fn path(&self) -> ObjectPath {
        ObjectPath::new(&self.db, &self.schema, &self.table)
    }

    /// Engine parameters naming this table.
    pub fn params(&self) -> Json {
        json!({"conn": self.conn, "db": self.db, "schema": self.schema, "table": self.table})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BottomTab {
    Jobs,
    History,
    Log,
}

pub enum Tab {
    Data(DataTab),
    Query(QueryTab),
    Design(DesignTab),
    Diagram(DiagramTab),
    /// Structure comparison of two databases.
    Compare(Box<crate::compare::CompareTab>),
    DataSync(Box<crate::datasync::DataSyncTab>),
}

/// A diagram that comes back into view after this long is read again.
pub(crate) const DIAGRAM_AGE: std::time::Duration = std::time::Duration::from_secs(30);

/// The ER diagram of a database (`schema` empty = all its schemas).
pub struct DiagramTab {
    pub conn: ConnId,
    pub db: String,
    pub schema: String,
    pub req: Option<u64>,
    pub data: Option<std::sync::Arc<dbcraft_core::DiagramData>>,
    pub error: Option<String>,
    pub view: Option<crate::diagram::View>,
    /// Set while `data` is the kept state and not yet read again: when it was read.
    pub kept: Option<String>,
    /// Read again as soon as possible.
    pub wanted: bool,
    /// When and after how many structure changes the server was last asked.
    pub asked: Option<(std::time::Instant, u64)>,
    /// The frame the tab was last on screen.
    pub seen: u64,
}

impl DiagramTab {
    pub fn new(conn: ConnId, db: &str, schema: &str) -> Self {
        Self {
            conn,
            db: db.to_string(),
            schema: schema.to_string(),
            req: None,
            data: None,
            error: None,
            view: None,
            kept: None,
            wanted: true,
            asked: None,
            seen: 0,
        }
    }

    /// Read the tables again; what is on screen stays until the answer is there.
    pub fn reload(&mut self) {
        self.error = None;
        self.wanted = true;
    }
}

impl Tab {
    pub fn conn(&self) -> ConnId {
        match self {
            Self::Data(d) => d.obj.conn,
            Self::Query(q) => q.conn,
            Self::Design(d) => d.obj.conn,
            Self::Diagram(d) => d.conn,
            // No single connection (and so no production frame around the whole tab).
            Self::Compare(_) | Self::DataSync(_) => 0,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Data(d) => d.obj.table.clone(),
            Self::Query(q) => q.title.clone(),
            Self::Design(d) if d.is_new => {
                let name = d.design.path.table.trim();
                if name.is_empty() {
                    tr("New table").to_string()
                } else {
                    trf("{table} (new)", &[("table", name)])
                }
            }
            Self::Design(d) => trf("{table} (design)", &[("table", &d.obj.table)]),
            Self::Diagram(d) => trf("{db} (diagram)", &[("db", &d.db)]),
            Self::Compare(_) => tr("Compare structure").to_string(),
            Self::DataSync(_) => tr("Compare data").to_string(),
        }
    }

    pub fn dirty(&self) -> bool {
        match self {
            Self::Data(d) => d.pending() > 0,
            Self::Query(_) => false,
            Self::Design(d) => d.changed(),
            Self::Diagram(_) | Self::Compare(_) | Self::DataSync(_) => false,
        }
    }
}

/// A cell of a new row: `None` = not set (the server fills in its default or auto value,
/// the column is left out of the INSERT), `Some(None)` = NULL, `Some(Some(text))` = a value.
pub type NewCell = Option<Option<String>>;

pub struct DataTab {
    pub obj: ObjRef,
    pub page: u64,
    pub page_size: u64,
    /// WHERE text being typed, and the one in effect.
    pub filter: String,
    pub filter_open: bool,
    /// The filter was just opened: put the caret into it.
    pub focus_filter: bool,
    /// Suggestions while typing the WHERE text.
    pub completion: Option<Completion>,
    pub applied_filter: String,
    pub sort: Option<(usize, bool)>,
    /// Changed cells: (row in page, column) -> new value (`None` = NULL).
    pub edits: BTreeMap<(usize, usize), Option<String>>,
    /// Rows to insert, one cell per column (see [`NewCell`]).
    pub new_rows: Vec<Vec<NewCell>>,
    /// Rows of the page marked for deletion.
    pub deleted: BTreeSet<usize>,
    /// Cell cursor in display rows (page rows first, then new rows).
    pub cursor: Option<(usize, usize)>,
    pub editing: Option<(usize, usize, String)>,
    /// Shared, so that drawing a frame does not copy the page.
    pub rows: Option<std::sync::Arc<ResultSet>>,
    /// The statement that loaded the page (shown in the footer).
    pub sql: String,
    pub error: Option<String>,
    /// Running page request, running apply request.
    pub req: Option<u64>,
    pub apply_req: Option<u64>,
    /// Needs (re)loading.
    pub stale: bool,
}

impl DataTab {
    pub fn new(obj: ObjRef) -> Self {
        Self {
            obj,
            page: 0,
            page_size: 1000,
            filter: String::new(),
            filter_open: false,
            focus_filter: false,
            completion: None,
            applied_filter: String::new(),
            sort: None,
            edits: BTreeMap::new(),
            new_rows: Vec::new(),
            deleted: BTreeSet::new(),
            cursor: None,
            editing: None,
            rows: None,
            sql: String::new(),
            error: None,
            req: None,
            apply_req: None,
            stale: true,
        }
    }

    pub fn pending(&self) -> usize {
        let edited_rows: BTreeSet<usize> = self.edits.keys().map(|(r, _)| *r).collect();
        edited_rows.difference(&self.deleted).count() + self.new_rows.len() + self.deleted.len()
    }

    pub fn page_rows(&self) -> usize {
        self.rows.as_ref().map_or(0, |r| r.rows.len())
    }

    pub fn clear_changes(&mut self) {
        self.edits.clear();
        self.new_rows.clear();
        self.deleted.clear();
        self.editing = None;
    }

    pub fn reload(&mut self) {
        self.stale = true;
        self.cursor = None;
        self.editing = None;
    }
}

pub struct QResult {
    pub title: String,
    pub rows: ResultSet,
    pub ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgKind {
    Info,
    Ok,
    Error,
}

pub struct Completion {
    pub items: Vec<(String, &'static str)>,
    pub selected: usize,
    /// Byte range of the word being completed.
    pub start: usize,
    pub end: usize,
}

pub struct QueryTab {
    pub conn: ConnId,
    /// The tab's own server connection (engine query session).
    pub session: u32,
    pub db: String,
    pub title: String,
    pub text: String,
    pub results: Vec<QResult>,
    /// Index into results; `results.len()` = messages.
    pub result_tab: usize,
    pub messages: Vec<(MsgKind, String)>,
    /// Running request.
    pub req: Option<u64>,
    /// Cursor position (byte offset) of the last frame.
    pub cursor: usize,
    pub completion: Option<Completion>,
    pub autocommit: bool,
    /// Share of the height the editor takes.
    pub split: f32,
    pub result_cursor: Option<(u64, usize)>,
    /// Selected text (byte range) of the last frame; Ctrl+Enter runs it.
    pub selection: Option<(usize, usize)>,
    /// Row limit per result.
    pub max_rows: u64,
    /// The saved query this tab shows (Ctrl+S updates it).
    pub saved_id: Option<u32>,
    /// Hash of the text whose tables were last loaded for completion.
    pub scanned: u64,
}

impl QueryTab {
    pub fn new(conn: ConnId, db: String, title: String, text: String) -> Self {
        Self {
            conn,
            db,
            title,
            text,
            results: Vec::new(),
            result_tab: 0,
            messages: Vec::new(),
            req: None,
            cursor: 0,
            completion: None,
            autocommit: true,
            split: 0.48,
            result_cursor: None,
            session: 0,
            selection: None,
            max_rows: 1000,
            saved_id: None,
            scanned: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesignSection {
    Columns,
    Indexes,
    ForeignKeys,
    Checks,
    Options,
    Ddl,
}

pub struct DesignTab {
    /// The table on the server (for a new table: where it is created).
    pub obj: ObjRef,
    /// The table as described by the server (None while loading, and for a new table).
    pub original: Option<TableInfo>,
    /// Not on the server yet: saving runs CREATE TABLE.
    pub is_new: bool,
    /// What is being edited; compared with `original` for the ALTER statements.
    pub design: TableDesign,
    pub section: DesignSection,
    /// Selected row of the current section (column, index, foreign key or check).
    pub selected: Option<usize>,
    pub ddl: Option<String>,
    pub ddl_req: Option<u64>,
    pub apply_req: Option<u64>,
}

impl DesignTab {
    /// Designer for an existing table (loads it) or a new one.
    pub fn new(obj: ObjRef, original: Option<TableInfo>, is_new: bool) -> Self {
        let design = match &original {
            Some(t) => TableDesign::from_table(t),
            None => TableDesign::new_table(obj.path()),
        };
        Self {
            obj,
            original,
            is_new,
            design,
            section: DesignSection::Columns,
            selected: None,
            ddl: None,
            ddl_req: None,
            apply_req: None,
        }
    }

    pub fn changed(&self) -> bool {
        if self.is_new {
            // A new table starts with its id column only: that alone is no change yet.
            let only_id = self.design.columns.len() == 1
                && self
                    .design
                    .columns
                    .first()
                    .is_some_and(|c| c.column.name == "id" && c.column.pk && c.column.auto);
            let d = &self.design;
            let untouched = d.path.table.trim().is_empty()
                && (d.columns.is_empty() || only_id)
                && d.indexes.is_empty()
                && d.foreign_keys.is_empty()
                && d.checks.is_empty()
                && d.comment.is_empty();
            return !untouched;
        }
        self.original
            .as_ref()
            .is_some_and(|o| TableDesign::from_table(o) != self.design)
    }

    /// Back to what the server has (or an empty new table).
    pub fn discard(&mut self) {
        self.design = match &self.original {
            Some(t) => TableDesign::from_table(t),
            None => TableDesign::new_table(self.obj.path()),
        };
        self.selected = None;
    }

    /// Number of rows in the current section.
    pub fn rows(&self) -> usize {
        match self.section {
            DesignSection::Columns => self.design.columns.len(),
            DesignSection::Indexes => self.design.indexes.len(),
            DesignSection::ForeignKeys => self.design.foreign_keys.len(),
            DesignSection::Checks => self.design.checks.len(),
            DesignSection::Options | DesignSection::Ddl => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnSection {
    General,
    Tls,
    Ssh,
    Agents,
}

/// What the SSH tunnel asks for: the password, or the passphrase of the key file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SshAsk {
    pub passphrase: bool,
    /// The last one was not accepted.
    pub wrong: bool,
}

/// An SSH host key to confirm (`expected` = the key trusted so far, when it changed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyAsk {
    /// Connection to open afterwards; 0 = a connection test (run it again by hand).
    pub conn: ConnId,
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint: String,
    pub expected: Option<String>,
    /// Changed key: "I have checked the new key" must be ticked.
    pub checked: bool,
}

/// The connection dialog's fields (text as typed; converted on save).
pub struct ConnForm {
    pub editing: Option<ConnId>,
    pub section: ConnSection,
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    pub save_password: bool,
    pub database: String,
    /// SQLite: the database file.
    pub file: String,
    pub folder: String,
    pub production: bool,
    pub mark: Mark,
    pub tls: TlsMode,
    pub ssh: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_auth: SshAuth,
    pub ssh_key: String,
    /// SSH password or key passphrase (empty when editing = unchanged).
    pub ssh_secret: String,
    pub save_ssh_secret: bool,
    /// Seconds to wait when connecting (empty = default).
    pub timeout: String,
    pub agent: AgentAccess,
    pub agent_login: String,
    pub redact: String,
    pub demo: Option<String>,
    pub ca_file: String,
    /// Result of "Test connection": Ok(server) or Err(message).
    pub test_result: Option<Result<String, String>>,
    pub test_req: Option<u64>,
}

impl ConnForm {
    pub fn new(kind: DbKind) -> Self {
        Self {
            editing: None,
            section: ConnSection::General,
            name: String::new(),
            kind,
            host: String::new(),
            port: kind.default_port().to_string(),
            user: String::new(),
            password: String::new(),
            save_password: true,
            database: String::new(),
            file: String::new(),
            folder: String::new(),
            production: false,
            mark: Mark::None,
            tls: TlsMode::Verify,
            ssh: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_auth: SshAuth::Key,
            ssh_key: "~/.ssh/id_ed25519".into(),
            ssh_secret: String::new(),
            save_ssh_secret: true,
            timeout: dbcraft_core::DEFAULT_CONNECT_TIMEOUT.to_string(),
            agent: AgentAccess::None,
            agent_login: String::new(),
            redact: dbcraft_core::default_redact().join(", "),
            demo: None,
            ca_file: String::new(),
            test_result: None,
            test_req: None,
        }
    }

    pub fn from_conn(c: &ConnConfig) -> Self {
        let ssh = c.ssh.clone().unwrap_or_default();
        Self {
            editing: Some(c.id),
            name: c.name.clone(),
            host: c.host.clone(),
            port: c.port.to_string(),
            user: c.user.clone(),
            database: c.database.clone(),
            file: c.file.clone(),
            folder: c.folder.clone(),
            production: c.production,
            mark: c.mark,
            tls: c.tls,
            ca_file: c.ca_file.clone(),
            ssh: c.ssh.is_some(),
            ssh_host: ssh.host,
            ssh_port: if ssh.port == 0 {
                "22".into()
            } else {
                ssh.port.to_string()
            },
            ssh_user: ssh.user,
            ssh_auth: ssh.auth,
            ssh_key: if ssh.key_file.is_empty() {
                "~/.ssh/id_ed25519".into()
            } else {
                ssh.key_file
            },
            timeout: c.connect_wait().as_secs().to_string(),
            agent: c.agent,
            agent_login: c.agent_login.clone(),
            redact: c.redact.join(", "),
            demo: c.demo.clone(),
            ..Self::new(c.kind)
        }
    }

    /// The saved form (passwords are not part of it; they go to the keychain in M2).
    pub fn to_config(&self) -> ConnConfig {
        let mut c = ConnConfig::new(
            self.editing.unwrap_or(0),
            self.name.trim(),
            self.kind,
            self.host.trim(),
            self.user.trim(),
        );
        c.port = self.port.trim().parse().unwrap_or(self.kind.default_port());
        c.database = self.database.trim().into();
        if self.kind == DbKind::Sqlite {
            c.file = self.file.trim().into();
        }
        c.folder = self.folder.trim().into();
        c.production = self.production;
        c.mark = self.mark;
        c.tls = self.tls;
        c.ssh = self.ssh.then(|| SshConfig {
            host: self.ssh_host.trim().into(),
            port: self.ssh_port.trim().parse().unwrap_or(22),
            user: self.ssh_user.trim().into(),
            auth: self.ssh_auth,
            key_file: self.ssh_key.trim().into(),
        });
        // The default is not written: a later default change applies to it.
        c.connect_timeout = match self.timeout.trim().parse::<u32>() {
            Ok(n) if n != dbcraft_core::DEFAULT_CONNECT_TIMEOUT => n.clamp(1, 300),
            _ => 0,
        };
        c.agent = self.agent;
        c.agent_login = self.agent_login.trim().into();
        c.redact = self
            .redact
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        c.ca_file = self.ca_file.trim().into();
        c.demo = self.demo.clone();
        c
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Sql,
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Sql => "sql",
        }
    }
}

/// The export dialog: a table (with the data tab's filter and order) or a query result.
pub struct ExportForm {
    pub conn: ConnId,
    pub db: String,
    pub table: Option<ObjRef>,
    pub filter: String,
    pub order: Option<(String, bool)>,
    /// Query export: the statement, run again on the job's own connection.
    pub sql: String,
    pub format: ExportFormat,
    pub path: String,
    pub header: bool,
    pub delimiter: char,
    pub bom: bool,
    /// Defuse text that a spreadsheet would run as a formula.
    pub guard: bool,
    /// The file exists: the next "Export" overwrites it (after the user saw the warning).
    pub overwrite: bool,
    pub error: Option<String>,
}

impl ExportForm {
    fn new(conn: ConnId, db: &str, name: &str) -> Self {
        let file = dbcraft_engine::export::default_dir().join(format!("{name}.csv"));
        Self {
            conn,
            db: db.to_string(),
            table: None,
            filter: String::new(),
            order: None,
            sql: String::new(),
            format: ExportFormat::Csv,
            path: file.display().to_string(),
            header: true,
            delimiter: ',',
            bom: false,
            guard: true,
            overwrite: false,
            error: None,
        }
    }

    /// Engine parameters for `export.run`.
    pub fn params(&self) -> Json {
        let mut p = match &self.table {
            Some(t) => {
                let mut p = t.params();
                p["where"] = json!(self.filter);
                if let Some((col, desc)) = &self.order {
                    p["orderBy"] = json!(col);
                    p["desc"] = json!(desc);
                }
                p
            }
            None => json!({"conn": self.conn, "db": self.db, "sql": self.sql}),
        };
        p["path"] = json!(self.path.trim());
        p["format"] = json!(self.format.ext());
        p["overwrite"] = json!(self.overwrite);
        if self.format == ExportFormat::Csv {
            p["delimiter"] = json!(self.delimiter.to_string());
            p["header"] = json!(self.header);
            p["bom"] = json!(self.bom);
            p["raw"] = json!(!self.guard);
        }
        p
    }
}

/// The "Run SQL file" dialog.
pub struct RunFileForm {
    pub conn: ConnId,
    /// Database to start in (the file may switch with USE).
    pub db: String,
    pub path: String,
    pub continue_on_error: bool,
    /// Production connections: "I have checked the file".
    pub checked: bool,
    pub error: Option<String>,
}

impl RunFileForm {
    pub fn new(conn: ConnId, db: &str) -> Self {
        let mut dir = dbcraft_engine::export::default_dir().display().to_string();
        dir.push(std::path::MAIN_SEPARATOR);
        Self {
            conn,
            db: db.to_string(),
            path: dir,
            continue_on_error: false,
            checked: false,
            error: None,
        }
    }

    /// Engine parameters for `sqlfile.run`.
    pub fn params(&self) -> Json {
        json!({
            "conn": self.conn,
            "db": self.db.trim(),
            "path": self.path.trim(),
            "continueOnError": self.continue_on_error,
            "confirmed": self.checked,
        })
    }
}

/// What a dump holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DumpContent {
    Both,
    Structure,
    Data,
}

/// The "SQL dump" dialog: a database, or one of its tables.
pub struct DumpForm {
    pub conn: ConnId,
    pub db: String,
    /// The table selected when the dialog opened: (schema, table).
    pub table: Option<(String, String)>,
    /// Only that table (else the whole database).
    pub only_table: bool,
    pub content: DumpContent,
    pub drop: bool,
    pub path: String,
    /// The file exists: the next "Dump" overwrites it (after the user saw the warning).
    pub overwrite: bool,
    pub error: Option<String>,
}

impl DumpForm {
    pub fn new(conn: ConnId, db: &str, table: Option<(String, String)>, only_table: bool) -> Self {
        let mut f = Self {
            conn,
            db: db.to_string(),
            only_table: only_table && table.is_some(),
            table,
            content: DumpContent::Both,
            drop: false,
            path: String::new(),
            overwrite: false,
            error: None,
        };
        f.path = f.default_path();
        f
    }

    /// `~/Downloads/<db>.sql`, `<db>-<table>.sql` for one table.
    pub fn default_path(&self) -> String {
        let name = match (&self.table, self.only_table) {
            (Some((_, t)), true) => format!("{}-{t}.sql", self.db),
            _ => format!("{}.sql", self.db),
        };
        let name: String = name
            .chars()
            .map(|c| if matches!(c, '/' | '\\' | ':') { '_' } else { c })
            .collect();
        dbcraft_engine::export::default_dir().join(name).display().to_string()
    }

    /// Switch between the whole database and the table; a file name not changed by the user
    /// follows.
    pub fn set_only_table(&mut self, only: bool) {
        let was_default = self.path == self.default_path();
        self.only_table = only && self.table.is_some();
        if was_default {
            self.path = self.default_path();
        }
        self.overwrite = false;
    }

    /// Engine parameters for `dump.run`.
    pub fn params(&self) -> Json {
        let mut p = json!({
            "conn": self.conn,
            "db": self.db,
            "path": self.path.trim(),
            "overwrite": self.overwrite,
            "drop": self.drop,
            "structure": self.content != DumpContent::Data,
            "data": self.content != DumpContent::Structure,
        });
        if let (Some((schema, table)), true) = (&self.table, self.only_table) {
            p["schema"] = json!(schema);
            p["tables"] = json!([table]);
        }
        p
    }
}

/// What `import.preview` answered: file columns, their target columns, the first rows.
pub struct ImportPreview {
    pub delimiter: String,
    pub source: Vec<String>,
    /// Target column per file column; `None` = not imported.
    pub columns: Vec<Option<String>>,
    pub table_columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub more: bool,
    /// SQL Server identity column the mapping writes to.
    pub identity: Option<String>,
    /// The mapping does not work (unknown column, nothing matches …).
    pub error: Option<String>,
}

impl ImportPreview {
    pub fn from_json(r: &Json) -> Self {
        let strings = |v: &Json| -> Vec<String> {
            v.as_array()
                .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect())
                .unwrap_or_default()
        };
        Self {
            delimiter: r["delimiter"].as_str().unwrap_or(",").to_string(),
            source: strings(&r["source"]),
            columns: r["columns"]
                .as_array()
                .map(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            table_columns: strings(&r["tableColumns"]),
            rows: r["rows"]
                .as_array()
                .map(|a| a.iter().map(strings).collect())
                .unwrap_or_default(),
            more: r["more"].as_bool().unwrap_or(false),
            identity: r["identity"].as_str().map(str::to_string),
            error: r["error"].as_str().map(str::to_string),
        }
    }
}

/// The "Import CSV" dialog for one table.
pub struct ImportForm {
    pub table: ObjRef,
    pub path: String,
    /// `None` = guess from the first line.
    pub delimiter: Option<char>,
    pub header: bool,
    pub empty_is_null: bool,
    pub blocks: bool,
    pub identity_insert: bool,
    /// Production connections: "I have checked the file and the mapping".
    pub checked: bool,
    pub preview: Option<ImportPreview>,
    /// The user changed the mapping: send it as `columns`.
    pub mapped: bool,
    pub error: Option<String>,
}

impl ImportForm {
    pub fn new(table: ObjRef) -> Self {
        let mut dir = dbcraft_engine::export::default_dir().display().to_string();
        dir.push(std::path::MAIN_SEPARATOR);
        Self {
            table,
            path: dir,
            delimiter: None,
            header: true,
            empty_is_null: true,
            blocks: false,
            identity_insert: false,
            checked: false,
            preview: None,
            mapped: false,
            error: None,
        }
    }

    /// Engine parameters for `import.preview` and `import.run`.
    pub fn params(&self) -> Json {
        let mut p = self.table.params();
        p["path"] = json!(self.path.trim());
        p["delimiter"] = json!(self.delimiter.map_or("auto".to_string(), |c| c.to_string()));
        p["header"] = json!(self.header);
        p["emptyIsNull"] = json!(self.empty_is_null);
        p["blocks"] = json!(self.blocks);
        p["identityInsert"] = json!(self.identity_insert);
        p["confirmed"] = json!(self.checked);
        if self.mapped
            && let Some(pv) = &self.preview
        {
            p["columns"] = json!(pv.columns);
        }
        p
    }
}

/// What to do after an open transaction was committed or rolled back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterTx {
    CloseTab(usize),
    Disconnect(ConnId),
    Quit,
}

pub enum Dialog {
    /// The one question before DBCraft looks for updates by itself.
    UpdateConsent,
    CompareScript,
    DataScript,
    DataApply {
        typed: String,
    },
    CompareApply {
        typed: String,
    },
    /// A newer release: notes, install, restart.
    Update,
    /// Help > Check for updates.
    Updates,
    /// The new version did not work, the previous one is back.
    UpdateFailed,
    Connection(Box<ConnForm>),
    ApplyEdits {
        tab: usize,
        sql: Vec<String>,
        confirmed: bool,
    },
    ApplyDesign {
        tab: usize,
        sql: Vec<String>,
        confirmed: bool,
        /// Columns removed with their data: a red button, no Enter.
        dropped: Vec<String>,
    },
    /// One cell of a data tab in a large editor (long text, JSON, several lines) or, for binary
    /// data, a read-only view.
    Value(Box<ValueEdit>),
    /// Tabs with changes not applied or saved; `then` would lose them.
    Unsaved {
        tabs: Vec<usize>,
        then: AfterUnsaved,
    },
    /// Drop, empty or rename a table, create or drop a database.
    Structure {
        op: StructOp,
        /// The name typed to confirm (destructive changes on production connections).
        typed: String,
        /// "I have checked the statements" (other changes on production connections).
        checked: bool,
    },
    Export(Box<ExportForm>),
    RunFile(Box<RunFileForm>),
    Dump(Box<DumpForm>),
    Blob(Box<BlobForm>),
    Import(Box<ImportForm>),
    About,
    /// The engine needs a password for this connection (`ssh`: for its SSH tunnel).
    Password {
        conn: ConnId,
        password: String,
        save: bool,
        ssh: Option<SshAsk>,
    },
    /// An SSH server shows a key that is not trusted yet, or another key than before.
    HostKey(Box<HostKeyAsk>),
    /// Production: statements of a query tab that may write, to confirm before they run.
    ConfirmRun {
        tab: usize,
        params: Json,
        statements: Vec<String>,
        checked: bool,
    },
    /// The password is in the locked vault.
    VaultUnlock {
        conn: Option<ConnId>,
        master: String,
        error: Option<String>,
    },
    Settings(Box<SettingsForm>),
    /// Transactions are open where something is about to close.
    OpenTransaction {
        targets: Vec<(ConnId, u32)>,
        then: AfterTx,
    },
    SaveQuery {
        tab: usize,
        name: String,
    },
}

/// The settings dialog's fields.
pub struct SettingsForm {
    pub store: dbcraft_engine::store::PasswordStore,
    pub keep_history: bool,
    pub new_master: String,
    pub repeat: String,
    pub error: Option<String>,
}

/// What to do when a request outside the tabs finishes.
pub struct ValueEdit {
    pub tab: usize,
    pub row: usize,
    pub col: usize,
    pub column: String,
    pub ty: String,
    pub text: String,
    /// Loading the full value from the server (the page had it cut).
    pub req: Option<u64>,
    /// Binary data: size and the first bytes. Not editable here.
    pub blob: Option<(u64, Vec<u8>)>,
    pub editable: bool,
    pub nullable: bool,
    pub error: Option<String>,
    /// The saved row's key (`blob.*`); `None` for new rows and tables without a key.
    pub key: Option<Json>,
    /// The column can be written (not generated, row not marked deleted).
    pub writable: bool,
}

/// One cell to or from a file (from the value editor).
pub struct BlobForm {
    pub obj: ObjRef,
    pub key: Json,
    pub column: String,
    pub ty: String,
    /// Load a file into the cell (else save the cell to a file).
    pub load: bool,
    pub path: String,
    /// Load: the UPDATE as checked by `blob.load` with `preview`.
    pub statement: Option<String>,
    /// Save: the file exists; the next click overwrites it.
    pub overwrite: bool,
    /// Production connections: "I have checked the statement".
    pub checked: bool,
    pub error: Option<String>,
}

impl BlobForm {
    pub fn new(obj: ObjRef, key: Json, column: &str, ty: &str, load: bool) -> Self {
        let mut dir = dbcraft_engine::export::default_dir().display().to_string();
        dir.push(std::path::MAIN_SEPARATOR);
        if !load {
            let ext = if dbcraft_engine::csvimport::kind(ty) == dbcraft_engine::csvimport::Kind::Text {
                "txt"
            } else {
                "bin"
            };
            let name: String = format!("{}-{column}.{ext}", obj.table)
                .chars()
                .map(|c| if matches!(c, '/' | '\\' | ':') { '_' } else { c })
                .collect();
            dir.push_str(&name);
        }
        Self {
            obj,
            key,
            column: column.to_string(),
            ty: ty.to_string(),
            load,
            path: dir,
            statement: None,
            overwrite: false,
            checked: false,
            error: None,
        }
    }

    /// Engine parameters for `blob.save` / `blob.load`.
    pub fn params(&self) -> Json {
        let mut p = self.obj.params();
        p["key"] = self.key.clone();
        p["column"] = json!(self.column);
        p["path"] = json!(self.path.trim());
        p["overwrite"] = json!(self.overwrite);
        p["confirmed"] = json!(self.checked);
        p
    }
}

/// What happens after the user chose to discard unsaved changes (or when there were none).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AfterUnsaved {
    CloseTab(usize),
    Quit,
    Disconnect(ConnId),
    /// Data tab actions that load other rows (pending changes are kept by row position).
    Page {
        tab: usize,
        page: u64,
    },
    Sort {
        tab: usize,
        sort: Option<(usize, bool)>,
    },
    Filter {
        tab: usize,
    },
    Refresh {
        tab: usize,
    },
}

pub enum Follow {
    /// A structure change from the tree; the tabs follow it when it worked.
    Structure(StructOp),
    /// The full value of a cell for the value editor.
    Cell,
}

/// Structure changes started from the tree (the designer has its own tab).
#[derive(Clone, Debug, PartialEq)]
pub enum StructOp {
    DropTable(ObjRef),
    Truncate(ObjRef),
    Rename {
        obj: ObjRef,
        name: String,
    },
    NewDb {
        conn: ConnId,
        name: String,
        charset: String,
        collation: String,
    },
    DropDb {
        conn: ConnId,
        name: String,
    },
}

impl StructOp {
    pub fn conn(&self) -> ConnId {
        match self {
            Self::DropTable(o) | Self::Truncate(o) | Self::Rename { obj: o, .. } => o.conn,
            Self::NewDb { conn, .. } | Self::DropDb { conn, .. } => *conn,
        }
    }

    /// Deletes data: the button is red, production needs the name typed.
    pub fn destructive(&self) -> bool {
        matches!(self, Self::DropTable(_) | Self::Truncate(_) | Self::DropDb { .. })
    }

    /// The name to type on production connections.
    pub fn target(&self) -> &str {
        match self {
            Self::DropTable(o) | Self::Truncate(o) | Self::Rename { obj: o, .. } => &o.table,
            Self::NewDb { name, .. } | Self::DropDb { name, .. } => name,
        }
    }

    /// Engine command and parameters (`confirmed` is added when the user confirmed).
    pub fn command(&self, preview: bool) -> (&'static str, Json) {
        let (cmd, mut p) = match self {
            Self::DropTable(o) => ("table.drop", o.params()),
            Self::Truncate(o) => ("table.truncate", o.params()),
            Self::Rename { obj, name } => {
                let mut p = obj.params();
                p["name"] = json!(name);
                ("table.rename", p)
            }
            Self::NewDb {
                conn,
                name,
                charset,
                collation,
            } => (
                "db.create",
                json!({"conn": conn, "name": name, "charset": charset, "collation": collation}),
            ),
            Self::DropDb { conn, name } => ("db.drop", json!({"conn": conn, "name": name})),
        };
        p["preview"] = json!(preview);
        (cmd, p)
    }
}

pub struct Palette {
    pub query: String,
    pub selected: usize,
}

pub struct App {
    pub s: Session,
    pub theme: ThemeMode,
    pub lang: Lang,
    pub custom_frame: bool,
    /// Counts the passes of [`App::update`].
    pub(crate) frame_count: u64,
    /// The system's menu bar shows the menus (macOS).
    pub native_menu: bool,
    pub expanded: HashSet<String>,
    pub tree_sel: Option<String>,
    /// Tabs changed their position: text field state kept by position is stale.
    pub tabs_moved: bool,
    pub tree_filter: String,
    pub history_filter: String,
    /// Tree data being loaded: request -> tree key; and errors per key.
    pub loading: HashMap<u64, String>,
    pub load_errors: HashMap<String, String>,
    pub follow: HashMap<u64, Follow>,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub sidebar_open: bool,
    pub bottom_open: bool,
    pub bottom_tab: BottomTab,
    pub dialog: Option<Dialog>,
    /// Connection dialog put aside while a host key is confirmed (its test hit a new key).
    pub parked_form: Option<Box<ConnForm>>,
    /// Running `blob.load` jobs: the table whose data tabs reload when it is done.
    pub blob_loads: HashMap<dbcraft_engine::jobs::JobId, ObjRef>,
    pub palette: Option<Palette>,
    pub notice: Option<(String, f64)>,
    pub now: f64,
    pub quit_requested: bool,
    /// The quit in progress is the restart into a downloaded version.
    pub restart_pending: bool,
    /// Where that version waits until the window is closed (`None` in tests).
    pub handover: Option<crate::Handover>,
    pub clipboard: Option<String>,
    pub next_query: u32,
}

/// UI command: id, English label (translated at display time), shortcut text.
pub struct UiCommand {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
}

const fn u(id: &'static str, label: &'static str, shortcut: Option<&'static str>) -> UiCommand {
    UiCommand { id, label, shortcut }
}

pub const UI_COMMANDS: &[UiCommand] = &[
    u("conn.new", "New connection…", Some("Ctrl+N")),
    u("conn.edit", "Edit connection…", None),
    u("conn.connect", "Connect", None),
    u("conn.disconnect", "Disconnect", None),
    u("conn.reconnect", "Reconnect", None),
    u("query.new", "New query", Some("Ctrl+T")),
    u("query.run", "Run statement at cursor", Some("Ctrl+Enter")),
    u("query.runAll", "Run all", Some("Ctrl+Shift+Enter")),
    u("query.stop", "Stop query", None),
    u("query.explain", "Explain", Some("Ctrl+E")),
    u("query.complete", "Complete name", Some("Ctrl+Space")),
    u("query.save", "Save query…", Some("Ctrl+S")),
    u("query.export", "Export result…", None),
    u("history.clear", "Clear query history", None),
    u("tx.commit", "Commit", None),
    u("tx.rollback", "Rollback", None),
    u("data.refresh", "Refresh", Some("F5")),
    u("data.addRow", "Add row", Some("Ctrl+I")),
    u("data.deleteRow", "Delete row", Some("Ctrl+Delete")),
    u("data.setNull", "Set to NULL", None),
    u("data.apply", "Apply changes…", Some("Ctrl+S")),
    u("data.discard", "Discard changes", None),
    u("data.filter", "Filter rows", Some("Ctrl+F")),
    u("data.prevPage", "Previous page", None),
    u("data.nextPage", "Next page", None),
    u("table.open", "Open table", None),
    u("table.design", "Design table", Some("Ctrl+D")),
    u("table.newQuery", "New query for this table", None),
    u("table.export", "Export…", None),
    u("table.import", "Import CSV…", None),
    u("table.dump", "SQL dump…", None),
    u("db.dump", "Export database (SQL)…", None),
    u("table.drop", "Drop table…", None),
    u("design.add", "Add (column, index, key or check)", None),
    u("design.remove", "Remove the selected row", None),
    u("design.moveUp", "Move up", None),
    u("design.moveDown", "Move down", None),
    u("table.new", "New table…", None),
    u("table.rename", "Rename table…", None),
    u("table.truncate", "Empty table…", None),
    u("db.new", "New database…", None),
    u("db.drop", "Drop database…", None),
    u("db.runFile", "Import SQL file…", None),
    u("db.diagram", "ER diagram", None),
    u("db.compare", "Compare structure…", None),
    u("db.datasync", "Compare data…", None),
    u("design.save", "Save design…", None),
    u("design.discard", "Discard design changes", None),
    u("tab.close", "Close tab", Some("Ctrl+W")),
    u("tab.next", "Next tab", Some("Ctrl+Tab")),
    u("view.toggleSidebar", "Show connections", Some("Ctrl+B")),
    u("view.toggleBottom", "Show jobs and log", Some("Ctrl+J")),
    u("view.jobs", "Jobs", None),
    u("view.history", "Query history", None),
    u("view.log", "Log", None),
    u("app.palette", "Command palette", Some("Ctrl+K")),
    u("app.theme", "Switch theme", None),
    u("app.lang", "Switch language (Deutsch/English)", None),
    u("app.settings", "Settings…", Some("Ctrl+,")),
    u("app.about", "About DBCraft", None),
    u("app.updates", "Check for updates…", None),
    u("app.quit", "Quit", Some("Ctrl+Q")),
];

pub const MENUS: &[(&str, &[&str])] = &[
    (
        "File",
        &[
            "conn.new",
            "conn.edit",
            "-",
            "query.new",
            "db.runFile",
            "db.dump",
            "db.compare",
            "db.datasync",
            "-",
            "app.settings",
            "-",
            "app.quit",
        ],
    ),
    (
        "Data",
        &[
            "data.refresh",
            "data.filter",
            "-",
            "data.addRow",
            "data.deleteRow",
            "data.setNull",
            "-",
            "data.apply",
            "data.discard",
        ],
    ),
    (
        "Query",
        &[
            "query.run",
            "query.runAll",
            "query.stop",
            "query.explain",
            "query.export",
            "-",
            "tx.commit",
            "tx.rollback",
        ],
    ),
    (
        "Table",
        &[
            "table.open",
            "table.design",
            "table.newQuery",
            "-",
            "table.export",
            "table.import",
            "table.dump",
            "-",
            "table.drop",
        ],
    ),
    (
        "View",
        &[
            "view.toggleSidebar",
            "view.toggleBottom",
            "-",
            "db.diagram",
            "-",
            "view.jobs",
            "view.history",
            "view.log",
            "-",
            "app.palette",
            "app.theme",
            "app.lang",
        ],
    ),
    ("Help", &["app.updates", "app.about"]),
];

pub fn command_meta(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    UI_COMMANDS.iter().find(|c| c.id == id).map(|c| (c.label, c.shortcut))
}

impl App {
    pub fn new(s: Session, theme: ThemeMode, lang: Lang) -> Self {
        dbcraft_i18n::set_lang(lang);
        Self {
            s,
            theme,
            lang,
            custom_frame: true,
            frame_count: 0,
            native_menu: false,
            expanded: HashSet::new(),
            tree_sel: None,
            tabs_moved: false,
            tree_filter: String::new(),
            history_filter: String::new(),
            loading: HashMap::new(),
            load_errors: HashMap::new(),
            follow: HashMap::new(),
            tabs: Vec::new(),
            active: 0,
            sidebar_open: true,
            bottom_open: false,
            bottom_tab: BottomTab::Jobs,
            dialog: None,
            parked_form: None,
            blob_loads: HashMap::new(),
            palette: None,
            notice: None,
            now: 0.0,
            quit_requested: false,
            restart_pending: false,
            handover: None,
            clipboard: None,
            next_query: 1,
        }
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), self.now + 4.0));
    }

    /// Run an engine command; errors become a notice. Returns the result.
    pub fn exec(&mut self, id: &str, params: Json) -> Option<Json> {
        match self.s.execute(id, &params) {
            Ok(v) => Some(v),
            Err(e) => {
                self.notify(e.0);
                None
            }
        }
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn active_conn(&self) -> Option<ConnId> {
        self.active_tab().map(Tab::conn)
    }

    pub fn conn(&self, id: ConnId) -> Option<&ConnConfig> {
        self.s.conn(id)
    }

    pub fn dialect(&self, conn: ConnId) -> Dialect {
        self.conn(conn).map_or(Dialect::MySql, |c| c.kind.into())
    }

    pub fn table(&self, obj: &ObjRef) -> Option<&TableInfo> {
        self.s.table(obj.conn, &obj.path())
    }

    /// The table the user means: selected in the tree, else the one of the active tab.
    pub fn current_table(&self) -> Option<ObjRef> {
        if let Some(key) = &self.tree_sel
            && let Some(obj) = Self::obj_from_key(key)
        {
            return Some(obj);
        }
        match self.active_tab()? {
            Tab::Data(d) => Some(d.obj.clone()),
            Tab::Design(d) if !d.is_new => Some(d.obj.clone()),
            Tab::Design(_) | Tab::Query(_) | Tab::Diagram(_) | Tab::Compare(_) | Tab::DataSync(_) => None,
        }
    }

    /// The database the user means `(conn, db, schema)`: the tree node selected (a database,
    /// schema or anything below it), else the one of the active tab.
    pub fn selected_db(&self) -> Option<(ConnId, String, String)> {
        if let Some(key) = &self.tree_sel {
            if let Some(obj) = Self::obj_from_key(key) {
                return Some((obj.conn, obj.db, obj.schema));
            }
            let parts: Vec<&str> = key.split('/').collect();
            if parts.first() == Some(&"c")
                && let (Some(conn), Some(db)) = (parts.get(1).and_then(|c| c.parse().ok()), parts.get(2))
                && !db.is_empty()
            {
                let schema = parts.get(3).copied().unwrap_or_default();
                return Some((conn, (*db).to_string(), schema.to_string()));
            }
        }
        match self.active_tab()? {
            Tab::Data(d) => Some((d.obj.conn, d.obj.db.clone(), d.obj.schema.clone())),
            Tab::Design(d) => Some((d.obj.conn, d.obj.db.clone(), d.obj.schema.clone())),
            Tab::Diagram(d) => Some((d.conn, d.db.clone(), d.schema.clone())),
            Tab::Query(q) => Some((q.conn, q.db.clone(), String::new())),
            Tab::Compare(_) | Tab::DataSync(_) => None,
        }
    }

    /// Tree key of a table: `t/<conn>/<db>/<schema>/<table>`.
    pub fn table_key(obj: &ObjRef) -> String {
        format!("t/{}/{}/{}/{}", obj.conn, obj.db, obj.schema, obj.table)
    }

    pub fn obj_from_key(key: &str) -> Option<ObjRef> {
        let rest = key.strip_prefix("t/")?;
        let mut it = rest.splitn(4, '/');
        let conn = it.next()?.parse().ok()?;
        Some(ObjRef::new(conn, it.next()?, it.next()?, it.next()?))
    }

    /// Connection selected in the tree (any node below it counts), else the active tab's.
    pub fn selected_conn(&self) -> Option<ConnId> {
        self.tree_sel
            .as_deref()
            .and_then(|k| k.split('/').nth(1))
            .and_then(|c| c.parse().ok())
            .or(self.active_conn())
    }

    pub fn enabled(&self, id: &str) -> bool {
        let tab = self.active_tab();
        let data = matches!(tab, Some(Tab::Data(_)));
        let query = matches!(tab, Some(Tab::Query(_)));
        let editable_data = match tab {
            Some(Tab::Data(d)) => self.table(&d.obj).is_some_and(|t| !t.key_columns().is_empty()) && d.rows.is_some(),
            _ => false,
        };
        let pending = match tab {
            Some(Tab::Data(d)) => d.pending() > 0 && d.apply_req.is_none(),
            _ => false,
        };
        let running = matches!(tab, Some(Tab::Query(q)) if q.req.is_some());
        let tx =
            matches!(tab, Some(Tab::Query(q)) if self.s.open_tx.get(&(q.conn, q.session)).copied().unwrap_or(false));
        let sel_conn = self.selected_conn();
        match id {
            "conn.edit" => sel_conn.is_some(),
            "conn.connect" => sel_conn.is_some_and(|c| !self.s.is_open(c)),
            "conn.disconnect" => sel_conn.is_some_and(|c| self.s.is_open(c)),
            "conn.reconnect" => sel_conn.is_some_and(|c| {
                matches!(
                    self.s.conn_state(c),
                    dbcraft_engine::ConnState::Open(_) | dbcraft_engine::ConnState::Failed(_)
                )
            }),
            "query.new" => !self.s.conns.is_empty(),
            "query.run" | "query.runAll" | "query.explain" | "query.complete" => query && !running,
            "query.stop" => running,
            "query.save" | "query.export" => query,
            "history.clear" => !self.s.history.is_empty(),
            "tx.commit" | "tx.rollback" => tx && !running,
            "data.refresh" | "data.filter" | "data.prevPage" | "data.nextPage" => data,
            "data.addRow" | "data.deleteRow" | "data.setNull" => editable_data,
            "data.apply" | "data.discard" => pending,
            "table.open" | "table.design" | "table.newQuery" | "table.export" | "table.import" | "table.dump"
            | "table.drop" | "table.truncate" | "table.rename" => self.current_table().is_some(),
            "table.new" | "db.diagram" => self.selected_db().is_some_and(|(c, _, _)| self.s.is_open(c)),
            // A SQLite connection is one file: nothing to create or drop beside it.
            "db.drop" => self
                .selected_db()
                .is_some_and(|(c, _, _)| self.s.is_open(c) && self.dialect(c) != Dialect::Sqlite),
            "db.new" => sel_conn.is_some_and(|c| self.s.is_open(c) && self.dialect(c) != Dialect::Sqlite),
            "db.runFile" => sel_conn.is_some_and(|c| self.s.is_open(c)),
            "db.dump" => self.dump_target().is_some(),
            "design.add" => {
                matches!(tab, Some(Tab::Design(d)) if !matches!(d.section, DesignSection::Options | DesignSection::Ddl))
            }
            "design.remove" | "design.moveUp" | "design.moveDown" => {
                matches!(tab, Some(Tab::Design(d)) if d.selected.is_some_and(|s| s < d.rows()))
            }
            "design.save" | "design.discard" => matches!(tab, Some(Tab::Design(d)) if d.changed()),
            "tab.close" | "tab.next" => !self.tabs.is_empty(),
            _ => true,
        }
    }

    /// `ui.state` of the control port: what is shown, without any content.
    pub(crate) fn control_state(&self) -> Json {
        let tabs: Vec<Json> = self
            .tabs
            .iter()
            .map(|t| {
                let kind = match t {
                    Tab::Data(_) => "data",
                    Tab::Query(_) => "query",
                    Tab::Design(_) => "design",
                    Tab::Diagram(_) => "diagram",
                    Tab::Compare(_) => "compare",
                    Tab::DataSync(_) => "datasync",
                };
                json!({
                    "kind": kind,
                    "title": t.title(),
                    "connection": self.conn(t.conn()).map(|c| c.name.clone()),
                })
            })
            .collect();
        json!({
            "tabs": tabs,
            "activeTab": self.active,
            "dialogOpen": self.dialog.is_some(),
        })
    }

    /// `ui.run` of the control port: view commands only, and never behind the user's dialog.
    pub(crate) fn control_run(&mut self, id: &str) -> Result<Json, String> {
        if !crate::control::UI_ALLOWED.contains(&id) {
            return Err("this command is not available over the control port (see commands)".into());
        }
        if self.dialog.is_some() {
            return Err("a dialog is open".into());
        }
        if !self.enabled(id) {
            return Err("not possible right now".into());
        }
        self.run(id);
        Ok(json!({ "done": id }))
    }

    pub fn run(&mut self, id: &str) {
        match id {
            "conn.new" => self.dialog = Some(Dialog::Connection(Box::new(ConnForm::new(DbKind::MySql)))),
            "conn.edit" => {
                if let Some(c) = self.selected_conn().and_then(|i| self.conn(i)) {
                    self.dialog = Some(Dialog::Connection(Box::new(ConnForm::from_conn(c))));
                }
            }
            "conn.connect" => {
                if let Some(i) = self.selected_conn() {
                    self.connect(i);
                }
            }
            "conn.disconnect" => {
                if let Some(i) = self.selected_conn() {
                    self.guarded(AfterUnsaved::Disconnect(i));
                }
            }
            "conn.reconnect" => {
                if let Some(i) = self.selected_conn() {
                    self.retry_loads(i);
                    if self.exec("conn.reconnect", json!({"conn": i})).is_some() {
                        self.expanded.insert(format!("c/{i}"));
                    }
                }
            }
            "query.new" => {
                let conn = self.selected_conn().or_else(|| self.s.conns.first().map(|c| c.id));
                if let Some(conn) = conn {
                    let db = self
                        .current_table()
                        .filter(|o| o.conn == conn)
                        .map(|o| o.db)
                        .or_else(|| self.conn(conn).map(|c| c.database.clone()))
                        .unwrap_or_default();
                    self.open_query(conn, db, String::new());
                }
            }
            "query.run" => self.run_query(false, false),
            "query.runAll" => self.run_query(true, false),
            "query.explain" => self.run_query(false, true),
            "query.stop" => {
                if let Some(Tab::Query(q)) = self.tabs.get(self.active)
                    && let Some(req) = q.req
                {
                    self.exec("query.cancel", json!({"request": req}));
                }
            }
            "query.complete" => self.open_completion(true),
            "query.save" => {
                let saved = match self.tabs.get(self.active) {
                    Some(Tab::Query(q)) => Some((q.saved_id, q.title.clone(), q.conn, q.db.clone(), q.text.clone())),
                    _ => None,
                };
                match saved {
                    Some((Some(id), title, conn, db, sql)) => {
                        let p = json!({"id": id, "conn": conn, "name": title, "db": db, "sql": sql});
                        if self.exec("saved.save", p).is_some() {
                            self.notify(trf("Query {name} saved", &[("name", &title)]));
                        }
                    }
                    Some((None, title, ..)) => {
                        self.dialog = Some(Dialog::SaveQuery {
                            tab: self.active,
                            name: title,
                        });
                    }
                    None => {}
                }
            }
            "app.save" => {
                let id = match self.active_tab() {
                    Some(Tab::Data(_)) => "data.apply",
                    Some(Tab::Query(_)) => "query.save",
                    Some(Tab::Design(_)) => "design.save",
                    Some(Tab::Diagram(_) | Tab::Compare(_) | Tab::DataSync(_)) | None => "",
                };
                if !id.is_empty() && self.enabled(id) {
                    self.run(id);
                }
            }
            "history.clear" => {
                self.exec("history.clear", json!({}));
            }
            "tx.commit" | "tx.rollback" => {
                if let Some(Tab::Query(q)) = self.tabs.get(self.active) {
                    let p = json!({"conn": q.conn, "session": q.session, "db": q.db});
                    if let Some(req) = self.exec(id, p).and_then(|r| r.get("request").and_then(Json::as_u64))
                        && let Some(Tab::Query(q)) = self.tabs.get_mut(self.active)
                    {
                        q.req = Some(req);
                    }
                }
            }
            "data.refresh" => {
                if matches!(self.active_tab(), Some(Tab::Data(_))) {
                    self.guarded(AfterUnsaved::Refresh { tab: self.active });
                }
            }
            "data.filter" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.filter_open = !d.filter_open;
                    d.focus_filter = d.filter_open;
                }
            }
            "data.prevPage" | "data.nextPage" => {
                let total = match self.active_tab() {
                    Some(Tab::Data(d)) => self.estimated_rows(&d.obj),
                    _ => None,
                };
                if let Some(Tab::Data(d)) = self.tabs.get(self.active) {
                    let page = if id == "data.nextPage" {
                        let last = total.map_or(u64::MAX, |t| t.saturating_sub(1) / d.page_size);
                        (d.page + 1).min(last)
                    } else {
                        d.page.saturating_sub(1)
                    };
                    if page != d.page {
                        self.guarded(AfterUnsaved::Page { tab: self.active, page });
                    }
                }
            }
            "data.addRow" => {
                let cols = self.active_table_columns().len();
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.new_rows.push(vec![None; cols]);
                    d.cursor = Some((d.page_rows() + d.new_rows.len() - 1, 0));
                }
            }
            "data.deleteRow" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active)
                    && let Some((row, _)) = d.cursor
                {
                    let n = d.page_rows();
                    if row >= n {
                        // A new row is simply removed.
                        if row - n < d.new_rows.len() {
                            d.new_rows.remove(row - n);
                            d.cursor = None;
                        }
                    } else if !d.deleted.remove(&row) {
                        // Toggle: a second "delete" on the same row takes it back.
                        d.deleted.insert(row);
                    }
                }
            }
            "data.setNull" => {
                let cols = self.active_table_columns();
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active)
                    && let Some((row, col)) = d.cursor
                {
                    if !cols.get(col).is_some_and(|c| c.nullable) {
                        self.notify(tr("This column does not allow NULL"));
                    } else if row >= d.page_rows() {
                        let n = d.page_rows();
                        if let Some(c) = d.new_rows.get_mut(row - n).and_then(|r| r.get_mut(col)) {
                            *c = Some(None);
                        }
                    } else {
                        d.edits.insert((row, col), None);
                    }
                }
            }
            "data.apply" => {
                if let Some(changes) = self.pending_changes()
                    && let Some(Tab::Data(d)) = self.tabs.get(self.active)
                {
                    let mut p = d.obj.params();
                    p["changes"] = changes;
                    if let Some(r) = self.exec("data.preview", p) {
                        let sql = r
                            .get("statements")
                            .and_then(Json::as_array)
                            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
                            .unwrap_or_default();
                        self.dialog = Some(Dialog::ApplyEdits {
                            tab: self.active,
                            sql,
                            confirmed: false,
                        });
                    }
                }
            }
            "data.discard" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.clear_changes();
                }
            }
            "table.open" => {
                if let Some(obj) = self.current_table() {
                    self.open_data(obj);
                }
            }
            "table.design" => {
                if let Some(obj) = self.current_table() {
                    self.open_design(obj);
                }
            }
            "table.newQuery" => {
                if let Some(obj) = self.current_table() {
                    let d = self.dialect(obj.conn);
                    let text = match d {
                        Dialect::MySql | Dialect::Sqlite => {
                            format!("SELECT *\nFROM {}\nLIMIT 100;", dbcraft_sql::quote_ident(&obj.table, d))
                        }
                        Dialect::MsSql => format!(
                            "SELECT TOP 100 *\nFROM {}.{};",
                            dbcraft_sql::quote_ident(&obj.schema, d),
                            dbcraft_sql::quote_ident(&obj.table, d)
                        ),
                    };
                    self.open_query(obj.conn, obj.db.clone(), text);
                }
            }
            "table.export" => self.export_table(),
            "query.export" => self.export_query(),
            "db.runFile" => {
                // The database selected in the tree (or of the active tab), else the connection's.
                let target = self
                    .selected_db()
                    .filter(|(c, _, _)| Some(*c) == self.selected_conn())
                    .map(|(c, db, _)| (c, db))
                    .or_else(|| {
                        self.selected_conn()
                            .map(|c| (c, self.conn(c).map(|x| x.database.clone()).unwrap_or_default()))
                    });
                if let Some((conn, db)) = target.filter(|(c, _)| self.s.is_open(*c)) {
                    self.dialog = Some(Dialog::RunFile(Box::new(RunFileForm::new(conn, &db))));
                }
            }
            "table.import" => {
                if let Some(obj) = self.current_table() {
                    // The preview needs the table's columns.
                    if self.s.table(obj.conn, &obj.path()).is_none() {
                        self.exec("table.describe", obj.params());
                    }
                    self.dialog = Some(Dialog::Import(Box::new(ImportForm::new(obj))));
                }
            }
            "table.dump" => {
                if let Some(obj) = self.current_table() {
                    let table = Some((obj.schema.clone(), obj.table.clone()));
                    self.dialog = Some(Dialog::Dump(Box::new(DumpForm::new(obj.conn, &obj.db, table, true))));
                }
            }
            "db.dump" => {
                if let Some((conn, db)) = self.dump_target() {
                    let table = self.current_table().map(|o| (o.schema, o.table));
                    self.dialog = Some(Dialog::Dump(Box::new(DumpForm::new(conn, &db, table, false))));
                }
            }
            "table.drop" | "table.truncate" | "table.rename" => {
                if let Some(obj) = self.current_table() {
                    let op = match id {
                        "table.drop" => StructOp::DropTable(obj),
                        "table.truncate" => StructOp::Truncate(obj),
                        _ => StructOp::Rename {
                            name: obj.table.clone(),
                            obj,
                        },
                    };
                    self.structure(op);
                }
            }
            "db.compare" => self.open_compare(),
            "db.datasync" => self.open_data_sync(),
            "db.diagram" => {
                if let Some((conn, db, schema)) = self.selected_db() {
                    self.open_diagram(conn, &db, &schema);
                }
            }
            "table.new" => {
                if let Some((conn, db, schema)) = self.selected_db() {
                    self.new_table(conn, &db, &schema);
                }
            }
            "db.new" => {
                if let Some(conn) = self.selected_conn().filter(|c| self.s.is_open(*c)) {
                    let mysql = self.dialect(conn) == Dialect::MySql;
                    self.structure(StructOp::NewDb {
                        conn,
                        name: String::new(),
                        charset: if mysql { "utf8mb4".into() } else { String::new() },
                        collation: if mysql {
                            "utf8mb4_unicode_ci".into()
                        } else {
                            String::new()
                        },
                    });
                }
            }
            "db.drop" => {
                if let Some((conn, name, _)) = self.selected_db() {
                    self.structure(StructOp::DropDb { conn, name });
                }
            }
            "design.add" => {
                let dialect = self.active_conn().map_or(Dialect::MySql, |c| self.dialect(c));
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    crate::design::add_row(d, dialect);
                }
            }
            "design.remove" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    crate::design::remove_row(d);
                }
            }
            "design.moveUp" | "design.moveDown" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    crate::design::move_row(d, id == "design.moveUp");
                }
            }
            "design.save" => self.save_design(),
            "design.discard" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    d.discard();
                }
            }
            "tab.close" => self.close_tab(self.active),
            "tab.next" => {
                if !self.tabs.is_empty() {
                    self.active = (self.active + 1) % self.tabs.len();
                }
            }
            "view.toggleSidebar" => self.sidebar_open = !self.sidebar_open,
            "view.toggleBottom" => self.bottom_open = !self.bottom_open,
            "view.jobs" => self.show_bottom(BottomTab::Jobs),
            "view.history" => self.show_bottom(BottomTab::History),
            "view.log" => self.show_bottom(BottomTab::Log),
            "app.palette" => {
                self.palette = Some(Palette {
                    query: String::new(),
                    selected: 0,
                })
            }
            "app.theme" => {
                self.theme = match self.theme {
                    ThemeMode::System => ThemeMode::Light,
                    ThemeMode::Light => ThemeMode::Dark,
                    ThemeMode::Dark => ThemeMode::System,
                }
            }
            "app.lang" => {
                self.lang = if self.lang == Lang::De { Lang::En } else { Lang::De };
                dbcraft_i18n::set_lang(self.lang);
            }
            "app.about" => self.dialog = Some(Dialog::About),
            "app.updates" => self.show_updates(),
            "app.settings" => {
                self.dialog = Some(Dialog::Settings(Box::new(SettingsForm {
                    store: self.s.settings.password_store,
                    keep_history: self.s.settings.keep_history,
                    new_master: String::new(),
                    repeat: String::new(),
                    error: None,
                })))
            }
            "app.quit" => self.quit(),
            _ => {}
        }
    }

    pub fn show_bottom(&mut self, tab: BottomTab) {
        self.bottom_open = true;
        self.bottom_tab = tab;
    }

    pub fn connect(&mut self, id: ConnId) {
        self.load_errors.retain(|k, _| !k.starts_with(&format!("c/{id}")));
        if !self.s.is_open(id) {
            self.exec("conn.connect", json!({"conn": id}));
        }
        self.expanded.insert(format!("c/{id}"));
    }

    /// Row estimate of a table from the schema cache. 0 means "unknown" (SQLite without
    /// statistics, a fresh table): paging must not stop at it.
    pub fn estimated_rows(&self, obj: &ObjRef) -> Option<u64> {
        if let Some(t) = self.table(obj) {
            return Some(t.rows_estimate).filter(|n| *n > 0);
        }
        self.s
            .cache
            .objects
            .get(&(obj.conn, obj.db.clone(), obj.schema.clone()))
            .and_then(|o| o.tables.iter().find(|(n, _)| *n == obj.table).map(|(_, r)| *r))
            .filter(|n| *n > 0)
    }

    fn active_table_columns(&self) -> Vec<ColumnInfo> {
        match self.active_tab() {
            Some(Tab::Data(d)) => self.table(&d.obj).map(|t| t.columns.clone()).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub fn open_data(&mut self, obj: ObjRef) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Data(d) if d.obj == obj)) {
            self.active = i;
            return;
        }
        self.tabs.push(Tab::Data(DataTab::new(obj)));
        self.active = self.tabs.len() - 1;
    }

    /// The data comparison (one tab), with the tree's database as the source.
    pub fn open_data_sync(&mut self) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::DataSync(_))) {
            self.active = i;
            return;
        }
        let tab = crate::datasync::DataSyncTab {
            source: self.compare_source(),
            ..Default::default()
        };
        self.tabs.push(Tab::DataSync(Box::new(tab)));
        self.active = self.tabs.len() - 1;
    }

    /// The database selected in the tree, as the source of a new comparison.
    fn compare_source(&self) -> crate::compare::Side {
        self.selected_db()
            .filter(|(c, _, _)| self.dialect(*c) != Dialect::Sqlite)
            .map(|(conn, db, _)| crate::compare::Side { conn: Some(conn), db })
            .unwrap_or_default()
    }

    pub fn open_compare(&mut self) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Compare(_))) {
            self.active = i;
            return;
        }
        let tab = crate::compare::CompareTab {
            source: self.compare_source(),
            ..Default::default()
        };
        self.tabs.push(Tab::Compare(Box::new(tab)));
        self.active = self.tabs.len() - 1;
    }

    pub fn open_diagram(&mut self, conn: ConnId, db: &str, schema: &str) {
        let same = |t: &Tab| matches!(t, Tab::Diagram(d) if d.conn == conn && d.db == db && d.schema == schema);
        if let Some(i) = self.tabs.iter().position(same) {
            self.active = i;
            return;
        }
        self.tabs.push(Tab::Diagram(DiagramTab::new(conn, db, schema)));
        self.active = self.tabs.len() - 1;
    }

    pub fn open_design(&mut self, obj: ObjRef) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Design(d) if d.obj == obj))
        {
            self.active = i;
            return;
        }
        let original = self.table(&obj).cloned();
        self.tabs.push(Tab::Design(DesignTab::new(obj, original, false)));
        self.active = self.tabs.len() - 1;
    }

    /// The designer for a new table in `db` (schema for T-SQL), starting with an id column.
    pub fn new_table(&mut self, conn: ConnId, db: &str, schema: &str) {
        let schema = if schema.is_empty() && self.dialect(conn) == Dialect::MsSql {
            "dbo"
        } else {
            schema
        };
        let mut d = DesignTab::new(ObjRef::new(conn, db, schema, ""), None, true);
        crate::design::add_row(&mut d, self.dialect(conn));
        if let Some(c) = d.design.columns.first_mut() {
            c.column = crate::design::id_column(self.dialect(conn));
        }
        d.selected = None;
        self.tabs.push(Tab::Design(d));
        self.active = self.tabs.len() - 1;
    }

    /// Open the dialog for a structure change from the tree.
    pub fn structure(&mut self, op: StructOp) {
        let blocked = match &op {
            StructOp::DropTable(o) | StructOp::Truncate(o) | StructOp::Rename { obj: o, .. } => self.pending_on(o),
            StructOp::DropDb { conn, name } => self
                .tabs
                .iter()
                .any(|t| matches!(t, Tab::Data(d) if d.obj.conn == *conn && d.obj.db == *name && d.pending() > 0)),
            StructOp::NewDb { .. } => false,
        };
        if blocked {
            self.notify(tr("Apply or discard the changes in the data tab first"));
            return;
        }
        self.dialog = Some(Dialog::Structure {
            op,
            typed: String::new(),
            checked: false,
        });
    }

    /// A data tab of this table has changes not applied yet. They are kept by column position,
    /// so the structure must not change under them.
    fn pending_on(&self, obj: &ObjRef) -> bool {
        self.tabs
            .iter()
            .any(|t| matches!(t, Tab::Data(d) if d.obj == *obj && d.pending() > 0))
    }

    /// Preview the designer's statements through the engine and ask for confirmation.
    fn save_design(&mut self) {
        let Some(Tab::Design(d)) = self.tabs.get(self.active) else {
            return;
        };
        if !d.is_new {
            let obj = d.obj.clone();
            if self.pending_on(&obj) {
                self.notify(tr("Apply or discard the changes in the data tab first"));
                return;
            }
            // The engine compares with the table as the server has it now; after other
            // structure changes that description is loaded again first.
            if self.table(&obj).is_none() {
                self.describe(&obj);
                self.notify(tr("The table is being loaded again; save once more in a moment"));
                return;
            }
        }
        let Some(Tab::Design(d)) = self.tabs.get(self.active) else {
            return;
        };
        let (cmd, p) = crate::design::save_params(d, true);
        let Some(r) = self.exec(cmd, p) else {
            return;
        };
        let problems: Vec<String> = r
            .get("problems")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if let Some(first) = problems.first() {
            self.notify(first.clone());
            return;
        }
        let sql: Vec<String> = r
            .get("statements")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if sql.is_empty() {
            self.notify(tr("No changes"));
            return;
        }
        let dropped: Vec<String> = r
            .get("dropped")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default();
        self.dialog = Some(Dialog::ApplyDesign {
            tab: self.active,
            sql,
            confirmed: false,
            dropped,
        });
    }

    pub fn open_query(&mut self, conn: ConnId, db: String, text: String) {
        let title = trf("Query {n}", &[("n", &self.next_query.to_string())]);
        self.next_query += 1;
        let cursor = text.len();
        let mut q = QueryTab::new(conn, db, title, text);
        q.cursor = cursor;
        // Each query tab gets its own server connection (opened on the first run).
        q.session = self
            .exec("session.new", json!({"conn": conn}))
            .and_then(|r| r.get("session").and_then(Json::as_u64))
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        self.tabs.push(Tab::Query(q));
        self.active = self.tabs.len() - 1;
    }

    /// Open a saved query in a new tab (or switch to the tab that shows it).
    pub fn open_saved(&mut self, id: u32) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Query(q) if q.saved_id == Some(id)))
        {
            self.active = i;
            return;
        }
        let Some(q) = self.s.saved.iter().find(|q| q.id == id).cloned() else {
            return;
        };
        let db = if q.db.is_empty() {
            self.conn(q.conn).map(|c| c.database.clone()).unwrap_or_default()
        } else {
            q.db.clone()
        };
        self.open_query(q.conn, db, q.sql.clone());
        if let Some(Tab::Query(t)) = self.tabs.get_mut(self.active) {
            t.title = q.name.clone();
            t.saved_id = Some(id);
        }
    }

    /// Open transactions of every connection and session.
    pub fn all_open_transactions(&self) -> Vec<(ConnId, u32)> {
        let mut v: Vec<(ConnId, u32)> = self
            .s
            .open_tx
            .iter()
            .filter(|(_, open)| **open)
            .map(|(k, _)| *k)
            .collect();
        v.sort_unstable();
        v
    }

    /// Tabs whose unsaved changes `then` would lose.
    fn unsaved_for(&self, then: AfterUnsaved) -> Vec<usize> {
        let dirty = |i: &usize| self.tabs.get(*i).is_some_and(Tab::dirty);
        match then {
            AfterUnsaved::CloseTab(tab)
            | AfterUnsaved::Page { tab, .. }
            | AfterUnsaved::Sort { tab, .. }
            | AfterUnsaved::Filter { tab }
            | AfterUnsaved::Refresh { tab } => Some(tab).filter(dirty).into_iter().collect(),
            AfterUnsaved::Quit => (0..self.tabs.len()).filter(dirty).collect(),
            AfterUnsaved::Disconnect(conn) => (0..self.tabs.len())
                .filter(|i| self.tabs.get(*i).is_some_and(|t| t.conn() == conn))
                .filter(dirty)
                .collect(),
        }
    }

    /// Do `then`, asking first when it would lose unsaved changes.
    pub fn guarded(&mut self, then: AfterUnsaved) {
        let tabs = self.unsaved_for(then);
        if tabs.is_empty() {
            self.after_unsaved(then);
        } else {
            self.dialog = Some(Dialog::Unsaved { tabs, then });
        }
    }

    /// Throw away the changes of these tabs, then go on.
    pub fn discard_and(&mut self, tabs: &[usize], then: AfterUnsaved) {
        for i in tabs {
            match self.tabs.get_mut(*i) {
                Some(Tab::Data(d)) => d.clear_changes(),
                Some(Tab::Design(d)) => {
                    d.discard();
                    // A new table that is thrown away has nothing left to show.
                    if d.is_new {
                        d.design.columns.clear();
                    }
                }
                _ => {}
            }
        }
        self.after_unsaved(then);
    }

    fn data_tab_mut(&mut self, tab: usize) -> Option<&mut DataTab> {
        match self.tabs.get_mut(tab) {
            Some(Tab::Data(d)) => Some(d),
            _ => None,
        }
    }

    fn after_unsaved(&mut self, then: AfterUnsaved) {
        let data = Self::data_tab_mut;
        match then {
            AfterUnsaved::CloseTab(i) => self.close_tab_checked(i),
            AfterUnsaved::Quit => self.quit_checked(),
            AfterUnsaved::Disconnect(conn) => self.disconnect_checked(conn),
            AfterUnsaved::Page { tab, page } => {
                if let Some(d) = data(self, tab) {
                    d.page = page;
                    d.clear_changes();
                    d.reload();
                }
            }
            AfterUnsaved::Sort { tab, sort } => {
                if let Some(d) = data(self, tab) {
                    d.sort = sort;
                    d.clear_changes();
                    d.reload();
                }
            }
            AfterUnsaved::Filter { tab } => {
                if let Some(d) = data(self, tab) {
                    d.applied_filter = d.filter.trim().to_string();
                    d.page = 0;
                    d.clear_changes();
                    d.reload();
                }
            }
            AfterUnsaved::Refresh { tab } => {
                if let Some(d) = data(self, tab) {
                    d.clear_changes();
                    d.reload();
                }
            }
        }
    }

    /// Open a cell of a data tab in the value editor. Values the page has cut are loaded in
    /// full first; binary data is only shown.
    pub fn open_value(&mut self, tab: usize, row: usize, col: usize) {
        let Some(Tab::Data(d)) = self.tabs.get(tab) else {
            return;
        };
        let Some(table) = self.table(&d.obj).cloned() else {
            return;
        };
        let Some(column) = table.columns.get(col).cloned() else {
            return;
        };
        let n = d.page_rows();
        let keyed = !table.key_columns().is_empty();
        let mut edit = ValueEdit {
            tab,
            row,
            col,
            column: column.name.clone(),
            ty: column.ty.clone(),
            text: String::new(),
            req: None,
            blob: None,
            editable: keyed && column.generated.is_empty() && !d.deleted.contains(&row),
            nullable: column.nullable,
            error: None,
            key: None,
            writable: keyed && column.generated.is_empty() && !d.deleted.contains(&row),
        };
        if keyed && row < n {
            let rs_row = d.rows.as_ref().and_then(|rs| rs.rows.get(row));
            let mut key = serde_json::Map::new();
            for k in table.key_columns() {
                if let (Some(c), Some(val)) = (table.columns.get(k), rs_row.and_then(|r| r.get(k))) {
                    key.insert(c.name.clone(), serde_json::to_value(val).unwrap_or(Json::Null));
                }
            }
            edit.key = Some(Json::Object(key));
        }
        let mut load_key: Option<Json> = None;
        if row >= n {
            edit.text = d
                .new_rows
                .get(row - n)
                .and_then(|r| r.get(col))
                .cloned()
                .flatten()
                .flatten()
                .unwrap_or_default();
        } else if let Some(v) = d.edits.get(&(row, col)) {
            edit.text = v.clone().unwrap_or_default();
        } else if let Some(v) = d.rows.as_ref().and_then(|rs| rs.rows.get(row)).and_then(|r| r.get(col)) {
            match v {
                Value::Bytes { len, head } => {
                    // Shown only: the page has the first bytes, not the content to write back.
                    edit.blob = Some((*len, head.clone()));
                    edit.editable = false;
                }
                _ if crate::grid::is_cut(d, v) => load_key = edit.key.clone(),
                Value::Null => {}
                other => edit.text = other.display(),
            }
        }
        if let Some(key) = load_key {
            let mut p = d.obj.params();
            p["key"] = key;
            p["column"] = json!(column.name);
            match self.s.execute("data.cell", &p) {
                Ok(r) => {
                    edit.req = r.get("request").and_then(Json::as_u64);
                    if let Some(req) = edit.req {
                        self.follow.insert(req, Follow::Cell);
                    }
                }
                Err(e) => {
                    edit.error = Some(e.0);
                    edit.editable = false;
                }
            }
        }
        self.dialog = Some(Dialog::Value(Box::new(edit)));
    }

    /// The value editor's result goes into the tab's pending changes (`None` = NULL).
    pub fn set_cell(&mut self, tab: usize, row: usize, col: usize, value: Option<String>) {
        let Some(Tab::Data(d)) = self.tabs.get_mut(tab) else {
            return;
        };
        let n = d.page_rows();
        if row >= n {
            if let Some(cell) = d.new_rows.get_mut(row - n).and_then(|r| r.get_mut(col)) {
                *cell = Some(value);
            }
        } else {
            d.edits.insert((row, col), value);
        }
    }

    /// Quit: unsaved changes and open transactions ask first.
    pub fn quit(&mut self) {
        self.guarded(AfterUnsaved::Quit);
    }

    fn quit_checked(&mut self) {
        let open = self.all_open_transactions();
        if open.is_empty() {
            self.quit_requested = true;
        } else {
            self.dialog = Some(Dialog::OpenTransaction {
                targets: open,
                then: AfterTx::Quit,
            });
        }
    }

    fn disconnect_checked(&mut self, i: ConnId) {
        let open: Vec<(ConnId, u32)> = self.s.open_transactions(i).into_iter().map(|s| (i, s)).collect();
        if !open.is_empty() {
            self.dialog = Some(Dialog::OpenTransaction {
                targets: open,
                then: AfterTx::Disconnect(i),
            });
            return;
        }
        self.exec("conn.disconnect", json!({"conn": i}));
        self.expanded.retain(|k| !k.starts_with(&format!("c/{i}")));
        self.load_errors.retain(|k, _| !k.starts_with(&format!("c/{i}")));
        let name = self.conn(i).map(|c| c.name.clone()).unwrap_or_default();
        self.notify(trf("Disconnected from {name}", &[("name", &name)]));
    }

    /// Close a tab: unsaved changes and an open transaction ask first.
    pub fn close_tab(&mut self, i: usize) {
        self.guarded(AfterUnsaved::CloseTab(i));
    }

    fn close_tab_checked(&mut self, i: usize) {
        // A running synchronisation is stopped with its button first, not by closing the tab.
        if let Some(Tab::DataSync(c)) = self.tabs.get_mut(i)
            && c.sync_job.is_some()
        {
            c.error = Some(tr("The synchronisation is still running. Cancel it first.").into());
            return;
        }
        // A query tab with an open transaction asks first (commit or roll back).
        if let Some(Tab::Query(q)) = self.tabs.get(i)
            && self.s.open_tx.get(&(q.conn, q.session)).copied().unwrap_or(false)
        {
            self.dialog = Some(Dialog::OpenTransaction {
                targets: vec![(q.conn, q.session)],
                then: AfterTx::CloseTab(i),
            });
            return;
        }
        self.close_tab_now(i);
    }

    /// Close without asking; a query tab's session (server connection) closes too.
    /// Move a tab in front of the tab now at `to` (`to == len`: to the end).
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let to = if to > from { to - 1 } else { to }.min(self.tabs.len().saturating_sub(1));
        if from >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        // The same tab stays active.
        self.active = match self.active {
            a if a == from => to,
            a if from < a && a <= to => a - 1,
            a if to <= a && a < from => a + 1,
            a => a,
        };
        self.tabs_moved = true;
    }

    pub fn close_tab_now(&mut self, i: usize) {
        if i < self.tabs.len() {
            if let Some(Tab::Query(q)) = self.tabs.get(i)
                && q.session != 0
            {
                let p = json!({"conn": q.conn, "session": q.session});
                self.exec("session.close", p);
            }
            self.tabs.remove(i);
            self.tabs_moved = true;
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            } else if i < self.active {
                self.active -= 1;
            }
        }
    }

    /// The pending grid changes in the engine's format (rows found by their key columns).
    pub fn pending_changes(&self) -> Option<Json> {
        let Some(Tab::Data(d)) = self.active_tab() else {
            return None;
        };
        let table = self.table(&d.obj)?;
        let rs = d.rows.as_ref()?;
        let keys = table.key_columns();
        let key_of = |row: usize| -> Option<Json> {
            let r = rs.rows.get(row)?;
            let mut m = serde_json::Map::new();
            for k in &keys {
                let name = table.columns.get(*k)?.name.clone();
                m.insert(name, serde_json::to_value(r.get(*k)?).ok()?);
            }
            Some(Json::Object(m))
        };
        let text = |v: &Option<String>| v.as_ref().map_or(Json::Null, |s| Json::String(s.clone()));
        let mut by_row: BTreeMap<usize, serde_json::Map<String, Json>> = BTreeMap::new();
        for ((r, c), v) in &d.edits {
            if d.deleted.contains(r) {
                continue;
            }
            if let Some(col) = table.columns.get(*c) {
                by_row.entry(*r).or_default().insert(col.name.clone(), text(v));
            }
        }
        let updates: Vec<Json> = by_row
            .into_iter()
            .filter_map(|(r, set)| Some(json!({"key": key_of(r)?, "set": set})))
            .collect();
        let inserts: Vec<Json> = d
            .new_rows
            .iter()
            .map(|row| {
                let m: serde_json::Map<String, Json> = table
                    .columns
                    .iter()
                    .zip(row)
                    // Cells not set are left out: the server fills in the auto value or default
                    // (or says which column needs a value).
                    .filter_map(|(c, v)| v.as_ref().map(|v| (c.name.clone(), text(v))))
                    .collect();
                Json::Object(m)
            })
            .collect();
        let deletes: Vec<Json> = d
            .deleted
            .iter()
            .filter_map(|r| Some(json!({"key": key_of(*r)?})))
            .collect();
        Some(json!({"updates": updates, "inserts": inserts, "deletes": deletes}))
    }

    fn run_query(&mut self, all: bool, explain: bool) {
        let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) else {
            return;
        };
        q.completion = None;
        // A selection runs as it is (all its statements); else the statement at the cursor.
        let selected = q
            .selection
            .filter(|(a, b)| b > a)
            .and_then(|(a, b)| q.text.get(a..b))
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string);
        let (sql, all) = match selected {
            Some(t) if !all => (t, true),
            _ => (q.text.clone(), all),
        };
        let p = json!({
            "conn": q.conn, "session": q.session, "db": q.db, "sql": sql, "all": all, "cursor": q.cursor,
            "explain": explain, "autocommit": q.autocommit, "maxRows": q.max_rows,
        });
        // Production: statements that may write are shown and confirmed first (KONZEPT 4.7).
        let (conn, cursor) = (q.conn, q.cursor);
        if let Some(c) = self.conn(conn)
            && c.production
        {
            let d: dbcraft_sql::Dialect = c.kind.into();
            let writing: Vec<String> = dbcraft_engine::cmd::query_statements(&sql, d, all, cursor)
                .into_iter()
                .filter(|st| dbcraft_engine::cmd::writes(st, d, explain))
                .map(|st| st.trim().to_string())
                .collect();
            if !writing.is_empty() {
                self.dialog = Some(Dialog::ConfirmRun {
                    tab: self.active,
                    params: p,
                    statements: writing,
                    checked: false,
                });
                return;
            }
        }
        self.send_query(self.active, &p);
    }

    /// Run `query.run` for the active query tab and remember the request.
    pub fn send_query(&mut self, tab: usize, p: &Json) {
        match self.s.execute("query.run", p) {
            Ok(r) => {
                if let Some(Tab::Query(q)) = self.tabs.get_mut(tab) {
                    q.req = r.get("request").and_then(Json::as_u64);
                }
            }
            Err(e) => {
                if let Some(Tab::Query(q)) = self.tabs.get_mut(tab) {
                    q.results.clear();
                    q.result_tab = 0;
                    q.messages = vec![(MsgKind::Info, e.0)];
                }
            }
        }
    }

    pub fn open_completion(&mut self, forced: bool) {
        let names = self.completion_names();
        if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
            crate::editor::update_completion(q, &names, forced);
        }
    }

    /// Table and column names of the query tab's database (from the schema cache).
    pub fn completion_names(&self) -> Vec<(String, &'static str)> {
        let Some(Tab::Query(q)) = self.active_tab() else {
            return Vec::new();
        };
        let mut out: Vec<(String, &'static str)> = Vec::new();
        for ((c, db, _), objs) in &self.s.cache.objects {
            if *c != q.conn || !db.eq_ignore_ascii_case(&q.db) {
                continue;
            }
            for (t, _) in &objs.tables {
                out.push((t.clone(), "table"));
            }
            for v in &objs.views {
                out.push((v.clone(), "view"));
            }
        }
        for ((c, path), t) in &self.s.cache.tables {
            if *c == q.conn && path.db.eq_ignore_ascii_case(&q.db) {
                for col in &t.columns {
                    if !out.iter().any(|(n, _)| n == &col.name) {
                        out.push((col.name.clone(), "column"));
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out.extend(dbcraft_sql::keywords(self.dialect(q.conn)).map(|k| (k.to_string(), "keyword")));
        out
    }

    /// Advance the UI clock (notices).
    pub fn advance(&mut self, dt: f64) {
        self.now += dt;
    }

    /// The database a dump is for: selected in the tree (or of the active tab), else the
    /// connection's default database; the connection must be open.
    fn dump_target(&self) -> Option<(ConnId, String)> {
        self.selected_db()
            .filter(|(c, _, _)| Some(*c) == self.selected_conn())
            .map(|(c, db, _)| (c, db))
            .or_else(|| {
                self.selected_conn()
                    .map(|c| (c, self.conn(c).map(|x| x.database.clone()).unwrap_or_default()))
            })
            .filter(|(c, db)| !db.is_empty() && self.s.is_open(*c))
    }

    /// Export dialog for the selected table; from its data tab with that tab's filter and order.
    fn export_table(&mut self) {
        let Some(obj) = self.current_table() else { return };
        let mut f = ExportForm::new(obj.conn, &obj.db, &obj.table);
        if let Some(Tab::Data(d)) = self.active_tab()
            && d.obj == obj
        {
            f.filter = d.applied_filter.clone();
            f.order = d.sort.and_then(|(c, asc)| {
                self.s
                    .table(obj.conn, &obj.path())
                    .and_then(|t| t.columns.get(c))
                    .map(|col| (col.name.clone(), !asc))
            });
        }
        f.table = Some(obj);
        self.dialog = Some(Dialog::Export(Box::new(f)));
    }

    /// Export dialog for the selection or the statement at the cursor of the query tab.
    fn export_query(&mut self) {
        let Some(Tab::Query(q)) = self.tabs.get(self.active) else {
            return;
        };
        let d = self.dialect(q.conn);
        let selected = q
            .selection
            .filter(|(a, b)| b > a)
            .and_then(|(a, b)| q.text.get(a..b))
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string);
        let sql = selected.or_else(|| {
            dbcraft_sql::statement_at(&q.text, d, q.cursor).and_then(|s| q.text.get(s.range).map(str::to_string))
        });
        let Some(sql) = sql
            .map(|s| s.trim().trim_end_matches(';').trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            self.notify(tr("No statement at the cursor"));
            return;
        };
        let mut f = ExportForm::new(q.conn, &q.db, "result");
        f.sql = sql;
        self.dialog = Some(Dialog::Export(Box::new(f)));
    }
}

pub fn is_numeric_type(ty: &str) -> bool {
    let t = ty.to_ascii_lowercase();
    ["int", "decimal", "numeric", "float", "double", "real", "bit", "money"]
        .iter()
        .any(|k| {
            t.starts_with(k)
                || ["tiny", "small", "big", "medium"]
                    .iter()
                    .any(|p| t.starts_with(&format!("{p}{k}")))
        })
}
