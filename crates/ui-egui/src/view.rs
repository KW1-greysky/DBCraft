//! Main window: title bar with menus, toolbar, connection tree, object tabs, bottom panel
//! (jobs, history, log) and status bar.

use dbcraft_i18n::{tr, trf};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Id, Key, KeyboardShortcut, Layout, Margin, Modifiers, Order, Rect,
    RichText, Sense, Stroke, TextEdit, Ui, pos2, vec2,
};

use crate::app::{App, BottomTab, MENUS, ObjRef, Tab, UI_COMMANDS, command_meta};
use crate::icons::{self, Icon};
use crate::theme::{ThemeMode, Tokens};
use crate::widgets;
use dbcraft_core::{AgentAccess, ConnId, DbKind, Mark};
use dbcraft_engine::{ConnState, LogKind};
use serde_json::json;

const TAB_H: f32 = 34.0;
const TREE_ROW_H: f32 = 24.0;

pub fn mark_color(t: &Tokens, m: Mark) -> Option<Color32> {
    match m {
        Mark::None => None,
        Mark::Red => Some(t.danger),
        Mark::Amber => Some(t.warning),
        Mark::Green => Some(t.success),
        Mark::Blue => Some(t.accent),
    }
}

/// A group below a schema: id, label, icon and its items as (name, hint).
type ObjectGroup<'a> = (&'a str, &'a str, Icon, Vec<(String, String)>);

/// One visible row of the connection tree (built first, drawn second).
struct TreeRow {
    key: String,
    depth: usize,
    label: String,
    hint: String,
    icon: Icon,
    icon_color: Color32,
    expandable: bool,
    expanded: bool,
    muted: bool,
    kind: RowKind,
}

#[derive(Clone)]
enum RowKind {
    Folder,
    Conn(ConnId),
    /// Loading, connecting or an error line.
    Status,
    Container,
    /// A database of an open connection.
    Database(ConnId, String),
    Table(ObjRef),
    Object,
    /// A saved query (by id).
    Saved(u32),
}

/// Connection and database of a tree key `c/<conn>/<db>/…`.
fn db_of_key(key: &str) -> Option<(ConnId, String)> {
    let mut parts = key.strip_prefix("c/")?.split('/');
    let conn = parts.next()?.parse().ok()?;
    Some((conn, parts.next()?.to_string()))
}

/// Context menu entries that run a command with `key` selected.
fn menu_items(ui: &mut Ui, ids: &[&'static str], key: &str, actions: &mut Vec<TreeAction>) {
    ui.set_min_width(200.0);
    for &id in ids {
        if let Some((label, _)) = command_meta(id)
            && ui.button(tr(label)).clicked()
        {
            actions.push(TreeAction::Run(id, key.to_string()));
            ui.close();
        }
    }
}

enum TreeAction {
    Toggle(String, Option<ConnId>),
    Select(String),
    Open(ObjRef),
    OpenSaved(u32),
    DeleteSaved(u32),
    Run(&'static str, String),
    /// New query tab on this database.
    QueryIn(ConnId, String),
    /// Load the objects of this database again.
    Refresh(ConnId, String),
    /// Open the table's CREATE statement.
    ShowDdl(ObjRef),
}

/// Room for the close, minimize and zoom buttons of macOS.
const MAC_BUTTONS_W: f32 = 70.0;

impl App {
    pub fn show(&mut self, ui: &mut Ui) {
        let t = Tokens::for_theme(ui.ctx().theme());
        let dt = f64::from(ui.input(|i| i.stable_dt).min(0.1));
        let busy = self.update();
        if std::mem::take(&mut self.tabs_moved) {
            // Or undo in one SQL tab would bring back the text of another.
            ui.ctx().data_mut(|d| {
                for i in 0..=self.tabs.len() {
                    d.remove::<egui::text_edit::TextEditState>(Id::unique(("sql", i)));
                }
            });
        }
        self.advance(dt);
        if busy {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        if let Some((_, until)) = &self.notice {
            if self.now > *until {
                self.notice = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        if let Some(text) = self.clipboard.take() {
            ui.ctx().copy_text(text);
        }
        self.shortcuts(ui);
        crate::grid::tab_key(self, ui);
        if self.custom_frame {
            window_frame(ui);
        }

        egui::Panel::top("menubar")
            .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin {
                left: 12,
                right: 6,
                top: 0,
                bottom: 0,
            }))
            .show_separator_line(false)
            .exact_size(42.0)
            .show(ui, |ui| self.title_bar(ui, &t));
        egui::Panel::top("toolbar")
            .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin {
                left: 10,
                right: 12,
                top: 0,
                bottom: 8,
            }))
            .show_separator_line(false)
            .show(ui, |ui| self.toolbar(ui, &t));
        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(t.surface)
                    .stroke(Stroke::new(1.0, t.border))
                    .inner_margin(Margin::symmetric(12, 0)),
            )
            .show_separator_line(false)
            .exact_size(28.0)
            .show(ui, |ui| self.status_bar(ui, &t));
        if self.sidebar_open {
            egui::Panel::left("tree")
                .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin {
                    left: 12,
                    right: 0,
                    top: 0,
                    bottom: 10,
                }))
                .show_separator_line(false)
                .resizable(true)
                .default_size(280.0)
                .size_range(220.0..=420.0)
                .show(ui, |ui| self.sidebar(ui, &t));
        }
        if self.bottom_open {
            egui::Panel::bottom("bottom")
                .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin {
                    left: 10,
                    right: 12,
                    top: 0,
                    bottom: 10,
                }))
                .show_separator_line(false)
                .resizable(true)
                .default_size(210.0)
                .size_range(120.0..=480.0)
                .show(ui, |ui| self.bottom_panel(ui, &t));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin {
                left: 10,
                right: 12,
                top: 0,
                bottom: 10,
            }))
            .show(ui, |ui| self.tab_area(ui, &t));

        self.palette_overlay(ui, &t);
        self.dialogs(ui, &t);
        self.notice_toast(ui, &t);

        // Closing the window with unsaved changes or open transactions asks first.
        if ui.ctx().input(|i| i.viewport().close_requested()) && !self.quit_requested {
            let dirty = self.tabs.iter().any(crate::app::Tab::dirty);
            let open = self.all_open_transactions();
            if dirty || !open.is_empty() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.dialog.is_none() {
                    self.quit();
                }
            }
        }
        // A dialog of the quit was cancelled: no restart later by surprise.
        if self.restart_pending && self.dialog.is_none() && !self.quit_requested {
            self.restart_pending = false;
        }
        if self.quit_requested && std::mem::take(&mut self.restart_pending) {
            // The new version takes this one's place once the window is gone.
            if let (Some(slot), Some(staged)) = (&self.handover, self.s.update_take_staged())
                && let Ok(mut slot) = slot.lock()
            {
                *slot = Some(staged);
            }
        }
        if self.quit_requested {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ui.ctx().set_theme(self.theme.preference());
    }

    /// A command picked in the system's menu bar: same rules as for a shortcut.
    pub fn menu_command(&mut self, id: &'static str) {
        if self.dialog.is_none() && self.palette.is_none() && self.enabled(id) {
            self.run(id);
        }
    }

    // ---- shortcuts ------------------------------------------------------------------------

    fn shortcuts(&mut self, ui: &mut Ui) {
        if self.dialog.is_some() || self.palette.is_some() {
            return;
        }
        let cmd = Modifiers::COMMAND;
        let shift = Modifiers::SHIFT;
        // egui matches Shift loosely: Shift variants first (lesson from FTPCraft issue #4).
        let table: [(Modifiers, Key, &str); 19] = [
            (cmd | shift, Key::Enter, "query.runAll"),
            (cmd, Key::Enter, "query.run"),
            (cmd, Key::E, "query.explain"),
            // Control also on macOS: ⌘Space opens Spotlight.
            (Modifiers::CTRL, Key::Space, "query.complete"),
            (cmd, Key::K, "app.palette"),
            (cmd, Key::N, "conn.new"),
            (cmd, Key::T, "query.new"),
            (cmd, Key::W, "tab.close"),
            (Modifiers::CTRL, Key::Tab, "tab.next"),
            (cmd, Key::B, "view.toggleSidebar"),
            (cmd, Key::J, "view.toggleBottom"),
            (cmd, Key::S, "app.save"),
            (cmd, Key::I, "data.addRow"),
            (cmd, Key::Delete, "data.deleteRow"),
            (cmd, Key::F, "data.filter"),
            (cmd, Key::D, "table.design"),
            (cmd, Key::Q, "app.quit"),
            (Modifiers::NONE, Key::F5, "data.refresh"),
            (cmd, Key::Comma, "app.settings"),
        ];
        let mut fire = Vec::new();
        ui.input_mut(|i| {
            for (m, k, id) in table {
                if i.consume_shortcut(&KeyboardShortcut::new(m, k)) {
                    fire.push(id);
                }
            }
        });
        for id in fire {
            if self.enabled(id) {
                self.run(id);
            }
        }
    }

    // ---- title bar ------------------------------------------------------------------------

    fn title_bar(&mut self, ui: &mut Ui, t: &Tokens) {
        let bar = ui.max_rect();
        let drag = ui.interact(bar, Id::unique("title_drag"), Sense::click_and_drag());
        if self.custom_frame {
            if drag.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if drag.double_clicked() {
                let max = ui.input(|i| i.viewport().maximized.unwrap_or(false));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
            }
        }
        ui.horizontal_centered(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            w.inactive.weak_bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_stroke = Stroke::NONE;
            w.hovered.bg_stroke = Stroke::NONE;
            w.hovered.weak_bg_fill = t.surface_alt;
            w.open.bg_stroke = Stroke::NONE;
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding.x = 8.0;
            // macOS draws its window buttons over the left end of this bar.
            let mac_frame = self.custom_frame && cfg!(target_os = "macos");
            if mac_frame {
                ui.add_space(MAC_BUTTONS_W);
            }
            // The macOS menu bar names the app already.
            if !self.native_menu {
                logo(ui, t);
                ui.add_space(6.0);
                ui.label(RichText::new("DBCraft").strong().size(14.0));
                ui.add_space(12.0);
            }
            let menus: &[(&str, &[&str])] = if self.native_menu { &[] } else { MENUS };
            for (menu, ids) in menus {
                ui.menu_button(RichText::new(tr(menu)).color(t.text_muted), |ui| {
                    ui.set_min_width(250.0);
                    for id in *ids {
                        if *id == "-" {
                            ui.separator();
                            continue;
                        }
                        let Some((label, shortcut)) = command_meta(id) else {
                            continue;
                        };
                        let mut b = egui::Button::new(tr(label));
                        if let Some(s) = shortcut {
                            b = b.shortcut_text(crate::keys::hint(s));
                        }
                        if ui.add_enabled(self.enabled(id), b).clicked() {
                            self.run(id);
                            ui.close();
                        }
                    }
                });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.custom_frame && !mac_frame {
                    window_controls(ui, t);
                    ui.add_space(10.0);
                }
                let (icon, tip) = match self.theme {
                    ThemeMode::System => (Icon::Gear, tr("Theme: System (click for Light)")),
                    ThemeMode::Light => (Icon::Sun, tr("Theme: Light (click for Dark)")),
                    ThemeMode::Dark => (Icon::Moon, tr("Theme: Dark (click for System)")),
                };
                if icons::button(ui, t, icon, tip).clicked() {
                    self.run("app.theme");
                }
                // Palette trigger styled like a search field.
                let (rect, resp) = ui.allocate_exact_size(vec2(260.0, 26.0), Sense::click());
                let resp = resp.on_hover_text(tr("Search commands, tables and connections"));
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr("Search…")));
                ui.painter().rect(
                    rect,
                    t.r_small(),
                    if resp.hovered() { t.surface_alt } else { t.surface },
                    Stroke::new(1.0, t.border),
                    egui::StrokeKind::Inside,
                );
                icons::paint(
                    ui,
                    Rect::from_center_size(rect.left_center() + vec2(15.0, 0.0), vec2(14.0, 14.0)),
                    Icon::Search,
                    t.text_muted,
                );
                ui.painter().text(
                    rect.left_center() + vec2(28.0, 0.0),
                    Align2::LEFT_CENTER,
                    tr("Search…"),
                    FontId::proportional(12.5),
                    t.text_muted,
                );
                ui.painter().text(
                    rect.right_center() - vec2(10.0, 0.0),
                    Align2::RIGHT_CENTER,
                    crate::keys::hint("Ctrl+K"),
                    FontId::proportional(11.0),
                    t.text_muted,
                );
                if resp.clicked() {
                    self.run("app.palette");
                }
            });
        });
    }

    // ---- toolbar --------------------------------------------------------------------------

    fn toolbar(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let items: [(Icon, &str, &'static str); 4] = [
                (Icon::Plug, tr("New connection"), "conn.new"),
                (Icon::Query, tr("New query"), "query.new"),
                (Icon::Table, tr("Open table"), "table.open"),
                (Icon::Design, tr("Design"), "table.design"),
            ];
            for (icon, label, id) in items {
                if icons::tool(ui, t, icon, label, self.enabled(id)).clicked() {
                    self.run(id);
                }
            }
            widgets::vsep(ui, t);
            let items: [(Icon, &str, &'static str); 3] = [
                (Icon::Download, tr("Export"), "table.export"),
                (Icon::Upload, tr("Import"), "table.import"),
                (Icon::Database, tr("Dump"), "db.dump"),
            ];
            for (icon, label, id) in items {
                if icons::tool(ui, t, icon, label, self.enabled(id)).clicked() {
                    self.run(id);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button_ex(
                    ui,
                    t,
                    Icon::Panel,
                    &crate::keys::hint(tr("Show jobs and log (Ctrl+J)")),
                    self.bottom_open,
                    true,
                )
                .clicked()
                {
                    self.run("view.toggleBottom");
                }
                if icons::button_ex(
                    ui,
                    t,
                    Icon::Sidebar,
                    &crate::keys::hint(tr("Show connections (Ctrl+B)")),
                    self.sidebar_open,
                    true,
                )
                .clicked()
                {
                    self.run("view.toggleSidebar");
                }
            });
        });
    }

    // ---- connection tree ------------------------------------------------------------------

    /// A muted status line in the tree: loading, connecting or an error.
    fn status_row(&self, t: &Tokens, key: &str, depth: usize) -> Option<TreeRow> {
        let (label, error) = match self.load_errors.get(key) {
            Some(e) => (e.clone(), true),
            None if self.loading.values().any(|k| k == key) => (tr("Loading …").to_string(), false),
            None => return None,
        };
        Some(TreeRow {
            key: format!("s/{key}"),
            depth,
            label,
            hint: String::new(),
            icon: if error { Icon::Warning } else { Icon::Refresh },
            icon_color: if error { t.danger } else { t.text_muted },
            expandable: false,
            expanded: false,
            muted: true,
            kind: RowKind::Status,
        })
    }

    fn tree_rows(&self, t: &Tokens) -> Vec<TreeRow> {
        let filter = self.tree_filter.trim().to_lowercase();
        let filtering = !filter.is_empty();
        let cache = &self.s.cache;
        let mut rows = Vec::new();
        let mut folders: Vec<String> = Vec::new();
        for c in &self.s.conns {
            if !folders.contains(&c.folder) {
                folders.push(c.folder.clone());
            }
        }
        // Connections without a folder come last.
        folders.sort_by_key(String::is_empty);
        for folder in folders {
            let base = if folder.is_empty() {
                0
            } else {
                rows.push(TreeRow {
                    key: format!("f/{folder}"),
                    depth: 0,
                    label: folder.clone(),
                    hint: String::new(),
                    icon: Icon::Schema,
                    icon_color: t.text_muted,
                    expandable: false,
                    expanded: true,
                    muted: true,
                    kind: RowKind::Folder,
                });
                1
            };
            for c in self.s.conns.iter().filter(|c| c.folder == folder) {
                let ckey = format!("c/{}", c.id);
                let state = self.s.conn_state(c.id);
                let online = matches!(state, ConnState::Open(_));
                let expanded = filtering || self.expanded.contains(&ckey);
                rows.push(TreeRow {
                    key: ckey.clone(),
                    depth: base,
                    label: c.name.clone(),
                    hint: c.kind.label().to_string(),
                    icon: Icon::Database,
                    icon_color: mark_color(t, c.mark).unwrap_or(t.object),
                    expandable: true,
                    expanded: expanded && online,
                    muted: !online,
                    kind: RowKind::Conn(c.id),
                });
                if !self.expanded.contains(&ckey) {
                    continue;
                }
                // Saved queries of this connection (also while it is offline).
                let saved: Vec<&dbcraft_engine::store::SavedQuery> = self
                    .s
                    .saved
                    .iter()
                    .filter(|q| q.conn == c.id && (!filtering || q.name.to_lowercase().contains(&filter)))
                    .collect();
                if !saved.is_empty() {
                    let qkey = format!("q/{}", c.id);
                    let qopen = filtering || self.expanded.contains(&qkey);
                    rows.push(TreeRow {
                        key: qkey.clone(),
                        depth: base + 1,
                        label: tr("Saved queries").into(),
                        hint: saved.len().to_string(),
                        icon: Icon::Query,
                        icon_color: t.text_muted,
                        expandable: true,
                        expanded: qopen,
                        muted: false,
                        kind: RowKind::Container,
                    });
                    if qopen {
                        for q in saved {
                            rows.push(TreeRow {
                                key: format!("{qkey}/{}", q.id),
                                depth: base + 2,
                                label: q.name.clone(),
                                hint: q.db.clone(),
                                icon: Icon::Query,
                                icon_color: t.accent,
                                expandable: false,
                                expanded: false,
                                muted: false,
                                kind: RowKind::Saved(q.id),
                            });
                        }
                    }
                }
                match state {
                    ConnState::Connecting => {
                        rows.push(TreeRow {
                            key: format!("s/{ckey}"),
                            depth: base + 1,
                            label: tr("Connecting …").into(),
                            hint: String::new(),
                            icon: Icon::Plug,
                            icon_color: t.text_muted,
                            expandable: false,
                            expanded: false,
                            muted: true,
                            kind: RowKind::Status,
                        });
                        continue;
                    }
                    ConnState::Failed(e) => {
                        rows.push(TreeRow {
                            key: format!("s/{ckey}"),
                            depth: base + 1,
                            label: e.clone(),
                            hint: String::new(),
                            icon: Icon::Warning,
                            icon_color: t.danger,
                            expandable: false,
                            expanded: false,
                            muted: true,
                            kind: RowKind::Status,
                        });
                        continue;
                    }
                    ConnState::Closed => continue,
                    ConnState::Open(_) => {}
                }
                let Some(dbs) = cache.databases.get(&c.id) else {
                    rows.extend(self.status_row(t, &ckey, base + 1));
                    continue;
                };
                for db in dbs {
                    let dkey = format!("{ckey}/{db}");
                    let dopen = filtering || self.expanded.contains(&dkey);
                    rows.push(TreeRow {
                        key: dkey.clone(),
                        depth: base + 1,
                        label: db.clone(),
                        hint: String::new(),
                        icon: Icon::Database,
                        icon_color: t.text_muted,
                        expandable: true,
                        expanded: dopen,
                        muted: false,
                        kind: RowKind::Database(c.id, db.clone()),
                    });
                    if !dopen {
                        continue;
                    }
                    // T-SQL: schemas below the database; MySQL: the database is the schema.
                    let schemas: Vec<String> = if c.kind.has_schemas() {
                        match cache.schemas.get(&(c.id, db.clone())) {
                            Some(s) => s.clone(),
                            None => {
                                rows.extend(self.status_row(t, &dkey, base + 2));
                                continue;
                            }
                        }
                    } else {
                        vec![String::new()]
                    };
                    for schema in schemas {
                        let skey = format!("{dkey}/{schema}");
                        let mut depth = base + 2;
                        if c.kind.has_schemas() {
                            let sopen = filtering || self.expanded.contains(&skey);
                            rows.push(TreeRow {
                                key: skey.clone(),
                                depth,
                                label: schema.clone(),
                                hint: tr("schema").into(),
                                icon: Icon::Schema,
                                icon_color: t.text_muted,
                                expandable: true,
                                expanded: sopen,
                                muted: false,
                                kind: RowKind::Container,
                            });
                            if !sopen {
                                continue;
                            }
                            depth += 1;
                        }
                        // Loads are filed under the node that asked: the database (MySQL) or
                        // the schema (T-SQL).
                        let load_key = if c.kind.has_schemas() {
                            skey.clone()
                        } else {
                            dkey.clone()
                        };
                        let Some(objs) = cache.objects.get(&(c.id, db.clone(), schema.clone())) else {
                            rows.extend(self.status_row(t, &load_key, depth));
                            continue;
                        };
                        let named = |v: &Vec<String>| -> Vec<(String, String)> {
                            v.iter().map(|n| (n.clone(), String::new())).collect()
                        };
                        let groups: [ObjectGroup; 5] = [
                            (
                                "tables",
                                tr("Tables"),
                                Icon::Table,
                                objs.tables
                                    .iter()
                                    .map(|(n, r)| {
                                        // SQLite counts rows only after ANALYZE: no "0" for unknown.
                                        let unknown = *r == 0 && c.kind == DbKind::Sqlite;
                                        (n.clone(), if unknown { String::new() } else { group_digits(*r) })
                                    })
                                    .collect(),
                            ),
                            ("views", tr("Views"), Icon::View, named(&objs.views)),
                            ("procedures", tr("Procedures"), Icon::Procedure, named(&objs.procedures)),
                            ("functions", tr("Functions"), Icon::Function, named(&objs.functions)),
                            ("triggers", tr("Triggers"), Icon::Trigger, named(&objs.triggers)),
                        ];
                        for (gid, glabel, icon, items) in groups {
                            let items: Vec<_> = items
                                .into_iter()
                                .filter(|(n, _)| !filtering || n.to_lowercase().contains(&filter))
                                .collect();
                            if filtering && items.is_empty() {
                                continue;
                            }
                            let gkey = format!("{skey}/{gid}");
                            let gopen = filtering || self.expanded.contains(&gkey);
                            rows.push(TreeRow {
                                key: gkey.clone(),
                                depth,
                                label: glabel.to_string(),
                                hint: items.len().to_string(),
                                icon,
                                icon_color: t.text_muted,
                                expandable: !items.is_empty(),
                                expanded: gopen,
                                muted: false,
                                kind: RowKind::Container,
                            });
                            if !gopen {
                                continue;
                            }
                            for (name, hint) in items {
                                let kind = if gid == "tables" {
                                    RowKind::Table(ObjRef::new(c.id, db, &schema, &name))
                                } else {
                                    RowKind::Object
                                };
                                let key = match &kind {
                                    RowKind::Table(o) => App::table_key(o),
                                    _ => format!("{gkey}/{name}"),
                                };
                                rows.push(TreeRow {
                                    key,
                                    depth: depth + 1,
                                    label: name,
                                    hint,
                                    icon,
                                    icon_color: if gid == "tables" { t.object } else { t.text_muted },
                                    expandable: false,
                                    expanded: false,
                                    muted: false,
                                    kind,
                                });
                            }
                        }
                    }
                }
            }
        }
        rows
    }

    fn sidebar(&mut self, ui: &mut Ui, t: &Tokens) {
        t.card().show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::Frame::new()
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        widgets::section_label(ui, t, tr("Connections"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icons::button(ui, t, Icon::Plus, &crate::keys::hint(tr("New connection (Ctrl+N)")))
                                .clicked()
                            {
                                self.run("conn.new");
                            }
                        });
                    });
                    ui.add(
                        TextEdit::singleline(&mut self.tree_filter)
                            .hint_text(tr("Filter tables…"))
                            .desired_width(f32::INFINITY),
                    )
                    .accessible_name(tr("Filter tables"));
                });
            let rows = self.tree_rows(t);
            let mut actions = Vec::new();
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .id_salt("tree_scroll")
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row in &rows {
                        // Rows far outside the view only take their space: large schemas stay
                        // fluent. The margin lets Tab walk on beyond the edge.
                        let place = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), TREE_ROW_H));
                        if ui.clip_rect().expand2(vec2(0.0, 4.0 * TREE_ROW_H)).intersects(place) {
                            self.tree_row(ui, t, row, &mut actions);
                        } else {
                            ui.allocate_space(place.size());
                        }
                    }
                    // The free space below the tree has a menu of its own.
                    let size = vec2(ui.available_width(), ui.available_height().max(TREE_ROW_H));
                    let (_, free) = ui.allocate_exact_size(size, Sense::click());
                    free.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::GenericContainer, true, tr("Connections"))
                    });
                    free.context_menu(|ui| menu_items(ui, &["conn.new"], "", &mut actions));
                });
            for a in actions {
                match a {
                    TreeAction::Toggle(key, conn) => {
                        if let Some(ci) = conn
                            && !self.s.is_open(ci)
                        {
                            self.retry_loads(ci);
                            self.connect(ci);
                        } else if !self.expanded.remove(&key) {
                            self.expanded.insert(key);
                        }
                    }
                    TreeAction::Select(key) => self.tree_sel = Some(key),
                    TreeAction::Open(obj) => {
                        self.tree_sel = Some(App::table_key(&obj));
                        self.open_data(obj);
                    }
                    TreeAction::OpenSaved(id) => self.open_saved(id),
                    TreeAction::DeleteSaved(id) => {
                        if self.exec("saved.delete", serde_json::json!({"id": id})).is_some() {
                            for tab in &mut self.tabs {
                                if let Tab::Query(q) = tab
                                    && q.saved_id == Some(id)
                                {
                                    q.saved_id = None;
                                }
                            }
                        }
                    }
                    TreeAction::Run(id, key) => {
                        self.tree_sel = (!key.is_empty()).then_some(key);
                        self.run(id);
                    }
                    TreeAction::QueryIn(conn, db) => self.open_query(conn, db, String::new()),
                    TreeAction::Refresh(conn, db) => self.refresh_db(conn, &db),
                    TreeAction::ShowDdl(obj) => {
                        self.tree_sel = Some(App::table_key(&obj));
                        self.open_design(obj);
                        if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                            d.section = crate::app::DesignSection::Ddl;
                        }
                    }
                }
            }
        });
    }

    fn tree_row(&self, ui: &mut Ui, t: &Tokens, row: &TreeRow, actions: &mut Vec<TreeAction>) {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, TREE_ROW_H), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TreeItem, true, &row.label));
        let selected = self.tree_sel.as_deref() == Some(row.key.as_str());
        if selected {
            ui.painter()
                .rect_filled(rect.shrink2(vec2(4.0, 1.0)), t.r_small(), t.row_selected);
        } else if resp.hovered() && !matches!(row.kind, RowKind::Folder) {
            ui.painter()
                .rect_filled(rect.shrink2(vec2(4.0, 1.0)), t.r_small(), t.row_hover);
        }
        let x0 = rect.left() + 8.0 + row.depth as f32 * 14.0;
        if matches!(row.kind, RowKind::Folder) {
            resp.context_menu(|ui| menu_items(ui, &["conn.new"], &row.key, actions));
            ui.painter().text(
                pos2(x0, rect.center().y),
                Align2::LEFT_CENTER,
                row.label.to_uppercase(),
                FontId::proportional(10.5),
                t.text_muted,
            );
            return;
        }
        if row.expandable {
            icons::paint(
                ui,
                Rect::from_center_size(pos2(x0 + 6.0, rect.center().y), vec2(12.0, 12.0)),
                if row.expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                t.text_muted,
            );
        }
        let ix = x0 + 22.0;
        icons::paint(
            ui,
            Rect::from_center_size(pos2(ix, rect.center().y), vec2(15.0, 15.0)),
            row.icon,
            if row.muted { t.text_muted } else { row.icon_color },
        );
        let mut right = rect.right() - 12.0;
        let conn = match &row.kind {
            RowKind::Conn(ci) => self.conn(*ci),
            _ => None,
        };
        if let Some(c) = conn
            && c.production
        {
            let g = ui
                .painter()
                .layout_no_wrap(tr("PROD").to_string(), FontId::proportional(9.5), t.danger);
            let r = Rect::from_min_size(
                pos2(right - g.size().x - 8.0, rect.center().y - g.size().y / 2.0 - 2.0),
                g.size() + vec2(8.0, 4.0),
            );
            ui.painter()
                .rect_filled(r, CornerRadius::same(3), t.danger.gamma_multiply(0.15));
            ui.painter().galley(r.min + vec2(4.0, 2.0), g, t.danger);
            right = r.left() - 6.0;
        }
        if !row.hint.is_empty() {
            let g = ui
                .painter()
                .layout_no_wrap(row.hint.clone(), FontId::proportional(11.0), t.text_muted);
            right -= g.size().x;
            ui.painter()
                .galley(pos2(right, rect.center().y - g.size().y / 2.0), g, t.text_muted);
            right -= 8.0;
        }
        let text_col = if row.muted { t.text_muted } else { t.text };
        let label_rect = Rect::from_min_max(pos2(ix + 12.0, rect.top()), pos2(right.max(ix + 40.0), rect.bottom()));
        ui.painter().with_clip_rect(label_rect).text(
            pos2(ix + 13.0, rect.center().y),
            Align2::LEFT_CENTER,
            &row.label,
            FontId::proportional(13.0),
            text_col,
        );

        let conn_idx = match &row.kind {
            RowKind::Conn(ci) => Some(*ci),
            _ => None,
        };
        if resp.clicked() {
            match &row.kind {
                RowKind::Table(_) | RowKind::Object | RowKind::Saved(_) => {
                    actions.push(TreeAction::Select(row.key.clone()))
                }
                _ => {
                    actions.push(TreeAction::Select(row.key.clone()));
                    if row.expandable {
                        actions.push(TreeAction::Toggle(row.key.clone(), conn_idx));
                    }
                }
            }
        }
        if resp.double_clicked() {
            match &row.kind {
                RowKind::Table(obj) => actions.push(TreeAction::Open(obj.clone())),
                RowKind::Saved(id) => actions.push(TreeAction::OpenSaved(*id)),
                _ => {}
            }
        }
        let key = row.key.clone();
        match &row.kind {
            RowKind::Saved(id) => {
                let id = *id;
                resp.context_menu(|ui| {
                    ui.set_min_width(200.0);
                    if ui.button(tr("Open")).clicked() {
                        actions.push(TreeAction::OpenSaved(id));
                        ui.close();
                    }
                    if ui.button(tr("Delete")).clicked() {
                        actions.push(TreeAction::DeleteSaved(id));
                        ui.close();
                    }
                });
            }
            RowKind::Table(obj) => {
                let obj = obj.clone();
                resp.context_menu(|ui| {
                    ui.set_min_width(220.0);
                    if ui.button(tr("Open table")).clicked() {
                        actions.push(TreeAction::Open(obj.clone()));
                        ui.close();
                    }
                    for id in [
                        "table.design",
                        "table.newQuery",
                        "-",
                        "table.export",
                        "table.import",
                        "-",
                        "table.rename",
                        "table.truncate",
                        "table.drop",
                    ] {
                        if id == "-" {
                            ui.separator();
                        } else if let Some((label, _)) = command_meta(id)
                            && ui.button(tr(label)).clicked()
                        {
                            actions.push(TreeAction::Run(id, key.clone()));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button(tr("Show CREATE statement")).clicked() {
                        actions.push(TreeAction::ShowDdl(obj.clone()));
                        ui.close();
                    }
                    if ui.button(tr("Copy name")).clicked() {
                        ui.ctx().copy_text(obj.table.clone());
                        ui.close();
                    }
                });
            }
            RowKind::Database(conn, db) => {
                let (conn, db) = (*conn, db.clone());
                resp.context_menu(|ui| {
                    ui.set_min_width(220.0);
                    if ui.button(tr("New query")).clicked() {
                        actions.push(TreeAction::QueryIn(conn, db.clone()));
                        ui.close();
                    }
                    if ui.button(tr("Refresh")).clicked() {
                        actions.push(TreeAction::Refresh(conn, db.clone()));
                        ui.close();
                    }
                    ui.separator();
                    for id in [
                        "db.diagram",
                        "db.compare",
                        "db.datasync",
                        "-",
                        "db.runFile",
                        "db.dump",
                        "-",
                        "table.new",
                        "db.new",
                        "-",
                        "db.drop",
                    ] {
                        if id == "-" {
                            ui.separator();
                        } else if !(self.dialect(conn) == dbcraft_sql::Dialect::Sqlite
                            && matches!(id, "db.new" | "db.drop"))
                            && let Some((label, _)) = command_meta(id)
                            && ui.button(tr(label)).clicked()
                        {
                            actions.push(TreeAction::Run(id, key.clone()));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button(tr("Copy name")).clicked() {
                        ui.ctx().copy_text(db.clone());
                        ui.close();
                    }
                });
            }
            RowKind::Conn(ci) => {
                let online = self.s.is_open(*ci);
                resp.context_menu(|ui| {
                    ui.set_min_width(220.0);
                    let ids: &[&'static str] = if online {
                        &[
                            "query.new",
                            "db.runFile",
                            "db.new",
                            "-",
                            "conn.edit",
                            "conn.reconnect",
                            "conn.disconnect",
                        ]
                    } else {
                        &["conn.connect", "-", "conn.edit"]
                    };
                    for id in ids {
                        if *id == "-" {
                            ui.separator();
                        } else if let Some((label, _)) = command_meta(id)
                            && ui.button(tr(label)).clicked()
                        {
                            actions.push(TreeAction::Run(id, key.clone()));
                            ui.close();
                        }
                    }
                });
            }
            RowKind::Object => {
                let name = row.label.clone();
                resp.context_menu(|ui| {
                    ui.set_min_width(200.0);
                    if let Some((conn, db)) = db_of_key(&key) {
                        if ui.button(tr("New query")).clicked() {
                            actions.push(TreeAction::QueryIn(conn, db.clone()));
                            ui.close();
                        }
                        if ui.button(tr("Refresh")).clicked() {
                            actions.push(TreeAction::Refresh(conn, db));
                            ui.close();
                        }
                    }
                    if ui.button(tr("Copy name")).clicked() {
                        ui.ctx().copy_text(name.clone());
                        ui.close();
                    }
                });
            }
            // Schemas and groups ("Tables", "Views", …) below a database.
            RowKind::Container => {
                if let Some((conn, db)) = db_of_key(&key) {
                    // `c/<conn>/<db>/<schema>` is a schema, a fifth part names the group.
                    let takes_tables = key.split('/').nth(4).is_none_or(|g| g == "tables");
                    resp.context_menu(|ui| {
                        ui.set_min_width(200.0);
                        // A schema row has no group part.
                        if key.split('/').nth(4).is_none() {
                            menu_items(ui, &["db.diagram"], &key, actions);
                        }
                        if takes_tables {
                            menu_items(ui, &["table.new"], &key, actions);
                        }
                        if ui.button(tr("Refresh")).clicked() {
                            actions.push(TreeAction::Refresh(conn, db.clone()));
                            ui.close();
                        }
                    });
                }
            }
            RowKind::Folder | RowKind::Status => {}
        }
    }

    // ---- tabs -----------------------------------------------------------------------------

    fn tab_area(&mut self, ui: &mut Ui, t: &Tokens) {
        t.card().show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if self.tabs.is_empty() {
                self.welcome(ui, t);
                return;
            }
            self.tab_bar(ui, t);
            let prod = self
                .active_conn()
                .and_then(|c| self.conn(c))
                .is_some_and(|c| c.production);
            // Production (KONZEPT 4.7): a red frame around the whole tab content, never colour
            // alone: the tab toolbar and the status bar say "PRODUCTION" as text.
            let frame = prod.then(|| {
                let r = ui.max_rect();
                Rect::from_min_max(pos2(r.left(), ui.cursor().top()), r.max)
            });
            let i = self.active;
            match self.tabs.get(i) {
                Some(Tab::Data(_)) => crate::grid::data_tab(self, ui, t),
                Some(Tab::Query(_)) => crate::editor::query_tab(self, ui, t),
                Some(Tab::Design(_)) => crate::design::design_tab(self, ui, t),
                Some(Tab::Diagram(_)) => crate::diagram::diagram_tab(self, ui, t),
                Some(Tab::Compare(_)) => crate::compare::compare_tab(self, ui, t),
                Some(Tab::DataSync(_)) => crate::datasync::data_sync_tab(self, ui, t),
                None => {}
            }
            if let Some(r) = frame {
                ui.painter().rect_stroke(
                    r,
                    CornerRadius::ZERO,
                    Stroke::new(2.0, t.danger),
                    egui::StrokeKind::Inside,
                );
            }
        });
    }

    fn tab_bar(&mut self, ui: &mut Ui, t: &Tokens) {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), TAB_H), Sense::hover());
        ui.painter()
            .line_segment([bar.left_bottom(), bar.right_bottom()], Stroke::new(1.0, t.border));
        let mut x = bar.left() + 6.0;
        let mut activate = None;
        let mut close = None;
        let can_move = self.dialog.is_none() && self.palette.is_none();
        let mut rects = Vec::new();
        let mut dragged = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            let title = tab.title();
            let conn = self.conn(tab.conn());
            let icon = match tab {
                Tab::Data(_) => Icon::Table,
                Tab::Query(_) => Icon::Query,
                Tab::Design(_) => Icon::Design,
                Tab::Diagram(_) => Icon::Link,
                Tab::Compare(_) | Tab::DataSync(_) => Icon::Refresh,
            };
            let g = ui
                .painter()
                .layout_no_wrap(title.clone(), FontId::proportional(13.0), t.text);
            let w = (g.size().x + 74.0).min(240.0);
            if x + w > bar.right() {
                break;
            }
            let r = Rect::from_min_size(pos2(x, bar.top() + 4.0), vec2(w, TAB_H - 4.0));
            let resp = ui.interact(r, Id::unique(("tab", i)), Sense::click_and_drag());
            rects.push(r);
            if can_move
                && (resp.dragged_by(egui::PointerButton::Primary) || resp.drag_stopped_by(egui::PointerButton::Primary))
            {
                dragged = Some((i, resp.drag_stopped()));
            }
            let label = match conn {
                Some(c) => format!("{title} ({})", c.name),
                None => title.clone(),
            };
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Tab, true, &label));
            let active = i == self.active;
            if active {
                ui.painter().rect_filled(
                    r,
                    CornerRadius {
                        nw: 6,
                        ne: 6,
                        sw: 0,
                        se: 0,
                    },
                    t.surface_alt,
                );
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(r.left(), r.bottom() - 2.0), r.right_bottom()),
                    CornerRadius::ZERO,
                    t.accent,
                );
            } else if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(6), t.row_hover);
            }
            let mut ix = r.left() + 10.0;
            if let Some(col) = conn.and_then(|c| mark_color(t, c.mark)) {
                ui.painter().rect_filled(
                    Rect::from_min_size(pos2(r.left() + 3.0, r.top() + 7.0), vec2(3.0, r.height() - 14.0)),
                    CornerRadius::same(2),
                    col,
                );
                ix += 2.0;
            }
            icons::paint(
                ui,
                Rect::from_min_size(pos2(ix, r.center().y - 7.0), vec2(14.0, 14.0)),
                icon,
                if active { t.accent } else { t.text_muted },
            );
            let text_col = if active { t.text } else { t.text_muted };
            let clip = Rect::from_min_max(pos2(ix + 20.0, r.top()), pos2(r.right() - 28.0, r.bottom()));
            ui.painter().with_clip_rect(clip).text(
                pos2(ix + 20.0, r.center().y),
                Align2::LEFT_CENTER,
                &title,
                FontId::proportional(13.0),
                text_col,
            );
            // Unsaved: a dot instead of the close cross until hovered.
            let cr = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(18.0, 18.0));
            let cresp = ui.interact(cr, Id::unique(("tab_close", i)), Sense::click());
            cresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr("Close tab")));
            if tab.dirty() && !cresp.hovered() {
                ui.painter().circle_filled(cr.center(), 3.5, t.warning);
            } else if resp.hovered() || active || cresp.hovered() {
                if cresp.hovered() {
                    ui.painter().rect_filled(cr, CornerRadius::same(4), t.border);
                }
                icons::paint(ui, cr.shrink(4.0), Icon::Close, t.text_muted);
            }
            if cresp.clicked() || resp.middle_clicked() {
                close = Some(i);
            } else if resp.clicked() {
                activate = Some(i);
            }
            x += w + 2.0;
        }
        // A dragged tab: show where it lands, move it on release.
        if let Some((from, released)) = dragged
            && let Some(p) = ui.input(|inp| inp.pointer.latest_pos())
        {
            let to = rects.iter().filter(|r| r.center().x < p.x).count();
            if released {
                self.move_tab(from, to);
                return;
            }
            let at = rects
                .get(to)
                .map_or_else(|| rects.last().map_or(x, |r| r.right()), |r| r.left())
                - 1.0;
            ui.painter().line_segment(
                [pos2(at, bar.top() + 6.0), pos2(at, bar.bottom())],
                Stroke::new(2.0, t.accent),
            );
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        let pr = Rect::from_min_size(pos2(x + 2.0, bar.top() + 6.0), vec2(26.0, 24.0));
        if pr.right() <= bar.right() {
            let presp = ui.interact(pr, Id::unique("tab_plus"), Sense::click());
            presp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr("New query")));
            if presp.hovered() {
                ui.painter().rect_filled(pr, t.r_small(), t.surface_alt);
            }
            icons::paint(ui, pr.shrink(6.0), Icon::Plus, t.text_muted);
            if presp
                .on_hover_text(crate::keys::hint(tr("New query (Ctrl+T)")))
                .clicked()
                && self.enabled("query.new")
            {
                self.run("query.new");
            }
        }
        if let Some(i) = activate {
            self.active = i;
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
    }

    fn welcome(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.25);
            let (r, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(14), t.accent_soft);
            icons::paint(ui, r.shrink(14.0), Icon::Database, t.accent);
            ui.add_space(12.0);
            if self.s.conns.is_empty() {
                ui.label(RichText::new(tr("No connections yet")).size(18.0).strong());
                ui.label(widgets::muted(
                    t,
                    crate::keys::hint(tr("Add a MySQL or MariaDB connection with Ctrl+N, or start with --demo to try the demo connections.")),
                ));
            } else {
                ui.label(RichText::new(tr("No table open")).size(18.0).strong());
                ui.label(widgets::muted(
                    t,
                    crate::keys::hint(tr("Double-click a table in the tree, or open a query with Ctrl+T.")),
                ));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let w = 300.0;
                ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                if widgets::primary(ui, t, tr("New connection…")).clicked() {
                    self.run("conn.new");
                }
                if widgets::secondary(ui, t, tr("New query")).clicked() && self.enabled("query.new") {
                    self.run("query.new");
                }
            });
        });
    }

    // ---- bottom panel ---------------------------------------------------------------------

    fn bottom_panel(&mut self, ui: &mut Ui, t: &Tokens) {
        t.card().show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::Frame::new()
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let running = self.s.jobs.active();
                        let jobs_label = if running > 0 {
                            trf("Jobs ({n})", &[("n", &running.to_string())])
                        } else {
                            tr("Jobs").to_string()
                        };
                        let mut tab = self.bottom_tab;
                        let opts = [
                            (BottomTab::Jobs, jobs_label.as_str()),
                            (BottomTab::History, tr("History")),
                            (BottomTab::Log, tr("Log")),
                        ];
                        if widgets::segmented(ui, t, &mut tab, &opts) {
                            self.bottom_tab = tab;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icons::button(ui, t, Icon::Close, tr("Hide panel")).clicked() {
                                self.bottom_open = false;
                            }
                        });
                    });
                });
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .id_salt("bottom_scroll")
                .show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(12, 4))
                        .show(ui, |ui| match self.bottom_tab {
                            BottomTab::Jobs => self.jobs_list(ui, t),
                            BottomTab::History => self.history_panel(ui, t),
                            BottomTab::Log => log_list(ui, t, self),
                        });
                });
        });
    }

    fn jobs_list(&mut self, ui: &mut Ui, t: &Tokens) {
        use dbcraft_engine::jobs::JobState;
        if self.s.jobs.list.is_empty() {
            ui.label(widgets::muted(
                t,
                tr("No jobs. Exports, imports and dumps run here with progress."),
            ));
            return;
        }
        let mut cancel = None;
        let mut remove = None;
        // Newest first.
        for j in self.s.jobs.list.iter().rev() {
            ui.horizontal(|ui| {
                let (icon, col, state) = match &j.state {
                    JobState::Queued => (Icon::Refresh, t.text_muted, tr("waiting")),
                    JobState::Running => (Icon::Refresh, t.accent, tr("running")),
                    // Went on after errors: finished, but not a success.
                    JobState::Done if j.progress.errors > 0 => (Icon::Warning, t.warning, tr("done with errors")),
                    JobState::Done => (Icon::Check, t.success, tr("done")),
                    JobState::Failed(_) => (Icon::Warning, t.danger, tr("failed")),
                    JobState::Cancelled => (Icon::Close, t.text_muted, tr("cancelled")),
                };
                icons::show(ui, icon, 16.0, col);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&j.label).strong());
                        widgets::badge(ui, t, state, col);
                    });
                    let p = &j.progress;
                    let detail = match &j.state {
                        JobState::Failed(e) => e.clone(),
                        JobState::Done => format!("{} · {}", j.path, j.summary),
                        JobState::Running => {
                            let size = dbcraft_engine::export::human_bytes(p.bytes);
                            let mut d = if j.kind == "sqlfile" || j.kind == "import" {
                                let total = dbcraft_engine::export::human_bytes(p.total_bytes.unwrap_or(0));
                                let args = [("n", p.rows.to_string()), ("size", size), ("total", total)];
                                let args: Vec<(&str, &str)> = args.iter().map(|(k, v)| (*k, v.as_str())).collect();
                                let mut d = if j.kind == "import" {
                                    trf("{n} rows, {size} of {total}", &args)
                                } else {
                                    trf("{n} statements, {size} of {total}", &args)
                                };
                                if p.errors > 0 {
                                    d = format!("{d}, {}", trf("{n} failed", &[("n", &p.errors.to_string())]));
                                }
                                d
                            } else {
                                trf("{rows} rows, {size}", &[("rows", &p.rows.to_string()), ("size", &size)])
                            };
                            if !p.step.is_empty() {
                                d = format!("{} · {d}", p.step);
                            }
                            format!("{} · {d}", j.path)
                        }
                        _ => j.path.clone(),
                    };
                    let detail = if j.error_log.is_empty() {
                        detail
                    } else {
                        format!("{detail} · {}", trf("errors: {path}", &[("path", &j.error_log)]))
                    };
                    ui.add(egui::Label::new(widgets::muted(t, detail).size(12.0)).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if j.state.is_active() {
                        if icons::button(ui, t, Icon::Close, tr("Cancel")).clicked() {
                            cancel = Some(j.id);
                        }
                    } else if icons::button(ui, t, Icon::Close, tr("Remove")).clicked() {
                        remove = Some(j.id);
                    }
                    if j.state == JobState::Running {
                        match j.progress.fraction() {
                            Some(f) => {
                                ui.label(widgets::muted(t, format!("{:.0} %", f * 100.0)));
                                widgets::progress(ui, t, 180.0, f, col);
                            }
                            None => {
                                ui.add(egui::Spinner::new().size(14.0));
                            }
                        }
                    }
                });
            });
            ui.add_space(6.0);
        }
        if let Some(id) = cancel {
            self.exec("job.cancel", json!({ "job": id }));
        }
        if let Some(id) = remove {
            self.exec("job.remove", json!({ "job": id }));
        }
    }

    /// History: search, double-click opens the statement in a query tab of its connection.
    fn history_panel(&mut self, ui: &mut Ui, t: &Tokens) {
        if self.s.history.is_empty() {
            ui.label(widgets::muted(
                t,
                tr("No queries yet. Every statement you run appears here."),
            ));
            return;
        }
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.history_filter)
                    .hint_text(tr("Search the history …"))
                    .desired_width(320.0),
            )
            .accessible_name(tr("Search the history"));
            if ui.button(tr("Clear history")).clicked() {
                clear = true;
            }
            let kept = if self.s.settings.keep_history && self.s.store.is_some() {
                tr("kept after closing")
            } else {
                tr("only for this session")
            };
            ui.label(widgets::muted(t, kept).size(12.0));
        });
        ui.add_space(4.0);
        let filter = self.history_filter.trim().to_lowercase();
        let mut open = None;
        egui::Grid::new("history")
            .num_columns(5)
            .spacing(vec2(16.0, 6.0))
            .show(ui, |ui| {
                for h in [
                    tr("Time"),
                    tr("Connection"),
                    tr("Statement"),
                    tr("Duration"),
                    tr("Result"),
                ] {
                    ui.label(widgets::muted(t, h).size(11.5).strong());
                }
                ui.end_row();
                let entries = self
                    .s
                    .history
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, h)| filter.is_empty() || h.sql.to_lowercase().contains(&filter))
                    .take(200);
                for (i, h) in entries {
                    let conn = self.conn(h.conn).map(|c| c.name.clone()).unwrap_or_default();
                    let sql: String = h.sql.split_whitespace().collect::<Vec<_>>().join(" ");
                    let sql = if sql.chars().count() > 90 {
                        format!("{}…", sql.chars().take(89).collect::<String>())
                    } else {
                        sql
                    };
                    ui.label(widgets::muted(t, dbcraft_i18n::fmt_datetime(&h.at)).monospace());
                    ui.label(conn);
                    let r = ui
                        .add(egui::Label::new(RichText::new(sql).monospace().size(12.0)).sense(Sense::click()))
                        .on_hover_text(tr("Double-click opens the statement in a new query tab"));
                    if r.double_clicked() {
                        open = Some(i);
                    }
                    ui.label(widgets::muted(t, format!("{} ms", h.ms)));
                    ui.label(widgets::muted(t, &h.result));
                    ui.end_row();
                }
            });
        if clear {
            self.run("history.clear");
        }
        if let Some(h) = open.and_then(|i| self.s.history.get(i)).cloned()
            && self.conn(h.conn).is_some()
        {
            self.open_query(h.conn, h.db, h.sql);
        }
    }

    // ---- status bar -----------------------------------------------------------------------

    fn status_bar(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let conn = self.active_conn().and_then(|c| self.conn(c));
            match conn {
                Some(c) => {
                    let server = self.s.server(c.id);
                    let (dot, state) = match self.s.conn_state(c.id) {
                        ConnState::Open(_) => (t.success, tr("connected")),
                        ConnState::Connecting => (t.warning, tr("connecting")),
                        ConnState::Failed(_) => (t.danger, tr("failed")),
                        ConnState::Closed => (t.text_muted, tr("offline")),
                    };
                    let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.0, dot);
                    ui.label(RichText::new(&c.name).strong().size(12.0));
                    let detail = match server {
                        Some(info) => format!("{state} · {}", info.version),
                        None => state.to_string(),
                    };
                    ui.label(widgets::muted(t, detail).size(12.0));
                    // A file has no connection that could be encrypted.
                    if let Some(info) = server.filter(|_| c.kind != DbKind::Sqlite) {
                        ui.add_space(4.0);
                        // Colour and text: checked, encrypted but unchecked, or plain.
                        let (icon, text, col) = match (&info.tls, info.tls_verified) {
                            (Some(v), true) => (Icon::Lock, v.clone(), t.success),
                            (Some(v), false) => (Icon::Lock, trf("{tls}, not checked", &[("tls", v)]), t.warning),
                            (None, _) => (Icon::Unlock, tr("unencrypted").to_string(), t.warning),
                        };
                        icons::show(ui, icon, 12.0, col);
                        ui.label(RichText::new(text).size(12.0).color(col));
                    }
                    if c.ssh.is_some() {
                        icons::show(ui, Icon::Tunnel, 12.0, t.text_muted);
                        ui.label(widgets::muted(t, tr("SSH tunnel")).size(12.0));
                    }
                    if c.production {
                        widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                    }
                    if c.agent_access() != AgentAccess::None {
                        icons::show(ui, Icon::Agent, 12.0, t.text_muted);
                        // Writing is not available yet, whatever is configured.
                        ui.label(widgets::muted(t, tr("Agents: read only")).size(12.0));
                    }
                }
                None => {
                    ui.label(widgets::muted(t, tr("No connection in use")).size(12.0));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let demo = self
                    .active_conn()
                    .and_then(|c| self.s.server(c))
                    .is_some_and(|i| i.demo);
                if demo {
                    widgets::badge(ui, t, tr("Demo database: nothing reaches a real server"), t.warning);
                }
                if let Some(Tab::Query(q)) = self.active_tab() {
                    if self.s.open_tx.get(&(q.conn, q.session)).copied().unwrap_or(false) {
                        widgets::badge(ui, t, tr("Transaction open"), t.warning);
                    } else if q.autocommit {
                        ui.label(widgets::muted(t, tr("Auto-commit")).size(12.0));
                    }
                }
            });
        });
    }

    // ---- palette --------------------------------------------------------------------------

    fn palette_overlay(&mut self, ui: &mut Ui, t: &Tokens) {
        let Some(mut pal) = self.palette.take() else { return };
        let ctx = ui.ctx().clone();
        let screen = ctx.content_rect();
        let bd = egui::Area::new(Id::unique("palette_backdrop"))
            .order(Order::Middle)
            .fixed_pos(screen.min)
            .show(&ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    r,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha(if t.dark { 110 } else { 60 }),
                );
                resp
            });
        let mut close = bd.inner.clicked() || ctx.input(|i| i.key_pressed(Key::Escape));

        enum Target {
            Command(&'static str),
            Table(ObjRef),
            Connect(ConnId),
        }
        let q = pal.query.to_lowercase();
        let mut items: Vec<(Icon, String, String, Target)> = Vec::new();
        // Tables already known (loaded in the tree); the full search over all objects comes later.
        let mut known: Vec<(ObjRef, String)> = self
            .s
            .cache
            .objects
            .iter()
            .flat_map(|((conn, db, schema), objs)| {
                let name = self.conn(*conn).map(|c| c.name.clone()).unwrap_or_default();
                objs.tables
                    .iter()
                    .map(move |(t, _)| (ObjRef::new(*conn, db, schema, t), name.clone()))
            })
            .collect();
        known.sort_by_key(|(o, _)| (o.conn, o.qualified()));
        for (obj, conn_name) in known {
            items.push((Icon::Table, obj.qualified(), conn_name, Target::Table(obj)));
        }
        for c in &self.s.conns {
            if !self.s.is_open(c.id) {
                items.push((
                    Icon::Plug,
                    trf("Connect: {name}", &[("name", &c.name)]),
                    if c.kind == DbKind::Sqlite {
                        c.file.clone()
                    } else {
                        c.host.clone()
                    },
                    Target::Connect(c.id),
                ));
            }
        }
        for c in UI_COMMANDS {
            if c.id != "app.palette" && self.enabled(c.id) {
                items.push((
                    Icon::ChevronRight,
                    tr(c.label).to_string(),
                    crate::keys::hint(c.shortcut.unwrap_or_default()).into_owned(),
                    Target::Command(c.id),
                ));
            }
        }
        let items: Vec<_> = items
            .into_iter()
            .filter(|(_, label, hint, _)| {
                q.split_whitespace()
                    .all(|w| label.to_lowercase().contains(w) || hint.to_lowercase().contains(w))
            })
            .take(10)
            .collect();
        let (down, up, enter) = ctx.input(|i| {
            (
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::Enter),
            )
        });
        if down {
            pal.selected = (pal.selected + 1).min(items.len().saturating_sub(1));
        }
        if up {
            pal.selected = pal.selected.saturating_sub(1);
        }
        pal.selected = pal.selected.min(items.len().saturating_sub(1));
        let mut chosen = None;
        egui::Area::new(Id::unique("palette"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 70.0))
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(t.surface)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(600.0);
                        ui.horizontal(|ui| {
                            icons::show(ui, Icon::Search, 16.0, t.text_muted);
                            let r = ui
                                .add(
                                    TextEdit::singleline(&mut pal.query)
                                        .hint_text(tr("Table, command or connection …"))
                                        .frame(egui::Frame::NONE)
                                        .font(FontId::proportional(15.0))
                                        .desired_width(f32::INFINITY),
                                )
                                .accessible_name(tr("Search"));
                            r.request_focus();
                            if r.changed() {
                                pal.selected = 0;
                            }
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        if items.is_empty() {
                            ui.add_space(8.0);
                            ui.label(widgets::muted(t, tr("No matches")));
                            ui.add_space(8.0);
                        }
                        for (i, (icon, label, hint, _)) in items.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
                            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
                            if resp.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                                pal.selected = i;
                            }
                            if i == pal.selected {
                                ui.painter().rect_filled(r, t.r_small(), t.accent_soft);
                            }
                            icons::paint(
                                ui,
                                Rect::from_center_size(r.left_center() + vec2(14.0, 0.0), vec2(14.0, 14.0)),
                                *icon,
                                t.text_muted,
                            );
                            ui.painter().text(
                                r.left_center() + vec2(32.0, 0.0),
                                Align2::LEFT_CENTER,
                                label,
                                FontId::proportional(13.5),
                                t.text,
                            );
                            ui.painter().text(
                                r.right_center() - vec2(10.0, 0.0),
                                Align2::RIGHT_CENTER,
                                hint,
                                FontId::proportional(12.0),
                                t.text_muted,
                            );
                            if resp.clicked() {
                                chosen = Some(i);
                            }
                        }
                    });
            });
        if enter && !items.is_empty() {
            chosen = Some(pal.selected);
        }
        if let Some(i) = chosen
            && let Some((_, _, _, target)) = items.into_iter().nth(i)
        {
            close = true;
            match target {
                Target::Command(id) => self.run(id),
                Target::Table(obj) => {
                    self.tree_sel = Some(App::table_key(&obj));
                    self.open_data(obj);
                }
                Target::Connect(ci) => self.connect(ci),
            }
        }
        if !close {
            // A command may have opened another palette (it cannot), keep ours.
            self.palette = Some(pal);
        }
    }

    fn notice_toast(&mut self, ui: &mut Ui, t: &Tokens) {
        let Some((text, _)) = &self.notice else { return };
        let text = text.clone();
        egui::Area::new(Id::unique("notice"))
            .order(Order::Tooltip)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -40.0))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .fill(t.surface)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            icons::show(ui, Icon::Check, 14.0, t.accent);
                            ui.label(text);
                        });
                    });
            });
    }
}

fn log_list(ui: &mut Ui, t: &Tokens, app: &App) {
    if app.s.log.is_empty() {
        ui.label(widgets::muted(t, tr("Nothing logged yet.")));
        return;
    }
    for l in app.s.log.iter().rev().take(500) {
        let conn = app.conn(l.conn).map(|c| c.name.clone()).unwrap_or_default();
        let col = match l.kind {
            LogKind::Error => t.danger,
            LogKind::Sent => t.text,
            LogKind::Info => t.text_muted,
        };
        ui.horizontal(|ui| {
            ui.label(widgets::muted(t, dbcraft_i18n::fmt_time(&l.at)).monospace().size(12.0));
            ui.label(RichText::new(conn).size(12.0).color(t.accent));
            ui.label(RichText::new(&l.text).monospace().size(12.0).color(col));
        });
    }
}

/// `48 213` (thin groups, locale-neutral).
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(if dbcraft_i18n::lang() == dbcraft_i18n::Lang::De {
                '.'
            } else {
                ','
            });
        }
        out.push(ch);
    }
    out
}

/// Kind label for the connection dialog.
pub fn kind_options() -> [(DbKind, &'static str); 4] {
    [
        (DbKind::MySql, DbKind::MySql.label()),
        (DbKind::MariaDb, DbKind::MariaDb.label()),
        (DbKind::MsSql, DbKind::MsSql.label()),
        (DbKind::Sqlite, DbKind::Sqlite.label()),
    ]
}

/// Resize handles along the window edges, needed without the system frame.
fn window_frame(ui: &mut Ui) {
    use egui::{CursorIcon as C, ResizeDirection as R};
    let ctx = ui.ctx().clone();
    let (maximized, fullscreen) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.viewport().fullscreen.unwrap_or(false),
        )
    });
    if maximized || fullscreen {
        return;
    }
    let screen = ctx.content_rect();
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let m = 5.0;
    let (l, r, top, b) = (
        p.x - screen.left() < m,
        screen.right() - p.x < m,
        p.y - screen.top() < m,
        screen.bottom() - p.y < m,
    );
    let dir = match (l, r, top, b) {
        (true, _, true, _) => Some((R::NorthWest, C::ResizeNorthWest)),
        (_, true, true, _) => Some((R::NorthEast, C::ResizeNorthEast)),
        (true, _, _, true) => Some((R::SouthWest, C::ResizeSouthWest)),
        (_, true, _, true) => Some((R::SouthEast, C::ResizeSouthEast)),
        (true, ..) => Some((R::West, C::ResizeWest)),
        (_, true, ..) => Some((R::East, C::ResizeEast)),
        (_, _, true, _) => Some((R::North, C::ResizeNorth)),
        (.., true) => Some((R::South, C::ResizeSouth)),
        _ => None,
    };
    if let Some((dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }
}

fn window_controls(ui: &mut Ui, t: &Tokens) {
    ui.spacing_mut().item_spacing.x = 0.0;
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let ctx = ui.ctx().clone();
    let button = |ui: &mut Ui, icon: Icon, label: &str, close: bool| -> bool {
        let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 28.0), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        let hovered = resp.hovered();
        let (bg, fg) = match (close, hovered) {
            (true, true) => (Color32::from_rgb(0xd9, 0x3b, 0x30), Color32::WHITE),
            (false, true) => (t.surface_alt, t.text),
            _ => (Color32::TRANSPARENT, t.text_muted),
        };
        ui.painter().rect_filled(rect, t.r_small(), bg);
        icons::paint(ui, Rect::from_center_size(rect.center(), vec2(14.0, 14.0)), icon, fg);
        resp.on_hover_text(label).clicked()
    };
    if button(ui, Icon::Close, tr("Close"), true) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let (icon, label) = if maximized {
        (Icon::WinRestore, tr("Restore"))
    } else {
        (Icon::WinMaximize, tr("Maximize"))
    };
    if button(ui, icon, label, false) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    if button(ui, Icon::WinMinimize, tr("Minimize"), false) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

fn logo(ui: &mut Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(6), t.accent_fill);
    icons::paint(ui, r.shrink(4.0), Icon::Database, t.on_accent);
}
