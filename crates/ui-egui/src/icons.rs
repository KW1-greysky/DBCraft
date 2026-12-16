//! Icons drawn in code (own work, no icon font or asset files).

use egui::{Align2, Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2};

use crate::theme::Tokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Database,
    Schema,
    Table,
    View,
    Function,
    Procedure,
    Trigger,
    Query,
    Design,
    Key,
    Link,
    Index,
    Filter,
    Play,
    PlayAll,
    Stop,
    Explain,
    Download,
    Upload,
    Refresh,
    Search,
    Plus,
    Minus,
    Check,
    Undo,
    Gear,
    Sun,
    Moon,
    Close,
    Warning,
    Plug,
    Lock,
    Unlock,
    Tunnel,
    Sidebar,
    Panel,
    Log,
    Clock,
    Agent,
    ChevronRight,
    ChevronLeft,
    ChevronDown,
    ChevronUp,
    WinMinimize,
    WinMaximize,
    WinRestore,
}

/// Paint `icon` centred in `rect`.
pub fn paint(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    let p = ui.painter();
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let u = s / 16.0; // design grid: 16×16
    let at = |x: f32, y: f32| -> Pos2 { pos2(c.x + (x - 8.0) * u, c.y + (y - 8.0) * u) };
    let st = Stroke::new(1.4 * u.max(0.8), color);
    let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32, from: f32, to: f32| -> Vec<Pos2> {
        (0..=24)
            .map(|i| {
                let a = from + (to - from) * i as f32 / 24.0;
                at(cx + rx * a.cos(), cy + ry * a.sin())
            })
            .collect()
    };
    let pi = std::f32::consts::PI;

    match icon {
        Icon::Database => {
            p.add(Shape::closed_line(ellipse(8.0, 3.8, 5.5, 2.0, 0.0, 2.0 * pi), st));
            p.add(Shape::line(ellipse(8.0, 8.0, 5.5, 2.0, 0.0, pi), st));
            p.add(Shape::line(ellipse(8.0, 12.2, 5.5, 2.0, 0.0, pi), st));
            p.line_segment([at(2.5, 3.8), at(2.5, 12.2)], st);
            p.line_segment([at(13.5, 3.8), at(13.5, 12.2)], st);
        }
        Icon::Schema => {
            let tab = vec![
                at(1.5, 4.0),
                at(6.0, 4.0),
                at(7.5, 5.5),
                at(14.5, 5.5),
                at(14.5, 13.0),
                at(1.5, 13.0),
                at(1.5, 4.0),
            ];
            p.add(Shape::line(tab, st));
        }
        Icon::Table => {
            let r = Rect::from_min_max(at(2.0, 3.0), at(14.0, 13.0));
            p.rect_stroke(r, 1.2 * u, st, egui::StrokeKind::Middle);
            p.rect_filled(
                Rect::from_min_max(at(2.0, 3.0), at(14.0, 6.0)),
                1.2 * u,
                color.gamma_multiply(0.6),
            );
            p.line_segment([at(2.0, 9.5), at(14.0, 9.5)], st);
            p.line_segment([at(7.0, 6.0), at(7.0, 13.0)], st);
        }
        Icon::View => {
            p.add(Shape::closed_line(
                vec![
                    at(1.5, 8.0),
                    at(5.0, 4.5),
                    at(11.0, 4.5),
                    at(14.5, 8.0),
                    at(11.0, 11.5),
                    at(5.0, 11.5),
                ],
                st,
            ));
            p.circle_filled(at(8.0, 8.0), 2.0 * u, color);
        }
        Icon::Function | Icon::Procedure => {
            let text = if icon == Icon::Function { "fx" } else { "{ }" };
            p.text(c, Align2::CENTER_CENTER, text, FontId::monospace(10.5 * u), color);
        }
        Icon::Trigger => {
            p.add(Shape::convex_polygon(
                vec![
                    at(9.5, 1.5),
                    at(3.5, 9.0),
                    at(7.5, 9.0),
                    at(6.5, 14.5),
                    at(12.5, 7.0),
                    at(8.5, 7.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Query => {
            p.rect_stroke(
                Rect::from_min_max(at(1.5, 2.5), at(14.5, 13.5)),
                1.5 * u,
                st,
                egui::StrokeKind::Middle,
            );
            p.add(Shape::line(vec![at(4.0, 6.0), at(6.5, 8.0), at(4.0, 10.0)], st));
            p.line_segment([at(8.0, 10.5), at(12.0, 10.5)], st);
        }
        Icon::Design => {
            // Pencil over a ruler line.
            p.add(Shape::line(
                vec![
                    at(10.5, 2.5),
                    at(13.5, 5.5),
                    at(5.5, 13.5),
                    at(2.5, 13.5),
                    at(2.5, 10.5),
                    at(10.5, 2.5),
                ],
                st,
            ));
            p.line_segment([at(9.0, 4.0), at(12.0, 7.0)], st);
        }
        Icon::Key => {
            p.circle_stroke(at(5.0, 8.0), 3.0 * u, st);
            p.add(Shape::line(vec![at(8.0, 8.0), at(14.5, 8.0), at(14.5, 10.5)], st));
            p.line_segment([at(12.0, 8.0), at(12.0, 10.0)], st);
        }
        Icon::Link => {
            p.rect_stroke(
                Rect::from_min_max(at(1.5, 5.5), at(8.5, 10.5)),
                2.5 * u,
                st,
                egui::StrokeKind::Middle,
            );
            p.rect_stroke(
                Rect::from_min_max(at(7.5, 5.5), at(14.5, 10.5)),
                2.5 * u,
                st,
                egui::StrokeKind::Middle,
            );
        }
        Icon::Index => {
            for (i, w) in [4.0f32, 7.0, 10.0, 13.0].iter().enumerate() {
                let y = 3.5 + i as f32 * 3.0;
                p.line_segment([at(1.5, y), at(1.5 + w, y)], st);
            }
        }
        Icon::Filter => {
            p.add(Shape::closed_line(
                vec![
                    at(2.0, 3.0),
                    at(14.0, 3.0),
                    at(9.5, 8.5),
                    at(9.5, 13.5),
                    at(6.5, 12.0),
                    at(6.5, 8.5),
                ],
                st,
            ));
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(
                vec![at(4.5, 2.5), at(13.5, 8.0), at(4.5, 13.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::PlayAll => {
            p.add(Shape::convex_polygon(
                vec![at(2.0, 3.0), at(8.5, 8.0), at(2.0, 13.0)],
                color,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![at(8.0, 3.0), at(14.5, 8.0), at(8.0, 13.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            p.rect_filled(Rect::from_min_max(at(3.5, 3.5), at(12.5, 12.5)), 1.5 * u, color);
        }
        Icon::Explain => {
            // Small plan tree.
            p.rect_filled(Rect::from_min_max(at(1.5, 2.0), at(6.5, 6.0)), 1.0 * u, color);
            p.add(Shape::line(vec![at(4.0, 6.0), at(4.0, 11.5), at(8.5, 11.5)], st));
            p.line_segment([at(4.0, 8.0), at(8.5, 8.0)], st);
            p.rect_stroke(
                Rect::from_min_max(at(8.5, 6.5), at(14.5, 9.5)),
                1.0 * u,
                st,
                egui::StrokeKind::Middle,
            );
            p.rect_stroke(
                Rect::from_min_max(at(8.5, 10.0), at(14.5, 13.0)),
                1.0 * u,
                st,
                egui::StrokeKind::Middle,
            );
        }
        Icon::Upload | Icon::Download => {
            let (a, b) = if icon == Icon::Upload { (12.0, 2.5) } else { (2.5, 12.0) };
            p.line_segment([at(8.0, a), at(8.0, b)], st);
            let dir = if icon == Icon::Upload { 1.0 } else { -1.0 };
            p.add(Shape::line(
                vec![at(4.0, b + 4.0 * dir), at(8.0, b), at(12.0, b + 4.0 * dir)],
                st,
            ));
            p.line_segment([at(3.0, 14.5), at(13.0, 14.5)], st);
        }
        Icon::Refresh | Icon::Undo => {
            let (from, len) = if icon == Icon::Refresh {
                (0.35, 5.2)
            } else {
                (-2.6, 4.4)
            };
            let mut pts = Vec::new();
            for i in 0..=20 {
                let a = from + (i as f32 / 20.0) * len;
                pts.push(at(8.0 + 5.0 * a.cos(), 8.0 + 5.0 * a.sin()));
            }
            let end = pts.last().copied().unwrap_or(at(8.0, 3.0));
            p.add(Shape::line(pts, st));
            p.add(Shape::convex_polygon(
                vec![
                    end + vec2(2.6, -1.2) * u,
                    end + vec2(-0.6, -2.6) * u,
                    end + vec2(0.4, 1.6) * u,
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Search => {
            p.circle_stroke(at(7.0, 7.0), 4.5 * u, st);
            p.line_segment([at(10.3, 10.3), at(14.0, 14.0)], st);
        }
        Icon::Plus => {
            p.line_segment([at(8.0, 3.0), at(8.0, 13.0)], st);
            p.line_segment([at(3.0, 8.0), at(13.0, 8.0)], st);
        }
        Icon::Minus => {
            p.line_segment([at(3.0, 8.0), at(13.0, 8.0)], st);
        }
        Icon::Check => {
            p.add(Shape::line(
                vec![at(3.0, 8.5), at(6.5, 12.0), at(13.0, 4.5)],
                Stroke::new(1.8 * u, color),
            ));
        }
        Icon::Gear => {
            p.circle_stroke(at(8.0, 8.0), 2.2 * u, st);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                p.line_segment(
                    [
                        at(8.0 + 4.0 * a.cos(), 8.0 + 4.0 * a.sin()),
                        at(8.0 + 6.0 * a.cos(), 8.0 + 6.0 * a.sin()),
                    ],
                    Stroke::new(2.0 * u, color),
                );
            }
            p.circle_stroke(at(8.0, 8.0), 4.4 * u, st);
        }
        Icon::Sun => {
            p.circle_filled(at(8.0, 8.0), 3.0 * u, color);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                p.line_segment(
                    [
                        at(8.0 + 4.8 * a.cos(), 8.0 + 4.8 * a.sin()),
                        at(8.0 + 6.6 * a.cos(), 8.0 + 6.6 * a.sin()),
                    ],
                    st,
                );
            }
        }
        Icon::Moon => {
            let mut pts = ellipse(8.0, 8.0, 5.8, 5.8, 0.9, 5.5);
            pts.extend(ellipse(10.2, 6.4, 4.2, 4.2, 5.5, 0.9));
            p.add(Shape::line(pts, st));
        }
        Icon::Close => {
            p.line_segment([at(4.0, 4.0), at(12.0, 12.0)], st);
            p.line_segment([at(12.0, 4.0), at(4.0, 12.0)], st);
        }
        Icon::Warning => {
            p.add(Shape::closed_line(
                vec![at(8.0, 1.8), at(14.8, 14.0), at(1.2, 14.0)],
                st,
            ));
            p.line_segment([at(8.0, 6.0), at(8.0, 9.8)], st);
            p.circle_filled(at(8.0, 12.0), 0.9 * u, color);
        }
        Icon::Plug => {
            p.line_segment([at(6.0, 1.5), at(6.0, 5.0)], st);
            p.line_segment([at(10.0, 1.5), at(10.0, 5.0)], st);
            p.add(Shape::line(
                vec![
                    at(3.5, 5.0),
                    at(12.5, 5.0),
                    at(12.5, 8.0),
                    at(8.0, 11.5),
                    at(3.5, 8.0),
                    at(3.5, 5.0),
                ],
                st,
            ));
            p.line_segment([at(8.0, 11.5), at(8.0, 14.5)], st);
        }
        Icon::Lock | Icon::Unlock => {
            p.rect_filled(Rect::from_min_max(at(3.0, 7.0), at(13.0, 14.5)), 1.5 * u, color);
            let shackle_end = if icon == Icon::Lock { 7.0 } else { 5.0 };
            let mut pts = vec![at(5.0, 7.0), at(5.0, 4.5)];
            for i in 0..=8 {
                let a = pi * (1.0 + i as f32 / 8.0);
                pts.push(at(8.0 + 3.0 * a.cos(), 4.5 + 3.0 * a.sin()));
            }
            pts.push(at(11.0, shackle_end));
            p.add(Shape::line(pts, st));
        }
        Icon::Tunnel => {
            p.add(Shape::line(ellipse(8.0, 11.0, 6.0, 7.0, pi, 2.0 * pi), st));
            p.line_segment([at(2.0, 11.0), at(2.0, 14.5)], st);
            p.line_segment([at(14.0, 11.0), at(14.0, 14.5)], st);
            p.line_segment([at(1.0, 14.5), at(15.0, 14.5)], st);
            p.add(Shape::line(ellipse(8.0, 11.5, 3.0, 3.5, pi, 2.0 * pi), st));
        }
        Icon::Sidebar | Icon::Panel => {
            p.rect_stroke(
                Rect::from_min_max(at(1.5, 2.5), at(14.5, 13.5)),
                2.0 * u,
                st,
                egui::StrokeKind::Middle,
            );
            if icon == Icon::Sidebar {
                p.line_segment([at(6.0, 2.5), at(6.0, 13.5)], st);
            } else {
                p.line_segment([at(1.5, 9.5), at(14.5, 9.5)], st);
            }
        }
        Icon::Log => {
            for (i, w) in [11.0f32, 8.0, 10.0, 6.0].iter().enumerate() {
                let y = 3.5 + i as f32 * 3.0;
                p.line_segment([at(2.5, y), at(2.5 + w, y)], st);
            }
        }
        Icon::Clock => {
            p.circle_stroke(at(8.0, 8.0), 6.0 * u, st);
            p.add(Shape::line(vec![at(8.0, 4.0), at(8.0, 8.0), at(11.0, 10.0)], st));
        }
        Icon::Agent => {
            // Four-pointed spark.
            p.add(Shape::convex_polygon(
                vec![at(8.0, 1.0), at(9.6, 6.4), at(15.0, 8.0), at(9.6, 9.6)],
                color,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![at(9.6, 9.6), at(8.0, 15.0), at(6.4, 9.6), at(8.0, 8.0)],
                color,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![at(6.4, 9.6), at(1.0, 8.0), at(6.4, 6.4), at(8.0, 8.0)],
                color,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![at(6.4, 6.4), at(8.0, 1.0), at(9.6, 6.4), at(8.0, 8.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::ChevronRight => {
            p.add(Shape::line(vec![at(6.0, 4.0), at(10.0, 8.0), at(6.0, 12.0)], st));
        }
        Icon::ChevronLeft => {
            p.add(Shape::line(vec![at(10.0, 4.0), at(6.0, 8.0), at(10.0, 12.0)], st));
        }
        Icon::ChevronDown => {
            p.add(Shape::line(vec![at(4.0, 6.0), at(8.0, 10.0), at(12.0, 6.0)], st));
        }
        Icon::ChevronUp => {
            p.add(Shape::line(vec![at(4.0, 10.0), at(8.0, 6.0), at(12.0, 10.0)], st));
        }
        Icon::WinMinimize => {
            p.line_segment([at(3.5, 8.5), at(12.5, 8.5)], Stroke::new(1.1 * u.max(0.8), color));
        }
        Icon::WinMaximize => {
            p.rect_stroke(
                Rect::from_min_max(at(3.5, 3.5), at(12.5, 12.5)),
                1.0 * u,
                Stroke::new(1.1 * u.max(0.8), color),
                egui::StrokeKind::Middle,
            );
        }
        Icon::WinRestore => {
            let thin = Stroke::new(1.1 * u.max(0.8), color);
            p.rect_stroke(
                Rect::from_min_max(at(3.5, 5.5), at(10.5, 12.5)),
                1.0 * u,
                thin,
                egui::StrokeKind::Middle,
            );
            p.add(Shape::line(
                vec![
                    at(5.5, 5.5),
                    at(5.5, 3.5),
                    at(12.5, 3.5),
                    at(12.5, 10.5),
                    at(10.5, 10.5),
                ],
                thin,
            ));
        }
    }
}

/// Allocate `size`×`size` and paint the icon.
pub fn show(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint(ui, rect, icon, color);
    resp
}

/// Flat square icon button with hover background and tooltip.
pub fn button(ui: &mut Ui, t: &Tokens, icon: Icon, tooltip: &str) -> Response {
    button_ex(ui, t, icon, tooltip, false, true)
}

pub fn button_ex(ui: &mut Ui, t: &Tokens, icon: Icon, tooltip: &str, active: bool, enabled: bool) -> Response {
    let size = Vec2::splat(28.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let resp = resp.on_hover_text(tooltip);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tooltip));
    let bg = if active {
        t.accent_soft
    } else if enabled && resp.hovered() {
        t.surface_alt
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, t.r_small(), bg);
    let col = if !enabled {
        t.text_muted.gamma_multiply(0.45)
    } else if active {
        t.accent
    } else {
        t.text_muted
    };
    paint(ui, rect.shrink(6.0), icon, col);
    resp
}

/// Toolbar button: icon plus label, flat until hovered.
pub fn tool(ui: &mut Ui, t: &Tokens, icon: Icon, label: &str, enabled: bool) -> Response {
    let font = FontId::proportional(13.0);
    let col = if enabled {
        t.text
    } else {
        t.text_muted.gamma_multiply(0.6)
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, col);
    let size = vec2(16.0 + 6.0 + galley.size().x + 18.0, 28.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, t.r_small(), t.surface_alt);
    }
    let icon_col = if enabled {
        t.text_muted
    } else {
        t.text_muted.gamma_multiply(0.45)
    };
    paint(
        ui,
        Rect::from_center_size(rect.left_center() + vec2(17.0, 0.0), vec2(14.0, 14.0)),
        icon,
        icon_col,
    );
    ui.painter().galley(
        pos2(rect.left() + 31.0, rect.center().y - galley.size().y / 2.0),
        galley,
        col,
    );
    resp
}
