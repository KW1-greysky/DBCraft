//! Entity relationship diagram: the tables of a database as boxes, foreign keys as lines.
//! Read only; the last state and the box positions are kept (see `engine::diagram_cache`).

use std::sync::Arc;

use dbcraft_core::{DiagramData, DiagramTable, ForeignKeyInfo};
use dbcraft_engine::diagram_cache::Place;
use dbcraft_i18n::{tr, trf};
use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Key, Margin, Modifiers, Pos2, Rect, Sense, Shape, Stroke, StrokeKind,
    Ui, UiBuilder, Vec2, pos2, vec2,
};

use crate::app::{App, DiagramTab, ObjRef, Tab};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::widgets;

const HEADER_H: f32 = 28.0;
const ROW_H: f32 = 20.0;
/// Columns listed in a box; the rest is counted.
const MAX_ROWS: usize = 40;
const GAP_X: f32 = 90.0;
const GAP_Y: f32 = 28.0;
/// Zoom levels for drawing: each text size is a set of glyphs, so only a few.
const ZOOMS: [f32; 9] = [0.25, 0.35, 0.5, 0.65, 0.8, 1.0, 1.25, 1.6, 2.0];

/// What the user sees of a diagram.
pub struct View {
    /// Box of each table in diagram coordinates.
    pub boxes: Vec<Rect>,
    pub pan: Vec2,
    pub zoom: f32,
    pub selected: Option<usize>,
    /// Fit everything into the canvas in the next frame.
    pub fit: bool,
    /// The user moved a box: positions are worth keeping.
    pub placed: bool,
}

impl View {
    pub fn new(d: &DiagramData) -> Self {
        let sizes: Vec<Vec2> = d.tables.iter().map(box_size).collect();
        let edges: Vec<(usize, usize)> = links(d).map(|(child, parent, _)| (child, parent)).collect();
        let mut boxes: Vec<Rect> = arrange(&sizes, &edges)
            .into_iter()
            .zip(sizes)
            .map(|(p, s)| Rect::from_min_size(p, s))
            .collect();
        // Boxes of one column get the same width, so that lines start beside all of them.
        let linked: Vec<bool> = (0..boxes.len())
            .map(|i| edges.iter().any(|(c, p)| c != p && (*c == i || *p == i)))
            .collect();
        let columns: Vec<Rect> = boxes.clone();
        for (b, _) in boxes.iter_mut().zip(&linked).filter(|(_, l)| **l) {
            let width = columns
                .iter()
                .zip(&linked)
                .filter(|(o, l)| **l && o.left() == b.left())
                .map(|(o, _)| o.width())
                .fold(b.width(), f32::max);
            b.set_width(width);
        }
        Self {
            boxes,
            pan: Vec2::ZERO,
            zoom: 1.0,
            selected: None,
            fit: true,
            placed: false,
        }
    }

    /// Put boxes where they were; tables without a kept position go below them.
    pub fn place(&mut self, d: &DiagramData, places: &[Place]) {
        if places.is_empty() {
            return;
        }
        let find = |t: &DiagramTable| places.iter().find(|p| p.schema == t.schema && p.table == t.name);
        let mut bottom = f32::MIN;
        for (table, b) in d.tables.iter().zip(&mut self.boxes) {
            if let Some(p) = find(table) {
                *b = Rect::from_min_size(pos2(p.x, p.y), b.size());
                bottom = bottom.max(b.bottom());
                self.placed = true;
            }
        }
        if !self.placed {
            return;
        }
        let mut x = 0.0;
        for (table, b) in d.tables.iter().zip(&mut self.boxes) {
            if find(table).is_none() {
                *b = Rect::from_min_size(pos2(x, bottom + GAP_Y), b.size());
                x += b.width() + GAP_Y;
            }
        }
    }

    /// Take over what the user sees from the view of an older state.
    pub fn keep(&mut self, d: &DiagramData, old: &DiagramData, before: &View) {
        if before.placed {
            self.place(d, &before.places(old));
        }
        (self.pan, self.zoom, self.fit) = (before.pan, before.zoom, before.fit);
        self.selected = before.selected.and_then(|i| old.tables.get(i)).and_then(|was| {
            d.tables
                .iter()
                .position(|t| t.schema == was.schema && t.name == was.name)
        });
    }

    fn places(&self, d: &DiagramData) -> Vec<Place> {
        d.tables
            .iter()
            .zip(&self.boxes)
            .map(|(t, b)| Place {
                schema: t.schema.clone(),
                table: t.name.clone(),
                x: b.min.x,
                y: b.min.y,
            })
            .collect()
    }

    fn scale(&self) -> f32 {
        ZOOMS
            .iter()
            .copied()
            .min_by(|a, b| (a - self.zoom).abs().total_cmp(&(b - self.zoom).abs()))
            .unwrap_or(1.0)
    }

    /// Change the zoom, keeping the point under `at` (relative to the canvas) where it is.
    fn zoom_to(&mut self, zoom: f32, at: Vec2) {
        let before = self.scale();
        self.zoom = zoom.clamp(ZOOMS[0], ZOOMS[ZOOMS.len() - 1]);
        let factor = self.scale() / before;
        self.pan = at - (at - self.pan) * factor;
    }

    /// The next drawing level up or down.
    fn step(&mut self, up: bool, at: Vec2) {
        let now = self.scale();
        let next = if up {
            ZOOMS.iter().copied().find(|z| *z > now)
        } else {
            ZOOMS.iter().copied().rev().find(|z| *z < now)
        };
        self.zoom_to(next.unwrap_or(now), at);
    }

    fn fit_into(&mut self, size: Vec2) {
        let Some(all) = self.boxes.iter().copied().reduce(|a, b| a.union(b)) else {
            return;
        };
        let room = (size - vec2(40.0, 40.0)).max(vec2(100.0, 100.0));
        let wanted = (room.x / all.width().max(1.0)).min(room.y / all.height().max(1.0));
        // Rounded down to a level, so that everything really fits.
        self.zoom = ZOOMS
            .iter()
            .copied()
            .rev()
            .find(|z| *z <= wanted.min(1.0))
            .unwrap_or(ZOOMS[0]);
        self.pan = size / 2.0 - all.center().to_vec2() * self.zoom;
    }
}

fn box_size(t: &DiagramTable) -> Vec2 {
    let chars = |s: &str| s.chars().count() as f32;
    let name = chars(&t.name) * 8.5 + 48.0;
    let columns = t
        .columns
        .iter()
        .map(|c| chars(&c.name) * 7.5 + chars(&c.ty).min(24.0) * 6.5 + 56.0)
        .fold(0.0, f32::max);
    let rows = t.columns.len().min(MAX_ROWS) + usize::from(t.columns.len() > MAX_ROWS);
    vec2(
        name.max(columns).clamp(170.0, 380.0),
        HEADER_H + rows as f32 * ROW_H + 6.0,
    )
}

/// Foreign keys between tables of the diagram: (table, referenced table, key).
fn links(d: &DiagramData) -> impl Iterator<Item = (usize, usize, &ForeignKeyInfo)> {
    d.tables.iter().enumerate().flat_map(move |(i, t)| {
        t.foreign_keys.iter().filter_map(move |fk| {
            let schema = if fk.ref_schema.is_empty() {
                &t.schema
            } else {
                &fk.ref_schema
            };
            let parent = d
                .tables
                .iter()
                .position(|p| p.schema == *schema && p.name.eq_ignore_ascii_case(&fk.ref_table))?;
            Some((i, parent, fk))
        })
    })
}

/// Place the boxes: referenced tables left of the tables that point at them; tables without
/// keys in rows below. `edges` = (table, referenced table).
pub fn arrange(sizes: &[Vec2], edges: &[(usize, usize)]) -> Vec<Pos2> {
    let n = sizes.len();
    let edges: Vec<(usize, usize)> = edges
        .iter()
        .copied()
        .filter(|(c, p)| c != p && *c < n && *p < n)
        .collect();
    // Longest path to a table without keys; cycles end at the table count.
    let mut depth = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for &(c, p) in &edges {
            let want = depth.get(p).map_or(0, |d| d + 1);
            if let Some(d) = depth.get_mut(c)
                && *d < want
                && want < n
            {
                *d = want;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Pull a referenced table right next to the nearest table pointing at it, so that its
    // lines do not cross a column of boxes.
    for i in 0..n {
        let nearest = edges
            .iter()
            .filter(|(_, p)| *p == i)
            .filter_map(|(c, _)| depth.get(*c).copied())
            .min();
        if let (Some(nearest), Some(d)) = (nearest, depth.get_mut(i))
            && nearest > *d + 1
        {
            *d = nearest - 1;
        }
    }
    let linked = |i: usize| edges.iter().any(|(c, p)| *c == i || *p == i);
    let area: f32 = sizes.iter().map(|s| (s.x + GAP_X) * (s.y + GAP_Y)).sum();
    let column_limit = area.sqrt().max(900.0);
    let mut pos = vec![Pos2::ZERO; n];
    let mut x = 0.0;
    let mut bottom = 0.0f32;
    let layers = depth.iter().copied().max().map_or(0, |m| m + 1);
    for layer in 0..layers {
        let mut nodes: Vec<usize> = (0..n).filter(|i| depth.get(*i) == Some(&layer) && linked(*i)).collect();
        // Next to the tables they point at, to keep the lines short.
        let wish = |i: usize| {
            let ys: Vec<f32> = edges
                .iter()
                .filter(|(c, _)| *c == i)
                .filter_map(|(_, p)| pos.get(*p).map(|p| p.y))
                .collect();
            if ys.is_empty() {
                0.0
            } else {
                ys.iter().sum::<f32>() / ys.len() as f32
            }
        };
        let mut keyed: Vec<(f32, usize)> = nodes.drain(..).map(|i| (wish(i), i)).collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        if keyed.is_empty() {
            continue;
        }
        let (mut y, mut width) = (0.0, 0.0f32);
        for (_, i) in keyed {
            let size = sizes.get(i).copied().unwrap_or_default();
            if y > 0.0 && y + size.y > column_limit {
                x += width + GAP_X;
                (y, width) = (0.0, 0.0);
            }
            if let Some(p) = pos.get_mut(i) {
                *p = pos2(x, y);
            }
            y += size.y + GAP_Y;
            width = width.max(size.x);
            bottom = bottom.max(y);
        }
        x += width + GAP_X;
    }
    // Tables without keys: rows below.
    let row_limit = (x - GAP_X).max(column_limit * 1.4);
    let (mut x, mut y, mut height) = (0.0, if bottom > 0.0 { bottom + GAP_Y } else { 0.0 }, 0.0f32);
    for (i, size) in sizes.iter().enumerate().filter(|(i, _)| !linked(*i)) {
        if x > 0.0 && x + size.x > row_limit {
            y += height + GAP_Y;
            (x, height) = (0.0, 0.0);
        }
        if let Some(p) = pos.get_mut(i) {
            *p = pos2(x, y);
        }
        x += size.x + GAP_Y;
        height = height.max(size.y);
    }
    pos
}

enum Action {
    Open(ObjRef),
    Design(ObjRef),
    Arrange,
    Moved,
    Reload,
}

pub fn diagram_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    // Keys only when no dialog or palette has the keyboard.
    let keys = app.dialog.is_none() && app.palette.is_none();
    let Some(Tab::Diagram(d)) = app.tabs.get_mut(i) else {
        return;
    };
    let mut action = None;
    toolbar(ui, t, d, &mut action);
    if let Some(e) = &d.error {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            icons::show(ui, Icon::Warning, 14.0, t.danger);
            ui.label(egui::RichText::new(e).color(t.danger));
        });
    }
    match (d.data.clone(), d.view.as_mut()) {
        (Some(data), Some(view)) if !data.tables.is_empty() => {
            let c = Canvas {
                tab: i,
                conn: d.conn,
                data: &data,
                db: &d.db,
                keys,
            };
            canvas(ui, t, &c, view, &mut action);
        }
        (Some(_), _) => {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label(widgets::muted(t, tr("This database has no tables."))));
        }
        _ if d.error.is_none() => {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.spinner();
                ui.label(tr("Reading the tables …"));
            });
        }
        _ => {}
    }
    match action {
        Some(Action::Open(obj)) => app.open_data(obj),
        Some(Action::Design(obj)) => app.open_design(obj),
        Some(Action::Arrange) => {
            if let Some(Tab::Diagram(d)) = app.tabs.get_mut(i) {
                d.view = d.data.as_deref().map(View::new);
            }
            keep_places(app, i);
        }
        Some(Action::Moved) => keep_places(app, i),
        Some(Action::Reload) => {
            if let Some(Tab::Diagram(d)) = app.tabs.get_mut(i) {
                d.reload();
            }
        }
        None => {}
    }
}

/// Hand the box positions to the engine; an arranged diagram keeps none.
fn keep_places(app: &mut App, tab: usize) {
    let Some(Tab::Diagram(d)) = app.tabs.get(tab) else {
        return;
    };
    let (Some(data), Some(view)) = (&d.data, &d.view) else {
        return;
    };
    let places = if view.placed { view.places(data) } else { Vec::new() };
    let params = serde_json::json!({"conn": d.conn, "db": d.db, "schema": d.schema, "places": places});
    if let Err(e) = app.s.execute("diagram.layout", &params)
        && let Some(Tab::Diagram(d)) = app.tabs.get_mut(tab)
    {
        d.error = Some(e.0);
    }
}

/// When a kept diagram was read, in local time.
pub(crate) fn read_at(at: jiff::Timestamp) -> String {
    at.to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

fn toolbar(ui: &mut Ui, t: &Tokens, d: &mut DiagramTab, action: &mut Option<Action>) {
    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icons::tool(ui, t, Icon::Refresh, tr("Refresh"), d.req.is_none()).clicked() {
                *action = Some(Action::Reload);
            }
            if icons::tool(ui, t, Icon::Schema, tr("Arrange"), d.view.is_some()).clicked() {
                *action = Some(Action::Arrange);
            }
            widgets::vsep(ui, t);
            let middle = ui.available_rect_before_wrap().size() / 2.0;
            if let Some(view) = d.view.as_mut() {
                if icons::button(ui, t, Icon::Minus, tr("Zoom out")).clicked() {
                    view.step(false, middle);
                }
                ui.label(widgets::muted(t, format!("{:.0} %", view.scale() * 100.0)).size(12.0));
                if icons::button(ui, t, Icon::Plus, tr("Zoom in")).clicked() {
                    view.step(true, middle);
                }
                if icons::tool(ui, t, Icon::Search, tr("Fit"), true).clicked() {
                    view.fit = true;
                }
            }
            if let Some(data) = &d.data {
                ui.add_space(12.0);
                let count = data.tables.len().to_string();
                let text = if data.omitted > 0 {
                    trf(
                        "{n} tables, {more} more not shown",
                        &[("n", &count), ("more", &data.omitted.to_string())],
                    )
                } else {
                    trf("{n} tables", &[("n", &count)])
                };
                ui.label(widgets::muted(t, text).size(12.0));
            }
            if let Some(time) = &d.kept {
                ui.add_space(12.0);
                if d.req.is_some() {
                    ui.spinner();
                    let text = trf("Saved state of {time}, updating …", &[("time", time)]);
                    ui.label(widgets::muted(t, text).size(12.0));
                } else {
                    let text = trf("Saved state of {time}", &[("time", time)]);
                    ui.label(widgets::muted(t, text).size(12.0));
                }
            }
        });
    });
}

struct Canvas<'a> {
    tab: usize,
    conn: dbcraft_core::ConnId,
    data: &'a Arc<DiagramData>,
    db: &'a str,
    /// Arrow and zoom keys are free.
    keys: bool,
}

fn canvas(ui: &mut Ui, t: &Tokens, c: &Canvas<'_>, view: &mut View, action: &mut Option<Action>) {
    let Canvas {
        tab,
        conn,
        data,
        db,
        keys,
    } = *c;
    let canvas = ui.available_rect_before_wrap();
    ui.allocate_rect(canvas, Sense::hover());
    let mut ui = ui.new_child(UiBuilder::new().max_rect(canvas));
    ui.set_clip_rect(canvas);
    if view.fit {
        view.fit_into(canvas.size());
        view.fit = false;
    }
    let background = ui.interact(canvas, Id::unique(("erd_bg", tab)), Sense::click_and_drag());
    background.widget_info(|| egui::WidgetInfo::labeled(egui::Role::GenericContainer, true, tr("ER diagram")));
    if background.dragged() {
        view.pan += background.drag_delta();
    }
    if background.clicked() {
        view.selected = None;
    }
    // Wheel and touchpad over the diagram: scroll; with ⌘/Ctrl or a pinch: zoom.
    if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| canvas.contains(*p))
        && ui.ctx().layer_id_at(p) == Some(ui.layer_id())
    {
        let (zoom, scroll) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta()));
        if zoom != 1.0 {
            view.zoom_to(view.zoom * zoom, p - canvas.min);
        }
        view.pan += scroll;
    }
    if keys && ui.ctx().memory(|m| m.focused()).is_none() {
        let middle = canvas.size() / 2.0;
        ui.input_mut(|i| {
            for (key, by) in [
                (Key::ArrowLeft, vec2(60.0, 0.0)),
                (Key::ArrowRight, vec2(-60.0, 0.0)),
                (Key::ArrowUp, vec2(0.0, 60.0)),
                (Key::ArrowDown, vec2(0.0, -60.0)),
            ] {
                if i.consume_key(Modifiers::NONE, key) {
                    view.pan += by;
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Plus) || i.consume_key(Modifiers::NONE, Key::Equals) {
                view.step(true, middle);
            }
            if i.consume_key(Modifiers::NONE, Key::Minus) {
                view.step(false, middle);
            }
            if i.consume_key(Modifiers::NONE, Key::Num0) {
                view.fit = true;
            }
        });
    }

    let z = view.scale();
    let origin = canvas.min + view.pan;
    let screen = |r: Rect| Rect::from_min_size(origin + r.min.to_vec2() * z, r.size() * z);
    lines(&ui, t, data, view, &screen, z);

    for (n, table) in data.tables.iter().enumerate() {
        let Some(world) = view.boxes.get(n).copied() else {
            continue;
        };
        let r = screen(world);
        // By name: a drag goes on with the same table when a new state arrives.
        let id = Id::unique(("erd_box", tab, &table.schema, &table.name));
        let resp = ui.interact(r, id, Sense::click_and_drag());
        let name = &table.name;
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, trf("Table {name}", &[("name", name)]))
        });
        if resp.dragged()
            && let Some(b) = view.boxes.get_mut(n)
        {
            *b = b.translate(resp.drag_delta() / z);
            view.placed = true;
        }
        if resp.drag_stopped() {
            *action = Some(Action::Moved);
        }
        if resp.clicked() || resp.drag_started() {
            view.selected = Some(n);
        }
        // Keyboard: a box that gets the focus comes into view; Enter opens it.
        if resp.gained_focus() {
            view.selected = Some(n);
            if !canvas.contains_rect(r) {
                view.pan += canvas.center() - r.center();
            }
        }
        let obj = ObjRef::new(conn, db, &table.schema, name);
        let enter = resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if resp.double_clicked() || enter {
            *action = Some(Action::Open(obj.clone()));
        }
        resp.context_menu(|ui| {
            ui.set_min_width(200.0);
            if ui.button(tr("Open table")).clicked() {
                *action = Some(Action::Open(obj.clone()));
                ui.close();
            }
            if ui.button(tr("Design table")).clicked() {
                *action = Some(Action::Design(obj.clone()));
                ui.close();
            }
        });
        if r.intersects(canvas) {
            let marked = view.selected == Some(n) || resp.has_focus();
            table_box(&ui, t, table, r, z, marked);
        }
    }
}

/// Height of a column's row inside its box, from the top (diagram units).
fn row_y(table: &DiagramTable, column: Option<&String>) -> f32 {
    let at = column.and_then(|c| table.columns.iter().position(|col| col.name.eq_ignore_ascii_case(c)));
    match at {
        Some(i) if i < MAX_ROWS => HEADER_H + i as f32 * ROW_H + ROW_H / 2.0,
        Some(_) => HEADER_H + MAX_ROWS as f32 * ROW_H + ROW_H / 2.0,
        None => HEADER_H / 2.0,
    }
}

/// One line per foreign key: a fork at the referencing column (many), a bar at the referenced
/// one (one). Lines of the selected table stand out.
fn lines(ui: &Ui, t: &Tokens, data: &DiagramData, view: &View, screen: &dyn Fn(Rect) -> Rect, z: f32) {
    for (child, parent, fk) in links(data) {
        let (Some(cb), Some(pb), Some(ct), Some(pt)) = (
            view.boxes.get(child).copied(),
            view.boxes.get(parent).copied(),
            data.tables.get(child),
            data.tables.get(parent),
        ) else {
            continue;
        };
        let marked = view.selected.is_some_and(|s| s == child || s == parent);
        let stroke = if marked {
            Stroke::new(2.0, t.accent)
        } else {
            Stroke::new(1.2, t.text_muted.gamma_multiply(0.7))
        };
        let (cr, pr) = (screen(cb), screen(pb));
        let cy = cr.top() + row_y(ct, fk.columns.first()) * z;
        let py = pr.top() + row_y(pt, fk.ref_columns.first()) * z;
        // Which side each end leaves its box: -1 left, 1 right.
        let (cs, ps) = if pr.right() + 20.0 * z < cr.left() {
            (-1.0, 1.0)
        } else if cr.right() + 20.0 * z < pr.left() {
            (1.0, -1.0)
        } else {
            (1.0, 1.0)
        };
        let side = |r: Rect, s: f32| if s < 0.0 { r.left() } else { r.right() };
        let from = pos2(side(cr, cs), cy);
        let to = pos2(side(pr, ps), py);
        let reach = ((to.x - from.x).abs() / 2.0).max(45.0 * z);
        let painter = ui.painter();
        painter.add(Shape::CubicBezier(egui::epaint::CubicBezierShape::from_points_stroke(
            [from, from + vec2(cs * reach, 0.0), to + vec2(ps * reach, 0.0), to],
            false,
            Color32::TRANSPARENT,
            stroke,
        )));
        // Fork (crow's foot) at the referencing side.
        let tip = from + vec2(cs * 10.0 * z, 0.0);
        for dy in [-5.0, 0.0, 5.0] {
            painter.line_segment([tip, from + vec2(0.0, dy * z)], stroke);
        }
        // Bar at the referenced side.
        let bar = to.x + ps * 8.0 * z;
        painter.line_segment([pos2(bar, to.y - 6.0 * z), pos2(bar, to.y + 6.0 * z)], stroke);
    }
}

fn table_box(ui: &Ui, t: &Tokens, table: &DiagramTable, r: Rect, z: f32, marked: bool) {
    let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()).expand(2.0));
    let round = CornerRadius::same(6);
    painter.rect_filled(r, round, t.surface);
    let head = Rect::from_min_size(r.min, vec2(r.width(), HEADER_H * z));
    painter.rect_filled(
        head,
        CornerRadius {
            nw: 6,
            ne: 6,
            sw: 0,
            se: 0,
        },
        t.surface_alt,
    );
    let border = if marked {
        Stroke::new(2.0, t.accent)
    } else {
        Stroke::new(1.0, t.border)
    };
    painter.rect_stroke(r, round, border, StrokeKind::Inside);
    painter.text(
        head.left_center() + vec2(10.0 * z, 0.0),
        Align2::LEFT_CENTER,
        &table.name,
        FontId::proportional(13.5 * z),
        t.text,
    );
    // Too small to read: the names of the tables are enough.
    if z < 0.5 {
        return;
    }
    let primary = |name: &str| table.columns.iter().any(|c| c.pk && c.name == name);
    let foreign = |name: &str| {
        table
            .foreign_keys
            .iter()
            .any(|f| f.columns.iter().any(|c| c.eq_ignore_ascii_case(name)))
    };
    for (k, c) in table.columns.iter().take(MAX_ROWS).enumerate() {
        let y = r.top() + (HEADER_H + k as f32 * ROW_H + ROW_H / 2.0) * z;
        let mark = if primary(&c.name) {
            Some((Icon::Key, t.warning))
        } else if foreign(&c.name) {
            Some((Icon::Link, t.accent))
        } else {
            None
        };
        if let Some((icon, color)) = mark {
            let at = Rect::from_center_size(pos2(r.left() + 13.0 * z, y), vec2(11.0, 11.0) * z);
            icons::paint(ui, at, icon, color);
        }
        let ty: String = c.ty.chars().take(24).collect();
        let types = painter.text(
            pos2(r.right() - 9.0 * z, y),
            Align2::RIGHT_CENTER,
            ty,
            FontId::monospace(10.5 * z),
            t.text_muted,
        );
        // The type stays readable: a long name is cut before it.
        let room = Rect::from_min_max(pos2(r.left(), r.top()), pos2(types.left() - 6.0 * z, r.bottom()));
        painter.with_clip_rect(room.intersect(painter.clip_rect())).text(
            pos2(r.left() + 24.0 * z, y),
            Align2::LEFT_CENTER,
            &c.name,
            FontId::monospace(12.0 * z),
            if c.nullable { t.text_muted } else { t.text },
        );
    }
    if table.columns.len() > MAX_ROWS {
        painter.text(
            pos2(
                r.left() + 24.0 * z,
                r.top() + (HEADER_H + (MAX_ROWS as f32 + 0.5) * ROW_H) * z,
            ),
            Align2::LEFT_CENTER,
            trf(
                "+ {n} more columns",
                &[("n", &(table.columns.len() - MAX_ROWS).to_string())],
            ),
            FontId::proportional(11.0 * z),
            t.text_muted,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_never_overlap_and_referenced_tables_stand_left() {
        let sizes: Vec<Vec2> = (0..12).map(|i| vec2(200.0, 80.0 + 30.0 * (i % 4) as f32)).collect();
        // A chain, a star, a cycle and tables without keys.
        let edges = [(1, 0), (2, 1), (3, 0), (4, 0), (5, 6), (6, 5), (7, 7)];
        let pos = arrange(&sizes, &edges);
        let boxes: Vec<Rect> = pos
            .iter()
            .zip(&sizes)
            .map(|(p, s)| Rect::from_min_size(*p, *s))
            .collect();
        for (a, ra) in boxes.iter().enumerate() {
            for (b, rb) in boxes.iter().enumerate().skip(a + 1) {
                assert!(!ra.intersects(*rb), "{a} overlaps {b}: {ra:?} {rb:?}");
            }
        }
        let x = |i: usize| pos.get(i).map_or(0.0, |p| p.x);
        assert!(x(0) < x(1) && x(1) < x(2) && x(0) < x(3));
    }

    fn table(name: &str) -> DiagramTable {
        DiagramTable {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_new_state_keeps_moved_boxes_and_the_selection() {
        let old = DiagramData {
            tables: vec![table("a"), table("b")],
            omitted: 0,
        };
        let mut before = View::new(&old);
        if let Some(b) = before.boxes.get_mut(1) {
            *b = Rect::from_min_size(pos2(500.0, 300.0), b.size());
        }
        (before.placed, before.selected) = (true, Some(1));
        // A table appears in front and one goes.
        let new = DiagramData {
            tables: vec![table("new"), table("b")],
            omitted: 0,
        };
        let mut view = View::new(&new);
        view.keep(&new, &old, &before);
        let at = |i: usize| view.boxes.get(i).map(|b| b.min);
        assert_eq!(at(1), Some(pos2(500.0, 300.0)));
        assert!(at(0).is_some_and(|p| p.y > 300.0), "new tables go below: {:?}", at(0));
        assert_eq!(view.selected, Some(1));
    }
}
