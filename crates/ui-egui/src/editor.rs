//! Query tab: SQL editor with highlighting, completion and simulated execution.
//!
//! Execution is simulated on the demo data (the clickdummy has no driver yet) and every
//! message says so; it understands just enough SQL to make the screens meaningful.

use std::ops::Range;
use std::sync::Arc;

use dbcraft_i18n::{tr, trf};
use dbcraft_sql::{Dialect, TokenKind};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Id, Key, Layout, Margin, Order, RichText, Sense, TextEdit, Ui, vec2,
};

use crate::app::{App, Completion, MsgKind, QResult, QueryTab, Tab};
use crate::demo::{self, Cell, Table};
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
    let cur = q.cursor.min(q.text.len());
    let before = q.text.get(..cur).unwrap_or("");
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map_or(cur, |(i, _)| i);
    let prefix = q.text.get(start..cur).unwrap_or("").to_lowercase();
    if prefix.chars().count() < 2 && !forced {
        q.completion = None;
        return;
    }
    let mut items: Vec<(String, &'static str)> = names
        .iter()
        .filter(|(n, _)| {
            let l = n.to_lowercase();
            l.starts_with(&prefix) && l != prefix
        })
        .cloned()
        .collect();
    // Schema names before keywords.
    items.sort_by_key(|(n, k)| (*k == "keyword", n.len()));
    items.truncate(8);
    q.completion = if items.is_empty() {
        None
    } else {
        Some(Completion {
            items,
            selected: 0,
            start,
            end: cur,
        })
    };
}

pub fn query_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Query(q)) = app.tabs.get(i) else { return };
    let Some(conn) = app.conns.get(q.conn).cloned() else {
        return;
    };
    let d = conn.kind.dialect();
    let running = q.running.is_some();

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
                    .width(140.0)
                    .show_ui(ui, |ui| {
                        for db in &conn.databases {
                            ui.selectable_value(&mut q.db, db.name.clone(), &db.name);
                        }
                    })
                    .response
                    .on_hover_text(tr("Database for this query"));
                ui.add_space(6.0);
                let mut auto = q.autocommit;
                if widgets::segmented(ui, t, &mut auto, &[(true, tr("Auto-commit")), (false, tr("Manual"))]) {
                    q.autocommit = auto;
                }
            }
            let tx = matches!(app.tabs.get(i), Some(Tab::Query(q)) if q.open_tx);
            if tx {
                ui.add_space(6.0);
                widgets::badge(ui, t, tr("Transaction open"), t.warning);
                if icons::tool(ui, t, Icon::Check, tr("Commit"), true).clicked() {
                    app.run("tx.commit");
                }
                if icons::tool(ui, t, Icon::Undo, tr("Rollback"), true).clicked() {
                    app.run("tx.rollback");
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                widgets::badge(ui, t, d.name(), t.accent);
                ui.label(widgets::muted(t, &conn.name).size(12.0));
                if conn.production {
                    widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                }
            });
        });
    });

    let names = app.completion_names();
    let Some(Tab::Query(q)) = app.tabs.get_mut(i) else {
        return;
    };
    let total_h = ui.available_height();
    let editor_h = (total_h * q.split).clamp(80.0, (total_h - 120.0).max(80.0));

    // Completion keys go before the editor sees them.
    let mut accept = false;
    if let Some(c) = q.completion.as_mut() {
        ui.input_mut(|inp| {
            if inp.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                c.selected = (c.selected + 1).min(c.items.len().saturating_sub(1));
            }
            if inp.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                c.selected = c.selected.saturating_sub(1);
            }
            accept =
                inp.consume_key(egui::Modifiers::NONE, Key::Tab) || inp.consume_key(egui::Modifiers::NONE, Key::Enter);
        });
        if ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            q.completion = None;
        }
    }
    let edit_id = Id::unique(("sql", i));
    if accept
        && let Some(c) = q.completion.take()
        && let Some((word, _)) = c.items.get(c.selected)
        && q.text.get(c.start..c.end).is_some()
    {
        q.text.replace_range(c.start..c.end, word);
        q.cursor = c.start + word.len();
        if let Some(mut state) = TextEdit::load_state(ui.ctx(), edit_id) {
            let cc = CCursor::new(byte_to_char(&q.text, q.cursor));
            state.cursor.set_char_range(Some(CCursorRange::one(cc)));
            state.store(ui.ctx(), edit_id);
        }
    }

    // Editor with line numbers.
    let current = dbcraft_sql::statement_at(&q.text, d, q.cursor).map(|s| s.range);
    let mut popup_at = None;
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
                    let cur = current.clone();
                    let tt = *t;
                    let mut layouter = move |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| -> Arc<egui::Galley> {
                        let mut job = highlight(buf.as_str(), d, &tt, cur.clone(), 13.0);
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
                        .hint_text(tr("Write SQL here. Ctrl+Enter runs the statement at the cursor."))
                        .layouter(&mut layouter)
                        .show(ui);
                    let _ = (*out.response).clone().accessible_name(tr("SQL editor"));
                    if let Some(r) = out.cursor_range {
                        q.cursor = char_to_byte(&q.text, r.primary.index.into());
                        if q.completion.is_some() {
                            let pos = out.galley.pos_from_cursor(r.primary);
                            popup_at = Some(out.galley_pos + pos.left_bottom().to_vec2() + vec2(0.0, 2.0));
                        }
                    }
                    if out.response.changed() {
                        update_completion(q, &names, false);
                        if q.completion.is_some()
                            && let Some(r) = out.cursor_range
                        {
                            let pos = out.galley.pos_from_cursor(r.primary);
                            popup_at = Some(out.galley_pos + pos.left_bottom().to_vec2() + vec2(0.0, 2.0));
                        }
                    }
                    if popup_at.is_none() && q.completion.is_some() {
                        popup_at = Some(out.galley_pos + vec2(40.0, 20.0));
                    }
                });
            });
    });

    // Completion popup.
    if let (Some(c), Some(pos)) = (q.completion.as_mut(), popup_at) {
        let mut chosen = None;
        egui::Area::new(Id::unique(("completion", i)))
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
        if let Some(k) = chosen {
            c.selected = k;
        }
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
            ui.label(tr("Running … (simulated)"));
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
                .map(|r| format!("{} ({})", r.title, group_digits(r.rows.len() as u64)))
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
            crate::grid::result_grid(ui, t, &format!("res{i}_{rt}"), &r.columns, &r.rows, &mut cursor);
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
                                "{rows} rows · {ms} ms · simulated",
                                &[("rows", &group_digits(r.rows.len() as u64)), ("ms", &r.ms.to_string())],
                            ),
                        )
                        .size(12.0),
                    );
                    if r.limited {
                        widgets::badge(ui, t, tr("limited to 1,000 rows"), t.warning);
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

// ---- simulated execution ------------------------------------------------------------------

/// Called when the simulated server "answers" (after a short delay, see `App::tick`).
pub fn finish_run(app: &mut App, i: usize) {
    let Some(Tab::Query(q)) = app.tabs.get(i) else { return };
    let Some((_, stmts, explain)) = q.running.clone() else {
        return;
    };
    let Some(conn) = app.conns.get(q.conn) else { return };
    let tables: Vec<Table> = conn
        .databases
        .iter()
        .filter(|d| d.name == q.db)
        .flat_map(|d| d.schemas.iter().flat_map(|s| s.tables.iter().cloned()))
        .collect();
    let d = conn.kind.dialect();
    let version = conn.version.clone();
    let autocommit = q.autocommit;
    let mut results = Vec::new();
    let mut messages = Vec::new();
    let mut wrote = false;
    for (k, stmt) in stmts.iter().enumerate() {
        let ms = 2 + (stmt.len() as u32 * 7) % 90;
        match simulate(stmt, d, &tables, explain, &version) {
            Outcome::Rows(columns, rows, limited) => {
                messages.push((
                    MsgKind::Ok,
                    trf(
                        "Statement {n}: {rows} rows in {ms} ms (simulated)",
                        &[
                            ("n", &(k + 1).to_string()),
                            ("rows", &rows.len().to_string()),
                            ("ms", &ms.to_string()),
                        ],
                    ),
                ));
                results.push(QResult {
                    title: trf("Result {n}", &[("n", &(results.len() + 1).to_string())]),
                    columns,
                    rows,
                    ms,
                    limited,
                });
            }
            Outcome::Affected(n) => {
                wrote = true;
                messages.push((
                    MsgKind::Ok,
                    trf(
                        "Statement {n}: {rows} rows affected (simulated, nothing was written)",
                        &[("n", &(k + 1).to_string()), ("rows", &n.to_string())],
                    ),
                ));
            }
            Outcome::Ok => messages.push((
                MsgKind::Ok,
                trf(
                    "Statement {n}: OK (simulated, nothing was changed)",
                    &[("n", &(k + 1).to_string())],
                ),
            )),
            Outcome::Error(e) => {
                messages.push((
                    MsgKind::Error,
                    trf("Statement {n}: {error}", &[("n", &(k + 1).to_string()), ("error", &e)]),
                ));
                break;
            }
        }
    }
    let Some(Tab::Query(q)) = app.tabs.get_mut(i) else {
        return;
    };
    q.running = None;
    // First result tab, or the messages when there is no result set.
    q.result_tab = 0;
    q.results = results;
    q.messages = messages;
    q.result_cursor = None;
    if wrote && !autocommit {
        q.open_tx = true;
    }
}

enum Outcome {
    Rows(Vec<String>, Vec<Vec<Cell>>, bool),
    Affected(u64),
    Ok,
    Error(String),
}

/// Meaningful words of a statement, upper-cased keywords, names without quotes.
fn words(stmt: &str, d: Dialect) -> Vec<(TokenKind, String)> {
    dbcraft_sql::tokenize(stmt, d)
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
        .filter_map(|t| {
            let s = stmt.get(t.range)?;
            let s = match t.kind {
                TokenKind::QuotedIdent => s
                    .trim_matches(|c| c == '`' || c == '[' || c == ']' || c == '"')
                    .to_string(),
                _ => s.to_string(),
            };
            Some((t.kind, s))
        })
        .collect()
}

fn is_kw(w: &(TokenKind, String), k: &str) -> bool {
    w.0 == TokenKind::Keyword && w.1.eq_ignore_ascii_case(k)
}

fn simulate(stmt: &str, d: Dialect, tables: &[Table], explain: bool, version: &str) -> Outcome {
    let w = words(stmt, d);
    let Some(first) = w.first() else { return Outcome::Ok };
    let verb = first.1.to_ascii_uppercase();
    let find_table = |name: &str| tables.iter().find(|t| t.name.eq_ignore_ascii_case(name));
    // Tables after FROM/JOIN/INTO/UPDATE with their aliases.
    let mut used: Vec<(&Table, String)> = Vec::new();
    let mut missing = None;
    for (k, x) in w.iter().enumerate() {
        if ["FROM", "JOIN", "INTO", "UPDATE"].iter().any(|kw| is_kw(x, kw)) {
            // Skip a schema prefix: dbo.orders
            let mut j = k + 1;
            if w.get(j + 1).is_some_and(|p| p.1 == ".") {
                j += 2;
            }
            if let Some(n) = w
                .get(j)
                .filter(|n| matches!(n.0, TokenKind::Ident | TokenKind::QuotedIdent))
            {
                match find_table(&n.1) {
                    Some(t) => {
                        let mut a = j + 1;
                        if w.get(a).is_some_and(|x| is_kw(x, "AS")) {
                            a += 1;
                        }
                        let alias = w
                            .get(a)
                            .filter(|x| x.0 == TokenKind::Ident)
                            .map_or(t.name.clone(), |x| x.1.clone());
                        used.push((t, alias));
                    }
                    None => missing = Some(n.1.clone()),
                }
            }
        }
    }
    if let Some(m) = missing {
        let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        return Outcome::Error(trf(
            "Table '{name}' does not exist (demo tables: {list})",
            &[("name", &m), ("list", &names.join(", "))],
        ));
    }
    if explain || verb == "EXPLAIN" {
        let tname = used.first().map_or("dual".to_string(), |(t, _)| t.name.clone());
        let uses_index = stmt.to_lowercase().contains("customer_id");
        return match d {
            Dialect::MySql => Outcome::Rows(
                [
                    "id",
                    "select_type",
                    "table",
                    "type",
                    "possible_keys",
                    "key",
                    "rows",
                    "Extra",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect(),
                vec![vec![
                    Cell::Int(1),
                    Cell::Text("SIMPLE".into()),
                    Cell::Text(tname),
                    Cell::Text(if uses_index { "ref" } else { "ALL" }.into()),
                    if uses_index {
                        Cell::Text("ix_orders_customer".into())
                    } else {
                        Cell::Null
                    },
                    if uses_index {
                        Cell::Text("ix_orders_customer".into())
                    } else {
                        Cell::Null
                    },
                    Cell::Int(if uses_index { 3 } else { 48_213 }),
                    Cell::Text(if uses_index { "" } else { "Using where" }.into()),
                ]],
                false,
            ),
            Dialect::MsSql => Outcome::Rows(
                ["Operation", "Object", "EstimateRows", "EstimatedCost"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                vec![
                    vec![
                        Cell::Text("SELECT".into()),
                        Cell::Null,
                        Cell::Dec("3".into()),
                        Cell::Dec("0.0065".into()),
                    ],
                    vec![
                        Cell::Text("Index Seek".into()),
                        Cell::Text(format!("[dbo].[{tname}].[ix_orders_customer]")),
                        Cell::Dec("3".into()),
                        Cell::Dec("0.0032".into()),
                    ],
                ],
                false,
            ),
        };
    }
    match verb.as_str() {
        "SELECT" | "WITH" => select(stmt, &w, &used, version),
        "SHOW" | "DESCRIBE" | "DESC" => Outcome::Rows(
            vec!["Tables".into()],
            tables.iter().map(|t| vec![Cell::Text(t.name.clone())]).collect(),
            false,
        ),
        "INSERT" => Outcome::Affected(1),
        "UPDATE" | "DELETE" => {
            if w.iter().any(|x| is_kw(x, "WHERE")) {
                Outcome::Affected(1)
            } else {
                Outcome::Affected(used.first().map_or(0, |(t, _)| t.rows))
            }
        }
        _ => Outcome::Ok,
    }
}

/// Very small SELECT evaluator over the demo rows: select list, one JOIN via `<table>_id`,
/// WHERE col = x / IN (…), GROUP BY one column with COUNT/SUM, ORDER BY, LIMIT/TOP.
fn select(stmt: &str, w: &[(TokenKind, String)], used: &[(&Table, String)], version: &str) -> Outcome {
    let upper: Vec<String> = w.iter().map(|x| x.1.to_ascii_uppercase()).collect();
    let pos = |k: &str| upper.iter().position(|u| u == k);
    let Some((main, _)) = used.first() else {
        // SELECT without FROM: one row.
        let expr = stmt.get(6..).unwrap_or("").trim().trim_end_matches(';').to_string();
        let v = if expr.to_uppercase().contains("VERSION") {
            Cell::Text(version.to_string())
        } else if let Ok(n) = expr.parse::<i64>() {
            Cell::Int(n)
        } else {
            Cell::Text(expr.clone())
        };
        return Outcome::Rows(vec![expr], vec![vec![v]], false);
    };
    let from = pos("FROM").unwrap_or(w.len());
    // Select list items: split on commas at depth 0.
    let mut items: Vec<Vec<&(TokenKind, String)>> = vec![Vec::new()];
    let mut depth = 0i32;
    let mut start = 1;
    if upper.get(1).is_some_and(|u| u == "TOP") {
        start = 3;
    }
    for x in w.get(start..from).unwrap_or(&[]) {
        match x.1.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                items.push(Vec::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = items.last_mut() {
            last.push(x);
        }
    }
    enum Expr {
        Col(Option<String>, String),
        Count,
        Sum(String),
    }
    let mut exprs: Vec<(String, Expr)> = Vec::new();
    for it in items.iter().filter(|it| !it.is_empty()) {
        let text: String = it.iter().map(|x| x.1.as_str()).collect::<Vec<_>>().join(" ");
        let alias_at = it.iter().position(|x| is_kw(x, "AS"));
        let label = alias_at
            .and_then(|a| it.get(a + 1))
            .map(|x| x.1.clone())
            .unwrap_or_else(|| {
                text.replace(" . ", ".")
                    .replace(" ( ", "(")
                    .replace(" )", ")")
                    .replace("( ", "(")
            });
        let body = &it[..alias_at.unwrap_or(it.len())];
        let first = body.first().map(|x| x.1.to_ascii_uppercase()).unwrap_or_default();
        if text.trim() == "*" {
            for c in &main.columns {
                exprs.push((c.name.clone(), Expr::Col(None, c.name.clone())));
            }
        } else if first == "COUNT" {
            exprs.push((label, Expr::Count));
        } else if first == "SUM" {
            let col = body
                .iter()
                .rev()
                .find(|x| x.0 == TokenKind::Ident || x.0 == TokenKind::QuotedIdent);
            exprs.push((label, Expr::Sum(col.map(|x| x.1.clone()).unwrap_or_default())));
        } else {
            let names: Vec<&String> = body
                .iter()
                .filter(|x| matches!(x.0, TokenKind::Ident | TokenKind::QuotedIdent))
                .map(|x| &x.1)
                .collect();
            let (prefix, col) = match names.as_slice() {
                [p, c] => (Some((*p).clone()), (*c).clone()),
                [c] => (None, (*c).clone()),
                _ => (None, label.clone()),
            };
            let label = if alias_at.is_some() { label } else { col.clone() };
            exprs.push((label, Expr::Col(prefix, col)));
        }
    }
    // Which table does a column come from?
    let table_for = |prefix: &Option<String>, col: &str| -> Option<&Table> {
        match prefix {
            Some(p) => used.iter().find(|(_, a)| a.eq_ignore_ascii_case(p)).map(|(t, _)| *t),
            None => used
                .iter()
                .find(|(t, _)| t.columns.iter().any(|c| c.name.eq_ignore_ascii_case(col)))
                .map(|(t, _)| *t),
        }
    };
    let value = |prefix: &Option<String>, col: &str, row: u64| -> Cell {
        let Some(t) = table_for(prefix, col) else {
            return Cell::Null;
        };
        if t.name == main.name {
            return demo::cell(&t.name, col, row);
        }
        // Joined table: follow `<singular>_id` of the main table.
        let fk = format!("{}_id", t.name.trim_end_matches('s'));
        match demo::cell(&main.name, &fk, row) {
            Cell::Int(id) if id > 0 => demo::cell(&t.name, col, (id - 1) as u64),
            _ => Cell::Null,
        }
    };
    // WHERE: col = 'x' or col IN ('a', 'b') (on the main table); other conditions ignored.
    let mut cond: Option<(String, Vec<String>)> = None;
    if let Some(wp) = pos("WHERE") {
        let col = w.get(wp + 1..).and_then(|r| {
            let mut k = 0;
            if r.get(1).is_some_and(|x| x.1 == ".") {
                k = 2;
            }
            r.get(k).map(|x| (k, x.1.clone()))
        });
        if let Some((k, col)) = col {
            let op_at = wp + 1 + k + 1;
            let vals: Vec<String> = match upper.get(op_at).map(String::as_str) {
                Some("=") => w.get(op_at + 1).map(|x| vec![unquote(&x.1)]).unwrap_or_default(),
                Some("IN") => w
                    .get(op_at + 1..)
                    .unwrap_or(&[])
                    .iter()
                    .take_while(|x| x.1 != ")")
                    .filter(|x| x.0 == TokenKind::String || x.0 == TokenKind::Number)
                    .map(|x| unquote(&x.1))
                    .collect(),
                _ => Vec::new(),
            };
            if !vals.is_empty() && main.columns.iter().any(|c| c.name.eq_ignore_ascii_case(&col)) {
                cond = Some((col, vals));
            }
        }
    }
    let limit: usize = pos("LIMIT")
        .and_then(|p| w.get(p + 1))
        .or_else(|| pos("TOP").and_then(|p| w.get(p + 1)))
        .and_then(|x| x.1.parse().ok())
        .unwrap_or(1000);
    let scan = main.rows.min(20_000);
    let rows_iter = (0..scan).filter(|r| {
        cond.as_ref().is_none_or(|(c, vals)| {
            vals.iter()
                .any(|v| demo::cell(&main.name, c, *r).display().eq_ignore_ascii_case(v))
        })
    });
    let group = pos("GROUP").and_then(|p| w.get(p + 2)).map(|x| x.1.clone());
    let mut out: Vec<Vec<Cell>> = Vec::new();
    if let Some(g) = group {
        let mut groups: Vec<(String, u64, f64)> = Vec::new();
        let sum_col = exprs.iter().find_map(|(_, e)| match e {
            Expr::Sum(c) => Some(c.clone()),
            _ => None,
        });
        for r in rows_iter {
            let key = demo::cell(&main.name, &g, r).display();
            let add = sum_col
                .as_ref()
                .and_then(|c| demo::cell(&main.name, c, r).display().parse::<f64>().ok())
                .unwrap_or(0.0);
            match groups.iter_mut().find(|(k, ..)| *k == key) {
                Some(e) => {
                    e.1 += 1;
                    e.2 += add;
                }
                None => groups.push((key, 1, add)),
            }
        }
        groups.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, n, sum) in groups {
            out.push(
                exprs
                    .iter()
                    .map(|(_, e)| match e {
                        Expr::Count => Cell::Int(n as i64),
                        Expr::Sum(_) => Cell::Dec(format!("{sum:.2}")),
                        Expr::Col(..) => Cell::Text(key.clone()),
                    })
                    .collect(),
            );
        }
    } else {
        let mut ids: Vec<u64> = rows_iter.collect();
        if let Some(op) = pos("ORDER") {
            let col = w.get(op + 2..).and_then(|r| {
                if r.get(1).is_some_and(|x| x.1 == ".") {
                    r.get(2)
                } else {
                    r.first()
                }
            });
            let desc = upper.get(op..).is_some_and(|r| r.iter().any(|u| u == "DESC"));
            if let Some(col) = col {
                let c = col.1.clone();
                ids.sort_by(|a, b| {
                    let (x, y) = (
                        demo::cell(&main.name, &c, *a).display(),
                        demo::cell(&main.name, &c, *b).display(),
                    );
                    let o = match (x.parse::<f64>(), y.parse::<f64>()) {
                        (Ok(p), Ok(q)) => p.total_cmp(&q),
                        _ => x.cmp(&y),
                    };
                    if desc { o.reverse() } else { o }
                });
            }
        }
        for r in ids.into_iter().take(limit.min(1000)) {
            out.push(
                exprs
                    .iter()
                    .map(|(_, e)| match e {
                        Expr::Col(p, c) => value(p, c, r),
                        Expr::Count => Cell::Int(1),
                        Expr::Sum(c) => demo::cell(&main.name, c, r),
                    })
                    .collect(),
            );
        }
    }
    let limited = limit > 1000 && out.len() >= 1000;
    Outcome::Rows(exprs.into_iter().map(|(l, _)| l).collect(), out, limited)
}

fn unquote(s: &str) -> String {
    s.trim_start_matches('N').trim_matches('\'').to_string()
}
