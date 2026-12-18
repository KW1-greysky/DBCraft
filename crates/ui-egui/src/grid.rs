//! Data grid: the table data tab (editable when the table has a key) and the read-only
//! result grid of the query tab. Only visible rows are drawn.

use dbcraft_i18n::{tr, trf};
use egui::{
    Align, Align2, CornerRadius, FontId, Id, Key, Layout, Margin, Rect, RichText, Sense, Stroke, TextEdit, Ui, pos2,
    vec2,
};

use dbcraft_core::{ResultSet, TableInfo, Value};

use crate::app::{App, DataTab, Tab};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::group_digits;
use crate::widgets;

pub const ROW_H: f32 = 24.0;
const HEADER_H: f32 = 40.0;
const GUTTER: f32 = 56.0;

pub struct ColSpec {
    pub name: String,
    pub ty: String,
    pub pk: bool,
    pub width: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RowMark {
    None,
    Edited,
    New,
    Deleted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CellStyle {
    Normal,
    Numeric,
    Null,
    Edited,
}

#[derive(Default)]
pub struct GridOut {
    pub clicked: Option<(usize, usize)>,
    pub double: Option<(usize, usize)>,
    pub header: Option<usize>,
    pub commit: bool,
    pub cancel: bool,
    /// Chosen in the row's context menu (acts on the cursor cell or row).
    pub copy: Option<CopyKind>,
}

/// What to copy from a grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    Value,
    /// The row, tab-separated (pastes into spreadsheets).
    Row,
    AllCsv,
    AllJson,
}

fn plain(v: &Value) -> String {
    if v.is_null() { String::new() } else { v.display() }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// JSON value of a cell. Exact numbers (DECIMAL) stay strings, never through f64.
fn json_value(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Int(i) => (*i).into(),
        Value::UInt(u) => (*u).into(),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Bool(b) => (*b).into(),
        other => other.display().into(),
    }
}

/// Text for the clipboard.
pub fn copy_text(
    kind: CopyKind,
    columns: &[String],
    rows: &[Vec<Value>],
    cursor: Option<(usize, usize)>,
) -> Option<String> {
    match kind {
        CopyKind::Value => {
            let (r, c) = cursor?;
            rows.get(r).and_then(|row| row.get(c)).map(plain)
        }
        CopyKind::Row => {
            let (r, _) = cursor?;
            rows.get(r).map(|row| {
                row.iter()
                    .map(|v| plain(v).replace(['\t', '\n', '\r'], " "))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
        }
        CopyKind::AllCsv => {
            let mut out = columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",");
            for row in rows {
                out.push('\n');
                out.push_str(&row.iter().map(|v| csv_field(&plain(v))).collect::<Vec<_>>().join(","));
            }
            Some(out)
        }
        CopyKind::AllJson => {
            let list: Vec<serde_json::Value> = rows
                .iter()
                .map(|row| {
                    let obj: serde_json::Map<String, serde_json::Value> =
                        columns.iter().cloned().zip(row.iter().map(json_value)).collect();
                    serde_json::Value::Object(obj)
                })
                .collect();
            serde_json::to_string_pretty(&list).ok()
        }
    }
}

/// Column width from the SQL type: numbers narrow, dates medium, text wide.
pub fn width_for(name: &str, ty: &str) -> f32 {
    let t = ty.to_ascii_lowercase();
    let base: f32 = if t.contains("int") || t.starts_with("bit") {
        84.0
    } else if t.starts_with("decimal") || t.starts_with("numeric") || t.starts_with("money") {
        104.0
    } else if t.contains("date") || t.contains("time") {
        156.0
    } else if t.starts_with("char(") {
        72.0
    } else if t.contains("json") || t.contains("max") || t == "text" || t.contains("blob") {
        240.0
    } else {
        176.0
    };
    base.max(name.chars().count() as f32 * 8.0 + 36.0)
}

pub fn cell_text(c: &Value) -> (String, CellStyle) {
    match c {
        Value::Null => ("NULL".into(), CellStyle::Null),
        c if c.is_numeric() => (c.display(), CellStyle::Numeric),
        c => (c.display(), CellStyle::Normal),
    }
}

/// What a grid shows; rows are display indices `0..nrows`.
pub struct GridSpec<'a> {
    pub id: &'a str,
    pub cols: &'a [ColSpec],
    pub nrows: usize,
    pub row_label: &'a dyn Fn(usize) -> String,
    pub cell: &'a dyn Fn(usize, usize) -> (String, CellStyle),
    pub mark: &'a dyn Fn(usize) -> RowMark,
    pub cursor: Option<(usize, usize)>,
    pub sort: Option<(usize, bool)>,
}

/// Generic virtualised grid. `editing` is the cell being edited and its text buffer.
pub fn grid(ui: &mut Ui, t: &Tokens, spec: &GridSpec<'_>, mut editing: Option<(usize, usize, &mut String)>) -> GridOut {
    let GridSpec {
        id,
        cols,
        nrows,
        row_label,
        cell,
        mark,
        cursor,
        sort,
    } = *spec;
    let mut out = GridOut::default();
    let total_w = GUTTER + cols.iter().map(|c| c.width).sum::<f32>();
    let mono = FontId::monospace(12.5);
    // Focus goes to the editor once, when editing starts. Requesting it every frame would
    // take it back from Enter and from clicks elsewhere, so the edit could never end.
    let focus_key = Id::unique((id, "editing-focus"));
    let edit_pos = editing.as_ref().map(|(r, c, _)| (*r, *c));
    let focus_now = match edit_pos {
        Some(pos) => {
            let last: Option<(usize, usize)> = ui.data(|d| d.get_temp(focus_key));
            ui.data_mut(|d| d.insert_temp(focus_key, pos));
            last != Some(pos)
        }
        None => {
            ui.data_mut(|d| d.remove::<(usize, usize)>(focus_key));
            false
        }
    };
    egui::ScrollArea::horizontal()
        .id_salt((id, "h"))
        .auto_shrink(false)
        .show(ui, |ui| {
            let width = total_w.max(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            // Header.
            let (hr, _) = ui.allocate_exact_size(vec2(width, HEADER_H), Sense::hover());
            let p = ui.painter();
            p.rect_filled(hr, CornerRadius::ZERO, t.surface_alt);
            p.line_segment([hr.left_bottom(), hr.right_bottom()], Stroke::new(1.0, t.border));
            let mut x = hr.left() + GUTTER;
            for (ci, c) in cols.iter().enumerate() {
                let r = Rect::from_min_size(pos2(x, hr.top()), vec2(c.width, HEADER_H));
                let resp = ui.interact(r, Id::unique((id, "hdr", ci)), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ColumnHeader, true, &c.name));
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::ZERO, t.row_hover);
                }
                if resp.clicked() {
                    out.header = Some(ci);
                }
                let clip = ui.painter().with_clip_rect(r.shrink2(vec2(6.0, 0.0)));
                let mut tx = r.left() + 8.0;
                if c.pk {
                    icons::paint(
                        ui,
                        Rect::from_min_size(pos2(tx, r.top() + 6.0), vec2(12.0, 12.0)),
                        Icon::Key,
                        t.warning,
                    );
                    tx += 16.0;
                }
                clip.text(
                    pos2(tx, r.top() + 12.0),
                    Align2::LEFT_CENTER,
                    &c.name,
                    FontId::proportional(12.5),
                    t.text,
                );
                clip.text(
                    pos2(r.left() + 8.0, r.top() + 29.0),
                    Align2::LEFT_CENTER,
                    &c.ty,
                    FontId::proportional(10.5),
                    t.text_muted,
                );
                if let Some((sc, asc)) = sort
                    && sc == ci
                {
                    icons::paint(
                        ui,
                        Rect::from_center_size(pos2(r.right() - 12.0, r.top() + 12.0), vec2(11.0, 11.0)),
                        if asc { Icon::ChevronUp } else { Icon::ChevronDown },
                        t.accent,
                    );
                }
                ui.painter()
                    .line_segment([r.right_top(), r.right_bottom()], Stroke::new(1.0, t.border));
                x += c.width;
            }

            if nrows == 0 {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.add_space(GUTTER);
                    ui.label(widgets::muted(t, tr("No rows")));
                });
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt((id, "v"))
                .auto_shrink(false)
                .show_rows(ui, ROW_H, nrows, |ui, range| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    let clip_x = ui.clip_rect().x_range();
                    for r in range {
                        let (rr, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                        let m = mark(r);
                        let label = row_label(r);
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Row, true, trf("Row {n}", &[("n", &label)]))
                        });
                        let bg = match m {
                            RowMark::Deleted => Some(t.danger.gamma_multiply(0.10)),
                            RowMark::New => Some(t.success.gamma_multiply(0.10)),
                            _ if cursor.is_some_and(|(cr, _)| cr == r) => Some(t.row_selected.gamma_multiply(0.5)),
                            _ if resp.hovered() => Some(t.row_hover),
                            _ => None,
                        };
                        if let Some(bg) = bg {
                            ui.painter().rect_filled(rr, CornerRadius::ZERO, bg);
                        }
                        ui.painter().line_segment(
                            [rr.left_bottom(), rr.right_bottom()],
                            Stroke::new(1.0, t.border.gamma_multiply(0.6)),
                        );
                        // Gutter: row number and the change marker (symbol and colour).
                        let (sym, scol) = match m {
                            RowMark::Edited => (Some(Icon::Design), t.warning),
                            RowMark::New => (Some(Icon::Plus), t.success),
                            RowMark::Deleted => (Some(Icon::Minus), t.danger),
                            RowMark::None => (None, t.text_muted),
                        };
                        if let Some(icon) = sym {
                            icons::paint(
                                ui,
                                Rect::from_center_size(pos2(rr.left() + 11.0, rr.center().y), vec2(11.0, 11.0)),
                                icon,
                                scol,
                            );
                        }
                        ui.painter().text(
                            pos2(rr.left() + GUTTER - 8.0, rr.center().y),
                            Align2::RIGHT_CENTER,
                            &label,
                            FontId::proportional(11.0),
                            t.text_muted,
                        );
                        let mut x = rr.left() + GUTTER;
                        let mut hit = None;
                        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
                        for (ci, c) in cols.iter().enumerate() {
                            let cr = Rect::from_min_size(pos2(x, rr.top()), vec2(c.width, ROW_H));
                            x += c.width;
                            if pointer.is_some_and(|p| cr.x_range().contains(p.x)) {
                                hit = Some(ci);
                            }
                            if cr.right() < clip_x.min || cr.left() > clip_x.max {
                                continue;
                            }
                            if let Some((er, ec, buf)) = editing.as_mut()
                                && *er == r
                                && *ec == ci
                            {
                                let te = ui
                                    .put(
                                        cr.shrink(1.0),
                                        TextEdit::singleline(&mut **buf)
                                            .font(mono.clone())
                                            .margin(Margin::symmetric(6, 3))
                                            .desired_width(cr.width()),
                                    )
                                    .labelled_by(resp.id);
                                if focus_now {
                                    te.request_focus();
                                }
                                // Enter or leaving the field keeps the value, Escape drops it.
                                let active = te.has_focus() || te.lost_focus();
                                if active && ui.input(|i| i.key_pressed(Key::Escape)) {
                                    out.cancel = true;
                                } else if (active && ui.input(|i| i.key_pressed(Key::Enter))) || te.lost_focus() {
                                    out.commit = true;
                                }
                                continue;
                            }
                            let (text, style) = cell(r, ci);
                            if style == CellStyle::Edited {
                                ui.painter().rect_filled(
                                    cr.shrink(1.0),
                                    CornerRadius::same(3),
                                    t.warning.gamma_multiply(0.16),
                                );
                            }
                            let col = match style {
                                CellStyle::Null => t.text_muted,
                                _ if m == RowMark::Deleted => t.text_muted,
                                _ => t.text,
                            };
                            let text = text.lines().next().unwrap_or("").to_string();
                            let clip = ui.painter().with_clip_rect(cr.shrink2(vec2(6.0, 0.0)));
                            let font = if style == CellStyle::Null {
                                FontId::proportional(11.5)
                            } else {
                                mono.clone()
                            };
                            let (pos, align) = if style == CellStyle::Numeric {
                                (pos2(cr.right() - 8.0, cr.center().y), Align2::RIGHT_CENTER)
                            } else {
                                (pos2(cr.left() + 8.0, cr.center().y), Align2::LEFT_CENTER)
                            };
                            let tr_rect = clip.text(pos, align, &text, font, col);
                            if m == RowMark::Deleted {
                                clip.line_segment(
                                    [tr_rect.left_center(), tr_rect.right_center()],
                                    Stroke::new(1.0, t.danger),
                                );
                            }
                            if cursor == Some((r, ci)) {
                                ui.painter().rect_stroke(
                                    cr.shrink(1.0),
                                    CornerRadius::same(3),
                                    Stroke::new(1.5, t.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            ui.painter().line_segment(
                                [cr.right_top(), cr.right_bottom()],
                                Stroke::new(1.0, t.border.gamma_multiply(0.5)),
                            );
                        }
                        if let Some(ci) = hit {
                            if resp.double_clicked() {
                                out.double = Some((r, ci));
                            } else if resp.clicked() || resp.secondary_clicked() {
                                out.clicked = Some((r, ci));
                            }
                        }
                        resp.context_menu(|ui| {
                            ui.set_min_width(200.0);
                            for (kind, label) in [
                                (CopyKind::Value, tr("Copy value")),
                                (CopyKind::Row, tr("Copy row (tab-separated)")),
                                (CopyKind::AllCsv, tr("Copy all as CSV")),
                                (CopyKind::AllJson, tr("Copy all as JSON")),
                            ] {
                                if ui.button(label).clicked() {
                                    out.copy = Some(kind);
                                    ui.close();
                                }
                            }
                        });
                    }
                });
        });
    out
}

// ---- data tab ---------------------------------------------------------------------------

/// Apply the typed WHERE text: the server evaluates it (the demo database understands a
/// subset and says so).
pub fn apply_filter(app: &mut App) {
    if let Some(Tab::Data(d)) = app.tabs.get_mut(app.active) {
        d.applied_filter = d.filter.trim().to_string();
        d.page = 0;
        d.clear_changes();
        d.reload();
    }
}

pub fn data_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Data(d)) = app.tabs.get(i) else { return };
    let obj = d.obj.clone();
    let Some(conn) = app.conn(obj.conn).cloned() else {
        return;
    };
    let table = app.table(&obj).cloned();
    let total = app.estimated_rows(&obj);
    let keys: Vec<usize> = table.as_ref().map(TableInfo::key_columns).unwrap_or_default();
    let editable = !keys.is_empty();
    // Grid keys only when no dialog or palette has the keyboard.
    let overlay = app.dialog.is_some() || app.palette.is_some();

    // Toolbar.
    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (icon, label, id) in [
                (Icon::Refresh, tr("Refresh"), "data.refresh"),
                (Icon::Filter, tr("Filter"), "data.filter"),
            ] {
                if icons::tool(ui, t, icon, label, app.enabled(id)).clicked() {
                    app.run(id);
                }
            }
            widgets::vsep(ui, t);
            for (icon, label, id) in [
                (Icon::Plus, tr("Row"), "data.addRow"),
                (Icon::Minus, tr("Delete"), "data.deleteRow"),
            ] {
                if icons::tool(ui, t, icon, label, app.enabled(id)).clicked() {
                    app.run(id);
                }
            }
            if ui
                .add_enabled(
                    app.enabled("data.setNull"),
                    egui::Button::new(RichText::new("NULL").size(11.5).monospace()).frame(false),
                )
                .on_hover_text(tr("Set to NULL"))
                .clicked()
            {
                app.run("data.setNull");
            }
            widgets::vsep(ui, t);
            let (pending, applying) = match app.tabs.get(i) {
                Some(Tab::Data(d)) => (d.pending(), d.apply_req.is_some()),
                _ => (0, false),
            };
            if applying {
                ui.spinner();
                ui.label(widgets::muted(t, tr("Applying …")).size(12.0));
            } else if pending > 0 {
                ui.add_space(4.0);
                if widgets::primary(ui, t, &trf("Apply {n} changes…", &[("n", &pending.to_string())])).clicked() {
                    app.run("data.apply");
                }
                ui.add_space(4.0);
                if widgets::secondary(ui, t, tr("Discard")).clicked() {
                    app.run("data.discard");
                }
            } else {
                ui.label(widgets::muted(t, tr("No changes")).size(12.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let page = match app.tabs.get(i) {
                    Some(Tab::Data(d)) => d.page,
                    _ => 0,
                };
                let pages = total.map(|n| n.div_ceil(1000).max(1));
                let has_next = pages.is_none_or(|p| page + 1 < p);
                if icons::button_ex(ui, t, Icon::ChevronRight, tr("Next page"), false, has_next).clicked() {
                    app.run("data.nextPage");
                }
                let label = match pages {
                    Some(p) => trf(
                        "Page {page} of {pages}",
                        &[("page", &group_digits(page + 1)), ("pages", &group_digits(p))],
                    ),
                    None => trf("Page {page}", &[("page", &group_digits(page + 1))]),
                };
                ui.label(widgets::muted(t, label).size(12.0));
                if icons::button_ex(ui, t, Icon::ChevronLeft, tr("Previous page"), false, page > 0).clicked() {
                    app.run("data.prevPage");
                }
                if conn.production {
                    ui.add_space(8.0);
                    widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                }
            });
        });
    });

    // Filter bar.
    let mut apply = false;
    if let Some(Tab::Data(d)) = app.tabs.get_mut(i)
        && d.filter_open
    {
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let wl = ui
                        .label(RichText::new("WHERE").monospace().color(t.syntax.keyword).strong())
                        .id;
                    let r = ui
                        .add(
                            TextEdit::singleline(&mut d.filter)
                                .font(FontId::monospace(12.5))
                                .hint_text("status = 'paid'")
                                .desired_width(ui.available_width() - 190.0),
                        )
                        .labelled_by(wl);
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        apply = true;
                    }
                    if widgets::secondary(ui, t, tr("Apply")).clicked() {
                        apply = true;
                    }
                    if widgets::secondary(ui, t, tr("Clear")).clicked() {
                        d.filter.clear();
                        apply = true;
                    }
                });
            });
    }
    if apply {
        apply_filter(app);
    }

    let error = match app.tabs.get(i) {
        Some(Tab::Data(d)) => d.error.clone(),
        _ => None,
    };
    if let Some(e) = &error {
        banner(ui, Icon::Warning, t.danger, e);
    }
    if table.is_some() && !editable {
        banner(
            ui,
            Icon::Lock,
            t.warning,
            tr("Read only: this table has no primary or unique key, so changed rows could not be found again safely."),
        );
    }

    let Some(Tab::Data(d)) = app.tabs.get_mut(i) else {
        return;
    };
    let loading = d.req.is_some() || (d.rows.is_none() && error.is_none());
    let (Some(table), Some(rs)) = (table, d.rows.clone()) else {
        if loading {
            ui.add_space(20.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.spinner();
                ui.label(tr("Loading …"));
            });
        }
        return;
    };
    let cols: Vec<ColSpec> = table
        .columns
        .iter()
        .map(|c| ColSpec {
            name: c.name.clone(),
            ty: c.ty.clone(),
            pk: c.pk,
            width: width_for(&c.name, &c.ty),
        })
        .collect();
    let n_existing = rs.rows.len();
    let nrows = n_existing + d.new_rows.len();
    let mut edit_buf = d.editing.as_ref().map(|(_, _, s)| s.clone()).unwrap_or_default();
    let editing_pos = d.editing.as_ref().map(|(r, c, _)| (*r, *c));
    let start = d.page * d.page_size;
    let footer_h = 28.0;
    let grid_h = (ui.available_height() - footer_h).max(60.0);
    let mut out = GridOut::default();
    {
        let (edits, new_rows, deleted) = (&d.edits, &d.new_rows, &d.deleted);
        ui.allocate_ui(vec2(ui.available_width(), grid_h), |ui| {
            let id = format!("data{i}");
            let spec = GridSpec {
                id: &id,
                cols: &cols,
                nrows,
                row_label: &|r| {
                    if r < n_existing {
                        group_digits(start + r as u64 + 1)
                    } else {
                        "*".into()
                    }
                },
                cell: &|r, c| {
                    if r < n_existing {
                        match edits.get(&(r, c)) {
                            Some(Some(v)) => (v.clone(), CellStyle::Edited),
                            Some(None) => ("NULL".into(), CellStyle::Edited),
                            None => rs
                                .rows
                                .get(r)
                                .and_then(|row| row.get(c))
                                .map_or((String::new(), CellStyle::Normal), cell_text),
                        }
                    } else {
                        match new_rows.get(r - n_existing).and_then(|row| row.get(c)) {
                            Some(Some(v)) => (v.clone(), CellStyle::Normal),
                            _ => ("NULL".into(), CellStyle::Null),
                        }
                    }
                },
                mark: &|r| {
                    if r >= n_existing {
                        RowMark::New
                    } else if deleted.contains(&r) {
                        RowMark::Deleted
                    } else if edits.keys().any(|(er, _)| *er == r) {
                        RowMark::Edited
                    } else {
                        RowMark::None
                    }
                },
                cursor: d.cursor,
                sort: d.sort,
            };
            out = grid(ui, t, &spec, editing_pos.map(|(r, c)| (r, c, &mut edit_buf)));
        });
    }

    // Apply grid interaction.
    let current = |d: &DataTab, r: usize, c: usize| -> String {
        if r < n_existing {
            match d.edits.get(&(r, c)) {
                Some(v) => v.clone().unwrap_or_default(),
                None => rs
                    .rows
                    .get(r)
                    .and_then(|row| row.get(c))
                    .map(|v| if v.is_null() { String::new() } else { v.display() })
                    .unwrap_or_default(),
            }
        } else {
            d.new_rows
                .get(r - n_existing)
                .and_then(|row| row.get(c))
                .cloned()
                .flatten()
                .unwrap_or_default()
        }
    };
    if let Some((_, _, buf)) = d.editing.as_mut() {
        *buf = edit_buf;
    }
    // A click on another cell ends the edit like Enter does (the field loses focus only a
    // frame later, when it is no longer drawn).
    let moved = |p: Option<(usize, usize)>| p.is_some_and(|p| editing_pos.is_some_and(|e| e != p));
    let commit = out.commit || (!out.cancel && (moved(out.clicked) || moved(out.double)));
    if commit && let Some((r, c, buf)) = d.editing.take() {
        if r >= n_existing {
            if let Some(cell) = d.new_rows.get_mut(r - n_existing).and_then(|row| row.get_mut(c)) {
                *cell = Some(buf);
            }
        } else {
            let orig = rs.rows.get(r).and_then(|row| row.get(c));
            if orig.is_some_and(|v| !v.is_null() && v.display() == buf) {
                d.edits.remove(&(r, c));
            } else {
                d.edits.insert((r, c), Some(buf));
            }
        }
    }
    if out.cancel {
        d.editing = None;
    }
    if let Some(kind) = out.copy
        && let Some(text) = copy_text(kind, &rs.columns, &rs.rows, out.clicked.or(d.cursor))
    {
        ui.ctx().copy_text(text);
    }
    if let Some((r, c)) = out.clicked {
        d.cursor = Some((r, c));
        if d.editing.as_ref().is_some_and(|(er, ec, _)| (*er, *ec) != (r, c)) {
            d.editing = None;
        }
    }
    if let Some((r, c)) = out.double {
        d.cursor = Some((r, c));
        if editable && !d.deleted.contains(&r) {
            let v = current(d, r, c);
            d.editing = Some((r, c, v));
        }
    }
    if let Some(c) = out.header {
        d.sort = match d.sort {
            Some((sc, true)) if sc == c => Some((c, false)),
            Some((sc, false)) if sc == c => None,
            _ => Some((c, true)),
        };
        d.clear_changes();
        d.reload();
    }
    // Keyboard: arrows move the cell cursor, Enter/F2 edits, Ctrl+C copies.
    let typing = ui.ctx().text_edit_focused();
    // Not in the frame an edit ended: the Enter that ended it must not start it again.
    if !typing && d.editing.is_none() && !overlay && !commit && !out.cancel {
        let (dx, dy, edit, copy) = ui.input_mut(|inp| {
            let mut dx = 0i64;
            let mut dy = 0i64;
            for (k, x, y) in [
                (Key::ArrowRight, 1, 0),
                (Key::ArrowLeft, -1, 0),
                (Key::ArrowDown, 0, 1),
                (Key::ArrowUp, 0, -1),
            ] {
                if inp.consume_key(egui::Modifiers::NONE, k) {
                    dx += x;
                    dy += y;
                }
            }
            let edit =
                inp.consume_key(egui::Modifiers::NONE, Key::Enter) || inp.consume_key(egui::Modifiers::NONE, Key::F2);
            let copy = inp.consume_key(egui::Modifiers::COMMAND, Key::C);
            (dx, dy, edit, copy)
        });
        if (dx != 0 || dy != 0) && nrows > 0 {
            let (r, c) = d.cursor.unwrap_or((0, 0));
            let nr = (r as i64 + dy).clamp(0, nrows as i64 - 1) as usize;
            let nc = (c as i64 + dx).clamp(0, cols.len() as i64 - 1) as usize;
            d.cursor = Some((nr, nc));
        }
        if edit
            && editable
            && let Some((r, c)) = d.cursor
            && !d.deleted.contains(&r)
        {
            let v = current(d, r, c);
            d.editing = Some((r, c, v));
        }
        if copy && let Some((r, c)) = d.cursor {
            ui.ctx().copy_text(current(d, r, c));
        }
    }

    // Footer: position, total and the statement that loaded the page.
    let shown = n_existing as u64;
    let summary = match total {
        _ if !d.applied_filter.is_empty() => trf("{n} matching rows on this page", &[("n", &group_digits(shown))]),
        Some(total) => trf(
            "Rows {from}–{to} of about {total}",
            &[
                ("from", &group_digits(if shown == 0 { 0 } else { start + 1 })),
                ("to", &group_digits(start + shown)),
                ("total", &group_digits(total)),
            ],
        ),
        None => trf("{n} rows", &[("n", &group_digits(shown))]),
    };
    let sql = d.sql.clone();
    egui::Frame::new()
        .fill(t.surface_alt)
        .inner_margin(Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), footer_h));
            ui.horizontal_centered(|ui| {
                ui.label(widgets::muted(t, summary).size(12.0));
                if rs.truncated && d.applied_filter.is_empty() {
                    widgets::badge(ui, t, tr("more rows on the next page"), t.text_muted);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let clip = ui.available_width() - 20.0;
                    ui.add_sized(
                        vec2(clip.max(50.0), 20.0),
                        egui::Label::new(RichText::new(sql).monospace().size(11.5).color(t.text_muted)).truncate(),
                    );
                });
            });
        });
}

fn banner(ui: &mut Ui, icon: Icon, color: egui::Color32, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icons::show(ui, icon, 14.0, color);
                ui.add(egui::Label::new(RichText::new(text).size(12.5)).wrap());
            });
        });
}

/// Read-only grid for query results.
pub fn result_grid(ui: &mut Ui, t: &Tokens, id: &str, rs: &ResultSet, cursor: &mut Option<(u64, usize)>) {
    let cols: Vec<ColSpec> = rs
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let reported = rs.types.get(i).filter(|t| !t.is_empty()).cloned();
            let ty = reported.unwrap_or_else(|| {
                rs.rows
                    .first()
                    .and_then(|r| r.get(i))
                    .map(|c| match c {
                        Value::Int(_) | Value::UInt(_) => "int",
                        Value::Dec(_) | Value::Float(_) => "decimal",
                        Value::DateTime(_) => "datetime",
                        Value::Bool(_) => "bit",
                        Value::Bytes { .. } => "blob",
                        _ => "varchar",
                    })
                    .unwrap_or("varchar")
                    .to_string()
            });
            ColSpec {
                name: name.clone(),
                width: width_for(name, &ty),
                ty,
                pk: false,
            }
        })
        .collect();
    let cur = cursor.map(|(r, c)| (r as usize, c));
    let spec = GridSpec {
        id,
        cols: &cols,
        nrows: rs.rows.len(),
        row_label: &|r| group_digits(r as u64 + 1),
        cell: &|r, c| {
            rs.rows
                .get(r)
                .and_then(|row| row.get(c))
                .map_or((String::new(), CellStyle::Normal), cell_text)
        },
        mark: &|_| RowMark::None,
        cursor: cur,
        sort: None,
    };
    let out = grid(ui, t, &spec, None);
    if let Some((r, c)) = out.clicked.or(out.double) {
        *cursor = Some((r as u64, c));
    }
    let cur = cursor.map(|(r, c)| (r as usize, c));
    if let Some(kind) = out.copy
        && let Some(text) = copy_text(kind, &rs.columns, &rs.rows, cur)
    {
        ui.ctx().copy_text(text);
    }
    // Ctrl+C copies the value under the cursor (unless someone types).
    if !ui.ctx().text_edit_focused()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::C))
        && let Some(text) = copy_text(CopyKind::Value, &rs.columns, &rs.rows, cur)
    {
        ui.ctx().copy_text(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_keep_exact_values_and_escape_csv() {
        let cols = vec!["id".to_string(), "note".to_string(), "total".to_string()];
        let rows = vec![
            vec![Value::Int(1), Value::Text("a, \"b\"".into()), Value::Dec("0.10".into())],
            vec![Value::Int(2), Value::Null, Value::Dec("19.90".into())],
        ];
        assert_eq!(
            copy_text(CopyKind::Value, &cols, &rows, Some((0, 2))).as_deref(),
            Some("0.10")
        );
        assert_eq!(
            copy_text(CopyKind::Row, &cols, &rows, Some((1, 0))).as_deref(),
            Some("2\t\t19.90")
        );
        assert_eq!(
            copy_text(CopyKind::AllCsv, &cols, &rows, None).as_deref(),
            Some("id,note,total\n1,\"a, \"\"b\"\"\",0.10\n2,,19.90")
        );
        let json = copy_text(CopyKind::AllJson, &cols, &rows, None).unwrap_or_default();
        assert!(
            json.contains("\"total\": \"0.10\"") && json.contains("\"note\": null"),
            "{json}"
        );
        assert_eq!(copy_text(CopyKind::Value, &cols, &rows, None), None);
    }
}
