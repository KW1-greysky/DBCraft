//! Data comparison of two databases of one type: choose source and target, look at the rows that
//! differ, pick per table what to take over, apply it to the target.
//!
//! Comparing and applying are engine jobs (`data.compare`, `data.sync`). After applying, the
//! databases are compared again.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use dbcraft_engine::datasync::{Comparison, DELETE, Diff, INSERT, Reason, SyncReport, UPDATE, note_text};
use dbcraft_engine::jobs::{JobId, JobState};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::datasync::{Note, Skip};
use egui::{
    Align, Checkbox, CollapsingHeader, CornerRadius, Layout, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};
use serde_json::json;

use crate::app::{App, Dialog, Tab};
use crate::compare::{Choice, Side, choices, production, side_name, side_picker};
use crate::dialogs::{Outcome, header};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::updates::footer;
use crate::view::group_digits;
use crate::widgets;

const FOOTER_H: f32 = 46.0;
const LIST_W: f32 = 290.0;

const KINDS: [usize; 3] = [INSERT, UPDATE, DELETE];

#[derive(Default)]
pub struct DataSyncTab {
    pub source: Side,
    pub target: Side,
    pub(crate) compare_job: Option<JobId>,
    pub(crate) result: Option<Arc<Comparison>>,
    /// Per table of the result: insert, update, delete.
    pub(crate) takes: Vec<[bool; 3]>,
    /// Insert and update as the user had them, per table title: kept over a new comparison of
    /// the same two databases. Deletions always start unticked.
    pub(crate) chosen: HashMap<String, [Option<bool>; 2]>,
    /// Columns left out, per table title.
    pub(crate) ignored: HashMap<String, BTreeSet<String>>,
    pub(crate) sync_job: Option<JobId>,
    pub(crate) report: Option<(SyncReport, JobState)>,
    pub(crate) error: Option<String>,
    pub(crate) selected: usize,
    pub(crate) preview: Option<usize>,
    pub(crate) all_tables: bool,
}

fn get<T: Copy + Default>(list: &[T; 3], kind: usize) -> T {
    list.get(kind).copied().unwrap_or_default()
}

fn diff(c: &Comparison, i: usize) -> Option<&Diff> {
    c.tables.get(i).and_then(|t| t.result.as_ref().ok())
}

/// The kinds that can be applied to a table at all.
fn possible(d: &Diff) -> [bool; 3] {
    let n = |k| get(&d.counts, k) > 0;
    [
        n(INSERT) && !d.plan.no_insert,
        n(UPDATE),
        n(DELETE) && !d.plan.no_delete,
    ]
}

impl DataSyncTab {
    fn busy(&self) -> bool {
        self.compare_job.is_some() && self.result.is_none() && self.error.is_none() || self.sync_job.is_some()
    }

    /// Take a comparison: new and changed rows ticked, deletions not.
    pub(crate) fn show(&mut self, result: Arc<Comparison>) {
        self.takes = (0..result.tables.len())
            .map(|i| {
                let can = diff(&result, i).map(possible).unwrap_or_default();
                let before = result
                    .tables
                    .get(i)
                    .and_then(|t| self.chosen.get(&t.title()))
                    .copied()
                    .unwrap_or_default();
                let [insert, update] = before;
                [
                    get(&can, INSERT) && insert.unwrap_or(true),
                    get(&can, UPDATE) && update.unwrap_or(true),
                    false,
                ]
            })
            .collect();
        let differs = |i: usize| diff(&result, i).is_some_and(|d| d.counts != [0; 3]);
        if !differs(self.selected) {
            self.selected = (0..result.tables.len()).find(|i| differs(*i)).unwrap_or(0);
        }
        self.preview = None;
        self.result = Some(result);
    }

    fn remember_choices(&mut self) {
        let Some(c) = &self.result else { return };
        for (i, (table, take)) in c.tables.iter().zip(&self.takes).enumerate() {
            let can = diff(c, i).map(possible).unwrap_or_default();
            let entry = self.chosen.entry(table.title()).or_default();
            for (slot, kind) in entry.iter_mut().zip([INSERT, UPDATE]) {
                if get(&can, kind) {
                    *slot = Some(get(take, kind));
                }
            }
        }
    }

    fn forget(&mut self) {
        self.chosen.clear();
        self.compare_job = None;
        self.result = None;
        self.report = None;
        self.error = None;
    }

    /// Whether the columns left out differ from those of the shown comparison.
    fn outdated(&self) -> bool {
        self.result.as_ref().is_some_and(|c| {
            let left = |t: &str| c.ignored.get(t).map(|v| v.iter().cloned().collect::<BTreeSet<_>>());
            self.ignored.iter().any(|(t, set)| left(t).unwrap_or_default() != *set)
        })
    }

    /// Rows of one table that are ticked.
    fn picked(&self, i: usize, kind: usize) -> u64 {
        let ticked = self.takes.get(i).is_some_and(|t| get(t, kind));
        self.result
            .as_ref()
            .and_then(|c| diff(c, i))
            .filter(|_| ticked)
            .map_or(0, |d| get(&d.counts, kind))
    }

    /// (rows per kind, tables touched)
    fn totals(&self) -> ([u64; 3], usize) {
        let n = self.takes.len();
        let sum = |k| (0..n).map(|i| self.picked(i, k)).sum();
        let touched = (0..n).filter(|i| KINDS.iter().any(|k| self.picked(*i, *k) > 0)).count();
        ([sum(INSERT), sum(UPDATE), sum(DELETE)], touched)
    }

    /// The tick in the list: new and changed rows. Deleting is only ticked on its own.
    fn toggle(&mut self, i: usize) {
        let can = self
            .result
            .as_ref()
            .and_then(|c| diff(c, i))
            .map(possible)
            .unwrap_or_default();
        if let Some(t) = self.takes.get_mut(i) {
            let on = *t == [false; 3];
            *t = [on && get(&can, INSERT), on && get(&can, UPDATE), false];
        }
    }

    fn selection(&self) -> Vec<serde_json::Value> {
        let Some(c) = &self.result else { return Vec::new() };
        c.tables
            .iter()
            .zip(&self.takes)
            .filter(|(_, t)| **t != [false; 3])
            .map(|(table, t)| {
                json!({"table": table.title(), "insert": get(t, INSERT), "update": get(t, UPDATE), "delete": get(t, DELETE)})
            })
            .collect()
    }
}

fn reason_text(r: &Reason) -> String {
    match r {
        Reason::Plan(Skip::NoKey) => tr("No primary or unique key: rows cannot be matched.").into(),
        Reason::Plan(Skip::Columns) => tr("The columns differ. Bring the structure up to date first.").into(),
        Reason::Plan(Skip::Missing) => {
            tr("The table is missing in the target. Create it with the structure comparison first.").into()
        }
        Reason::Engine(e) => trf(
            "The target table uses the {engine} engine, which cannot undo changes.",
            &[("engine", e)],
        ),
        Reason::InsteadOfTrigger => tr("A trigger of the target table replaces what is written to it.").into(),
        Reason::Restricted => tr("Data masking or row-level security hides what is really in this table.").into(),
        Reason::Failed(e) => e.clone(),
    }
}

fn kind_color(k: usize, t: &Tokens) -> egui::Color32 {
    match k {
        INSERT => t.success,
        UPDATE => t.warning,
        _ => t.danger,
    }
}

fn kind_label(k: usize) -> &'static str {
    match k {
        INSERT => tr("New rows"),
        UPDATE => tr("Changed rows"),
        _ => tr("Only in target"),
    }
}

/// The two pickers and the button. Returns (compare now, connection to open).
fn chooser(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab, list: &[Choice]) -> (bool, Option<dbcraft_core::ConnId>) {
    let (mut go, mut connect) = (false, None);
    let busy = c.busy();
    ui.add_enabled_ui(!busy, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            let other = c.target.clone();
            let label = tr("Source: these rows are right");
            let (mut changed, open) = side_picker(ui, t, label, "data_source", list, &mut c.source, &other);
            connect = connect.or(open);
            ui.vertical(|ui| {
                ui.add_space(16.0);
                if widgets::secondary(ui, t, tr("Swap"))
                    .on_hover_text(tr("Swap source and target"))
                    .clicked()
                {
                    std::mem::swap(&mut c.source, &mut c.target);
                    changed = true;
                }
            });
            let other = c.source.clone();
            let label = tr("Target: this will be changed");
            let (changed_target, open) = side_picker(ui, t, label, "data_target", list, &mut c.target, &other);
            connect = connect.or(open);
            if changed || changed_target {
                c.forget();
                c.ignored.clear();
            }
            ui.vertical(|ui| {
                ui.add_space(16.0);
                let ready = !c.source.db.is_empty() && !c.target.db.is_empty();
                let label = if c.result.is_some() {
                    tr("Compare again")
                } else {
                    tr("Compare data")
                };
                ui.add_enabled_ui(ready, |ui| {
                    go = widgets::primary(ui, t, label).clicked();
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
            RichText::new(tr("Bring the rows of one database into another"))
                .size(17.0)
                .strong(),
        );
        ui.add_space(14.0);
        for step in [
            tr("1. Choose source and target above, then press Compare data."),
            tr("2. Look at what differs and choose per table what to take over."),
            tr("3. Apply it to the target."),
        ] {
            ui.label(step);
            ui.add_space(4.0);
        }
        ui.add_space(10.0);
        ui.label(widgets::muted(
            t,
            tr("Rows are matched by their primary key. Nothing is deleted unless you tick it."),
        ));
    });
}

fn table_list(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab) {
    let Some(result) = c.result.clone() else { return };
    ScrollArea::vertical().id_salt("data_list").show(ui, |ui| {
        for (i, table) in result.tables.iter().enumerate() {
            let same = table.result.as_ref().is_ok_and(|d| d.counts == [0; 3]);
            if !c.all_tables && same {
                continue;
            }
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            let title = table.title();
            let name = title.as_str();
            resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, name));
            if resp.clicked() {
                c.selected = i;
            }
            if c.selected == i {
                ui.painter().rect_filled(row, t.r_small(), t.row_selected);
            } else if resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(row, t.r_small(), t.row_hover);
            }
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(row.shrink2(vec2(8.0, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    let can = table.result.as_ref().map(possible).unwrap_or_default();
                    let ticked = KINDS.iter().filter(|k| c.picked(i, **k) > 0).count();
                    let choices = can.iter().filter(|x| **x).count();
                    let mut on = ticked > 0 && ticked == choices;
                    let r = ui.add_enabled(
                        choices > 0,
                        Checkbox::new(&mut on, "").indeterminate(ticked > 0 && ticked < choices),
                    );
                    r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, choices > 0, on, name));
                    if r.changed() {
                        c.toggle(i);
                        c.selected = i;
                    }
                    icons::show(ui, Icon::Table, 14.0, t.object);
                    ui.add(egui::Label::new(name).selectable(false).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let text = |ui: &mut Ui, s: String, color| {
                            ui.add(egui::Label::new(RichText::new(s).size(11.5).color(color)).selectable(false));
                        };
                        match &table.result {
                            Err(Reason::Failed(_)) => text(ui, tr("error").into(), t.danger),
                            Err(_) => text(ui, tr("not comparable").into(), t.text_muted),
                            Ok(d) if d.counts == [0; 3] => text(ui, tr("identical").into(), t.text_muted),
                            // Right to left: deletes first, so that the line reads + ~ −.
                            Ok(d) => {
                                for (k, sign) in [(DELETE, "−"), (UPDATE, "~"), (INSERT, "+")] {
                                    let n = get(&d.counts, k);
                                    if n > 0 {
                                        text(ui, format!("{sign}{}", group_digits(n)), kind_color(k, t));
                                    }
                                }
                            }
                        }
                    });
                },
            );
        }
    });
}

fn detail(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab) {
    let selected = c.selected;
    let Some(result) = c.result.clone() else { return };
    let Some(table) = result.tables.get(selected) else {
        ui.add_space(20.0);
        ui.label(widgets::muted(t, tr("No tables to compare.")));
        return;
    };
    ScrollArea::vertical().id_salt("data_detail").show(ui, |ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(table.title()).size(16.0).strong());
        let d = match &table.result {
            Ok(d) => d,
            Err(r) => {
                ui.label(widgets::muted(t, reason_text(r)));
                return;
            }
        };
        let key: Vec<&str> = d
            .plan
            .columns
            .iter()
            .filter(|c| c.key)
            .map(|c| c.name.as_str())
            .collect();
        ui.label(widgets::muted(
            t,
            trf(
                "Rows are matched by {key}. {same} rows are identical.",
                &[("key", &key.join(", ")), ("same", &group_digits(d.same))],
            ),
        ));
        ui.add_space(10.0);
        let can = possible(d);
        for k in KINDS {
            let n = get(&d.counts, k);
            let number = group_digits(n);
            let text = match k {
                INSERT => trf("Insert {n} new rows", &[("n", &number)]),
                UPDATE => trf("Update {n} changed rows", &[("n", &number)]),
                _ => trf("Delete {n} rows that only the target has", &[("n", &number)]),
            };
            let Some(on) = c.takes.get_mut(selected).and_then(|x| x.get_mut(k)) else {
                continue;
            };
            let text = if *on {
                RichText::new(text).color(kind_color(k, t))
            } else {
                RichText::new(text)
            };
            ui.add_enabled(get(&can, k), Checkbox::new(on, text));
        }
        if d.plan.no_insert && get(&d.counts, INSERT) > 0 {
            ui.label(widgets::muted(
                t,
                tr("No new rows here: a required column cannot be copied."),
            ));
        }
        if d.plan.no_delete && get(&d.counts, DELETE) > 0 {
            ui.label(widgets::muted(
                t,
                tr("No deletions here: they would change other rows of this table by cascade."),
            ));
        }
        ui.add_space(6.0);
        column_choice(ui, t, c, &table.title(), d);

        ui.add_space(12.0);
        // The kind shown: the chosen one, else the first that has rows.
        let has = |k: &usize| get(&d.counts, *k) > 0;
        let shown = c.preview.filter(has).or_else(|| KINDS.into_iter().find(has));
        let Some(mut shown) = shown else {
            ui.label(tr("Nothing to do: both sides have the same rows."));
            return;
        };
        let labels: Vec<(usize, String)> = KINDS
            .into_iter()
            .map(|k| (k, format!("{} ({})", kind_label(k), group_digits(get(&d.counts, k)))))
            .collect();
        let labels: Vec<(usize, &str)> = labels.iter().map(|(k, l)| (*k, l.as_str())).collect();
        if widgets::segmented(ui, t, &mut shown, &labels) {
            c.preview = Some(shown);
        }
        ui.add_space(8.0);
        row_grid(ui, t, d, shown);
    });
}

fn column_choice(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab, table: &str, d: &Diff) {
    let left = c.ignored.entry(table.to_string()).or_default();
    let choosable = |note: Option<Note>| matches!(note, None | Some(Note::Ignored));
    let columns: Vec<_> = d.plan.columns.iter().filter(|c| !c.key && choosable(c.note)).collect();
    let used = columns.iter().filter(|c| !left.contains(&c.name)).count();
    let title = trf(
        "Columns to compare ({n} of {total})",
        &[("n", &used.to_string()), ("total", &columns.len().to_string())],
    );
    CollapsingHeader::new(title).id_salt("data_columns").show(ui, |ui| {
        ui.label(widgets::muted(
            t,
            tr("Leave out columns that may differ, for example a time of the last change. New rows still get their value."),
        ));
        ui.horizontal_wrapped(|ui| {
            for column in &columns {
                let mut on = !left.contains(&column.name);
                if ui.checkbox(&mut on, column.name.as_str()).changed() {
                    if on {
                        left.remove(&column.name);
                    } else {
                        left.insert(column.name.clone());
                    }
                }
            }
        });
    });
    for (name, note) in d.plan.left_out.iter().filter(|(_, n)| *n != Note::Ignored) {
        ui.label(widgets::muted(
            t,
            trf(
                "Not compared: {column} ({why})",
                &[("column", name), ("why", note_text(*note))],
            ),
        ));
        if *note == Note::Unsupported && get(&d.counts, INSERT) > 0 {
            ui.label(
                RichText::new(trf(
                    "New rows get NULL or the default in {column}.",
                    &[("column", name)],
                ))
                .color(t.warning),
            );
        }
    }
}

fn row_grid(ui: &mut Ui, t: &Tokens, d: &Diff, kind: usize) {
    let rows: Vec<_> = d.samples.iter().filter(|r| r.kind == kind).collect();
    ScrollArea::horizontal().id_salt("data_rows").show(ui, |ui| {
        egui::Grid::new("data_grid")
            .striped(true)
            .spacing(vec2(22.0, 8.0))
            .show(ui, |ui| {
                for column in &d.plan.columns {
                    ui.label(widgets::muted(t, column.name.as_str()).size(11.5));
                }
                ui.end_row();
                for r in &rows {
                    for cell in &r.cells {
                        let target = cell.target.as_deref().unwrap_or("");
                        let source = cell.source.as_deref().unwrap_or("");
                        match kind {
                            INSERT => {
                                ui.label(RichText::new(source).monospace());
                            }
                            DELETE => {
                                ui.label(RichText::new(target).monospace().color(t.danger));
                            }
                            _ if !cell.changed => {
                                ui.label(widgets::muted(t, source).monospace());
                            }
                            // Old above new, so that wide rows stay narrow.
                            _ => {
                                ui.vertical(|ui| {
                                    ui.label(widgets::muted(t, target).monospace().strikethrough());
                                    ui.label(RichText::new(source).monospace().strong().color(t.warning));
                                });
                            }
                        }
                    }
                    ui.end_row();
                }
            });
    });
    ui.add_space(6.0);
    let total = group_digits(get(&d.counts, kind));
    ui.label(widgets::muted(
        t,
        trf(
            "Showing {n} of {total} rows",
            &[("n", &rows.len().to_string()), ("total", &total)],
        ),
    ));
}

fn report_line(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab) {
    if let Some(error) = &c.error {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            icons::show(ui, Icon::Warning, 13.0, t.danger);
            ui.label(RichText::new(error).color(t.danger));
        });
    }
    if c.outdated() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(10.0);
            icons::show(ui, Icon::Warning, 13.0, t.warning);
            let text = tr("The columns to compare changed: compare again.");
            ui.label(RichText::new(text).color(t.warning));
        });
    }
    let Some((report, state)) = &c.report else { return };
    let mut dismiss = false;
    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        let [i, u, d] = report.changed.map(group_digits);
        let counts = [("i", i.as_str()), ("u", u.as_str()), ("d", d.as_str())];
        let done = trf("{i} rows inserted, {u} updated, {d} deleted", &counts);
        if *state == JobState::Done {
            icons::show(ui, Icon::Check, 13.0, t.success);
            ui.label(done);
        } else {
            icons::show(ui, Icon::Warning, 13.0, t.danger);
            let head = match &report.failed {
                Some((table, why)) => trf("Stopped at table {table}: {why}", &[("table", table), ("why", why)]),
                None => match state {
                    JobState::Failed(e) => e.clone(),
                    _ => tr("Cancelled.").into(),
                },
            };
            ui.label(RichText::new(head).color(t.danger));
            ui.label(trf("Saved before that: {done}", &[("done", &done)]));
        }
        dismiss = ui.button(tr("OK")).clicked();
    });
    if dismiss {
        c.report = None;
    }
}

impl App {
    /// Compare the two databases of the data tab at `index`.
    pub(crate) fn start_data_compare(&mut self, index: usize) {
        let Some(Tab::DataSync(c)) = self.tabs.get(index) else {
            return;
        };
        let (Some(source), Some(target)) = (c.source.conn, c.target.conn) else {
            return;
        };
        let ignore: HashMap<&String, &BTreeSet<String>> = c.ignored.iter().filter(|(_, s)| !s.is_empty()).collect();
        let params = json!({
            "source": {"conn": source, "db": c.source.db},
            "target": {"conn": target, "db": c.target.db},
            "ignore": ignore,
        });
        let job = self
            .exec("data.compare", params)
            .and_then(|r| r.get("job").and_then(serde_json::Value::as_u64));
        if let Some(Tab::DataSync(c)) = self.tabs.get_mut(index) {
            c.remember_choices();
            c.compare_job = job;
            c.result = None;
            c.error = None;
        }
    }

    /// Confirmed by the user: apply the ticked changes of the active tab.
    pub(crate) fn start_data_sync(&mut self) {
        let index = self.active;
        let Some(Tab::DataSync(c)) = self.tabs.get(index) else {
            return;
        };
        let (Some(compare), tables) = (c.compare_job, c.selection()) else {
            return;
        };
        if c.busy() || c.outdated() || tables.is_empty() {
            return;
        }
        let job = self
            .exec(
                "data.sync",
                json!({"job": compare, "tables": tables, "confirmed": true}),
            )
            .and_then(|r| r.get("job").and_then(serde_json::Value::as_u64));
        if let Some(Tab::DataSync(c)) = self.tabs.get_mut(index) {
            c.sync_job = job;
            c.report = None;
        }
    }

    /// Take what finished jobs of the data tab at `index` brought.
    fn poll_data_sync(&mut self, index: usize) {
        let Some(Tab::DataSync(c)) = self.tabs.get(index) else {
            return;
        };
        let state = |id: JobId| self.s.jobs.get(id).map(|j| j.state.clone());
        if let Some(id) = c.sync_job {
            let report = self.s.data_report(id).unwrap_or_default();
            // A finished job may have been cleared from the list meanwhile.
            let state = state(id).unwrap_or(if report.finished {
                JobState::Done
            } else {
                JobState::Cancelled
            });
            if state.is_active() {
                return;
            }
            if let Some(Tab::DataSync(c)) = self.tabs.get_mut(index) {
                c.sync_job = None;
                c.report = Some((report, state));
            }
            // Show what is left, whatever happened.
            self.start_data_compare(index);
            return;
        }
        let Some(id) = c.compare_job.filter(|_| c.result.is_none() && c.error.is_none()) else {
            return;
        };
        let (result, error) = match state(id) {
            Some(s) if s.is_active() => return,
            Some(JobState::Failed(e)) => (None, Some(e)),
            Some(JobState::Done) => (self.s.data_comparison(id), None),
            None if self.s.data_comparison(id).is_some() => (self.s.data_comparison(id), None),
            _ => (None, Some(tr("Cancelled.").to_string())),
        };
        if let Some(Tab::DataSync(c)) = self.tabs.get_mut(index) {
            match result {
                Some(r) => c.show(r),
                None => c.error = error.or_else(|| Some(tr("Unexpected answer").into())),
            }
        }
    }
}

/// Spinner, what the job is doing and a button to stop it.
fn progress(app: &mut App, ui: &mut Ui, job: JobId, what: &str) {
    let Some(info) = app.s.jobs.get(job) else { return };
    let text = trf(
        "{what} {table} ({rows} rows)",
        &[
            ("what", what),
            ("table", &info.progress.step),
            ("rows", &group_digits(info.progress.rows)),
        ],
    );
    let mut cancel = false;
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.spinner();
        ui.label(text);
        cancel = ui.button(tr("Cancel")).clicked();
    });
    if cancel {
        app.exec("job.cancel", json!({ "job": job }));
    }
}

pub(crate) fn data_sync_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    app.poll_data_sync(i);
    let list = choices(app);
    let Some(Tab::DataSync(c)) = app.tabs.get(i) else {
        return;
    };
    let conns: Vec<_> = [c.source.conn, c.target.conn].into_iter().flatten().collect();
    for conn in conns {
        app.ensure_databases(conn);
    }
    let Some(Tab::DataSync(c)) = app.tabs.get_mut(i) else {
        return;
    };
    let mut open = None;
    ui.add_space(8.0);
    let (go, connect) = chooser(ui, t, c, &list);
    ui.add_space(6.0);
    report_line(ui, t, c);
    let running = match (c.sync_job, c.compare_job) {
        (Some(job), _) => Some((job, tr("Applying:"))),
        (None, Some(job)) if c.result.is_none() && c.error.is_none() => Some((job, tr("Comparing:"))),
        _ => None,
    };
    if let Some((job, what)) = running {
        progress(app, ui, job, what);
    } else if c.result.is_none() {
        if c.error.is_none() {
            start_page(ui, t);
        }
    } else {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let options = [(false, tr("Differences")), (true, tr("All tables"))];
            widgets::segmented(ui, t, &mut c.all_tables, &options);
        });
        ui.add_space(6.0);

        let mut middle = ui.available_rect_before_wrap();
        middle.max.y -= FOOTER_H;
        let footer_rect = Rect::from_min_max(pos2(middle.left(), middle.bottom()), ui.max_rect().max);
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
            detail(ui, t, c);
        });

        ui.painter()
            .line_segment([footer_rect.left_top(), footer_rect.right_top()], line);
        ui.painter()
            .rect_filled(footer_rect.shrink2(vec2(1.0, 1.0)), CornerRadius::ZERO, t.surface);
        let ([inserts, updates, deletes], tables) = c.totals();
        let ready = tables > 0 && !c.outdated();
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(footer_rect.shrink2(vec2(12.0, 6.0)))
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.label(summary(inserts, updates, deletes, tables));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(ready, |ui| {
                        if widgets::primary(ui, t, tr("Apply to target…")).clicked() {
                            open = Some(Dialog::DataApply { typed: String::new() });
                        }
                        if widgets::secondary(ui, t, tr("Show SQL…")).clicked() {
                            open = Some(Dialog::DataScript);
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
        app.start_data_compare(i);
    }
}

fn summary(inserts: u64, updates: u64, deletes: u64, tables: usize) -> String {
    trf(
        "Selected: {i} new, {u} changed, {d} deleted rows in {tables} tables",
        &[
            ("i", &group_digits(inserts)),
            ("u", &group_digits(updates)),
            ("d", &group_digits(deletes)),
            ("tables", &tables.to_string()),
        ],
    )
}

impl App {
    fn data_sync_of_active(&self) -> Option<&DataSyncTab> {
        match self.active_tab() {
            Some(Tab::DataSync(c)) => Some(c),
            _ => None,
        }
    }

    pub(crate) fn data_script_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        ui.set_width(620.0);
        let Some(c) = self.data_sync_of_active() else {
            return Outcome::Close;
        };
        let Some(result) = &c.result else {
            return Outcome::Close;
        };
        let mut sql = String::new();
        for (table, take) in result.tables.iter().zip(&c.takes) {
            let Ok(d) = &table.result else { continue };
            for s in d.samples.iter().filter(|s| get(take, s.kind) && !s.sql.is_empty()) {
                sql.push_str(&s.sql);
                sql.push_str(";\n");
            }
        }
        let dialect = result.dialect;
        header(ui, t, Icon::Query, t.accent, tr("SQL (examples)"));
        ui.label(widgets::muted(
            t,
            tr("The first statements of each kind, for reading: what runs has its values as parameters."),
        ));
        ui.add_space(6.0);
        ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            sql_view(ui, t, sql.trim_end(), dialect);
        });
        let mut out = Outcome::Keep;
        footer(ui, |ui| {
            if widgets::primary(ui, t, tr("Close")).clicked() {
                out = Outcome::Close;
            }
        });
        out
    }

    pub(crate) fn data_apply_dialog(&mut self, ui: &mut Ui, t: &Tokens, typed: &mut String) -> Outcome {
        ui.set_width(460.0);
        let list = choices(self);
        let Some(c) = self.data_sync_of_active() else {
            return Outcome::Close;
        };
        let ([inserts, updates, deletes], tables) = c.totals();
        let target = side_name(&list, &c.target);
        let database = c.target.db.clone();
        // Production, or anything that overwrites or deletes: typing the name is the confirmation.
        let needs_name = production(&list, &c.target) || updates + deletes > 0;
        header(
            ui,
            t,
            Icon::Warning,
            t.warning,
            &trf("Change {target}?", &[("target", &target)]),
        );
        ui.label(summary(inserts, updates, deletes, tables));
        let mut lines = Vec::new();
        let mut defaults = Vec::new();
        if let Some(result) = &c.result {
            for (i, table) in result.tables.iter().enumerate() {
                let [new, changed, gone] = KINDS.map(|k| c.picked(i, k));
                if new + changed + gone == 0 {
                    continue;
                }
                lines.push(format!(
                    "{}:  +{}  ~{}  −{}",
                    table.title(),
                    group_digits(new),
                    group_digits(changed),
                    group_digits(gone)
                ));
                if let Ok(d) = &table.result
                    && new > 0
                {
                    let lost = d.plan.left_out.iter().filter(|(_, n)| *n == Note::Unsupported);
                    defaults.extend(lost.map(|(column, _)| format!("{}.{column}", table.title())));
                }
            }
        }
        ScrollArea::vertical()
            .id_salt("data_confirm_tables")
            .max_height(140.0)
            .show(ui, |ui| {
                for line in &lines {
                    ui.label(RichText::new(line).monospace().size(12.0));
                }
            });
        if !defaults.is_empty() {
            let text = trf(
                "New rows get NULL or the default in {column}.",
                &[("column", &defaults.join(", "))],
            );
            ui.label(RichText::new(text).color(t.warning));
        }
        ui.label(widgets::muted(
            t,
            tr("First new and changed rows, then deletions, each table in one transaction: an error stops everything and leaves that table as it was. The table is locked while it is changed, and its triggers run."),
        ));
        if needs_name {
            ui.add_space(8.0);
            let l = ui
                .label(trf("Type the database name to confirm: {name}", &[("name", &database)]))
                .id;
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(0, 4))
                .show(ui, |ui| {
                    ui.add(TextEdit::singleline(typed).desired_width(f32::INFINITY))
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
            self.start_data_sync();
            out = Outcome::Close;
        }
        out
    }

    /// An example as a scene, for screenshots and UI tests: the demo databases cannot stream.
    pub(crate) fn data_sync_scene(&mut self) {
        self.open_data_sync();
        if let Some(Tab::DataSync(c)) = self.tabs.get_mut(self.active) {
            c.source = Side {
                conn: Some(2),
                db: "shop".into(),
            };
            c.target = Side {
                conn: Some(1),
                db: "shop".into(),
            };
            c.show(Arc::new(example()));
        }
    }
}

fn example() -> Comparison {
    use dbcraft_core::{ColumnInfo, ObjectPath, TableInfo};
    use dbcraft_engine::datasync::{Cell, Sample, TableResult};
    use dbcraft_sql::Dialect;

    let table = |name: &str, columns: &[&str]| TableInfo {
        path: ObjectPath::new("shop", "", name),
        rows_estimate: 0,
        columns: columns
            .iter()
            .enumerate()
            .map(|(i, c)| ColumnInfo {
                name: (*c).into(),
                ty: if i == 0 { "int".into() } else { "varchar(60)".into() },
                nullable: i > 0,
                pk: i == 0,
                ..ColumnInfo::default()
            })
            .collect(),
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        comment: String::new(),
        rebuild_blocked: String::new(),
    };
    let row = |kind: usize, cells: &[(&str, &str)], sql: &str| Sample {
        kind,
        cells: cells
            .iter()
            .map(|(a, b)| {
                let side = |v: &str| (!v.is_empty()).then(|| v.to_string());
                Cell {
                    target: side(a),
                    source: side(b),
                    changed: kind == UPDATE && a != b,
                }
            })
            .collect(),
        sql: sql.into(),
    };
    let compared = |name: &str, columns: &[&str], counts: [u64; 3], same: u64, samples: Vec<Sample>| {
        let info = table(name, columns);
        let result = dbcraft_sql::datasync::plan(Some(&info), &info, &[], &[], Dialect::MySql)
            .map_err(Reason::Plan)
            .map(|plan| Diff {
                plan,
                counts,
                same,
                fingerprint: [0; 3],
                samples,
            });
        TableResult {
            schema: String::new(),
            name: name.into(),
            result,
        }
    };
    let skipped = |name: &str, skip| TableResult {
        schema: String::new(),
        name: name.into(),
        result: Err(Reason::Plan(skip)),
    };
    Comparison {
        source: (2, "shop".into()),
        target: (1, "shop".into()),
        dialect: Dialect::MySql,
        endpoints: Default::default(),
        ignored: HashMap::new(),
        tables: vec![
            compared(
                "coupons",
                &["id", "code", "percent", "valid_until"],
                [12, 3, 2],
                1_204,
                vec![
                    row(
                        INSERT,
                        &[("", "1217"), ("", "WINTER27"), ("", "15"), ("", "2027-02-28")],
                        "INSERT INTO `coupons` (`id`, `code`, `percent`, `valid_until`) VALUES (1217, 'WINTER27', '15', '2027-02-28')",
                    ),
                    row(
                        INSERT,
                        &[("", "1218"), ("", "NEWYEAR"), ("", "10"), ("", "2027-01-15")],
                        "INSERT INTO `coupons` (`id`, `code`, `percent`, `valid_until`) VALUES (1218, 'NEWYEAR', '10', '2027-01-15')",
                    ),
                    row(
                        UPDATE,
                        &[
                            ("88", "88"),
                            ("AUTUMN", "AUTUMN"),
                            ("10", "20"),
                            ("2026-11-30", "2026-12-31"),
                        ],
                        "UPDATE `coupons` SET `percent` = '20', `valid_until` = '2026-12-31' WHERE `id` = 88",
                    ),
                    row(
                        DELETE,
                        &[("940", ""), ("TEST", ""), ("100", ""), ("2030-01-01", "")],
                        "DELETE FROM `coupons` WHERE `id` = 940",
                    ),
                ],
            ),
            compared(
                "customers",
                &["id", "name", "country", "updated_at"],
                [0, 41, 0],
                48_190,
                vec![row(
                    UPDATE,
                    &[
                        ("17", "17"),
                        ("Ada Berg", "Ada Berg"),
                        ("DE", "AT"),
                        ("2026-10-02 09:14", "2026-12-28 16:40"),
                    ],
                    "UPDATE `customers` SET `country` = 'AT', `updated_at` = '2026-12-28 16:40' WHERE `id` = 17",
                )],
            ),
            compared(
                "countries",
                &["id", "iso", "name"],
                [249, 0, 0],
                0,
                vec![row(
                    INSERT,
                    &[("", "1"), ("", "AD"), ("", "Andorra")],
                    "INSERT INTO `countries` (`id`, `iso`, `name`) VALUES (1, 'AD', 'Andorra')",
                )],
            ),
            compared("settings", &["id", "name", "value"], [0, 0, 0], 36, Vec::new()),
            skipped("audit_log", Skip::NoKey),
            skipped("orders", Skip::Columns),
            skipped("tmp_import_2024", Skip::Missing),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_comparison_keeps_what_was_unticked_and_never_ticks_deletions() {
        let mut tab = DataSyncTab::default();
        tab.show(Arc::new(example()));
        assert_eq!(tab.takes.first(), Some(&[true, true, false]));
        if let Some(t) = tab.takes.first_mut() {
            *t = [false, true, true];
        }
        tab.remember_choices();
        tab.show(Arc::new(example()));
        assert_eq!(tab.takes.first(), Some(&[false, true, false]));
    }
}
