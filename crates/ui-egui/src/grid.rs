//! Data grid: the table data tab (editable when the table has a key) and the read-only
//! result grid of the query tab. Only visible rows are drawn.

use dbcraft_i18n::{tr, trf};
use egui::{
    Align, Align2, CornerRadius, FontId, Id, Key, Layout, Margin, Rect, RichText, Sense, Stroke, TextEdit, Ui, pos2,
    vec2,
};

use dbcraft_core::{ObjectPath, ResultSet, TableInfo, Value};
use dbcraft_sql::Dialect;

use crate::app::{AfterUnsaved, App, Completion, DataTab, Tab};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::group_digits;
use crate::widgets;

pub const ROW_H: f32 = 24.0;
/// Characters of a cell that are laid out.
const CELL_CHARS: usize = 300;
const HEADER_H: f32 = 40.0;
/// Narrowest row-number column; it grows with the widest row number.
const GUTTER_MIN: f32 = 26.0;
/// Width of the change marker at the left edge of a changed row.
const MARK_W: f32 = 3.0;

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
    /// The edit ended with Tab (`true`) or Shift+Tab (`false`): continue in the next cell.
    pub tab: Option<bool>,
    /// Chosen in the row's context menu (acts on the cursor cell or row).
    pub copy: Option<CopyKind>,
    /// "Open in editor…" for the cell under the pointer.
    pub open_editor: Option<(usize, usize)>,
}

/// What to copy from a grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    Value,
    /// The row, tab-separated (pastes into spreadsheets).
    Row,
    AllCsv,
    AllJson,
    /// INSERT statements (data tabs, which know their table).
    RowInsert,
    AllInsert,
}

/// `INSERT INTO t (cols) VALUES (…);` per row (rules: `dbcraft_sql::export`).
fn insert_text(path: &ObjectPath, d: Dialect, columns: &[String], rows: &[&Vec<Value>]) -> String {
    rows.iter()
        .map(|row| export::insert_statement(path, d, columns, &[row.as_slice()]))
        .collect::<Vec<_>>()
        .join("\n")
}

use dbcraft_sql::export::{self, json_value, plain};

fn csv_field(s: &str) -> String {
    export::csv_field(s, ',')
}

/// Like [`plain`] for copies that are pasted into spreadsheets.
fn pasted(v: &Value) -> String {
    match v {
        Value::Text(t) => export::formula_safe(t).into_owned(),
        v => plain(v),
    }
}

/// Text for the clipboard.
pub fn copy_text(
    kind: CopyKind,
    columns: &[String],
    rows: &[Vec<Value>],
    cursor: Option<(usize, usize)>,
    insert_into: Option<(&ObjectPath, Dialect)>,
) -> Option<String> {
    match kind {
        CopyKind::RowInsert => {
            let (path, d) = insert_into?;
            let row = rows.get(cursor?.0)?;
            Some(insert_text(path, d, columns, &[row]))
        }
        CopyKind::AllInsert => {
            let (path, d) = insert_into?;
            Some(insert_text(path, d, columns, &rows.iter().collect::<Vec<_>>()))
        }
        CopyKind::Value => {
            let (r, c) = cursor?;
            rows.get(r).and_then(|row| row.get(c)).map(plain)
        }
        CopyKind::Row => {
            let (r, _) = cursor?;
            rows.get(r).map(|row| {
                row.iter()
                    .map(|v| pasted(v).replace(['\t', '\n', '\r'], " "))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
        }
        CopyKind::AllCsv => {
            let mut out = columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",");
            for row in rows {
                out.push('\n');
                out.push_str(&row.iter().map(|v| csv_field(&pasted(v))).collect::<Vec<_>>().join(","));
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
    /// The row menu offers "Open in editor…" (data tabs).
    pub value_editor: bool,
    /// Table for "Copy as INSERT" (data tabs).
    pub insert_into: Option<(&'a ObjectPath, Dialect)>,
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
        value_editor,
        insert_into,
    } = *spec;
    let mut out = GridOut::default();
    // Row numbers: only as wide as the widest label (the last rows have the longest).
    let label_font = FontId::proportional(11.0);
    let widest = std::iter::once(0)
        .chain(nrows.saturating_sub(64)..nrows)
        .map(|r| {
            ui.painter()
                .layout_no_wrap(row_label(r), label_font.clone(), t.text_muted)
                .size()
                .x
        })
        .fold(0.0, f32::max);
    let gutter = (widest + 16.0).max(GUTTER_MIN).ceil();
    let total_w = gutter + cols.iter().map(|c| c.width).sum::<f32>();
    let mono = FontId::monospace(12.5);
    let picker_key = Id::unique((id, "date-picker-rect"));
    // Focus goes to the editor once, when editing starts. Requesting it every frame would
    // take it back from Enter and from clicks elsewhere, so the edit could never end.
    let focus_key = Id::unique((id, "editing-focus"));
    let edit_pos = editing.as_ref().map(|(r, c, _)| (*r, *c));
    // Marked as done only once the field is really drawn (it may first need scrolling to).
    let focus_now = match edit_pos {
        Some(pos) => ui.data(|d| d.get_temp::<(usize, usize)>(focus_key)) != Some(pos),
        None => {
            ui.data_mut(|d| d.remove::<(usize, usize)>(focus_key));
            false
        }
    };
    // Keep the cursor cell in view when it moves (keyboard, Tab, new row): the offsets found
    // in one frame are applied in the next.
    let seen_key = Id::unique((id, "cursor-seen"));
    let jump_key = Id::unique((id, "scroll-jump"));
    let moved = ui.data(|d| d.get_temp::<Option<(usize, usize)>>(seen_key)) != Some(cursor);
    ui.data_mut(|d| d.insert_temp(seen_key, cursor));
    let (jump_v, jump_h) = ui
        .data_mut(|d| d.remove_temp::<(Option<f32>, Option<f32>)>(jump_key))
        .unwrap_or((None, None));
    let mut want: (Option<f32>, Option<f32>) = (None, None);
    let mut h_area = egui::ScrollArea::horizontal().id_salt((id, "h")).auto_shrink(false);
    if let Some(x) = jump_h {
        h_area = h_area.horizontal_scroll_offset(x);
    }
    h_area.show(ui, |ui| {
        let width = total_w.max(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        // Header.
        let (hr, _) = ui.allocate_exact_size(vec2(width, HEADER_H), Sense::hover());
        let p = ui.painter();
        p.rect_filled(hr, CornerRadius::ZERO, t.surface_alt);
        p.line_segment([hr.left_bottom(), hr.right_bottom()], Stroke::new(1.0, t.border));
        let mut x = hr.left() + gutter;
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
                ui.add_space(gutter);
                ui.label(widgets::muted(t, tr("No rows")));
            });
            return;
        }
        let mut v_area = egui::ScrollArea::vertical().id_salt((id, "v")).auto_shrink(false);
        if let Some(y) = jump_v {
            v_area = v_area.vertical_scroll_offset(y);
        }
        v_area.show_rows(ui, ROW_H, nrows, |ui, range| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let clip_x = ui.clip_rect().x_range();
            if moved && let Some((cr, cc)) = cursor {
                // Rows (the first and last in range may be cut off): above → to the top,
                // below → fully into view (`range` counts cut-off rows, hence the margin of 3).
                let visible = range.len().max(4);
                if cr <= range.start && cr > 0 {
                    want.0 = Some(cr as f32 * ROW_H);
                } else if cr + 1 >= range.end {
                    want.0 = Some(cr.saturating_sub(visible - 3) as f32 * ROW_H);
                }
                // Columns: content x of the cell against the visible part right of the
                // row numbers.
                let left = gutter + cols.iter().take(cc).map(|c| c.width).sum::<f32>();
                let right = left + cols.get(cc).map_or(0.0, |c| c.width);
                let origin = ui.max_rect().left();
                let offset = clip_x.min - origin;
                let view = clip_x.max - clip_x.min;
                if left < offset + gutter {
                    want.1 = Some((left - gutter).max(0.0));
                } else if right > offset + view {
                    want.1 = Some(right - view);
                }
            }
            for r in range {
                let (rr, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                let m = mark(r);
                let label = row_label(r);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Row, true, trf("Row {n}", &[("n", &label)])));
                // Unsaved changes stand out: tinted row, coloured bar at the left edge,
                // and a coloured row number (new rows are numbered "*", deleted ones
                // are struck through).
                let mark_col = match m {
                    RowMark::Edited => Some(t.warning),
                    RowMark::New => Some(t.success),
                    RowMark::Deleted => Some(t.danger),
                    RowMark::None => None,
                };
                let bg = match m {
                    RowMark::Deleted => Some(t.danger.gamma_multiply(0.20)),
                    RowMark::New => Some(t.success.gamma_multiply(0.20)),
                    RowMark::Edited => Some(t.warning.gamma_multiply(0.09)),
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
                if let Some(c) = mark_col {
                    ui.painter().rect_filled(
                        Rect::from_min_size(rr.left_top(), vec2(MARK_W, ROW_H)),
                        CornerRadius::ZERO,
                        c,
                    );
                }
                ui.painter().text(
                    pos2(rr.left() + gutter - 8.0, rr.center().y),
                    Align2::RIGHT_CENTER,
                    &label,
                    label_font.clone(),
                    mark_col.unwrap_or(t.text_muted),
                );
                let mut x = rr.left() + gutter;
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
                        // lock_focus: Tab moves to the next cell instead of leaving the grid.
                        // The field stays inside the row: other controls are higher than that.
                        let field = cr.shrink(1.0);
                        let te = ui
                            .scope(|ui| {
                                ui.spacing_mut().interact_size.y = field.height();
                                ui.put(
                                    field,
                                    TextEdit::singleline(&mut **buf)
                                        .font(mono.clone())
                                        .margin(Margin::symmetric(6, 2))
                                        .desired_width(cr.width())
                                        .lock_focus(true),
                                )
                            })
                            .inner
                            .labelled_by(resp.id);
                        // Date and time columns get a calendar below the cell. A click in
                        // it keeps the edit going (the field gets its focus back).
                        let picker =
                            date_kind(&c.ty).map(|with_time| date_picker(ui, t, (id, r, ci), cr, buf, with_time));
                        let picked = picker.is_some_and(|(_, used)| used);
                        let picker = picker.map(|(rect, _)| rect);
                        let over_picker = |ui: &Ui| {
                            let last: Option<Rect> = ui.data(|d| d.get_temp(picker_key));
                            let pos = ui.input(|i| i.pointer.latest_pos());
                            last.or(picker).zip(pos).is_some_and(|(r, p)| r.contains(p))
                        };
                        ui.data_mut(|d| {
                            if let Some(rect) = picker {
                                d.insert_temp(picker_key, rect);
                            } else {
                                d.remove::<Rect>(picker_key);
                            }
                        });
                        // Keys first: Enter or Tab keeps the value, Escape drops it.
                        let active = te.has_focus() || te.lost_focus();
                        let (esc, enter, tab, shift) = ui.input(|i| {
                            (
                                i.key_pressed(Key::Escape),
                                i.key_pressed(Key::Enter),
                                i.key_pressed(Key::Tab),
                                i.modifiers.shift,
                            )
                        });
                        if active && esc {
                            out.cancel = true;
                        } else if active && tab {
                            out.commit = true;
                            out.tab = Some(!shift);
                        } else if active && enter {
                            out.commit = true;
                        } else if focus_now || picked || (te.lost_focus() && over_picker(ui)) {
                            // Editing starts, or the calendar was used or clicked: the field
                            // (re)takes the keyboard focus. A clicked calendar button takes the
                            // focus later in this frame, so then ask again in the next one.
                            te.request_focus();
                            ui.data_mut(|d| {
                                if picked {
                                    d.remove::<(usize, usize)>(focus_key);
                                } else {
                                    d.insert_temp(focus_key, (r, ci));
                                }
                            });
                        } else if te.lost_focus() {
                            // Clicked somewhere else: keep the value.
                            out.commit = true;
                        }
                        continue;
                    }
                    let (text, style) = cell(r, ci);
                    if style == CellStyle::Edited {
                        ui.painter()
                            .rect_filled(cr.shrink(1.0), CornerRadius::same(3), t.warning.gamma_multiply(0.30));
                    }
                    let col = match style {
                        CellStyle::Null => t.text_muted,
                        _ if m == RowMark::Deleted => t.text_muted,
                        _ => t.text,
                    };
                    // A column shows a fraction of this; laying out whole long texts is slow.
                    let text: String = text.lines().next().unwrap_or("").chars().take(CELL_CHARS).collect();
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
                    if value_editor {
                        if ui.button(tr("Open in editor…")).clicked() {
                            out.open_editor = cursor.or(Some((r, 0)));
                            ui.close();
                        }
                        ui.separator();
                    }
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
                    if insert_into.is_some() {
                        for (kind, label) in [
                            (CopyKind::RowInsert, tr("Copy row as INSERT")),
                            (CopyKind::AllInsert, tr("Copy all as INSERT")),
                        ] {
                            if ui.button(label).clicked() {
                                out.copy = Some(kind);
                                ui.close();
                            }
                        }
                    }
                });
            }
        });
    });
    if want != (None, None) {
        ui.data_mut(|d| d.insert_temp(jump_key, want));
        ui.ctx().request_repaint();
    }
    out
}

/// What a new row's cell shows before it is set.
fn not_set_text(col: Option<&dbcraft_core::ColumnInfo>) -> String {
    match col {
        Some(c) if c.auto => tr("(auto)").into(),
        Some(c) if !c.default.is_empty() && !c.default.eq_ignore_ascii_case("NULL") => {
            trf("(default: {value})", &[("value", &c.default)])
        }
        Some(c) if c.nullable => "NULL".into(),
        _ => String::new(),
    }
}

// ---- date picker --------------------------------------------------------------------------

/// `Some(with_time)` for date and date-time columns.
pub fn date_kind(ty: &str) -> Option<bool> {
    let t = ty.trim().to_ascii_lowercase();
    if t == "date" {
        Some(false)
    } else if t.starts_with("datetime") || t.starts_with("smalldatetime") || t.starts_with("timestamp") {
        Some(true)
    } else {
        None
    }
}

/// Date part and the rest (time) of a cell text like `2026-12-15 10:00:00`.
fn split_date(text: &str) -> (Option<jiff::civil::Date>, String) {
    let s = text.trim();
    let (d, rest) = match s.find([' ', 'T']) {
        Some(i) => (s.get(..i).unwrap_or(""), s.get(i + 1..).unwrap_or("").trim()),
        None => (s, ""),
    };
    (d.parse::<jiff::civil::Date>().ok(), rest.to_string())
}

/// The text for a picked day; the time already typed is kept.
pub fn with_date(text: &str, day: jiff::civil::Date, with_time: bool) -> String {
    if !with_time {
        return day.to_string();
    }
    let (_, time) = split_date(text);
    let time = if time.is_empty() { "00:00:00".to_string() } else { time };
    format!("{day} {time}")
}

fn month_name(m: i8) -> &'static str {
    match m {
        1 => tr("January"),
        2 => tr("February"),
        3 => tr("March"),
        4 => tr("April"),
        5 => tr("May"),
        6 => tr("June"),
        7 => tr("July"),
        8 => tr("August"),
        9 => tr("September"),
        10 => tr("October"),
        11 => tr("November"),
        _ => tr("December"),
    }
}

/// Calendar below an edited date cell. Picking a day writes it into `buf` (the time typed in
/// the field stays). Returns the calendar's rect, so a click in it does not end the edit, and
/// whether one of its buttons was used (the field then takes the keyboard focus back).
fn date_picker(
    ui: &Ui,
    t: &Tokens,
    salt: (&str, usize, usize),
    cell: Rect,
    buf: &mut String,
    with_time: bool,
) -> (Rect, bool) {
    let base = Id::unique((salt, "date-picker"));
    let mut used = false;
    let (picked, _) = split_date(buf);
    let today = jiff::ZonedDateTime::now().date();
    let start = picked.unwrap_or(today);
    let (mut year, mut month): (i16, i8) = ui.data(|d| d.get_temp(base)).unwrap_or((start.year(), start.month()));
    // Below the cell, or above it when the window ends first (height from the last frame).
    let last_h = ui.data(|d| d.get_temp::<f32>(base.with("h"))).unwrap_or(300.0);
    let below = cell.bottom() + 2.0 + last_h <= ui.ctx().content_rect().bottom();
    let (pivot, pos) = if below {
        (Align2::LEFT_TOP, cell.left_bottom() + vec2(0.0, 2.0))
    } else {
        (Align2::LEFT_BOTTOM, cell.left_top() - vec2(0.0, 2.0))
    };
    let area = egui::Area::new(base.with("area"))
        .order(egui::Order::Foreground)
        .pivot(pivot)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                ui.horizontal(|ui| {
                    if icons::button(ui, t, Icon::ChevronLeft, tr("Previous month")).clicked() {
                        (year, month) = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
                        used = true;
                    }
                    ui.add_sized(
                        [150.0, 28.0],
                        egui::Label::new(RichText::new(format!("{} {year}", month_name(month))).strong()),
                    );
                    if icons::button(ui, t, Icon::ChevronRight, tr("Next month")).clicked() {
                        (year, month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
                        used = true;
                    }
                });
                let Ok(first) = jiff::civil::Date::new(year, month, 1) else {
                    return;
                };
                let offset = i32::from(first.weekday().to_monday_zero_offset());
                let days = i32::from(first.days_in_month());
                egui::Grid::new(base.with("days"))
                    .spacing(vec2(2.0, 2.0))
                    .show(ui, |ui| {
                        for wd in [
                            tr("Mon"),
                            tr("Tue"),
                            tr("Wed"),
                            tr("Thu"),
                            tr("Fri"),
                            tr("Sat"),
                            tr("Sun"),
                        ] {
                            ui.add_sized([28.0, 18.0], egui::Label::new(widgets::muted(t, wd).size(11.0)));
                        }
                        ui.end_row();
                        for cell in 0..42 {
                            let day = cell - offset + 1;
                            match i8::try_from(day).ok().filter(|d| (1..=days).contains(&i32::from(*d))) {
                                Some(d) => {
                                    let Ok(date) = jiff::civil::Date::new(year, month, d) else {
                                        continue;
                                    };
                                    let mut text = RichText::new(d.to_string());
                                    if date == today {
                                        text = text.strong().color(t.accent);
                                    }
                                    let b = ui
                                        .add_sized([28.0, 24.0], egui::Button::selectable(picked == Some(date), text))
                                        .on_hover_text(date.to_string());
                                    if b.clicked() {
                                        *buf = with_date(buf, date, with_time);
                                        used = true;
                                    }
                                }
                                None => {
                                    ui.label("");
                                }
                            }
                            if cell % 7 == 6 {
                                ui.end_row();
                            }
                        }
                    });
                ui.horizontal(|ui| {
                    if with_time {
                        if ui.button(tr("Now")).clicked() {
                            *buf = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S").to_string();
                            used = true;
                        }
                        ui.label(widgets::muted(t, tr("Type the time in the field")).size(11.0));
                    } else if ui.button(tr("Today")).clicked() {
                        *buf = today.to_string();
                        used = true;
                    }
                });
            });
        });
    ui.data_mut(|d| {
        d.insert_temp(base, (year, month));
        d.insert_temp(base.with("h"), area.response.rect.height());
    });
    (area.response.rect, used)
}

// ---- data tab ---------------------------------------------------------------------------

/// Apply the typed WHERE text: the server evaluates it (the demo database understands a
/// subset and says so).
/// Tab / Shift+Tab without editing: along the cells, wrapping into the next row. At the first
/// and last cell, and while a control has the focus, Tab moves the focus as usual. Runs before
/// the widgets are drawn, or one of them would take the focus first.
pub fn tab_key(app: &mut App, ui: &mut Ui) {
    if app.dialog.is_some() || app.palette.is_some() || ui.ctx().memory(|m| m.focused()).is_some() {
        return;
    }
    let Some(Tab::Data(d)) = app.tabs.get_mut(app.active) else {
        return;
    };
    let (Some((r, c)), Some(rs), None) = (d.cursor, d.rows.as_ref(), d.editing.as_ref()) else {
        return;
    };
    let nrows = rs.rows.len() + d.new_rows.len();
    let Some(last) = rs.columns.len().checked_sub(1) else {
        return;
    };
    let step = ui.input_mut(|inp| {
        // Shift first: a key asked for without modifiers also matches with Shift held.
        let back = inp.modifiers.shift;
        let next = match (back, c) {
            (false, c) if c < last => Some((r, c + 1)),
            (false, _) => (r + 1 < nrows).then_some((r + 1, 0)),
            (true, 0) => r.checked_sub(1).map(|r| (r, last)),
            (true, c) => Some((r, c - 1)),
        };
        let modifiers = if back {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        };
        next.filter(|_| inp.consume_key(modifiers, Key::Tab))
    });
    if let Some(next) = step {
        d.cursor = Some(next);
        // egui already read the Tab as "focus the next control": take that back.
        ui.ctx().memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
}

/// The WHERE field: suggests the table's columns and a few operators while typing.
fn filter_field(
    ui: &mut Ui,
    t: &Tokens,
    i: usize,
    d: &mut DataTab,
    dialect: Dialect,
    table: Option<&TableInfo>,
    label: egui::Id,
) -> egui::Response {
    let id = egui::Id::unique(("filter", i));
    let mut accept = None;
    if ui.memory(|m| m.has_focus(id)) && crate::editor::completion_keys(ui, &mut d.completion) {
        accept = d.completion.take();
    }
    if let Some(c) = accept {
        crate::editor::insert_completion(ui, id, &mut d.filter, &c);
    }
    let width = ui.available_width() - 190.0;
    let out = TextEdit::singleline(&mut d.filter)
        .id(id)
        .font(FontId::monospace(12.5))
        .hint_text("status = 'paid'")
        .desired_width(width)
        .show(ui);
    let r = (*out.response).clone().labelled_by(label);
    if std::mem::take(&mut d.focus_filter) {
        r.request_focus();
    }
    let cursor = out.cursor_range.map(|c| c.primary);
    if r.changed()
        && let Some(cur) = cursor
    {
        let byte = d
            .filter
            .char_indices()
            .nth(cur.index.into())
            .map_or(d.filter.len(), |(b, _)| b);
        d.completion = filter_completion(&d.filter, byte, dialect, table);
    }
    let mut over_popup = false;
    if let (Some(c), Some(cur)) = (d.completion.as_mut(), cursor) {
        let pos = out.galley_pos + out.galley.pos_from_cursor(cur).left_bottom().to_vec2() + egui::vec2(0.0, 6.0);
        let (chosen, layer) =
            crate::editor::completion_popup(ui, t, egui::Id::unique(("filter_completion", i)), c, pos);
        over_popup = ui
            .input(|inp| inp.pointer.interact_pos())
            .is_some_and(|p| ui.ctx().layer_id_at(p) == Some(layer));
        if let Some(k) = chosen {
            c.selected = k;
            r.request_focus();
            if let Some(c) = d.completion.take() {
                crate::editor::insert_completion(ui, id, &mut d.filter, &c);
            }
        }
    }
    if d.completion.is_some() {
        if ui.memory(|m| m.has_focus(id)) {
            // Tab and Esc belong to the list, not to the focus handling.
            let filter = egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
        } else if !over_popup {
            d.completion = None;
        }
    }
    r
}

/// Suggestions for the WHERE text at byte `cursor`; none inside quotes or behind a number.
fn filter_completion(text: &str, cursor: usize, dialect: Dialect, table: Option<&TableInfo>) -> Option<Completion> {
    let before = text.get(..cursor)?;
    let mut quote = None;
    for c in before.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '[' => quote = Some(']'),
                _ => {}
            },
        }
    }
    let word = before
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default();
    if quote.is_some() || word.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut names: Vec<(String, &'static str)> = table
        .into_iter()
        .flat_map(|t| &t.columns)
        .map(|c| {
            let plain = c.name.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
                && !c.name.starts_with(|ch: char| ch.is_ascii_digit())
                && !dbcraft_sql::keywords(dialect).any(|k| k.eq_ignore_ascii_case(&c.name));
            let name = if plain {
                c.name.clone()
            } else {
                dbcraft_sql::quote_ident(&c.name, dialect)
            };
            (name, "column")
        })
        .collect();
    names.extend(
        [
            "AND", "OR", "NOT", "LIKE", "IN", "IS", "NULL", "BETWEEN", "TRUE", "FALSE",
        ]
        .map(|k| (k.to_string(), "keyword")),
    );
    // A word typed in full is left alone, so that Enter applies the filter.
    let done = names.iter().any(|(n, _)| n.eq_ignore_ascii_case(word));
    if done {
        return None;
    }
    crate::editor::complete(text, cursor, &names, 1)
}

pub fn apply_filter(app: &mut App) {
    if matches!(app.active_tab(), Some(Tab::Data(_))) {
        app.guarded(AfterUnsaved::Filter { tab: app.active });
    }
}

pub fn data_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Data(d)) = app.tabs.get(i) else { return };
    let obj = d.obj.clone();
    let Some(conn) = app.conn(obj.conn).cloned() else {
        return;
    };
    let dialect = app.dialect(obj.conn);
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
                // Without an estimate a full page means there may be more.
                let full = matches!(app.tabs.get(i), Some(Tab::Data(d)) if d.page_rows() as u64 >= d.page_size);
                let has_next = pages.map_or(full, |p| page + 1 < p);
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
                    let r = filter_field(ui, t, i, d, dialect, table.as_ref(), wl);
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        apply = true;
                    }
                    if widgets::secondary(ui, t, tr("Apply")).clicked() {
                        apply = true;
                    }
                    if widgets::secondary(ui, t, tr("Clear")).clicked() {
                        d.filter.clear();
                        d.completion = None;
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
                            Some(Some(Some(v))) => (v.clone(), CellStyle::Normal),
                            Some(Some(None)) => ("NULL".into(), CellStyle::Null),
                            // Not set: say what the server will put there.
                            _ => (not_set_text(table.columns.get(c)), CellStyle::Null),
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
                value_editor: true,
                insert_into: Some((&table.path, dialect)),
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
                .flatten()
                .unwrap_or_default()
        }
    };
    // Cells edited in place: not binary data, not values the page has cut (they would be
    // written back cut), not several lines, not generated columns. Those open the editor.
    let in_place = |d: &DataTab, r: usize, c: usize| -> bool {
        if table.columns.get(c).is_some_and(|col| !col.generated.is_empty()) {
            return false;
        }
        if current(d, r, c).contains('\n') {
            return false;
        }
        if r < n_existing && !d.edits.contains_key(&(r, c)) {
            return match rs.rows.get(r).and_then(|row| row.get(c)) {
                Some(Value::Bytes { .. }) => false,
                Some(v) => !is_cut(d, v),
                None => true,
            };
        }
        true
    };
    let mut open_value: Option<(usize, usize)> = out.open_editor;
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
                // Passing through a cell without typing leaves it to the server's default.
                if !(cell.is_none() && buf.is_empty()) {
                    *cell = Some(Some(buf));
                }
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
    // Tab / Shift+Tab: on to the next (previous) cell, wrapping into the next (previous) row.
    if let (Some(forward), Some((r, c))) = (out.tab, editing_pos)
        && !cols.is_empty()
    {
        let last = cols.len() - 1;
        let next = match (forward, c) {
            (true, c) if c < last => Some((r, c + 1)),
            (true, _) => (r + 1 < nrows).then_some((r + 1, 0)),
            (false, 0) => r.checked_sub(1).map(|r| (r, last)),
            (false, c) => Some((r, c - 1)),
        };
        if let Some((nr, nc)) = next {
            d.cursor = Some((nr, nc));
            // Cells for the editor are passed over by Tab (the cursor stays on them).
            if !d.deleted.contains(&nr) && in_place(d, nr, nc) {
                let v = current(d, nr, nc);
                d.editing = Some((nr, nc, v));
            }
        } else {
            d.cursor = Some((r, c));
        }
    }
    let mut notice: Option<&str> = None;
    if let Some(kind) = out.copy {
        let insert = matches!(kind, CopyKind::RowInsert | CopyKind::AllInsert);
        if insert && rs.cells_cut {
            // Cut values would make wrong statements.
            notice = Some(tr(
                "Some values on this page are cut; INSERT statements would be incomplete",
            ));
        } else if let Some(text) = copy_text(
            kind,
            &rs.columns,
            &rs.rows,
            out.clicked.or(d.cursor),
            Some((&table.path, dialect)),
        ) {
            ui.ctx().copy_text(text);
        }
    }
    if let Some((r, c)) = out.clicked {
        d.cursor = Some((r, c));
        if d.editing.as_ref().is_some_and(|(er, ec, _)| (*er, *ec) != (r, c)) {
            d.editing = None;
        }
    }
    if let Some((r, c)) = out.double {
        d.cursor = Some((r, c));
        if !in_place(d, r, c) {
            open_value = Some((r, c));
        } else if editable && !d.deleted.contains(&r) {
            let v = current(d, r, c);
            d.editing = Some((r, c, v));
        }
    }
    let sort_to = out.header.map(|c| match d.sort {
        Some((sc, true)) if sc == c => Some((c, false)),
        Some((sc, false)) if sc == c => None,
        _ => Some((c, true)),
    });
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
            // Shift+Enter opens any cell in the editor.
            let editor = inp.consume_key(egui::Modifiers::SHIFT, Key::Enter);
            let edit =
                inp.consume_key(egui::Modifiers::NONE, Key::Enter) || inp.consume_key(egui::Modifiers::NONE, Key::F2);
            let copy = inp.consume_key(egui::Modifiers::COMMAND, Key::C);
            (dx, dy, (edit, editor), copy)
        });
        let (edit, editor) = edit;
        if editor && let Some(cell) = d.cursor {
            open_value = Some(cell);
        }
        if (dx != 0 || dy != 0) && nrows > 0 {
            let (r, c) = d.cursor.unwrap_or((0, 0));
            let nr = (r as i64 + dy).clamp(0, nrows as i64 - 1) as usize;
            let nc = (c as i64 + dx).clamp(0, cols.len() as i64 - 1) as usize;
            d.cursor = Some((nr, nc));
        }
        if edit && let Some((r, c)) = d.cursor {
            if !in_place(d, r, c) {
                open_value = Some((r, c));
            } else if editable && !d.deleted.contains(&r) {
                let v = current(d, r, c);
                d.editing = Some((r, c, v));
            }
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
    // Sorting loads other rows: with pending changes it asks first.
    if let Some(sort) = sort_to {
        app.guarded(AfterUnsaved::Sort { tab: i, sort });
    }
    if let Some((r, c)) = open_value {
        app.open_value(i, r, c);
    }
    if let Some(n) = notice {
        app.notify(n);
    }
}

/// A value the data page cut to its size limit (it ends with "…" at the limit).
pub fn is_cut(d: &DataTab, v: &Value) -> bool {
    let limit = dbcraft_core::Limits::default().max_cell_bytes;
    d.rows.as_ref().is_some_and(|rs| rs.cells_cut)
        && matches!(v, Value::Text(s) | Value::Dec(s) | Value::DateTime(s) if s.len() >= limit && s.ends_with('…'))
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
        value_editor: false,
        insert_into: None,
    };
    let out = grid(ui, t, &spec, None);
    if let Some((r, c)) = out.clicked.or(out.double) {
        *cursor = Some((r as u64, c));
    }
    let cur = cursor.map(|(r, c)| (r as usize, c));
    if let Some(kind) = out.copy
        && let Some(text) = copy_text(kind, &rs.columns, &rs.rows, cur, None)
    {
        ui.ctx().copy_text(text);
    }
    // Ctrl+C copies the value under the cursor (unless someone types).
    if !ui.ctx().text_edit_focused()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::C))
        && let Some(text) = copy_text(CopyKind::Value, &rs.columns, &rs.rows, cur, None)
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
            copy_text(CopyKind::Value, &cols, &rows, Some((0, 2)), None).as_deref(),
            Some("0.10")
        );
        assert_eq!(
            copy_text(CopyKind::Row, &cols, &rows, Some((1, 0)), None).as_deref(),
            Some("2\t\t19.90")
        );
        assert_eq!(
            copy_text(CopyKind::AllCsv, &cols, &rows, None, None).as_deref(),
            Some("id,note,total\n1,\"a, \"\"b\"\"\",0.10\n2,,19.90")
        );
        let json = copy_text(CopyKind::AllJson, &cols, &rows, None, None).unwrap_or_default();
        assert!(
            json.contains("\"total\": \"0.10\"") && json.contains("\"note\": null"),
            "{json}"
        );
        assert_eq!(copy_text(CopyKind::Value, &cols, &rows, None, None), None);
        // INSERT: only where the table is known; quotes doubled, NULL bare, decimals exact.
        let path = ObjectPath::new("shop", "", "orders");
        assert_eq!(copy_text(CopyKind::RowInsert, &cols, &rows, Some((0, 0)), None), None);
        assert_eq!(
            copy_text(CopyKind::AllInsert, &cols, &rows, None, Some((&path, Dialect::MySql))).as_deref(),
            Some(
                "INSERT INTO `orders` (`id`, `note`, `total`) VALUES (1, 'a, \"b\"', 0.10);\n\
                 INSERT INTO `orders` (`id`, `note`, `total`) VALUES (2, NULL, 19.90);"
            )
        );
    }
}
