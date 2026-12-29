//! Query tab: SQL editor with highlighting and completion; statements run in the engine.

use std::ops::Range;
use std::sync::Arc;

use dbcraft_i18n::{tr, trf};
use dbcraft_sql::{Dialect, TokenKind};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Id, Key, Layout, Margin, Order, RichText, Sense, TextEdit, Ui, vec2,
};

use crate::app::{App, Completion, MsgKind, QueryTab, Tab};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::group_digits;
use crate::widgets;

/// Build the coloured layout of SQL text; `current` (byte range) gets a faint background.
pub fn highlight(text: &str, d: Dialect, t: &Tokens, current: Option<Range<usize>>, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let tint = t.accent.gamma_multiply(if t.dark { 0.08 } else { 0.06 });
    for tok in dbcraft_sql::tokenize(text, d) {
        let Some(s) = text.get(tok.range.clone()) else { continue };
        let s_ = &t.syntax;
        let color = match tok.kind {
            TokenKind::Keyword => s_.keyword,
            TokenKind::String => s_.string,
            TokenKind::Number => s_.number,
            TokenKind::Comment => s_.comment,
            TokenKind::Variable => s_.variable,
            TokenKind::QuotedIdent => s_.quoted,
            TokenKind::Unterminated => s_.error,
            _ => t.text,
        };
        let bg = match &current {
            Some(c) if c.start <= tok.range.start && tok.range.end <= c.end && tok.kind != TokenKind::Whitespace => {
                tint
            }
            Some(c) if c.start <= tok.range.start && tok.range.end <= c.end && !s.contains('\n') => tint,
            _ => Color32::TRANSPARENT,
        };
        job.append(
            s,
            0.0,
            TextFormat {
                font_id: FontId::monospace(size),
                color,
                background: bg,
                ..Default::default()
            },
        );
    }
    job
}

/// Above this size the text is shown without colours: every frame would lay it out in pieces.
const HIGHLIGHT_LIMIT: usize = 200 * 1024;

#[derive(Default)]
struct Highlighter;

type HighlightKey<'a> = (&'a str, Dialect, bool, Option<(usize, usize)>);

impl egui::cache::ComputerMut<HighlightKey<'_>, Arc<LayoutJob>> for Highlighter {
    fn compute(&mut self, (text, d, dark, current): HighlightKey<'_>) -> Arc<LayoutJob> {
        let t = Tokens::for_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
        Arc::new(highlight(text, d, &t, current.map(|(a, b)| a..b), 13.0))
    }
}

#[derive(Default)]
struct StatementFinder;

impl egui::cache::ComputerMut<(&str, Dialect, usize), Option<(usize, usize)>> for StatementFinder {
    fn compute(&mut self, (text, d, cursor): (&str, Dialect, usize)) -> Option<(usize, usize)> {
        dbcraft_sql::statement_at(text, d, cursor).map(|s| (s.range.start, s.range.end))
    }
}

/// The editor's layout; splitting and colouring run only when the text or cursor changed.
fn editor_job(ctx: &egui::Context, text: &str, d: Dialect, t: &Tokens, current: Option<(usize, usize)>) -> LayoutJob {
    if text.len() > HIGHLIGHT_LIMIT {
        let format = TextFormat {
            font_id: FontId::monospace(13.0),
            color: t.text,
            ..Default::default()
        };
        return LayoutJob::single_section(text.to_string(), format);
    }
    ctx.memory_mut(|m| {
        let cache = m.caches.cache::<egui::cache::FrameCache<Arc<LayoutJob>, Highlighter>>();
        LayoutJob::clone(cache.get((text, d, t.dark, current)))
    })
}

/// Show SQL read-only with highlighting (previews in dialogs and the designer).
pub fn sql_view(ui: &mut Ui, t: &Tokens, sql: &str, d: Dialect) {
    let job = highlight(sql, d, t, None, 12.5);
    let galley = ui.painter().layout_job(job);
    ui.add(egui::Label::new(galley).selectable(true));
}

fn char_to_byte(text: &str, ci: usize) -> usize {
    text.char_indices().nth(ci).map_or(text.len(), |(b, _)| b)
}

fn byte_to_char(text: &str, b: usize) -> usize {
    text.get(..b).map_or(text.chars().count(), |s| s.chars().count())
}

/// Open or refresh the completion list for the word before the cursor.
pub fn update_completion(q: &mut QueryTab, names: &[(String, &'static str)], forced: bool) {
    q.completion = complete(&q.text, q.cursor, names, if forced { 0 } else { 2 });
}

/// Suggestions for the word that ends at byte `cursor`, once it has `min` characters.
pub fn complete(text: &str, cursor: usize, names: &[(String, &'static str)], min: usize) -> Option<Completion> {
    let cur = cursor.min(text.len());
    let before = text.get(..cur).unwrap_or("");
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map_or(cur, |(i, _)| i);
    let prefix = text.get(start..cur).unwrap_or("").to_lowercase();
    if prefix.chars().count() < min {
        return None;
    }
    // A name may be inserted quoted; it is matched without the quote.
    let mut items: Vec<(String, &'static str)> = names
        .iter()
        .filter(|(n, _)| {
            let l = n.trim_start_matches(['`', '[']).to_lowercase();
            l.starts_with(&prefix) && l != prefix
        })
        .cloned()
        .collect();
    // Schema names before keywords.
    items.sort_by_key(|(n, k)| (*k == "keyword", n.len()));
    items.truncate(8);
    (!items.is_empty()).then_some(Completion {
        items,
        selected: 0,
        start,
        end: cur,
    })
}

/// Arrows, Tab / Enter and Esc while suggestions are open; call before the text field.
/// True: insert the selected one.
pub fn completion_keys(ui: &mut Ui, completion: &mut Option<Completion>) -> bool {
    let Some(c) = completion.as_mut() else {
        return false;
    };
    let accept = ui.input_mut(|inp| {
        if inp.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
            c.selected = (c.selected + 1).min(c.items.len().saturating_sub(1));
        }
        if inp.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
            c.selected = c.selected.saturating_sub(1);
        }
        inp.consume_key(egui::Modifiers::NONE, Key::Tab) || inp.consume_key(egui::Modifiers::NONE, Key::Enter)
    });
    if ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, Key::Escape)) {
        *completion = None;
    }
    accept
}

/// Replace the typed word with the selected suggestion and put the caret behind it.
pub fn insert_completion(ui: &Ui, id: Id, text: &mut String, c: &Completion) -> Option<usize> {
    let (word, _) = c.items.get(c.selected)?;
    text.get(c.start..c.end)?;
    text.replace_range(c.start..c.end, word);
    let cursor = c.start + word.len();
    if let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
        let cc = CCursor::new(byte_to_char(text, cursor));
        state.cursor.set_char_range(Some(CCursorRange::one(cc)));
        state.store(ui.ctx(), id);
    }
    Some(cursor)
}

pub fn query_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Query(q)) = app.tabs.get(i) else { return };
    let (qconn, qdb, running, session) = (q.conn, q.db.clone(), q.req.is_some(), q.session);
    let Some(conn) = app.conn(qconn).cloned() else {
        return;
    };
    let d = app.dialect(qconn);
    let databases: Vec<String> = match app.s.cache.databases.get(&qconn) {
        Some(list) => list.clone(),
        None => {
            app.ensure_databases(qconn);
            vec![qdb]
        }
    };

    // Toolbar.
    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (icon, label, id) in [
                (Icon::Play, tr("Run"), "query.run"),
                (Icon::PlayAll, tr("Run all"), "query.runAll"),
                (Icon::Stop, tr("Stop"), "query.stop"),
                (Icon::Explain, tr("Explain"), "query.explain"),
            ] {
                let tip = command_tip(id);
                if icons::tool(ui, t, icon, label, app.enabled(id))
                    .on_hover_text(tip)
                    .clicked()
                {
                    app.run(id);
                }
            }
            widgets::vsep(ui, t);
            if let Some(Tab::Query(q)) = app.tabs.get_mut(i) {
                icons::show(ui, Icon::Database, 14.0, t.text_muted);
                egui::ComboBox::from_id_salt(("db", i))
                    .selected_text(q.db.clone())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for db in &databases {
                            ui.selectable_value(&mut q.db, db.clone(), db);
                        }
                    })
                    .response
                    .on_hover_text(tr("Database for this query"));
                ui.add_space(6.0);
                let mut auto = q.autocommit;
                if widgets::segmented(ui, t, &mut auto, &[(true, tr("Auto-commit")), (false, tr("Manual"))]) {
                    q.autocommit = auto;
                }
                ui.add_space(6.0);
                let limit_label = trf("Max. {n} rows", &[("n", &crate::view::group_digits(q.max_rows))]);
                egui::ComboBox::from_id_salt(("limit", i))
                    .selected_text(limit_label)
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for n in [100u64, 1000, 10_000, 100_000] {
                            let label = trf("Max. {n} rows", &[("n", &crate::view::group_digits(n))]);
                            ui.selectable_value(&mut q.max_rows, n, label);
                        }
                    })
                    .response
                    .on_hover_text(tr("Rows per result; more are cut off and marked"));
            }
            let tx = app.s.open_tx.get(&(conn.id, session)).copied().unwrap_or(false);
            if tx {
                // The status bar says "Transaction open"; here only the two actions, highlighted,
                // as icon buttons (tooltip and accessible name carry the text) so the row fits.
                ui.add_space(6.0);
                if icons::button_ex(ui, t, Icon::Check, tr("Commit"), true, !running).clicked() {
                    app.run("tx.commit");
                }
                if icons::button_ex(ui, t, Icon::Undo, tr("Rollback"), true, !running).clicked() {
                    app.run("tx.rollback");
                }
            }
            // Connection name, demo notice and production warning are in the status bar too;
            // here dialect and production badge only when there is room, never overlapping.
            let room = if conn.production { 125.0 } else { 50.0 };
            if ui.available_width() < room {
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                widgets::badge(ui, t, d.name(), t.accent).on_hover_text(trf(
                    "{name} · {kind}",
                    &[("name", &conn.name), ("kind", conn.kind.label())],
                ));
                if conn.production {
                    widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                }
            });
        });
    });

    let Some(Tab::Query(q)) = app.tabs.get_mut(i) else {
        return;
    };
    let total_h = ui.available_height();
    let editor_h = (total_h * q.split).clamp(80.0, (total_h - 120.0).max(80.0));

    // Completion keys go before the editor sees them.
    let accept = completion_keys(ui, &mut q.completion);
    let edit_id = Id::unique(("sql", i));
    if accept
        && let Some(c) = q.completion.take()
        && let Some(cursor) = insert_completion(ui, edit_id, &mut q.text, &c)
    {
        q.cursor = cursor;
    }

    // Editor with line numbers.
    let current = ui.ctx().memory_mut(|m| {
        let cache = m
            .caches
            .cache::<egui::cache::FrameCache<Option<(usize, usize)>, StatementFinder>>();
        *cache.get((q.text.as_str(), d, q.cursor))
    });
    let mut popup_at = None;
    let (mut changed, mut caret) = (false, None);
    egui::Frame::new().fill(t.editor_bg).show(ui, |ui| {
        ui.set_height(editor_h);
        egui::ScrollArea::vertical()
            .id_salt(("sql_scroll", i))
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let lines = q.text.split('\n').count().max(1);
                    let nums: String = (1..=lines).map(|n| format!("{n}\n")).collect();
                    egui::Frame::new()
                        .inner_margin(Margin {
                            left: 8,
                            right: 6,
                            top: 4,
                            bottom: 0,
                        })
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(nums.trim_end())
                                        .font(FontId::monospace(13.0))
                                        .color(t.text_muted.gamma_multiply(0.8)),
                                )
                                .selectable(false),
                            );
                        });
                    let tt = *t;
                    let mut layouter = move |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| -> Arc<egui::Galley> {
                        let mut job = editor_job(ui.ctx(), buf.as_str(), d, &tt, current);
                        job.wrap.max_width = wrap;
                        ui.painter().layout_job(job)
                    };
                    let out = TextEdit::multiline(&mut q.text)
                        .id(edit_id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .margin(Margin::symmetric(4, 4))
                        .desired_width(f32::INFINITY)
                        .desired_rows(((editor_h / 17.0) as usize).max(4))
                        .lock_focus(true)
                        .hint_text(crate::keys::hint(tr(
                            "Write SQL here. Ctrl+Enter runs the statement at the cursor.",
                        )))
                        .layouter(&mut layouter)
                        .show(ui);
                    let _ = (*out.response).clone().accessible_name(tr("SQL editor"));
                    if let Some(r) = out.cursor_range {
                        q.cursor = char_to_byte(&q.text, r.primary.index.into());
                        // Remember a selection for "run selection".
                        let other = char_to_byte(&q.text, r.secondary.index.into());
                        q.selection = (other != q.cursor).then(|| (q.cursor.min(other), q.cursor.max(other)));
                        if q.completion.is_some() {
                            let pos = out.galley.pos_from_cursor(r.primary);
                            popup_at = Some(out.galley_pos + pos.left_bottom().to_vec2() + vec2(0.0, 2.0));
                        }
                    }
                    changed = out.response.changed();
                    if let Some(r) = out.cursor_range {
                        caret = Some(out.galley_pos + out.galley.pos_from_cursor(r.primary).left_bottom().to_vec2());
                    }
                    if popup_at.is_none() && q.completion.is_some() {
                        popup_at = Some(out.galley_pos + vec2(40.0, 20.0));
                    }
                });
            });
    });

    // The list of names is long for large schemas: it is built only after typing.
    if changed {
        let names = app.completion_names();
        if let Some(Tab::Query(q)) = app.tabs.get_mut(i) {
            update_completion(q, &names, false);
            popup_at = caret.map(|p| p + vec2(0.0, 2.0));
        }
    }
    let Some(Tab::Query(q)) = app.tabs.get_mut(i) else {
        return;
    };

    // Completion popup.
    if let (Some(c), Some(pos)) = (q.completion.as_mut(), popup_at)
        && let Some(k) = completion_popup(ui, t, Id::unique(("completion", i)), c, pos).0
    {
        c.selected = k;
    }

    // Splitter.
    let (sr, sresp) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::drag());
    sresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Splitter, true, tr("Resize editor")));
    if sresp.hovered() || sresp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    ui.painter().rect_filled(sr, CornerRadius::ZERO, t.surface_alt);
    ui.painter()
        .line_segment([sr.left_top(), sr.right_top()], egui::Stroke::new(1.0, t.border));
    if sresp.dragged() && total_h > 0.0 {
        q.split = (q.split + sresp.drag_delta().y / total_h).clamp(0.15, 0.85);
    }

    // Results.
    if running {
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.spinner();
            ui.label(tr("Running …"));
        });
        return;
    }
    if q.results.is_empty() && q.messages.is_empty() {
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(widgets::muted(
                t,
                tr("Results appear here. Several statements give several result tabs."),
            ));
        });
        return;
    }
    egui::Frame::new().inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let mut sel = q.result_tab.min(q.results.len());
            let labels: Vec<String> = q
                .results
                .iter()
                .map(|r| format!("{} ({})", r.title, group_digits(r.rows.rows.len() as u64)))
                .chain(std::iter::once(trf(
                    "Messages ({n})",
                    &[("n", &q.messages.len().to_string())],
                )))
                .collect();
            let opts: Vec<(usize, &str)> = labels.iter().enumerate().map(|(k, l)| (k, l.as_str())).collect();
            if widgets::segmented(ui, t, &mut sel, &opts) {
                q.result_tab = sel;
                q.result_cursor = None;
            }
        });
    });
    let rt = q.result_tab.min(q.results.len());
    if let Some(r) = q.results.get(rt) {
        let footer_h = 26.0;
        let h = (ui.available_height() - footer_h).max(40.0);
        let mut cursor = q.result_cursor;
        ui.allocate_ui(vec2(ui.available_width(), h), |ui| {
            crate::grid::result_grid(ui, t, &format!("res{i}_{rt}"), &r.rows, &mut cursor);
        });
        q.result_cursor = cursor;
        egui::Frame::new()
            .fill(t.surface_alt)
            .inner_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), footer_h));
                ui.horizontal_centered(|ui| {
                    ui.label(
                        widgets::muted(
                            t,
                            trf(
                                "{rows} rows · {ms} ms",
                                &[
                                    ("rows", &group_digits(r.rows.rows.len() as u64)),
                                    ("ms", &r.ms.to_string()),
                                ],
                            ),
                        )
                        .size(12.0),
                    );
                    if r.rows.truncated {
                        widgets::badge(ui, t, tr("limited: more rows exist"), t.warning);
                    }
                    if r.rows.cells_cut {
                        widgets::badge(ui, t, tr("long values cut"), t.warning);
                    }
                });
            });
    } else {
        egui::ScrollArea::vertical()
            .id_salt(("msgs", i))
            .auto_shrink(false)
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(14, 6))
                    .show(ui, |ui| {
                        for (kind, text) in &q.messages {
                            ui.horizontal(|ui| {
                                let (icon, col) = match kind {
                                    MsgKind::Ok => (Icon::Check, t.success),
                                    MsgKind::Info => (Icon::Log, t.text_muted),
                                    MsgKind::Error => (Icon::Warning, t.danger),
                                };
                                icons::show(ui, icon, 14.0, col);
                                ui.label(RichText::new(text).monospace().size(12.5));
                            });
                        }
                    });
            });
    }
}

fn command_tip(id: &str) -> String {
    match crate::app::command_meta(id) {
        Some((label, Some(s))) => format!("{} ({s})", tr(label)),
        Some((label, None)) => tr(label).to_string(),
        None => id.to_string(),
    }
}

/// The suggestion list at `pos`: the clicked entry, and the layer it is drawn on.
pub fn completion_popup(
    ui: &Ui,
    t: &Tokens,
    id: Id,
    c: &Completion,
    pos: egui::Pos2,
) -> (Option<usize>, egui::LayerId) {
    let mut chosen = None;
    let area = egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .fill(t.surface)
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(280.0);
                    for (k, (word, kind)) in c.items.iter().enumerate() {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, word));
                        if k == c.selected {
                            ui.painter().rect_filled(r, t.r_small(), t.accent_soft);
                        }
                        let icon = match *kind {
                            "table" => Icon::Table,
                            "view" => Icon::View,
                            "column" => Icon::Index,
                            _ => Icon::Query,
                        };
                        icons::paint(
                            ui,
                            egui::Rect::from_center_size(r.left_center() + vec2(12.0, 0.0), vec2(13.0, 13.0)),
                            icon,
                            t.text_muted,
                        );
                        ui.painter().text(
                            r.left_center() + vec2(26.0, 0.0),
                            Align2::LEFT_CENTER,
                            word,
                            FontId::monospace(12.5),
                            t.text,
                        );
                        let kl = match *kind {
                            "table" => tr("table"),
                            "view" => tr("view"),
                            "column" => tr("column"),
                            _ => tr("keyword"),
                        };
                        ui.painter().text(
                            r.right_center() - vec2(8.0, 0.0),
                            Align2::RIGHT_CENTER,
                            kl,
                            FontId::proportional(11.0),
                            t.text_muted,
                        );
                        if resp.clicked() {
                            chosen = Some(k);
                        }
                    }
                    ui.label(widgets::muted(t, tr("Tab or Enter inserts, Esc closes")).size(11.0));
                });
        });
    (chosen, area.response.layer_id)
}
