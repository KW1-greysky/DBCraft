//! Data grid: the table data tab (editable when the table has a key) and the read-only
//! result grid of the query tab. Only visible rows are drawn.

use dbcraft_i18n::{tr, trf};
use egui::{
    Align, Align2, CornerRadius, FontId, Id, Key, Layout, Margin, Rect, RichText, Sense, Stroke, TextEdit, Ui, pos2,
    vec2,
};

use crate::app::{App, DataTab, Filter, FilterOp, Tab};
use crate::demo::{self, Cell, Table};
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

pub fn cell_text(c: &Cell) -> (String, CellStyle) {
    match c {
        Cell::Null => ("NULL".into(), CellStyle::Null),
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
                                te.request_focus();
                                if te.lost_focus() {
                                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                                        out.cancel = true;
                                    } else {
                                        out.commit = true;
                                    }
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
                            } else if resp.clicked() {
                                out.clicked = Some((r, ci));
                            }
                        }
                    }
                });
        });
    out
}

// ---- data tab ---------------------------------------------------------------------------

/// Parse the WHERE field of the data tab into the subset the clickdummy understands.
pub fn apply_filter(app: &mut App) {
    let i = app.active;
    let table = match app.tabs.get(i) {
        Some(Tab::Data(d)) => app.table(&d.obj).cloned(),
        _ => None,
    };
    let Some(table) = table else { return };
    let Some(Tab::Data(d)) = app.tabs.get_mut(i) else {
        return;
    };
    d.rows_dirty = true;
    d.cursor = None;
    let f = d.filter.trim();
    if f.is_empty() {
        d.applied = None;
        d.filter_error = None;
        return;
    }
    match parse_filter(f, &table) {
        Some(filter) => {
            d.applied = Some(filter);
            d.filter_error = None;
        }
        None => {
            d.applied = None;
            d.filter_error = Some(
                tr("The clickdummy understands only: column = value, <>, <, >, LIKE '%x%', IS NULL, IS NOT NULL")
                    .into(),
            );
        }
    }
}

fn parse_filter(f: &str, table: &Table) -> Option<Filter> {
    let f = f.trim().trim_end_matches(';');
    let name_end = f.find(|c: char| c.is_whitespace() || "=<>!".contains(c))?;
    let name = f
        .get(..name_end)?
        .trim_matches(|c| c == '`' || c == '[' || c == ']' || c == '"');
    let column = table.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))?;
    let rest = f.get(name_end..)?.trim();
    let up = rest.to_ascii_uppercase();
    let (op, value) = if up == "IS NULL" {
        (FilterOp::IsNull, "")
    } else if up == "IS NOT NULL" {
        (FilterOp::NotNull, "")
    } else if up.starts_with("LIKE ") {
        (FilterOp::Like, rest.get(5..)?)
    } else if let Some(v) = rest.strip_prefix("<>").or(rest.strip_prefix("!=")) {
        (FilterOp::Ne, v)
    } else if let Some(v) = rest.strip_prefix('=') {
        (FilterOp::Eq, v)
    } else if let Some(v) = rest.strip_prefix('<') {
        (FilterOp::Lt, v)
    } else {
        (FilterOp::Gt, rest.strip_prefix('>')?)
    };
    let value = value.trim();
    let value = value
        .strip_prefix(['\'', 'N'])
        .map(|v| v.trim_start_matches('\''))
        .unwrap_or(value)
        .trim_end_matches('\'')
        .to_string();
    if matches!(op, FilterOp::IsNull | FilterOp::NotNull) || !value.is_empty() {
        Some(Filter { column, op, value })
    } else {
        None
    }
}

fn matches(f: &Filter, c: &Cell) -> bool {
    let text = c.display();
    let num = |s: &str| s.parse::<f64>().ok();
    match f.op {
        FilterOp::IsNull => *c == Cell::Null,
        FilterOp::NotNull => *c != Cell::Null,
        _ if *c == Cell::Null => false,
        FilterOp::Eq => text.eq_ignore_ascii_case(&f.value),
        FilterOp::Ne => !text.eq_ignore_ascii_case(&f.value),
        FilterOp::Lt | FilterOp::Gt => {
            let ord = match (num(&text), num(&f.value)) {
                (Some(a), Some(b)) => a.partial_cmp(&b),
                _ => Some(text.as_str().cmp(f.value.as_str())),
            };
            ord == Some(if f.op == FilterOp::Lt {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            })
        }
        FilterOp::Like => {
            let hay = text.to_lowercase();
            let pat = f.value.to_lowercase();
            let parts: Vec<&str> = pat.split('%').collect();
            let mut at = 0usize;
            for (k, part) in parts.iter().enumerate() {
                if part.is_empty() {
                    continue;
                }
                match hay.get(at..).and_then(|h| h.find(part)) {
                    Some(p) if k == 0 && p != 0 => return false,
                    Some(p) => at += p + part.len(),
                    None => return false,
                }
            }
            parts.last().is_none_or(|l| l.is_empty()) || at == hay.len()
        }
    }
}

fn compute_rows(d: &mut DataTab, table: &Table) {
    let start = d.page * d.page_size;
    let end = (start + d.page_size).min(table.rows);
    let col_name = |i: usize| table.columns.get(i).map(|c| c.name.as_str()).unwrap_or("");
    let mut rows: Vec<u64> = (start..end)
        .filter(|r| {
            d.applied
                .as_ref()
                .is_none_or(|f| matches(f, &demo::cell(&table.name, col_name(f.column), *r)))
        })
        .collect();
    if let Some((c, asc)) = d.sort {
        let name = col_name(c);
        rows.sort_by(|a, b| {
            let (x, y) = (demo::cell(&table.name, name, *a), demo::cell(&table.name, name, *b));
            let o = match (&x, &y) {
                (Cell::Int(p), Cell::Int(q)) => p.cmp(q),
                _ => match (x.display().parse::<f64>(), y.display().parse::<f64>()) {
                    (Ok(p), Ok(q)) => p.total_cmp(&q),
                    _ => x.display().cmp(&y.display()),
                },
            };
            if asc { o } else { o.reverse() }
        });
    }
    d.rows = rows;
    d.rows_dirty = false;
}

pub fn data_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Data(d)) = app.tabs.get(i) else { return };
    let obj = d.obj.clone();
    let Some(table) = app.table(&obj).cloned() else {
        ui.label(tr("Table not found"));
        return;
    };
    let Some(conn) = app.conns.get(obj.conn).cloned() else {
        return;
    };
    let dialect = conn.kind.dialect();
    let editable = table.columns.iter().any(|c| c.pk);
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
            let pending = match app.tabs.get(i) {
                Some(Tab::Data(d)) => d.pending(),
                _ => 0,
            };
            if pending > 0 {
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
                let pages = table.rows.div_ceil(1000).max(1);
                if icons::button_ex(ui, t, Icon::ChevronRight, tr("Next page"), false, page + 1 < pages).clicked() {
                    app.run("data.nextPage");
                }
                ui.label(
                    widgets::muted(
                        t,
                        trf(
                            "Page {page} of {pages}",
                            &[("page", &(page + 1).to_string()), ("pages", &group_digits(pages))],
                        ),
                    )
                    .size(12.0),
                );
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
                if let Some(e) = &d.filter_error {
                    ui.label(RichText::new(e).color(t.danger).size(12.0));
                }
            });
    }
    if apply {
        apply_filter(app);
    }

    if !editable {
        egui::Frame::new()
            .fill(t.warning.gamma_multiply(0.12))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    icons::show(ui, Icon::Lock, 14.0, t.warning);
                    ui.label(
                        RichText::new(tr(
                            "Read only: this table has no primary or unique key, so changed rows could not be found again safely.",
                        ))
                        .size(12.5),
                    );
                });
            });
    }

    let Some(Tab::Data(d)) = app.tabs.get_mut(i) else {
        return;
    };
    if d.rows_dirty {
        compute_rows(d, &table);
    }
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
    let n_existing = d.rows.len();
    let nrows = n_existing + d.new_rows.len();
    let rows = d.rows.clone();
    let row_of = |r: usize| rows.get(r).copied();
    let cursor = d.cursor.and_then(|(id, c)| {
        if id >= u64::MAX / 2 {
            Some(((id - u64::MAX / 2) as usize + n_existing, c))
        } else {
            rows.iter().position(|x| *x == id).map(|p| (p, c))
        }
    });
    let editing_pos = d.editing.as_ref().and_then(|(id, c, _)| {
        if *id >= u64::MAX / 2 {
            Some(((*id - u64::MAX / 2) as usize + n_existing, *c))
        } else {
            rows.iter().position(|x| x == id).map(|p| (p, *c))
        }
    });
    let mut edit_buf = d.editing.as_ref().map(|(_, _, s)| s.clone()).unwrap_or_default();
    let edits = d.edits.clone();
    let new_rows = d.new_rows.clone();
    let deleted = d.deleted.clone();
    let sort = d.sort;
    let tname = table.name.clone();
    let colnames: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();

    let footer_h = 28.0;
    let grid_h = (ui.available_height() - footer_h).max(60.0);
    let mut out = GridOut::default();
    ui.allocate_ui(vec2(ui.available_width(), grid_h), |ui| {
        let id = format!("data{i}");
        let spec = GridSpec {
            id: &id,
            cols: &cols,
            nrows,
            row_label: &|r| match row_of(r) {
                Some(id) => group_digits(id + 1),
                None => "*".into(),
            },
            cell: &|r, c| match row_of(r) {
                Some(id) => match edits.get(&(id, c)) {
                    Some(Some(v)) => (v.clone(), CellStyle::Edited),
                    Some(None) => ("NULL".into(), CellStyle::Edited),
                    None => cell_text(&demo::cell(&tname, colnames.get(c).map_or("", String::as_str), id)),
                },
                None => match new_rows.get(r - n_existing).and_then(|row| row.get(c)) {
                    Some(Some(v)) => (v.clone(), CellStyle::Normal),
                    _ => ("NULL".into(), CellStyle::Null),
                },
            },
            mark: &|r| match row_of(r) {
                Some(id) if deleted.contains(&id) => RowMark::Deleted,
                Some(id) if edits.keys().any(|(er, _)| *er == id) => RowMark::Edited,
                Some(_) => RowMark::None,
                None => RowMark::New,
            },
            cursor,
            sort,
        };
        out = grid(ui, t, &spec, editing_pos.map(|(r, c)| (r, c, &mut edit_buf)));
    });

    // Apply grid interaction.
    let Some(Tab::Data(d)) = app.tabs.get_mut(i) else {
        return;
    };
    let id_of = |r: usize| -> u64 {
        match rows.get(r) {
            Some(id) => *id,
            None => u64::MAX / 2 + (r - n_existing) as u64,
        }
    };
    if let Some((_, _, buf)) = d.editing.as_mut() {
        *buf = edit_buf;
    }
    if out.commit
        && let Some((id, c, buf)) = d.editing.take()
    {
        if id >= u64::MAX / 2 {
            let k = (id - u64::MAX / 2) as usize;
            if let Some(cell) = d.new_rows.get_mut(k).and_then(|row| row.get_mut(c)) {
                *cell = Some(buf);
            }
        } else {
            let orig = demo::cell(&table.name, colnames.get(c).map_or("", String::as_str), id).display();
            if orig == buf {
                d.edits.remove(&(id, c));
            } else {
                d.edits.insert((id, c), Some(buf));
            }
        }
    }
    if out.cancel {
        d.editing = None;
    }
    if let Some((r, c)) = out.clicked {
        d.cursor = Some((id_of(r), c));
        if d.editing
            .as_ref()
            .is_some_and(|(id, ec, _)| (*id, *ec) != (id_of(r), c))
        {
            d.editing = None;
        }
    }
    if let Some((r, c)) = out.double {
        let id = id_of(r);
        d.cursor = Some((id, c));
        if editable && !d.deleted.contains(&id) {
            let current = if id >= u64::MAX / 2 {
                new_rows
                    .get(r - n_existing)
                    .and_then(|row| row.get(c))
                    .cloned()
                    .flatten()
                    .unwrap_or_default()
            } else {
                match d.edits.get(&(id, c)) {
                    Some(v) => v.clone().unwrap_or_default(),
                    None => demo::cell(&table.name, colnames.get(c).map_or("", String::as_str), id).display(),
                }
            };
            d.editing = Some((id, c, current));
        }
    }
    if let Some(c) = out.header {
        d.sort = match d.sort {
            Some((sc, true)) if sc == c => Some((c, false)),
            Some((sc, false)) if sc == c => None,
            _ => Some((c, true)),
        };
        d.rows_dirty = true;
    }
    // Keyboard: arrows move the cell cursor, Enter/F2 edits, Ctrl+C copies.
    let typing = ui.ctx().text_edit_focused();
    if !typing && d.editing.is_none() && !overlay {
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
            let (r, c) = cursor.unwrap_or((0, 0));
            let nr = (r as i64 + dy).clamp(0, nrows as i64 - 1) as usize;
            let nc = (c as i64 + dx).clamp(0, cols.len() as i64 - 1) as usize;
            d.cursor = Some((id_of(nr), nc));
        }
        if edit
            && editable
            && let Some((id, c)) = d.cursor
            && id < u64::MAX / 2
        {
            let current = match d.edits.get(&(id, c)) {
                Some(v) => v.clone().unwrap_or_default(),
                None => demo::cell(&table.name, colnames.get(c).map_or("", String::as_str), id).display(),
            };
            d.editing = Some((id, c, current));
        }
        if copy
            && let Some((id, c)) = d.cursor
            && id < u64::MAX / 2
        {
            let v = demo::cell(&table.name, colnames.get(c).map_or("", String::as_str), id).display();
            ui.ctx().copy_text(v);
        }
    }

    // Footer: position, total and the statement the real app would send.
    let start = d.page * d.page_size;
    let shown = d.rows.len();
    let q = |s: &str| dbcraft_sql::quote_ident(s, dialect);
    let mut sql = match dialect {
        dbcraft_sql::Dialect::MySql => format!("SELECT * FROM {}", q(&table.name)),
        dbcraft_sql::Dialect::MsSql => format!("SELECT * FROM {}.{}", q(&obj.schema), q(&table.name)),
    };
    if let Some(f) = d.applied.as_ref().filter(|_| !d.filter.trim().is_empty()) {
        let _ = f;
        sql.push_str(&format!(" WHERE {}", d.filter.trim()));
    }
    let order = match d.sort {
        Some((c, asc)) => format!(
            "{} {}",
            q(colnames.get(c).map_or("", String::as_str)),
            if asc { "ASC" } else { "DESC" }
        ),
        None => table
            .columns
            .iter()
            .find(|c| c.pk)
            .map(|c| q(&c.name))
            .unwrap_or_else(|| "1".into()),
    };
    match dialect {
        dbcraft_sql::Dialect::MySql => sql.push_str(&format!(" ORDER BY {order} LIMIT {} OFFSET {start}", d.page_size)),
        dbcraft_sql::Dialect::MsSql => sql.push_str(&format!(
            " ORDER BY {order} OFFSET {start} ROWS FETCH NEXT {} ROWS ONLY",
            d.page_size
        )),
    }
    let summary = if d.applied.is_some() {
        trf(
            "{n} matching rows on this page (demo filter)",
            &[("n", &group_digits(shown as u64))],
        )
    } else {
        trf(
            "Rows {from}–{to} of about {total}",
            &[
                ("from", &group_digits(start + 1)),
                ("to", &group_digits(start + shown as u64)),
                ("total", &group_digits(table.rows)),
            ],
        )
    };
    egui::Frame::new()
        .fill(t.surface_alt)
        .inner_margin(Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), footer_h));
            ui.horizontal_centered(|ui| {
                ui.label(widgets::muted(t, summary).size(12.0));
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

/// Read-only grid for query results.
pub fn result_grid(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    columns: &[String],
    rows: &[Vec<Cell>],
    cursor: &mut Option<(u64, usize)>,
) {
    let cols: Vec<ColSpec> = columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let ty = rows
                .first()
                .and_then(|r| r.get(i))
                .map(|c| match c {
                    Cell::Int(_) => "int",
                    Cell::Dec(_) => "decimal",
                    Cell::DateTime(_) => "datetime",
                    Cell::Bool(_) => "bit",
                    Cell::Bytes(_) => "blob",
                    _ => "varchar",
                })
                .unwrap_or("varchar");
            ColSpec {
                name: name.clone(),
                ty: ty.to_string(),
                pk: false,
                width: width_for(name, ty),
            }
        })
        .collect();
    let cur = cursor.map(|(r, c)| (r as usize, c));
    let spec = GridSpec {
        id,
        cols: &cols,
        nrows: rows.len(),
        row_label: &|r| group_digits(r as u64 + 1),
        cell: &|r, c| {
            rows.get(r)
                .and_then(|row| row.get(c))
                .map_or(("".into(), CellStyle::Normal), cell_text)
        },
        mark: &|_| RowMark::None,
        cursor: cur,
        sort: None,
    };
    let out = grid(ui, t, &spec, None);
    if let Some((r, c)) = out.clicked.or(out.double) {
        *cursor = Some((r as u64, c));
    }
}
