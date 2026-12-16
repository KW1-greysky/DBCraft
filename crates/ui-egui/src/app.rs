//! UI state of the clickdummy and its command table.
//!
//! Like in FTPCraft, every menu entry, shortcut and palette entry is a command with an id and
//! runs through [`App::run`]. In the clickdummy the commands change fake state directly; from
//! M1 on they move into the engine (`Session::execute`), so CLI and MCP get the same ids.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use dbcraft_i18n::{Lang, tr, trf};
use dbcraft_sql::Dialect;

use crate::demo::{self, AgentAccess, Cell, Column, Connection, DbKind, Mark, Table};
use crate::theme::ThemeMode;

/// A table (or view) inside a connection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub conn: usize,
    pub db: String,
    /// Empty for MySQL.
    pub schema: String,
    pub table: String,
}

impl ObjRef {
    /// `shop.orders` or `ErpShop.dbo.orders`.
    pub fn qualified(&self) -> String {
        if self.schema.is_empty() {
            format!("{}.{}", self.db, self.table)
        } else {
            format!("{}.{}.{}", self.db, self.schema, self.table)
        }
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
}

impl Tab {
    pub fn conn(&self) -> usize {
        match self {
            Self::Data(d) => d.obj.conn,
            Self::Query(q) => q.conn,
            Self::Design(d) => d.obj.conn,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Data(d) => d.obj.table.clone(),
            Self::Query(q) => q.title.clone(),
            Self::Design(d) => trf("{table} (design)", &[("table", &d.obj.table)]),
        }
    }

    pub fn dirty(&self) -> bool {
        match self {
            Self::Data(d) => d.pending() > 0,
            Self::Query(q) => q.open_tx,
            Self::Design(d) => d.columns != d.original.columns,
        }
    }
}

pub struct DataTab {
    pub obj: ObjRef,
    pub page: u64,
    pub page_size: u64,
    pub filter: String,
    pub filter_open: bool,
    /// The WHERE clause in effect and its parse result.
    pub applied: Option<Filter>,
    pub filter_error: Option<String>,
    pub sort: Option<(usize, bool)>,
    /// Changed cells: (row id, column) -> new value (`None` = NULL).
    pub edits: BTreeMap<(u64, usize), Option<String>>,
    pub new_rows: Vec<Vec<Option<String>>>,
    pub deleted: BTreeSet<u64>,
    pub cursor: Option<(u64, usize)>,
    pub editing: Option<(u64, usize, String)>,
    /// Row ids of the current page after filter and sort (cache).
    pub rows: Vec<u64>,
    pub rows_dirty: bool,
}

impl DataTab {
    pub fn new(obj: ObjRef) -> Self {
        Self {
            obj,
            page: 0,
            page_size: 1000,
            filter: String::new(),
            filter_open: false,
            applied: None,
            filter_error: None,
            sort: None,
            edits: BTreeMap::new(),
            new_rows: Vec::new(),
            deleted: BTreeSet::new(),
            cursor: None,
            editing: None,
            rows: Vec::new(),
            rows_dirty: true,
        }
    }

    pub fn pending(&self) -> usize {
        let edited_rows: BTreeSet<u64> = self.edits.keys().map(|(r, _)| *r).collect();
        edited_rows.len() + self.new_rows.len() + self.deleted.len()
    }
}

/// The tiny WHERE subset the clickdummy can evaluate on the fake rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub column: usize,
    pub op: FilterOp,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Like,
    IsNull,
    NotNull,
}

pub struct QResult {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub ms: u32,
    pub limited: bool,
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
    pub conn: usize,
    pub db: String,
    pub title: String,
    pub text: String,
    pub results: Vec<QResult>,
    /// Index into results; `results.len()` = messages.
    pub result_tab: usize,
    pub messages: Vec<(MsgKind, String)>,
    /// Statements waiting for the simulated server, with the start time.
    pub running: Option<(f64, Vec<String>, bool)>,
    /// Cursor position (byte offset) of the last frame.
    pub cursor: usize,
    pub completion: Option<Completion>,
    pub autocommit: bool,
    pub open_tx: bool,
    /// Share of the height the editor takes.
    pub split: f32,
    pub result_cursor: Option<(u64, usize)>,
}

impl QueryTab {
    pub fn new(conn: usize, db: String, title: String, text: String) -> Self {
        Self {
            conn,
            db,
            title,
            text,
            results: Vec::new(),
            result_tab: 0,
            messages: Vec::new(),
            running: None,
            cursor: 0,
            completion: None,
            autocommit: true,
            open_tx: false,
            split: 0.48,
            result_cursor: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesignSection {
    Columns,
    Indexes,
    ForeignKeys,
    Ddl,
}

pub struct DesignTab {
    pub obj: ObjRef,
    pub original: Table,
    pub columns: Vec<Column>,
    pub section: DesignSection,
    pub selected: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Done,
    Failed,
}

pub struct Job {
    pub label: String,
    pub detail: String,
    pub progress: f32,
    pub speed: f32,
    pub state: JobState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnSection {
    General,
    Tls,
    Ssh,
    Agents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    Off,
    Preferred,
    Required,
    Verify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshAuth {
    Password,
    Key,
    Agent,
}

pub struct ConnForm {
    pub editing: Option<usize>,
    pub section: ConnSection,
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    pub save_password: bool,
    pub database: String,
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
    pub agent: AgentAccess,
    pub agent_login: String,
    pub redact: String,
    pub test_result: Option<String>,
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
            folder: String::new(),
            production: false,
            mark: Mark::None,
            tls: TlsMode::Required,
            ssh: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_auth: SshAuth::Key,
            ssh_key: "~/.ssh/id_ed25519".into(),
            agent: AgentAccess::None,
            agent_login: String::new(),
            redact: "*password*, *token*, *secret*".into(),
            test_result: None,
        }
    }

    pub fn from_conn(i: usize, c: &Connection) -> Self {
        Self {
            editing: Some(i),
            name: c.name.clone(),
            host: c.host.clone(),
            port: c.port.to_string(),
            user: c.user.clone(),
            password: "********".into(),
            database: c.databases.first().map(|d| d.name.clone()).unwrap_or_default(),
            folder: c.folder.clone().unwrap_or_default(),
            production: c.production,
            mark: c.mark,
            tls: if c.tls { TlsMode::Verify } else { TlsMode::Off },
            ssh: c.ssh.is_some(),
            ssh_host: c.ssh.clone().unwrap_or_default(),
            ssh_user: if c.ssh.is_some() {
                "deploy".into()
            } else {
                String::new()
            },
            agent: c.agent,
            agent_login: if c.agent != AgentAccess::None {
                format!("{}_agent", c.user.split('_').next().unwrap_or("db"))
            } else {
                String::new()
            },
            ..Self::new(c.kind)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Sql,
}

pub enum Dialog {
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
    },
    Drop {
        obj: ObjRef,
        typed: String,
    },
    Export {
        obj: ObjRef,
        format: ExportFormat,
        path: String,
        header: bool,
    },
    About,
}

pub struct Palette {
    pub query: String,
    pub selected: usize,
}

pub struct App {
    pub theme: ThemeMode,
    pub lang: Lang,
    pub custom_frame: bool,
    pub conns: Vec<Connection>,
    pub expanded: HashSet<String>,
    pub tree_sel: Option<String>,
    pub tree_filter: String,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub sidebar_open: bool,
    pub bottom_open: bool,
    pub bottom_tab: BottomTab,
    pub jobs: Vec<Job>,
    pub dialog: Option<Dialog>,
    pub palette: Option<Palette>,
    pub notice: Option<(String, f64)>,
    pub now: f64,
    pub quit_requested: bool,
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
    u("query.new", "New query", Some("Ctrl+T")),
    u("query.run", "Run statement at cursor", Some("Ctrl+Enter")),
    u("query.runAll", "Run all", Some("Ctrl+Shift+Enter")),
    u("query.stop", "Stop query", None),
    u("query.explain", "Explain", Some("Ctrl+E")),
    u("query.complete", "Complete name", Some("Ctrl+Space")),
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
    u("table.drop", "Drop table…", None),
    u("design.addColumn", "Add column", None),
    u("design.removeColumn", "Remove column", None),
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
    u("app.about", "About DBCraft", None),
    u("app.quit", "Quit", Some("Ctrl+Q")),
];

pub const MENUS: &[(&str, &[&str])] = &[
    ("File", &["conn.new", "conn.edit", "-", "query.new", "-", "app.quit"]),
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
            "view.jobs",
            "view.history",
            "view.log",
            "-",
            "app.palette",
            "app.theme",
            "app.lang",
        ],
    ),
    ("Help", &["app.about"]),
];

pub fn command_meta(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    UI_COMMANDS.iter().find(|c| c.id == id).map(|c| (c.label, c.shortcut))
}

impl App {
    pub fn new(theme: ThemeMode, lang: Lang) -> Self {
        dbcraft_i18n::set_lang(lang);
        Self {
            theme,
            lang,
            custom_frame: true,
            conns: demo::connections(),
            expanded: HashSet::new(),
            tree_sel: None,
            tree_filter: String::new(),
            tabs: Vec::new(),
            active: 0,
            sidebar_open: true,
            bottom_open: false,
            bottom_tab: BottomTab::Jobs,
            jobs: Vec::new(),
            dialog: None,
            palette: None,
            notice: None,
            now: 0.0,
            quit_requested: false,
            clipboard: None,
            next_query: 1,
        }
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), self.now + 4.0));
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn active_conn(&self) -> Option<usize> {
        self.active_tab().map(Tab::conn)
    }

    pub fn dialect(&self, conn: usize) -> Dialect {
        self.conns.get(conn).map_or(Dialect::MySql, |c| c.kind.dialect())
    }

    pub fn table(&self, obj: &ObjRef) -> Option<&Table> {
        self.conns
            .get(obj.conn)?
            .databases
            .iter()
            .find(|d| d.name == obj.db)?
            .schemas
            .iter()
            .find(|s| s.name == obj.schema)?
            .tables
            .iter()
            .find(|t| t.name == obj.table)
    }

    /// The table the user means: selected in the tree, else the one of the active tab.
    pub fn current_table(&self) -> Option<ObjRef> {
        if let Some(key) = &self.tree_sel
            && let Some(obj) = self.obj_from_key(key)
        {
            return Some(obj);
        }
        match self.active_tab()? {
            Tab::Data(d) => Some(d.obj.clone()),
            Tab::Design(d) => Some(d.obj.clone()),
            Tab::Query(_) => None,
        }
    }

    /// Tree key of a table: `t/<conn>/<db>/<schema>/<table>`.
    pub fn table_key(obj: &ObjRef) -> String {
        format!("t/{}/{}/{}/{}", obj.conn, obj.db, obj.schema, obj.table)
    }

    pub fn obj_from_key(&self, key: &str) -> Option<ObjRef> {
        let rest = key.strip_prefix("t/")?;
        let mut it = rest.splitn(4, '/');
        let conn = it.next()?.parse().ok()?;
        let obj = ObjRef {
            conn,
            db: it.next()?.to_string(),
            schema: it.next()?.to_string(),
            table: it.next()?.to_string(),
        };
        self.table(&obj).map(|_| obj)
    }

    pub fn enabled(&self, id: &str) -> bool {
        let tab = self.active_tab();
        let data = matches!(tab, Some(Tab::Data(_)));
        let query = matches!(tab, Some(Tab::Query(_)));
        let design = matches!(tab, Some(Tab::Design(_)));
        let editable_data = match tab {
            Some(Tab::Data(d)) => self.table(&d.obj).is_some_and(|t| t.columns.iter().any(|c| c.pk)),
            _ => false,
        };
        let pending = match tab {
            Some(Tab::Data(d)) => d.pending() > 0,
            _ => false,
        };
        let running = matches!(tab, Some(Tab::Query(q)) if q.running.is_some());
        let tx = matches!(tab, Some(Tab::Query(q)) if q.open_tx);
        let sel_conn = self.selected_conn();
        match id {
            "conn.edit" => sel_conn.is_some(),
            "conn.connect" => sel_conn.is_some_and(|c| self.conns.get(c).is_some_and(|c| !c.online)),
            "conn.disconnect" => sel_conn.is_some_and(|c| self.conns.get(c).is_some_and(|c| c.online)),
            "query.new" => self.conns.iter().any(|c| c.online),
            "query.run" | "query.runAll" | "query.explain" | "query.complete" => query && !running,
            "query.stop" => running,
            "tx.commit" | "tx.rollback" => tx,
            "data.refresh" | "data.filter" | "data.prevPage" | "data.nextPage" => data,
            "data.addRow" | "data.deleteRow" | "data.setNull" => editable_data,
            "data.apply" | "data.discard" => pending,
            "table.open" | "table.design" | "table.newQuery" | "table.export" | "table.import" | "table.dump"
            | "table.drop" => self.current_table().is_some(),
            "design.addColumn" | "design.removeColumn" => design,
            "design.save" | "design.discard" => matches!(tab, Some(Tab::Design(d)) if d.columns != d.original.columns),
            "tab.close" | "tab.next" => !self.tabs.is_empty(),
            _ => true,
        }
    }

    /// Connection selected in the tree (any node below it counts), else the active tab's.
    pub fn selected_conn(&self) -> Option<usize> {
        self.tree_sel
            .as_deref()
            .and_then(|k| k.split('/').nth(1))
            .and_then(|c| c.parse().ok())
            .or(self.active_conn())
    }

    pub fn run(&mut self, id: &str) {
        match id {
            "conn.new" => self.dialog = Some(Dialog::Connection(Box::new(ConnForm::new(DbKind::MySql)))),
            "conn.edit" => {
                if let Some(i) = self.selected_conn()
                    && let Some(c) = self.conns.get(i)
                {
                    self.dialog = Some(Dialog::Connection(Box::new(ConnForm::from_conn(i, c))));
                }
            }
            "conn.connect" => {
                if let Some(i) = self.selected_conn() {
                    self.connect(i);
                }
            }
            "conn.disconnect" => {
                if let Some(i) = self.selected_conn()
                    && let Some(c) = self.conns.get_mut(i)
                {
                    c.online = false;
                    let name = c.name.clone();
                    self.expanded.retain(|k| !k.starts_with(&format!("c/{i}")));
                    self.notify(trf("Disconnected from {name}", &[("name", &name)]));
                }
            }
            "query.new" => {
                let conn = self
                    .selected_conn()
                    .filter(|c| self.conns.get(*c).is_some_and(|c| c.online))
                    .or_else(|| self.conns.iter().position(|c| c.online));
                if let Some(conn) = conn {
                    let db = self.current_table().map(|o| o.db).unwrap_or_else(|| {
                        self.conns
                            .get(conn)
                            .and_then(|c| c.databases.first())
                            .map(|d| d.name.clone())
                            .unwrap_or_default()
                    });
                    self.open_query(conn, db, String::new());
                }
            }
            "query.run" => self.run_query(false, false),
            "query.runAll" => self.run_query(true, false),
            "query.explain" => self.run_query(false, true),
            "query.stop" => self.stop_query(),
            "query.complete" => self.open_completion(true),
            "tx.commit" | "tx.rollback" => {
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.open_tx = false;
                    let msg = if id == "tx.commit" {
                        tr("Transaction committed (simulated)")
                    } else {
                        tr("Transaction rolled back (simulated)")
                    };
                    q.messages.push((MsgKind::Info, msg.into()));
                }
            }
            "data.refresh" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.rows_dirty = true;
                    self.notify(tr("Reloaded (demo data)"));
                }
            }
            "data.filter" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.filter_open = !d.filter_open;
                }
            }
            "data.prevPage" | "data.nextPage" => {
                let total = self.active_tab().and_then(|t| match t {
                    Tab::Data(d) => self.table(&d.obj).map(|t| t.rows),
                    _ => None,
                });
                if let (Some(Tab::Data(d)), Some(total)) = (self.tabs.get_mut(self.active), total) {
                    let last = total.saturating_sub(1) / d.page_size;
                    d.page = if id == "data.nextPage" {
                        (d.page + 1).min(last)
                    } else {
                        d.page.saturating_sub(1)
                    };
                    d.cursor = None;
                    d.rows_dirty = true;
                }
            }
            "data.addRow" => {
                let cols = self.active_table_columns().len();
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.new_rows.push(vec![None; cols]);
                }
            }
            "data.deleteRow" => {
                // Toggle: a second "delete" on the same row takes it back.
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active)
                    && let Some((row, _)) = d.cursor
                    && !d.deleted.remove(&row)
                {
                    d.deleted.insert(row);
                }
            }
            "data.setNull" => {
                let nullable = self.active_table_columns();
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active)
                    && let Some((row, col)) = d.cursor
                {
                    if nullable.get(col).is_some_and(|c| c.nullable) {
                        d.edits.insert((row, col), None);
                    } else {
                        self.notify(tr("This column does not allow NULL"));
                    }
                }
            }
            "data.apply" => {
                if let Some(sql) = self.pending_sql() {
                    self.dialog = Some(Dialog::ApplyEdits {
                        tab: self.active,
                        sql,
                        confirmed: false,
                    });
                }
            }
            "data.discard" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.edits.clear();
                    d.new_rows.clear();
                    d.deleted.clear();
                    d.editing = None;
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
                        Dialect::MySql => {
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
            "table.export" => {
                if let Some(obj) = self.current_table() {
                    let path = format!("~/Exports/{}.csv", obj.table);
                    self.dialog = Some(Dialog::Export {
                        obj,
                        format: ExportFormat::Csv,
                        path,
                        header: true,
                    });
                }
            }
            "table.import" | "table.dump" => self.notify(tr("Not part of the clickdummy yet (planned for M7)")),
            "table.drop" => {
                if let Some(obj) = self.current_table() {
                    self.dialog = Some(Dialog::Drop {
                        obj,
                        typed: String::new(),
                    });
                }
            }
            "design.addColumn" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    let n = d.columns.len() + 1;
                    d.columns.push(Column {
                        name: format!("new_column_{n}"),
                        ty: "varchar(100)".into(),
                        nullable: true,
                        default: "NULL".into(),
                        pk: false,
                        auto: false,
                        comment: String::new(),
                    });
                    d.selected = Some(d.columns.len() - 1);
                }
            }
            "design.removeColumn" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active)
                    && let Some(i) = d.selected
                    && i < d.columns.len()
                {
                    d.columns.remove(i);
                    d.selected = None;
                }
            }
            "design.save" => {
                if let Some(Tab::Design(d)) = self.tabs.get(self.active) {
                    let sql = crate::design::alter_sql(d, self.dialect(d.obj.conn));
                    self.dialog = Some(Dialog::ApplyDesign {
                        tab: self.active,
                        sql,
                        confirmed: false,
                    });
                }
            }
            "design.discard" => {
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    d.columns = d.original.columns.clone();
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
            "app.quit" => self.quit_requested = true,
            _ => {}
        }
    }

    fn show_bottom(&mut self, tab: BottomTab) {
        self.bottom_open = true;
        self.bottom_tab = tab;
    }

    pub fn connect(&mut self, i: usize) {
        if let Some(c) = self.conns.get_mut(i) {
            if !c.online {
                c.online = true;
                let name = c.name.clone();
                self.notify(trf("Connected to {name} (simulated)", &[("name", &name)]));
            }
            self.expanded.insert(format!("c/{i}"));
        }
    }

    fn active_table_columns(&self) -> Vec<Column> {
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

    pub fn open_design(&mut self, obj: ObjRef) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Design(d) if d.obj == obj))
        {
            self.active = i;
            return;
        }
        let Some(table) = self.table(&obj).cloned() else { return };
        self.tabs.push(Tab::Design(DesignTab {
            obj,
            columns: table.columns.clone(),
            original: table,
            section: DesignSection::Columns,
            selected: None,
        }));
        self.active = self.tabs.len() - 1;
    }

    pub fn open_query(&mut self, conn: usize, db: String, text: String) {
        let title = trf("Query {n}", &[("n", &self.next_query.to_string())]);
        self.next_query += 1;
        let cursor = text.len();
        let mut q = QueryTab::new(conn, db, title, text);
        q.cursor = cursor;
        self.tabs.push(Tab::Query(q));
        self.active = self.tabs.len() - 1;
    }

    pub fn close_tab(&mut self, i: usize) {
        if i < self.tabs.len() {
            if self.tabs.get(i).is_some_and(Tab::dirty) {
                self.notify(tr("Closed a tab with unsaved changes (the real app will ask first)"));
            }
            self.tabs.remove(i);
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len().saturating_sub(1);
            } else if i < self.active {
                self.active -= 1;
            }
        }
    }

    /// UPDATE/INSERT/DELETE statements for the pending grid changes (display form; the real
    /// app sends them parameterised).
    pub fn pending_sql(&self) -> Option<Vec<String>> {
        let Some(Tab::Data(d)) = self.active_tab() else {
            return None;
        };
        let table = self.table(&d.obj)?;
        let dialect = self.dialect(d.obj.conn);
        let q = |s: &str| dbcraft_sql::quote_ident(s, dialect);
        let name = if d.obj.schema.is_empty() {
            q(&table.name)
        } else {
            format!("{}.{}", q(&d.obj.schema), q(&table.name))
        };
        let lit = |v: &Option<String>, col: &Column| match v {
            None => "NULL".to_string(),
            Some(s) if is_numeric_type(&col.ty) && s.parse::<f64>().is_ok() => s.clone(),
            Some(s) => format!("'{}'", s.replace('\'', "''")),
        };
        let pk = table.columns.iter().position(|c| c.pk)?;
        let pk_name = table.columns.get(pk).map(|c| c.name.clone()).unwrap_or_default();
        let mut out = Vec::new();
        let mut rows: BTreeMap<u64, Vec<(usize, &Option<String>)>> = BTreeMap::new();
        for ((r, c), v) in &d.edits {
            rows.entry(*r).or_default().push((*c, v));
        }
        for (r, changes) in rows {
            if d.deleted.contains(&r) {
                continue;
            }
            let sets: Vec<String> = changes
                .iter()
                .filter_map(|(c, v)| {
                    table
                        .columns
                        .get(*c)
                        .map(|col| format!("{} = {}", q(&col.name), lit(v, col)))
                })
                .collect();
            let id = demo::cell(&table.name, &pk_name, r).display();
            out.push(format!(
                "UPDATE {name} SET {} WHERE {} = {id}",
                sets.join(", "),
                q(&pk_name)
            ));
        }
        for row in &d.new_rows {
            let (cols, vals): (Vec<String>, Vec<String>) = table
                .columns
                .iter()
                .zip(row)
                .filter(|(c, v)| !(c.auto && v.is_none()))
                .map(|(c, v)| (q(&c.name), lit(v, c)))
                .unzip();
            out.push(format!(
                "INSERT INTO {name} ({}) VALUES ({})",
                cols.join(", "),
                vals.join(", ")
            ));
        }
        for r in &d.deleted {
            let id = demo::cell(&table.name, &pk_name, *r).display();
            out.push(format!("DELETE FROM {name} WHERE {} = {id}", q(&pk_name)));
        }
        Some(out)
    }

    /// Advance simulated work: running queries and jobs.
    pub fn tick(&mut self, dt: f64) -> bool {
        self.now += dt;
        let mut busy = false;
        for job in &mut self.jobs {
            if job.state == JobState::Running {
                busy = true;
                job.progress = (job.progress + job.speed * dt as f32).min(1.0);
                if job.progress >= 1.0 {
                    job.state = JobState::Done;
                }
            }
        }
        let now = self.now;
        let finished: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| match t {
                Tab::Query(q) if q.running.as_ref().is_some_and(|(start, ..)| now - start > 0.6) => Some(i),
                _ => None,
            })
            .collect();
        for i in finished {
            crate::editor::finish_run(self, i);
        }
        busy || self
            .tabs
            .iter()
            .any(|t| matches!(t, Tab::Query(q) if q.running.is_some()))
    }

    fn run_query(&mut self, all: bool, explain: bool) {
        let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) else {
            return;
        };
        let d = self.conns.get(q.conn).map_or(Dialect::MySql, |c| c.kind.dialect());
        let stmts: Vec<String> = if all {
            dbcraft_sql::split_statements(&q.text, d)
                .into_iter()
                .filter_map(|s| q.text.get(s.range).map(str::to_string))
                .collect()
        } else {
            dbcraft_sql::statement_at(&q.text, d, q.cursor)
                .and_then(|s| q.text.get(s.range).map(str::to_string))
                .into_iter()
                .collect()
        };
        if stmts.is_empty() {
            q.messages = vec![(MsgKind::Info, tr("Nothing to run").into())];
            q.results.clear();
            q.result_tab = 0;
            return;
        }
        q.completion = None;
        q.running = Some((self.now, stmts, explain));
    }

    fn stop_query(&mut self) {
        if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active)
            && q.running.take().is_some()
        {
            q.results.clear();
            q.result_tab = 0;
            q.messages = vec![(MsgKind::Error, tr("Query cancelled (simulated)").into())];
        }
    }

    fn open_completion(&mut self, forced: bool) {
        let names = self.completion_names();
        if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
            crate::editor::update_completion(q, &names, forced);
        }
    }

    /// Table and column names of the query tab's database (for completion).
    pub fn completion_names(&self) -> Vec<(String, &'static str)> {
        let Some(Tab::Query(q)) = self.active_tab() else {
            return Vec::new();
        };
        let Some(c) = self.conns.get(q.conn) else {
            return Vec::new();
        };
        let d = c.kind.dialect();
        let mut out: Vec<(String, &'static str)> = Vec::new();
        for db in c.databases.iter().filter(|db| db.name == q.db) {
            for s in &db.schemas {
                for t in &s.tables {
                    out.push((t.name.clone(), "table"));
                    for col in &t.columns {
                        if !out.iter().any(|(n, _)| n == &col.name) {
                            out.push((col.name.clone(), "column"));
                        }
                    }
                }
                for v in &s.views {
                    out.push((v.clone(), "view"));
                }
            }
        }
        out.extend(dbcraft_sql::keywords(d).map(|k| (k.to_string(), "keyword")));
        out
    }

    /// Set up a named demo state (screenshots, tests, `--scene`).
    pub fn apply_scene(&mut self, scene: &str) {
        let staging_orders = ObjRef {
            conn: 1,
            db: "shop".into(),
            schema: String::new(),
            table: "orders".into(),
        };
        let live = |table: &str| ObjRef {
            conn: 0,
            db: "shop".into(),
            schema: String::new(),
            table: table.into(),
        };
        let erp = |table: &str| ObjRef {
            conn: 2,
            db: "ErpShop".into(),
            schema: "dbo".into(),
            table: table.into(),
        };
        for k in ["c/1", "c/1/shop", "c/1/shop//tables", "c/0", "c/2"] {
            self.expanded.insert(k.into());
        }
        if scene == "empty" {
            self.expanded.clear();
            return;
        }
        // Common base: a few tabs open, orders of the staging shop selected.
        self.open_design(ObjRef {
            table: "customers".into(),
            ..staging_orders.clone()
        });
        self.open_query(
            1,
            "shop".into(),
            "SELECT status, COUNT(*) AS orders, SUM(total) AS revenue\nFROM orders\nGROUP BY status;".into(),
        );
        self.open_data(staging_orders.clone());
        self.tree_sel = Some(Self::table_key(&staging_orders));
        if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
            d.cursor = Some((3, 2));
        }
        match scene {
            "main" => {}
            "edits" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.edits.insert((1, 2), Some("shipped".into()));
                    d.edits.insert((1, 6), Some("2026-12-15 09:30:00".into()));
                    d.edits.insert((4, 7), Some("Bitte nicht vor 10 Uhr liefern".into()));
                    d.deleted.insert(6);
                    d.new_rows.push(vec![
                        None,
                        Some("42".into()),
                        Some("new".into()),
                        Some("19.90".into()),
                        Some("EUR".into()),
                        Some("2026-12-15 10:00:00".into()),
                        None,
                        None,
                    ]);
                    d.cursor = Some((4, 7));
                }
                self.run("data.apply");
            }
            "filter" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.filter_open = true;
                    d.filter = "status = 'cancelled'".into();
                }
                crate::grid::apply_filter(self);
            }
            "query" => {
                self.open_query(
                    1,
                    "shop".into(),
                    "-- Umsatz je Status, nur bezahlte und versendete Bestellungen\nSELECT status, COUNT(*) AS orders, SUM(total) AS revenue\nFROM orders\nWHERE status IN ('paid', 'shipped')\nGROUP BY status;\n\nSELECT o.id, o.total, c.email\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nWHERE o.created_at >= '2026-12-01'\nORDER BY o.total DESC\nLIMIT 50;".into(),
                );
                self.run("query.runAll");
                self.finish_now();
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.cursor = q.text.find("o.total DESC").unwrap_or(0);
                    q.result_tab = 1;
                }
            }
            "complete" => {
                self.open_query(1, "shop".into(), "SELECT id, total, cu\nFROM orders".into());
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.cursor = "SELECT id, total, cu".len();
                }
                self.open_completion(true);
            }
            "mssql" => {
                self.expanded.extend([
                    "c/2/ErpShop".to_string(),
                    "c/2/ErpShop/dbo".into(),
                    "c/2/ErpShop/dbo/tables".into(),
                ]);
                self.open_query(
                    2,
                    "ErpShop".into(),
                    "SET NOCOUNT ON;\nGO\n\n-- Neueste Bestellungen mit Kunde\nSELECT TOP 100 o.[id], o.[total], o.[currency], c.[email]\nFROM [dbo].[orders] AS o\nJOIN [dbo].[customers] AS c ON c.[id] = o.[customer_id]\nWHERE o.[status] = N'paid'\nORDER BY o.[created_at] DESC;".into(),
                );
                self.run("query.runAll");
                self.finish_now();
                self.tree_sel = Some(Self::table_key(&erp("orders")));
            }
            "explain" => {
                self.open_query(0, "shop".into(), "SELECT * FROM orders WHERE customer_id = 42;".into());
                self.run("query.explain");
                self.finish_now();
            }
            "design" => {
                self.open_design(staging_orders.clone());
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    if let Some(c) = d.columns.get_mut(7) {
                        c.ty = "varchar(500)".into();
                        c.comment = "Customer note shown on the packing slip".into();
                    }
                    d.columns.push(Column {
                        name: "tracking_code".into(),
                        ty: "varchar(64)".into(),
                        nullable: true,
                        default: "NULL".into(),
                        pk: false,
                        auto: false,
                        comment: String::new(),
                    });
                    d.selected = Some(8);
                }
            }
            "ddl" => {
                self.open_design(erp("orders"));
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    d.section = DesignSection::Ddl;
                }
            }
            "connect" => {
                let mut f = ConnForm::new(DbKind::MsSql);
                f.name = "ERP Test".into();
                f.host = "sql02.corp.example".into();
                f.user = "erp_dev".into();
                f.password = "secret".into();
                f.database = "ErpShop".into();
                f.folder = "Firma".into();
                f.mark = Mark::Green;
                self.dialog = Some(Dialog::Connection(Box::new(f)));
            }
            "ssh" | "agents" => {
                if let Some(c) = self.conns.first() {
                    let mut f = ConnForm::from_conn(0, c);
                    f.section = if scene == "ssh" {
                        ConnSection::Ssh
                    } else {
                        ConnSection::Agents
                    };
                    self.dialog = Some(Dialog::Connection(Box::new(f)));
                }
            }
            "drop" => {
                self.open_data(live("orders"));
                self.tree_sel = Some(Self::table_key(&live("orders")));
                self.expanded
                    .extend(["c/0/shop".to_string(), "c/0/shop//tables".into()]);
                self.dialog = Some(Dialog::Drop {
                    obj: live("orders"),
                    typed: "ord".into(),
                });
            }
            "live" => {
                self.expanded
                    .extend(["c/0/shop".to_string(), "c/0/shop//tables".into()]);
                self.open_data(live("customers"));
                self.tree_sel = Some(Self::table_key(&live("customers")));
            }
            "readonly" => {
                self.open_data(ObjRef {
                    table: "audit_log".into(),
                    ..staging_orders.clone()
                });
            }
            "palette" => {
                self.palette = Some(Palette {
                    query: "ord".into(),
                    selected: 0,
                });
            }
            "export" => {
                self.run("table.export");
            }
            "jobs" => {
                self.seed_jobs();
                self.show_bottom(BottomTab::Jobs);
            }
            "history" => self.show_bottom(BottomTab::History),
            "log" => self.show_bottom(BottomTab::Log),
            _ => {}
        }
    }

    fn finish_now(&mut self) {
        let i = self.active;
        crate::editor::finish_run(self, i);
    }

    fn seed_jobs(&mut self) {
        self.jobs = vec![
            Job {
                label: trf("Export {table} to CSV", &[("table", "shop.orders")]),
                detail: "~/Exports/orders.csv".into(),
                progress: 0.62,
                speed: 0.0,
                state: JobState::Running,
            },
            Job {
                label: trf("SQL dump of {db}", &[("db", "shop")]),
                detail: "~/Backups/shop-2026-12-15.sql".into(),
                progress: 1.0,
                speed: 0.0,
                state: JobState::Done,
            },
            Job {
                label: trf(
                    "Import {file} into {table}",
                    &[("file", "kunden.csv"), ("table", "customers")],
                ),
                detail: tr("Row 214: duplicate entry for uq_customers_email. Rolled back.").into(),
                progress: 0.31,
                speed: 0.0,
                state: JobState::Failed,
            },
        ];
    }
}

pub fn is_numeric_type(ty: &str) -> bool {
    let t = ty.to_ascii_lowercase();
    ["int", "decimal", "numeric", "float", "double", "real", "bit", "money"]
        .iter()
        .any(|k| {
            t.starts_with(k)
                || t.starts_with(&format!("tiny{k}"))
                || t.starts_with(&format!("small{k}"))
                || t.starts_with(&format!("big{k}"))
        })
}
