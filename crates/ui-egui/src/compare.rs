//! Structure comparison of two databases of one type: choose source and target, look at the
//! differences, pick what to take over, apply the script to the target.
//!
//! The comparison and the script come from `dbcraft_sql::compare`; reading and running go
//! through engine commands. Right before applying, the target is read again: if it changed
//! since the comparison, nothing runs.

use std::sync::Arc;

use dbcraft_core::ConnId;
use dbcraft_core::{Diagram, TableInfo};
use dbcraft_engine::{Reply, ReqState, problem_text};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::Dialect;
use dbcraft_sql::compare::{Part, Risk, Status, TableDiff, compare, script};
use egui::{
    Align, Checkbox, ComboBox, CornerRadius, Id, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit,
    Ui, UiBuilder, WidgetInfo, pos2, vec2,
};
use serde_json::json;

use crate::app::{App, Dialog, Tab};
use crate::dialogs::{Outcome, header};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::updates::footer;
use crate::view::group_digits;
use crate::widgets;

const FOOTER_H: f32 = 46.0;
const LIST_W: f32 = 290.0;

/// One database of the pair.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Side {
    pub conn: Option<ConnId>,
    pub db: String,
}

impl Side {
    fn chosen(&self) -> Option<(ConnId, &str)> {
        self.conn.filter(|_| !self.db.is_empty()).map(|c| (c, self.db.as_str()))
    }
}

/// Why the two databases are being read.
pub enum Why {
    Show,
    /// Read the target once more, then run these statements if it did not change.
    Apply(Vec<String>),
}

pub struct Loading {
    pub source_req: Option<u64>,
    pub target_req: Option<u64>,
    pub source: Option<Arc<Diagram>>,
    pub target: Option<Arc<Diagram>>,
    pub why: Why,
}

pub struct Comparison {
    pub source: Vec<TableInfo>,
    pub target: Vec<TableInfo>,
    pub tables: Vec<TableDiff>,
    pub dialect: Dialect,
}

impl Comparison {
    pub fn new(source: Vec<TableInfo>, target: Vec<TableInfo>, dialect: Dialect) -> Self {
        let tables = compare(&source, &target, dialect);
        Self {
            source,
            target,
            tables,
            dialect,
        }
    }
}

/// What happened when the script ran.
pub struct Report {
    pub done: usize,
    pub total: usize,
    pub failed: Option<(String, String)>,
    /// No answer says how far the script got.
    pub unknown: bool,
    /// SQL Server: the error undid the whole script.
    pub rolled_back: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Differences,
    New,
    Changed,
    Extra,
    All,
}

impl Filter {
    fn shows(self, s: Status) -> bool {
        match self {
            Self::Differences => s != Status::Same,
            Self::New => s == Status::New,
            Self::Changed => s == Status::Changed,
            Self::Extra => s == Status::Extra,
            Self::All => true,
        }
    }
}

pub struct CompareTab {
    pub source: Side,
    pub target: Side,
    pub loading: Option<Loading>,
    pub result: Option<Comparison>,
    pub apply_req: Option<(u64, Vec<String>)>,
    pub report: Option<Report>,
    pub error: Option<String>,
    pub filter: Filter,
    pub selected: usize,
    pub show_unchanged: bool,
}

impl Default for CompareTab {
    fn default() -> Self {
        Self {
            source: Side::default(),
            target: Side::default(),
            loading: None,
            result: None,
            apply_req: None,
            report: None,
            error: None,
            filter: Filter::Differences,
            selected: 0,
            show_unchanged: false,
        }
    }
}

impl CompareTab {
    pub fn busy(&self) -> bool {
        self.loading.is_some() || self.apply_req.is_some()
    }

    /// Take a comparison and select the first difference.
    pub fn show(&mut self, result: Comparison) {
        self.selected = result
            .tables
            .iter()
            .position(|t| t.status() != Status::Same)
            .unwrap_or(0);
        self.filter = Filter::Differences;
        self.result = Some(result);
    }

    /// A result belongs to the pair it was read for.
    fn forget(&mut self) {
        self.result = None;
        self.loading = None;
        self.report = None;
        self.error = None;
    }

    fn swap(&mut self) {
        std::mem::swap(&mut self.source, &mut self.target);
        let old = self.result.take();
        self.forget();
        if let Some(c) = old {
            self.show(Comparison::new(c.target, c.source, c.dialect));
        }
    }

    fn tables(&self) -> &[TableDiff] {
        self.result.as_ref().map_or(&[], |c| &c.tables)
    }

    fn count(&self, filter: Filter) -> usize {
        self.tables().iter().filter(|t| filter.shows(t.status())).count()
    }

    /// (changes, tables touched, changes that can lose data, tables the server cannot change)
    fn totals(&self) -> (usize, usize, usize, usize) {
        let Some(c) = &self.result else {
            return (0, 0, 0, 0);
        };
        c.tables.iter().fold((0, 0, 0, 0), |(n, tables, losses, blocked), t| {
            let s = t.selected();
            // A new or dropped table counts as one change.
            let changes = if t.whole() { s.min(1) } else { s };
            (
                n + changes,
                tables + usize::from(s > 0),
                losses + t.data_losses(),
                blocked + usize::from(!t.problems(c.dialect).is_empty()),
            )
        })
    }

    fn script(&self) -> Vec<String> {
        self.result
            .as_ref()
            .map(|c| script(&c.tables, &self.target.db, c.dialect))
            .unwrap_or_default()
    }

    fn owns(&self, req: u64) -> bool {
        self.apply_req.as_ref().is_some_and(|(r, _)| *r == req)
            || self
                .loading
                .as_ref()
                .is_some_and(|l| l.source_req == Some(req) || l.target_req == Some(req))
    }
}

/// The parts of a table that matter for "did it change since we looked": not the row estimate.
fn structure(tables: &[TableInfo]) -> Vec<TableInfo> {
    let mut out: Vec<TableInfo> = tables
        .iter()
        .map(|t| TableInfo {
            rows_estimate: 0,
            ..t.clone()
        })
        .collect();
    out.sort_by(|a, b| (&a.path.schema, &a.path.table).cmp(&(&b.path.schema, &b.path.table)));
    out
}

impl App {
    fn read_side(&mut self, side: &Side) -> Option<u64> {
        let (conn, db) = side.chosen()?;
        self.exec("schema.diagram", json!({"conn": conn, "db": db, "complete": true}))?
            .get("request")
            .and_then(serde_json::Value::as_u64)
    }

    /// Read both databases of the tab at `index`.
    pub(crate) fn start_compare(&mut self, index: usize) {
        let Some(Tab::Compare(c)) = self.tabs.get(index) else {
            return;
        };
        let (source, target) = (c.source.clone(), c.target.clone());
        let source_req = self.read_side(&source);
        let target_req = self.read_side(&target);
        if let Some(Tab::Compare(c)) = self.tabs.get_mut(index) {
            c.error = None;
            c.result = None;
            c.loading = (source_req.is_some() && target_req.is_some()).then_some(Loading {
                source_req,
                target_req,
                source: None,
                target: None,
                why: Why::Show,
            });
        }
    }

    /// Confirmed by the user: look at the target again, then run the script.
    pub(crate) fn apply_compare(&mut self) {
        let index = self.active;
        let Some(Tab::Compare(c)) = self.tabs.get(index) else {
            return;
        };
        if c.busy() {
            return;
        }
        let (target, sql) = (c.target.clone(), c.script());
        if sql.is_empty() {
            return;
        }
        let target_req = self.read_side(&target);
        if let Some(Tab::Compare(c)) = self.tabs.get_mut(index) {
            c.report = None;
            c.error = None;
            c.loading = target_req.is_some().then_some(Loading {
                source_req: None,
                target_req,
                source: None,
                target: None,
                why: Why::Apply(sql),
            });
        }
    }

    /// An answer of the engine; true when it belonged to a comparison.
    pub(crate) fn compare_answer(&mut self, req: u64, state: &ReqState) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| matches!(t, Tab::Compare(c) if c.owns(req)))
        else {
            return false;
        };
        let Some(Tab::Compare(c)) = self.tabs.get_mut(index) else {
            return false;
        };
        if let Some((_, sql)) = c.apply_req.take_if(|(r, _)| *r == req) {
            let total = sql.len();
            let transaction = c.result.as_ref().is_some_and(|r| r.dialect == Dialect::MsSql);
            let report = match state {
                ReqState::Done(Reply::Statements(list)) => {
                    let failed = list
                        .iter()
                        .find_map(|s| s.outcome.as_ref().err().map(|e| (s.sql.clone(), e.message.clone())));
                    let rolled_back = transaction && failed.is_some();
                    Report {
                        done: if rolled_back {
                            0
                        } else {
                            list.iter().filter(|s| s.outcome.is_ok()).count()
                        },
                        total,
                        failed,
                        unknown: false,
                        rolled_back,
                    }
                }
                state => {
                    let error = match state {
                        ReqState::Failed(e) => e.clone(),
                        _ => tr("Unexpected answer").into(),
                    };
                    Report {
                        done: 0,
                        total,
                        failed: Some((String::new(), error)),
                        unknown: true,
                        rolled_back: false,
                    }
                }
            };
            c.report = Some(report);
            // Show what is left, whatever happened.
            self.start_compare(index);
            return true;
        }
        let data = match state {
            ReqState::Done(Reply::Diagram(d)) => Ok(d.clone()),
            ReqState::Failed(e) => Err(e.clone()),
            _ => Err(tr("Unexpected answer").to_string()),
        };
        let data = data.and_then(|d| {
            if d.omitted == 0 {
                Ok(d)
            } else {
                Err(tr("Too many tables to compare (more than 2000)").to_string())
            }
        });
        let data = match data {
            Ok(d) => d,
            Err(e) => {
                c.loading = None;
                c.error = Some(e);
                return true;
            }
        };
        let Some(loading) = &mut c.loading else {
            return true;
        };
        if loading.source_req == Some(req) {
            loading.source = Some(data);
        } else {
            loading.target = Some(data);
        }
        let waiting = loading.source_req.is_some() && loading.source.is_none();
        if waiting || loading.target.is_none() {
            return true;
        }
        let Some(loading) = c.loading.take() else { return true };
        let conn = c.target.conn.unwrap_or_default();
        let target = loading.target.map(|d| d.tables.clone()).unwrap_or_default();
        let dialect = self.dialect(conn);
        let Some(Tab::Compare(c)) = self.tabs.get_mut(index) else {
            return true;
        };
        match loading.why {
            Why::Show => {
                let source = loading.source.map(|d| d.tables.clone()).unwrap_or_default();
                c.show(Comparison::new(source, target, dialect));
            }
            Why::Apply(sql) => {
                let Some(old) = c.result.take() else { return true };
                if structure(&old.target) != structure(&target) {
                    c.error = Some(
                        tr("The target changed since the comparison. Nothing was run: check the differences again.")
                            .into(),
                    );
                    c.show(Comparison::new(old.source, target, dialect));
                    return true;
                }
                c.result = Some(old);
                let (db, conn) = (c.target.db.clone(), c.target.conn);
                let started = self
                    .exec(
                        "schema.apply",
                        json!({"conn": conn, "db": db, "statements": sql, "confirmed": true}),
                    )
                    .and_then(|r| r.get("request").and_then(serde_json::Value::as_u64));
                if let Some(Tab::Compare(c)) = self.tabs.get_mut(index) {
                    c.apply_req = started.map(|r| (r, sql));
                }
            }
        }
        true
    }
}

fn part_label(p: Part) -> &'static str {
    match p {
        Part::Column => tr("Column"),
        Part::PrimaryKey => tr("Primary key"),
        Part::Index => tr("Index"),
        Part::ForeignKey => tr("Foreign key"),
        Part::Check => tr("Check"),
        Part::Comment => tr("Comment"),
    }
}

fn status_text(t: &TableDiff, tokens: &Tokens) -> (String, egui::Color32) {
    match t.status() {
        Status::New => (tr("new").into(), tokens.success),
        Status::Changed => {
            let n = t.differences();
            let text = if n == 1 {
                tr("1 difference").into()
            } else {
                trf("{n} differences", &[("n", &n.to_string())])
            };
            (text, tokens.warning)
        }
        Status::Extra => (tr("only in target").into(), tokens.danger),
        Status::Same => (tr("identical").into(), tokens.text_muted),
    }
}

/// A connection that can be compared (SQLite needs a table rebuild and is not covered yet).
pub(crate) struct Choice {
    conn: ConnId,
    name: String,
    production: bool,
    dialect: Dialect,
    open: bool,
    databases: Vec<String>,
}

pub(crate) fn choices(app: &App) -> Vec<Choice> {
    app.s
        .conns
        .iter()
        .filter(|c| app.dialect(c.id) != Dialect::Sqlite)
        .map(|c| Choice {
            conn: c.id,
            name: c.name.clone(),
            production: c.production,
            dialect: app.dialect(c.id),
            open: app.s.is_open(c.id),
            databases: app.s.cache.databases.get(&c.id).cloned().unwrap_or_default(),
        })
        .collect()
}

pub(crate) fn side_name(list: &[Choice], side: &Side) -> String {
    let name = list
        .iter()
        .find(|c| Some(c.conn) == side.conn)
        .map_or("", |c| c.name.as_str());
    format!("{name} · {}", side.db)
}

pub(crate) fn production(list: &[Choice], side: &Side) -> bool {
    list.iter().any(|c| Some(c.conn) == side.conn && c.production)
}

/// Connection and database of one side. Returns (changed, connection to open).
pub(crate) fn side_picker(
    ui: &mut Ui,
    t: &Tokens,
    label: &str,
    id: &str,
    list: &[Choice],
    side: &mut Side,
    other: &Side,
) -> (bool, Option<ConnId>) {
    let (mut changed, mut connect) = (false, None);
    // The other side fixes the type of server.
    let wanted = list.iter().find(|c| Some(c.conn) == other.conn).map(|c| c.dialect);
    let current = list.iter().find(|c| Some(c.conn) == side.conn);
    ui.vertical(|ui| {
        let l = ui.label(widgets::muted(t, label).size(11.5)).id;
        ui.horizontal(|ui| {
            let name = current.map_or_else(|| tr("Connection …").to_string(), |c| c.name.clone());
            ComboBox::from_id_salt((id, "conn"))
                .width(130.0)
                .selected_text(name)
                .truncate()
                .show_ui(ui, |ui| {
                    for c in list.iter().filter(|c| wanted.is_none_or(|w| w == c.dialect)) {
                        if ui.selectable_label(side.conn == Some(c.conn), &c.name).clicked() {
                            side.conn = Some(c.conn);
                            side.db.clear();
                            changed = true;
                            if !c.open {
                                connect = Some(c.conn);
                            }
                        }
                    }
                })
                .response
                .labelled_by(l);
            let db = if side.db.is_empty() {
                tr("Database …").to_string()
            } else {
                side.db.clone()
            };
            ui.add_enabled_ui(current.is_some(), |ui| {
                ComboBox::from_id_salt((id, "db"))
                    .width(130.0)
                    .selected_text(db)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for db in current.map(|c| c.databases.as_slice()).unwrap_or_default() {
                            // Never the same database on both sides.
                            if other.conn == side.conn && other.db == *db {
                                continue;
                            }
                            if ui.selectable_label(side.db == *db, db).clicked() {
                                side.db = db.clone();
                                changed = true;
                            }
                        }
                    })
                    .response
                    .labelled_by(l);
            });
            if production(list, side) {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            }
        });
    });
    (changed, connect)
}

/// The two pickers and the buttons. Returns (compare now, connection to open).
fn chooser(ui: &mut Ui, t: &Tokens, c: &mut CompareTab, list: &[Choice]) -> (bool, Option<ConnId>) {
    let (mut go, mut connect) = (false, None);
    let busy = c.busy();
    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        ui.add_enabled_ui(!busy, |ui| {
            let other = c.target.clone();
            let label = tr("Source: this is how it should be");
            let (mut changed, open) = side_picker(ui, t, label, "compare_source", list, &mut c.source, &other);
            connect = connect.or(open);
            ui.vertical(|ui| {
                ui.add_space(16.0);
                if widgets::secondary(ui, t, tr("Swap"))
                    .on_hover_text(tr("Swap source and target"))
                    .clicked()
                {
                    c.swap();
                }
            });
            let other = c.source.clone();
            let label = tr("Target: this will be changed");
            let (changed_target, open) = side_picker(ui, t, label, "compare_target", list, &mut c.target, &other);
            connect = connect.or(open);
            changed |= changed_target;
            if changed {
                c.forget();
            }
            ui.vertical(|ui| {
                ui.add_space(16.0);
                let label = if c.result.is_some() {
                    tr("Compare again")
                } else {
                    tr("Compare")
                };
                let ready = c.source.chosen().is_some() && c.target.chosen().is_some();
                ui.add_enabled_ui(ready, |ui| {
                    if widgets::primary(ui, t, label).clicked() {
                        c.report = None;
                        go = true;
                    }
                });
            });
        });
    });
    (go, connect)
}

fn start_page(ui: &mut Ui, t: &Tokens) {
    ui.add_space(ui.available_height() * 0.22);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(tr("Bring one database up to the structure of another"))
                .size(17.0)
                .strong(),
        );
        ui.add_space(14.0);
        for step in [
            tr("1. Choose source and target above, then press Compare."),
            tr("2. Tick the differences you want to take over."),
            tr("3. Check the SQL, then apply it to the target."),
        ] {
            ui.label(step);
            ui.add_space(4.0);
        }
        ui.add_space(10.0);
        ui.label(widgets::muted(
            t,
            tr("Only databases of the same type can be compared. Nothing is changed before you confirm."),
        ));
    });
}

fn table_list(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let filter = c.filter;
    let mut selected = c.selected;
    let Some(result) = &mut c.result else { return };
    ScrollArea::vertical().id_salt("compare_list").show(ui, |ui| {
        for (i, table) in result.tables.iter_mut().enumerate() {
            if !filter.shows(table.status()) {
                continue;
            }
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            let title = table.title();
            let name = title.as_str();
            resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, name));
            if resp.clicked() {
                selected = i;
            }
            if selected == i {
                ui.painter().rect_filled(row, t.r_small(), t.row_selected);
            } else if resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(row, t.r_small(), t.row_hover);
            }
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(row.shrink2(vec2(8.0, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    let differences = table.differences();
                    let picked = table.selected();
                    let mut on = picked > 0 && picked == differences;
                    let r = ui.add_enabled(
                        differences > 0,
                        Checkbox::new(&mut on, "").indeterminate(picked > 0 && picked < differences),
                    );
                    r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, true, on, name));
                    if r.changed() {
                        table.toggle();
                        selected = i;
                    }
                    icons::show(ui, Icon::Table, 14.0, t.object);
                    ui.add(egui::Label::new(name).selectable(false).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (text, color) = status_text(table, t);
                        ui.add(egui::Label::new(RichText::new(text).size(11.5).color(color)).selectable(false));
                    });
                },
            );
        }
    });
    c.selected = selected;
}

fn detail(ui: &mut Ui, t: &Tokens, c: &mut CompareTab, target: &str) {
    let filter = c.filter;
    let selected = c.selected;
    let show_unchanged = &mut c.show_unchanged;
    let Some(result) = &mut c.result else { return };
    let dialect = result.dialect;
    let Some(table) = result.tables.get_mut(selected).filter(|x| filter.shows(x.status())) else {
        ui.add_space(20.0);
        let text = if filter == Filter::Differences {
            tr("No differences: both databases have the same table structure.")
        } else {
            tr("Choose a table on the left.")
        };
        ui.label(widgets::muted(t, text));
        return;
    };
    ScrollArea::vertical().id_salt("compare_detail").show(ui, |ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(table.title()).size(16.0).strong());
        let rows = group_digits(table.target.as_ref().map_or(0, |x| x.rows_estimate));
        let explain = match table.status() {
            Status::New => trf(
                "Only in the source. It will be created in {target}.",
                &[("target", target)],
            ),
            Status::Changed => trf(
                "Differs. {target} has about {rows} rows in this table.",
                &[("target", target), ("rows", &rows)],
            ),
            Status::Extra => trf(
                "Only in {target}, with about {rows} rows. Tick it only if the table should be deleted.",
                &[("target", target), ("rows", &rows)],
            ),
            Status::Same => tr("The same on both sides.").into(),
        };
        ui.label(widgets::muted(t, explain));
        for problem in table.problems(dialect) {
            ui.horizontal_wrapped(|ui| {
                icons::show(ui, Icon::Warning, 13.0, t.danger);
                ui.label(RichText::new(problem_text(&problem)).color(t.danger));
            });
        }
        ui.add_space(8.0);

        let unchanged = table.elements.len() - table.differences();
        if unchanged > 0 && table.status() == Status::Changed {
            let label = trf("Show unchanged ({n})", &[("n", &unchanged.to_string())]);
            ui.checkbox(show_unchanged, label);
            ui.add_space(6.0);
        }
        element_grid(ui, t, table, *show_unchanged);
        ui.add_space(14.0);
        widgets::section_label(ui, t, tr("SQL for this table"));
        let db = table.target.as_ref().map_or_else(String::new, |x| x.path.db.clone());
        let sql = script(std::slice::from_ref(table), &db, dialect);
        if sql.is_empty() {
            ui.label(widgets::muted(t, tr("Nothing selected: this table stays as it is.")));
        } else {
            let text: String = sql.iter().map(|s| format!("{s};\n")).collect();
            sql_view(ui, t, text.trim_end(), dialect);
        }
    });
}

/// One row per column, index or key: what the target has today beside what the source says.
fn element_grid(ui: &mut Ui, t: &Tokens, table: &mut TableDiff, show_unchanged: bool) {
    const TAKE: f32 = 96.0;
    const WHAT: f32 = 150.0;
    const GAP: f32 = 14.0;
    // Fixed widths: a grid sizing itself squeezes the definitions into narrow columns.
    let side = ((ui.available_width() - TAKE - WHAT - 3.0 * GAP - 8.0) / 2.0).max(150.0);
    let whole = table.whole();
    let cell = |ui: &mut Ui, width: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.vertical(|ui| {
            ui.set_width(width);
            add(ui);
        });
    };
    egui::Grid::new("compare_elements")
        .num_columns(4)
        .striped(true)
        .spacing(vec2(GAP, 8.0))
        .show(ui, |ui| {
            for (width, head) in [
                (TAKE, tr("Take over")),
                (WHAT, tr("What")),
                (side, tr("Target today")),
                (side, tr("Source")),
            ] {
                cell(ui, width, &mut |ui| {
                    ui.label(widgets::muted(t, head).size(11.5));
                });
            }
            ui.end_row();
            for e in &mut table.elements {
                let differs = e.differs;
                if !differs && !show_unchanged {
                    continue;
                }
                cell(ui, TAKE, &mut |ui| {
                    if !differs {
                        ui.label(widgets::muted(t, "="));
                        return;
                    }
                    let (mark, color) = match (&e.source, &e.target) {
                        (Some(_), None) => (tr("+ add"), t.success),
                        (None, _) => (tr("− remove"), t.danger),
                        _ => (tr("~ change"), t.warning),
                    };
                    ui.horizontal(|ui| {
                        let name = e.name.as_str();
                        let r = ui.add_enabled(!whole, Checkbox::new(&mut e.on, ""));
                        let on = e.on;
                        r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, !whole, on, name));
                        ui.label(RichText::new(mark).color(color).size(12.0));
                    });
                });
                cell(ui, WHAT, &mut |ui| {
                    ui.add(egui::Label::new(RichText::new(&e.name).monospace()).wrap());
                    ui.label(widgets::muted(t, part_label(e.part)).size(11.0));
                });
                cell(ui, side, &mut |ui| {
                    let today = e.target.as_deref().unwrap_or("—");
                    ui.add(egui::Label::new(widgets::muted(t, today).monospace()).wrap());
                });
                cell(ui, side, &mut |ui| {
                    let text = RichText::new(e.source.as_deref().unwrap_or("—")).monospace();
                    let text = if differs && e.on {
                        text.strong()
                    } else {
                        text.color(t.text_muted)
                    };
                    ui.add(egui::Label::new(text).wrap());
                    if let Some(risk) = e.risk {
                        let text = match risk {
                            Risk::DataLoss => tr("Data can be lost"),
                            Risk::MayFail => tr("Fails if the rows do not fit"),
                        };
                        ui.horizontal(|ui| {
                            icons::show(ui, Icon::Warning, 12.0, t.warning);
                            ui.label(RichText::new(text).color(t.warning).size(11.5));
                        });
                    }
                });
                ui.end_row();
            }
        });
}

fn filters(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let options: Vec<(Filter, String)> = [
        (Filter::Differences, tr("Differences")),
        (Filter::New, tr("New")),
        (Filter::Changed, tr("Changed")),
        (Filter::Extra, tr("Only in target")),
        (Filter::All, tr("All tables")),
    ]
    .into_iter()
    .map(|(f, label)| (f, format!("{label} ({})", c.count(f))))
    .collect();
    let options: Vec<(Filter, &str)> = options.iter().map(|(f, l)| (*f, l.as_str())).collect();
    if widgets::segmented(ui, t, &mut c.filter, &options) {
        // Keep the detail in step with the list.
        let filter = c.filter;
        if let Some(i) = c.tables().iter().position(|x| filter.shows(x.status())) {
            c.selected = i;
        }
    }
}

fn report_line(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let mut dismiss = false;
    if let Some(error) = &c.error {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            icons::show(ui, Icon::Warning, 13.0, t.danger);
            ui.label(RichText::new(error).color(t.danger));
        });
    }
    let Some(r) = &c.report else { return };
    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        let count = [("done", r.done.to_string()), ("total", r.total.to_string())];
        let count: Vec<(&str, &str)> = count.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match &r.failed {
            None => {
                icons::show(ui, Icon::Check, 13.0, t.success);
                ui.label(trf("Applied: {done} of {total} statements", &count));
            }
            Some((_, error)) => {
                icons::show(ui, Icon::Warning, 13.0, t.danger);
                let head = if r.unknown {
                    tr("It is not known how far the script got. Check the differences.").to_string()
                } else if r.rolled_back {
                    tr("Stopped by an error. Everything was rolled back: nothing changed.").to_string()
                } else {
                    trf("Stopped after {done} of {total} statements", &count)
                };
                ui.label(RichText::new(head).color(t.danger));
                ui.label(RichText::new(error).color(t.danger));
            }
        }
        dismiss = ui.button(tr("OK")).clicked();
    });
    if let Some((sql, _)) = r.failed.as_ref().filter(|(s, _)| !s.is_empty()) {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.add(egui::Label::new(widgets::muted(t, sql.as_str()).monospace()).truncate());
        });
    }
    if dismiss {
        c.report = None;
    }
}

pub(crate) fn compare_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let list = choices(app);
    let Some(Tab::Compare(c)) = app.tabs.get_mut(i) else {
        return;
    };
    // Database lists of the chosen connections, as soon as they are open.
    let conns: Vec<ConnId> = [c.source.conn, c.target.conn].into_iter().flatten().collect();
    for conn in conns {
        app.ensure_databases(conn);
    }
    let Some(Tab::Compare(c)) = app.tabs.get_mut(i) else {
        return;
    };
    let mut open = None;
    ui.add_space(8.0);
    let (go, connect) = chooser(ui, t, c, &list);
    ui.add_space(6.0);
    report_line(ui, t, c);
    if let Some(Loading { why, .. }) = &c.loading {
        let text = match why {
            Why::Show => tr("Reading both databases …"),
            Why::Apply(_) => tr("Checking the target before applying …"),
        };
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.spinner();
            ui.label(text);
        });
    } else if c.apply_req.is_some() {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.spinner();
            ui.label(tr("Applying the changes …"));
        });
    } else if c.result.is_none() {
        if c.error.is_none() {
            start_page(ui, t);
        }
    } else {
        let target = side_name(&list, &c.target);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            filters(ui, t, c);
        });
        ui.add_space(6.0);

        let mut middle = ui.available_rect_before_wrap();
        middle.max.y -= FOOTER_H;
        let footer = Rect::from_min_max(pos2(middle.left(), middle.bottom()), ui.max_rect().max);
        let line = Stroke::new(1.0, t.border);
        ui.painter().line_segment([middle.left_top(), middle.right_top()], line);
        let split = middle.left() + LIST_W;
        ui.painter()
            .line_segment([pos2(split, middle.top()), pos2(split, middle.bottom())], line);
        let left = Rect::from_min_max(middle.min, pos2(split, middle.bottom())).shrink(6.0);
        let right = Rect::from_min_max(pos2(split + 14.0, middle.top()), middle.max - vec2(8.0, 6.0));
        ui.scope_builder(UiBuilder::new().max_rect(left), |ui| {
            ui.set_clip_rect(left);
            table_list(ui, t, c);
        });
        ui.scope_builder(UiBuilder::new().max_rect(right), |ui| {
            ui.set_clip_rect(right);
            detail(ui, t, c, &target);
        });

        ui.painter().line_segment([footer.left_top(), footer.right_top()], line);
        ui.painter()
            .rect_filled(footer.shrink2(vec2(1.0, 1.0)), CornerRadius::ZERO, t.surface);
        let (changes, tables, losses, blocked) = c.totals();
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(footer.shrink2(vec2(12.0, 6.0)))
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.label(trf(
                    "Selected: {changes} changes in {tables} tables",
                    &[("changes", &changes.to_string()), ("tables", &tables.to_string())],
                ));
                if losses > 0 {
                    ui.add_space(10.0);
                    icons::show(ui, Icon::Warning, 13.0, t.warning);
                    ui.label(RichText::new(trf("{n} can lose data", &[("n", &losses.to_string())])).color(t.warning));
                }
                if blocked > 0 {
                    ui.add_space(10.0);
                    icons::show(ui, Icon::Warning, 13.0, t.danger);
                    let text = trf("{n} tables cannot be changed like this", &[("n", &blocked.to_string())]);
                    ui.label(RichText::new(text).color(t.danger));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(changes > 0, |ui| {
                        ui.add_enabled_ui(blocked == 0, |ui| {
                            if widgets::primary(ui, t, tr("Apply to target…")).clicked() {
                                open = Some(Dialog::CompareApply { typed: String::new() });
                            }
                        });
                        if widgets::secondary(ui, t, tr("Show whole SQL script…")).clicked() {
                            open = Some(Dialog::CompareScript);
                        }
                    });
                });
            },
        );
    }
    if open.is_some() {
        app.dialog = open;
    }
    if let Some(conn) = connect {
        app.connect(conn);
    }
    if go {
        app.start_compare(i);
    }
}

impl App {
    fn compare_of_active(&self) -> Option<&CompareTab> {
        match self.active_tab() {
            Some(Tab::Compare(c)) => Some(c),
            _ => None,
        }
    }

    pub(crate) fn compare_script_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        ui.set_width(620.0);
        let list = choices(self);
        let Some(c) = self.compare_of_active() else {
            return Outcome::Close;
        };
        let Some(dialect) = c.result.as_ref().map(|r| r.dialect) else {
            return Outcome::Close;
        };
        let text: String = c.script().iter().map(|s| format!("{s};\n\n")).collect();
        header(ui, t, Icon::Query, t.accent, tr("SQL script for the target"));
        ui.label(widgets::muted(t, side_name(&list, &c.target)));
        ui.add_space(6.0);
        ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
            sql_view(ui, t, text.trim_end(), dialect);
        });
        ui.add_space(12.0);
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            if widgets::secondary(ui, t, tr("Copy")).clicked() {
                ui.ctx().copy_text(text.clone());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Close")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    pub(crate) fn compare_apply_dialog(&mut self, ui: &mut Ui, t: &Tokens, typed: &mut String) -> Outcome {
        ui.set_width(460.0);
        let list = choices(self);
        let Some(c) = self.compare_of_active() else {
            return Outcome::Close;
        };
        let (changes, tables, losses, _) = c.totals();
        let target = side_name(&list, &c.target);
        let database = c.target.db.clone();
        // Production, or anything that deletes: typing the name is the confirmation.
        let needs_name = production(&list, &c.target) || losses > 0;
        header(
            ui,
            t,
            Icon::Warning,
            t.warning,
            &trf("Change {target}?", &[("target", &target)]),
        );
        ui.label(trf(
            "Selected: {changes} changes in {tables} tables",
            &[("changes", &changes.to_string()), ("tables", &tables.to_string())],
        ));
        if losses > 0 {
            ui.label(RichText::new(trf("{n} can lose data", &[("n", &losses.to_string())])).color(t.danger));
            ui.label(widgets::muted(
                t,
                tr("Views, routines and triggers that use what is removed are not checked."),
            ));
        }
        ui.label(widgets::muted(
            t,
            tr("Structure changes cannot be undone. Make a backup first if in doubt."),
        ));
        if needs_name {
            ui.add_space(8.0);
            let l = ui
                .label(trf("Type the database name to confirm: {name}", &[("name", &database)]))
                .id;
            egui::Frame::new().inner_margin(Margin::symmetric(0, 4)).show(ui, |ui| {
                ui.add(
                    TextEdit::singleline(typed)
                        .id(Id::unique("compare_confirm"))
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(l);
            });
        }
        let mut out = Outcome::Keep;
        let mut apply = false;
        footer(ui, |ui| {
            ui.add_enabled_ui(!needs_name || *typed == database, |ui| {
                apply = widgets::danger(ui, t, tr("Apply")).clicked();
            });
            if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                out = Outcome::Close;
            }
        });
        if apply {
            self.apply_compare();
            out = Outcome::Close;
        }
        out
    }
}

/// Example differences for screenshots and UI tests: the demo databases are all alike.
impl App {
    pub(crate) fn compare_scene(&mut self) {
        use dbcraft_core::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectPath};
        let column = |name: &str, ty: &str, nullable: bool| ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable,
            ..ColumnInfo::default()
        };
        let table = |name: &str, rows: u64, columns: Vec<ColumnInfo>| TableInfo {
            path: ObjectPath::new("shop", "", name),
            rows_estimate: rows,
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            comment: String::new(),
            rebuild_blocked: String::new(),
        };
        let id = column("id", "int unsigned", false);
        let coupons = table("coupons", 0, vec![id.clone(), column("code", "varchar(32)", false)]);
        let currency = column("currency", "char(3)", false);
        let mut orders = table(
            "orders",
            0,
            vec![
                id.clone(),
                column("coupon_id", "int unsigned", true),
                ColumnInfo {
                    default: "'EUR'".into(),
                    ..currency.clone()
                },
                column("note", "varchar(500)", true),
            ],
        );
        orders.indexes.push(IndexInfo {
            name: "idx_currency".into(),
            columns: vec!["currency".into()],
            ..IndexInfo::default()
        });
        orders.foreign_keys.push(ForeignKeyInfo {
            name: "fk_orders_coupon".into(),
            columns: vec!["coupon_id".into()],
            ref_table: "coupons".into(),
            ref_columns: vec!["id".into()],
            ..ForeignKeyInfo::default()
        });
        let old = table(
            "orders",
            48_213,
            vec![id.clone(), currency, column("note", "text", true)],
        );
        let extra = table("tmp_import_2024", 1_377, vec![column("line", "int", true)]);
        self.open_compare();
        let result = Comparison::new(vec![coupons, orders], vec![old, extra], Dialect::MySql);
        if let Some(Tab::Compare(c)) = self.tabs.get_mut(self.active) {
            c.source = Side {
                conn: Some(2),
                db: "shop".into(),
            };
            c.target = Side {
                conn: Some(1),
                db: "shop".into(),
            };
            c.show(result);
            c.selected = 1;
        }
    }
}
