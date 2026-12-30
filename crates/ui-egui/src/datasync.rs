//! Data comparison of two databases of one type: **click dummy**. The result is built from
//! example rows; no database is read or changed. The engine part follows once the way it is
//! used has been approved.

use dbcraft_i18n::{tr, trf};
use egui::{
    Align, Checkbox, CollapsingHeader, CornerRadius, Layout, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};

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

/// What happens to a row of the target.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Insert,
    Update,
    Delete,
}

const KINDS: [Kind; 3] = [Kind::Insert, Kind::Update, Kind::Delete];

/// A row of the preview: per column the value in the target and in the source.
pub struct Row {
    kind: Kind,
    cells: Vec<(&'static str, &'static str)>,
}

/// Why the rows of a table cannot be compared.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    NoKey,
    Columns,
    Missing,
}

pub struct Table {
    name: &'static str,
    skip: Option<Skip>,
    key: &'static str,
    columns: Vec<(&'static str, bool)>,
    same: u64,
    counts: [u64; 3],
    take: [bool; 3],
    rows: Vec<Row>,
}

impl Table {
    fn differences(&self) -> u64 {
        self.counts.iter().sum()
    }

    fn selected(&self, k: Kind) -> u64 {
        let i = k as usize;
        if self.take[i] { self.counts[i] } else { 0 }
    }

    /// The tick in the list: new and changed rows. Deleting is only ticked on its own.
    fn toggle(&mut self) {
        let on = !(self.take[0] || self.take[1] || self.take[2]);
        self.take = [on && self.counts[0] > 0, on && self.counts[1] > 0, false];
    }
}

#[derive(Default)]
pub struct DataSyncTab {
    pub source: Side,
    pub target: Side,
    pub result: Option<Vec<Table>>,
    pub(crate) selected: usize,
    pub(crate) preview: Option<Kind>,
    pub(crate) all_tables: bool,
    pub(crate) applied: bool,
}

impl DataSyncTab {
    /// (inserts, updates, deletes, tables)
    fn totals(&self) -> ([u64; 3], usize) {
        let tables = self.result.as_deref().unwrap_or_default();
        let sum = |k| tables.iter().map(|t| t.selected(k)).sum();
        let touched = tables
            .iter()
            .filter(|t| KINDS.iter().any(|k| t.selected(*k) > 0))
            .count();
        ([sum(Kind::Insert), sum(Kind::Update), sum(Kind::Delete)], touched)
    }

    fn show_example(&mut self) {
        self.result = Some(example());
        self.selected = 0;
        self.preview = None;
        self.applied = false;
    }
}

fn row(kind: Kind, cells: &[(&'static str, &'static str)]) -> Row {
    Row {
        kind,
        cells: cells.to_vec(),
    }
}

fn example() -> Vec<Table> {
    let columns = |names: &[&'static str]| names.iter().map(|n| (*n, true)).collect::<Vec<_>>();
    let table = |name, same, counts: [u64; 3], names: &[&'static str], rows| Table {
        name,
        skip: None,
        key: "id",
        columns: columns(names),
        same,
        counts,
        take: [counts[0] > 0, counts[1] > 0, false],
        rows,
    };
    let skipped = |name, skip| Table {
        name,
        skip: Some(skip),
        key: "",
        columns: Vec::new(),
        same: 0,
        counts: [0; 3],
        take: [false; 3],
        rows: Vec::new(),
    };
    vec![
        table(
            "coupons",
            1_204,
            [12, 3, 2],
            &["id", "code", "percent", "valid_until"],
            vec![
                row(
                    Kind::Insert,
                    &[("", "1217"), ("", "WINTER27"), ("", "15"), ("", "2027-02-28")],
                ),
                row(
                    Kind::Insert,
                    &[("", "1218"), ("", "NEWYEAR"), ("", "10"), ("", "2027-01-15")],
                ),
                row(
                    Kind::Update,
                    &[
                        ("88", "88"),
                        ("AUTUMN", "AUTUMN"),
                        ("10", "20"),
                        ("2026-11-30", "2026-12-31"),
                    ],
                ),
                row(
                    Kind::Update,
                    &[("91", "91"), ("VIP", "VIP"), ("25", "30"), ("2027-06-30", "2027-06-30")],
                ),
                row(
                    Kind::Delete,
                    &[("940", ""), ("TEST", ""), ("100", ""), ("2030-01-01", "")],
                ),
            ],
        ),
        table(
            "customers",
            48_190,
            [0, 41, 0],
            &["id", "name", "country", "updated_at"],
            vec![row(
                Kind::Update,
                &[
                    ("17", "17"),
                    ("Ada Berg", "Ada Berg"),
                    ("DE", "AT"),
                    ("2026-10-02 09:14", "2026-12-28 16:40"),
                ],
            )],
        ),
        table(
            "countries",
            0,
            [249, 0, 0],
            &["id", "iso", "name"],
            vec![row(Kind::Insert, &[("", "1"), ("", "AD"), ("", "Andorra")])],
        ),
        table("settings", 36, [0, 0, 0], &["id", "name", "value"], Vec::new()),
        skipped("audit_log", Skip::NoKey),
        skipped("orders", Skip::Columns),
        skipped("tmp_import_2024", Skip::Missing),
    ]
}

fn skip_text(skip: Skip) -> &'static str {
    match skip {
        Skip::NoKey => tr("No primary or unique key: rows cannot be matched."),
        Skip::Columns => tr("The columns differ. Bring the structure up to date first."),
        Skip::Missing => tr("The table is missing in the target. Create it with the structure comparison first."),
    }
}

fn kind_color(k: Kind, t: &Tokens) -> egui::Color32 {
    match k {
        Kind::Insert => t.success,
        Kind::Update => t.warning,
        Kind::Delete => t.danger,
    }
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Insert => tr("New rows"),
        Kind::Update => tr("Changed rows"),
        Kind::Delete => tr("Only in target"),
    }
}

/// The two pickers and the button. Returns (compare now, connection to open).
fn chooser(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab, list: &[Choice]) -> (bool, Option<dbcraft_core::ConnId>) {
    let (mut go, mut connect) = (false, None);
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
            c.result = None;
        }
        ui.vertical(|ui| {
            ui.add_space(16.0);
            let ready = !c.source.db.is_empty() && !c.target.db.is_empty();
            ui.add_enabled_ui(ready, |ui| {
                go = widgets::primary(ui, t, tr("Compare data")).clicked();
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
    let all = c.all_tables;
    let mut selected = c.selected;
    let Some(tables) = &mut c.result else { return };
    ScrollArea::vertical().id_salt("data_list").show(ui, |ui| {
        for (i, table) in tables.iter_mut().enumerate() {
            if !all && table.skip.is_none() && table.differences() == 0 {
                continue;
            }
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            let name = table.name;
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
                    let ticked = KINDS.iter().filter(|k| table.selected(**k) > 0).count();
                    let possible = table.counts.iter().filter(|n| **n > 0).count();
                    let mut on = ticked > 0 && ticked == possible;
                    let r = ui.add_enabled(
                        possible > 0,
                        Checkbox::new(&mut on, "").indeterminate(ticked > 0 && ticked < possible),
                    );
                    r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, possible > 0, on, name));
                    if r.changed() {
                        table.toggle();
                        selected = i;
                    }
                    icons::show(ui, Icon::Table, 14.0, t.object);
                    ui.add(egui::Label::new(name).selectable(false).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let text = |ui: &mut Ui, s: String, color| {
                            ui.add(egui::Label::new(RichText::new(s).size(11.5).color(color)).selectable(false));
                        };
                        if table.skip.is_some() {
                            text(ui, tr("not comparable").into(), t.text_muted);
                        } else if table.differences() == 0 {
                            text(ui, tr("identical").into(), t.text_muted);
                        } else {
                            // Right to left: deletes first, so that the line reads + ~ −.
                            for (k, sign) in [(Kind::Delete, "−"), (Kind::Update, "~"), (Kind::Insert, "+")] {
                                let n = table.counts[k as usize];
                                if n > 0 {
                                    text(ui, format!("{sign}{}", group_digits(n)), kind_color(k, t));
                                }
                            }
                        }
                    });
                },
            );
        }
    });
    c.selected = selected;
}

fn detail(ui: &mut Ui, t: &Tokens, c: &mut DataSyncTab) {
    let selected = c.selected;
    let preview = &mut c.preview;
    let Some(table) = c.result.as_mut().and_then(|r| r.get_mut(selected)) else {
        return;
    };
    ScrollArea::vertical().id_salt("data_detail").show(ui, |ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(table.name).size(16.0).strong());
        if let Some(skip) = table.skip {
            ui.label(widgets::muted(t, skip_text(skip)));
            return;
        }
        ui.label(widgets::muted(
            t,
            trf(
                "Rows are matched by {key}. {same} rows are identical.",
                &[("key", table.key), ("same", &group_digits(table.same))],
            ),
        ));
        ui.add_space(10.0);
        if table.differences() == 0 {
            ui.label(tr("Nothing to do: both sides have the same rows."));
            return;
        }
        for k in KINDS {
            let i = k as usize;
            let n = table.counts[i];
            let number = group_digits(n);
            let text = match k {
                Kind::Insert => trf("Insert {n} new rows", &[("n", &number)]),
                Kind::Update => trf("Update {n} changed rows", &[("n", &number)]),
                Kind::Delete => trf("Delete {n} rows that only the target has", &[("n", &number)]),
            };
            let text = if n > 0 && table.take[i] {
                RichText::new(text).color(kind_color(k, t))
            } else {
                RichText::new(text)
            };
            ui.add_enabled(n > 0, Checkbox::new(&mut table.take[i], text));
        }
        ui.add_space(6.0);
        let used = table.columns.iter().filter(|c| c.1).count();
        let title = trf(
            "Columns to compare ({n} of {total})",
            &[("n", &used.to_string()), ("total", &table.columns.len().to_string())],
        );
        CollapsingHeader::new(title).id_salt("data_columns").show(ui, |ui| {
            ui.label(widgets::muted(
                t,
                tr("Leave out columns that may differ, for example a time of the last change."),
            ));
            let key = table.key;
            ui.horizontal_wrapped(|ui| {
                for (name, on) in &mut table.columns {
                    ui.add_enabled(*name != key, Checkbox::new(on, *name));
                }
            });
        });

        ui.add_space(12.0);
        // The kind shown: the chosen one, else the first that has rows.
        let shown = preview
            .filter(|k| table.counts[*k as usize] > 0)
            .or_else(|| KINDS.into_iter().find(|k| table.counts[*k as usize] > 0));
        let Some(mut shown) = shown else { return };
        let labels: Vec<(Kind, String)> = KINDS
            .into_iter()
            .map(|k| {
                (
                    k,
                    format!("{} ({})", kind_label(k), group_digits(table.counts[k as usize])),
                )
            })
            .collect();
        let labels: Vec<(Kind, &str)> = labels.iter().map(|(k, l)| (*k, l.as_str())).collect();
        if widgets::segmented(ui, t, &mut shown, &labels) {
            *preview = Some(shown);
        }
        ui.add_space(8.0);
        row_grid(ui, t, table, shown);
    });
}

fn row_grid(ui: &mut Ui, t: &Tokens, table: &Table, kind: Kind) {
    let rows: Vec<&Row> = table.rows.iter().filter(|r| r.kind == kind).collect();
    ScrollArea::horizontal().id_salt("data_rows").show(ui, |ui| {
        egui::Grid::new("data_grid")
            .striped(true)
            .spacing(vec2(22.0, 8.0))
            .show(ui, |ui| {
                for (name, _) in &table.columns {
                    ui.label(widgets::muted(t, *name).size(11.5));
                }
                ui.end_row();
                for r in &rows {
                    for (target, source) in &r.cells {
                        match kind {
                            Kind::Insert => {
                                ui.label(RichText::new(*source).monospace());
                            }
                            Kind::Delete => {
                                ui.label(RichText::new(*target).monospace().color(t.danger));
                            }
                            Kind::Update if target == source => {
                                ui.label(widgets::muted(t, *source).monospace());
                            }
                            // Old above new, so that wide rows stay narrow.
                            Kind::Update => {
                                ui.vertical(|ui| {
                                    ui.label(widgets::muted(t, *target).monospace().strikethrough());
                                    ui.label(RichText::new(*source).monospace().strong().color(t.warning));
                                });
                            }
                        }
                    }
                    ui.end_row();
                }
            });
    });
    ui.add_space(6.0);
    let total = group_digits(table.counts[kind as usize]);
    ui.label(widgets::muted(
        t,
        trf(
            "Showing {n} of {total} rows",
            &[("n", &rows.len().to_string()), ("total", &total)],
        ),
    ));
}

pub(crate) fn data_sync_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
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
    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        icons::show(ui, Icon::Warning, 13.0, t.warning);
        let text = tr("Click dummy: example data, nothing is read or changed.");
        ui.label(RichText::new(text).color(t.warning));
        if c.applied {
            ui.add_space(14.0);
            icons::show(ui, Icon::Check, 13.0, t.success);
            ui.label(tr("Applied (example)."));
        }
    });
    if go {
        c.show_example();
    }
    if c.result.is_none() {
        start_page(ui, t);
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
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(footer_rect.shrink2(vec2(12.0, 6.0)))
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.label(summary(inserts, updates, deletes, tables));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(tables > 0, |ui| {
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
        let dialect = dbcraft_sql::Dialect::MySql;
        header(ui, t, Icon::Query, t.accent, tr("SQL (example)"));
        ui.label(widgets::muted(
            t,
            tr("The first statements of each kind. Large comparisons are not listed in full."),
        ));
        ui.add_space(6.0);
        sql_view(
            ui,
            t,
            "INSERT INTO `coupons` (`id`, `code`, `percent`, `valid_until`)\n  VALUES (1217, 'WINTER27', 15, '2027-02-28');\n\
             UPDATE `coupons` SET `percent` = 20, `valid_until` = '2026-12-31' WHERE `id` = 88;",
            dialect,
        );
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
        ui.label(widgets::muted(
            t,
            tr("Each table is changed in one transaction: an error leaves that table as it was. Referenced tables come first."),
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
            if let Some(Tab::DataSync(c)) = self.tabs.get_mut(self.active) {
                c.applied = true;
            }
            out = Outcome::Close;
        }
        out
    }

    /// The example as a scene, for screenshots and UI tests.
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
            c.show_example();
        }
    }
}
