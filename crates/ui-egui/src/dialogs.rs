//! Modal dialogs. Anything that changes data shows its SQL first; production connections
//! need an extra confirmation.

use dbcraft_i18n::{tr, trf};
use egui::{Align, Color32, Id, Key, Layout, Margin, RichText, TextEdit, Ui, vec2};

use crate::app::{App, ConnForm, ConnSection, Dialog, ExportFormat, Job, JobState, SshAuth, Tab, TlsMode};
use crate::demo::{AgentAccess, Connection, Database, DbKind, Mark, Schema};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::{kind_options, mark_color};
use crate::widgets;

enum Outcome {
    Keep,
    Close,
}

const W_MEDIUM: f32 = 520.0;
const W_WIDE: f32 = 640.0;

fn header(ui: &mut Ui, t: &Tokens, icon: Icon, color: Color32, title: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
        ui.painter().rect_filled(r, t.r_small(), color.gamma_multiply(0.15));
        icons::paint(ui, r.shrink(8.0), icon, color);
        ui.add_space(4.0);
        ui.label(RichText::new(title).size(17.0).strong());
    });
    ui.add_space(10.0);
}

fn sql_box(ui: &mut Ui, t: &Tokens, sql: &[String], dialect: dbcraft_sql::Dialect) {
    egui::Frame::new()
        .fill(t.editor_bg)
        .stroke(egui::Stroke::new(1.0, t.border))
        .corner_radius(t.r_small())
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let text: String = sql.iter().map(|s| format!("{s};\n")).collect();
                    sql_view(ui, t, text.trim_end(), dialect);
                });
        });
}

/// Label in the first grid column, everything else together in the second (a Grid puts each
/// widget into its own column otherwise).
fn form_row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui, Id)) {
    let l = ui.label(label).id;
    ui.horizontal(|ui| add(ui, l));
    ui.end_row();
}

impl App {
    pub fn dialogs(&mut self, ui: &mut Ui, t: &Tokens) {
        let Some(mut d) = self.dialog.take() else { return };
        let ctx = ui.ctx().clone();
        let modal = egui::Modal::new(Id::unique("dialog"))
            .backdrop_color(Color32::from_black_alpha(if t.dark { 130 } else { 70 }))
            .frame(
                egui::Frame::popup(&ctx.global_style())
                    .fill(t.surface)
                    .corner_radius(12)
                    .inner_margin(Margin::same(22)),
            );
        let mut outcome = Outcome::Keep;
        let resp = modal.show(&ctx, |ui| {
            outcome = if let Dialog::Connection(f) = &mut d {
                self.connection_dialog(ui, t, f)
            } else if matches!(d, Dialog::Drop { .. }) {
                self.drop_dialog(ui, t, &mut d)
            } else if matches!(d, Dialog::Export { .. }) {
                self.export_dialog(ui, t, &mut d)
            } else if matches!(d, Dialog::About) {
                about(ui, t)
            } else {
                self.apply_dialog(ui, t, &mut d)
            };
        });
        if resp.should_close() {
            outcome = Outcome::Close;
        }
        if matches!(outcome, Outcome::Close) {
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if matches!(outcome, Outcome::Keep) && self.dialog.is_none() {
            self.dialog = Some(d);
        }
    }

    fn connection_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut ConnForm) -> Outcome {
        ui.set_width(W_WIDE);
        let title = if f.editing.is_some() {
            tr("Edit connection")
        } else {
            tr("New connection")
        };
        header(ui, t, Icon::Plug, t.accent, title);
        let mut section = f.section;
        if widgets::segmented(
            ui,
            t,
            &mut section,
            &[
                (ConnSection::General, tr("General")),
                (ConnSection::Tls, "TLS"),
                (ConnSection::Ssh, tr("SSH tunnel")),
                (ConnSection::Agents, tr("Agents")),
            ],
        ) {
            f.section = section;
        }
        ui.add_space(12.0);
        ui.set_min_height(330.0);
        match f.section {
            ConnSection::General => {
                egui::Grid::new("conn_general")
                    .num_columns(2)
                    .spacing(vec2(14.0, 10.0))
                    .show(ui, |ui| {
                        form_row(ui, tr("Name"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.name)
                                    .hint_text(tr("e.g. Shop Live"))
                                    .desired_width(380.0),
                            )
                            .labelled_by(l);
                        });
                        form_row(ui, tr("Type"), |ui, _| {
                            let mut k = f.kind;
                            if widgets::segmented(ui, t, &mut k, &kind_options()) {
                                if f.port == f.kind.default_port().to_string() {
                                    f.port = k.default_port().to_string();
                                }
                                f.kind = k;
                            }
                        });
                        form_row(ui, tr("Host"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.host)
                                    .hint_text("db.example.com")
                                    .desired_width(270.0),
                            )
                            .labelled_by(l);
                            let p = ui.label(tr("Port")).id;
                            ui.add(TextEdit::singleline(&mut f.port).desired_width(60.0))
                                .labelled_by(p);
                        });
                        form_row(ui, tr("User"), |ui, l| {
                            ui.add(TextEdit::singleline(&mut f.user).desired_width(380.0))
                                .labelled_by(l);
                        });
                        form_row(ui, tr("Password"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.password)
                                    .password(true)
                                    .desired_width(240.0),
                            )
                            .labelled_by(l);
                            ui.checkbox(&mut f.save_password, tr("Save in keychain"));
                        });
                        form_row(ui, tr("Database"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.database)
                                    .hint_text(tr("optional"))
                                    .desired_width(380.0),
                            )
                            .labelled_by(l);
                        });
                        form_row(ui, tr("Folder"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.folder)
                                    .hint_text(tr("optional"))
                                    .desired_width(380.0),
                            )
                            .labelled_by(l);
                        });
                        form_row(ui, tr("Colour"), |ui, _| {
                            for m in [Mark::None, Mark::Red, Mark::Amber, Mark::Green, Mark::Blue] {
                                let col = mark_color(t, m).unwrap_or(t.border);
                                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::click());
                                let name = match m {
                                    Mark::None => tr("No colour"),
                                    Mark::Red => tr("Red"),
                                    Mark::Amber => tr("Amber"),
                                    Mark::Green => tr("Green"),
                                    Mark::Blue => tr("Blue"),
                                };
                                resp.widget_info(|| {
                                    egui::WidgetInfo::selected(egui::Role::RadioButton, true, f.mark == m, name)
                                });
                                ui.painter().circle_filled(r.center(), 8.0, col);
                                if f.mark == m {
                                    ui.painter()
                                        .circle_stroke(r.center(), 10.5, egui::Stroke::new(2.0, t.text));
                                }
                                if resp.on_hover_text(name).clicked() {
                                    f.mark = m;
                                }
                            }
                        });
                        form_row(ui, "", |ui, _| {
                            ui.checkbox(
                                &mut f.production,
                                tr("Production: mark clearly, ask twice before writing, agents read only"),
                            );
                        });
                    });
            }
            ConnSection::Tls => {
                egui::Grid::new("conn_tls")
                    .num_columns(2)
                    .spacing(vec2(14.0, 10.0))
                    .show(ui, |ui| {
                        form_row(ui, tr("Encryption"), |ui, _| {
                            ui.vertical(|ui| {
                                for (m, label) in [
                                    (TlsMode::Off, tr("Off (only for local servers)")),
                                    (TlsMode::Preferred, tr("Preferred: use TLS when the server offers it")),
                                    (TlsMode::Required, tr("Required: connect only with TLS")),
                                    (TlsMode::Verify, tr("Required and verify the certificate (recommended)")),
                                ] {
                                    ui.radio_value(&mut f.tls, m, label);
                                }
                            });
                        });
                    });
                ui.add_space(10.0);
                ui.label(widgets::muted(
                    t,
                    tr("Unknown or self-signed certificates are shown with their fingerprint on first contact and pinned, like host keys."),
                ));
                if f.tls == TlsMode::Off {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        icons::show(ui, Icon::Warning, 14.0, t.warning);
                        ui.label(RichText::new(tr("Passwords and data travel unencrypted.")).color(t.warning));
                    });
                }
            }
            ConnSection::Ssh => {
                ui.checkbox(&mut f.ssh, tr("Connect through an SSH tunnel"));
                ui.add_space(8.0);
                ui.add_enabled_ui(f.ssh, |ui| {
                    egui::Grid::new("conn_ssh").num_columns(2).spacing(vec2(14.0, 10.0)).show(ui, |ui| {
                        form_row(ui, tr("SSH host"), |ui, l| {
                            ui.add(TextEdit::singleline(&mut f.ssh_host).hint_text("bastion.example.com").desired_width(270.0)).labelled_by(l);
                            let p = ui.label(tr("Port")).id;
                            ui.add(TextEdit::singleline(&mut f.ssh_port).desired_width(60.0)).labelled_by(p);
                        });
                        form_row(ui, tr("SSH user"), |ui, l| {
                            ui.add(TextEdit::singleline(&mut f.ssh_user).desired_width(380.0)).labelled_by(l);
                        });
                        form_row(ui, tr("Login"), |ui, _| {
                            let mut a = f.ssh_auth;
                            if widgets::segmented(
                                ui,
                                t,
                                &mut a,
                                &[(SshAuth::Key, tr("Key file")), (SshAuth::Agent, tr("SSH agent")), (SshAuth::Password, tr("Password"))],
                            ) {
                                f.ssh_auth = a;
                            }
                        });
                        if f.ssh_auth == SshAuth::Key {
                            form_row(ui, tr("Key file"), |ui, l| {
                                ui.add(TextEdit::singleline(&mut f.ssh_key).desired_width(380.0)).labelled_by(l);
                            });
                        }
                    });
                    ui.add_space(10.0);
                    ui.label(widgets::muted(
                        t,
                        tr("The database host is then resolved on the SSH server (e.g. 127.0.0.1). OpenSSH and PuTTY (.ppk) keys, host key check as in FTPCraft."),
                    ));
                });
            }
            ConnSection::Agents => {
                ui.label(tr("What may AI agents (MCP) do with this connection?"));
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.radio_value(
                        &mut f.agent,
                        AgentAccess::None,
                        tr("Nothing: agents do not see this connection"),
                    );
                    ui.radio_value(
                        &mut f.agent,
                        AgentAccess::ReadOnly,
                        tr("Read only: SELECT, SHOW, EXPLAIN (recommended)"),
                    );
                    ui.add_enabled_ui(!f.production, |ui| {
                        ui.radio_value(
                            &mut f.agent,
                            AgentAccess::ReadWrite,
                            tr("Read and write: INSERT, UPDATE, DELETE with a WHERE clause"),
                        );
                    });
                });
                if f.production {
                    if f.agent == AgentAccess::ReadWrite {
                        f.agent = AgentAccess::ReadOnly;
                    }
                    ui.horizontal(|ui| {
                        icons::show(ui, Icon::Lock, 13.0, t.danger);
                        ui.label(
                            RichText::new(tr("Production connections are always read only for agents."))
                                .color(t.danger)
                                .size(12.5),
                        );
                    });
                }
                ui.add_space(10.0);
                ui.add_enabled_ui(f.agent != AgentAccess::None, |ui| {
                    egui::Grid::new("conn_agent").num_columns(2).spacing(vec2(14.0, 10.0)).show(ui, |ui| {
                        form_row(ui, tr("Agent login"), |ui, l| {
                            ui.add(
                                TextEdit::singleline(&mut f.agent_login)
                                    .hint_text(tr("own database user with read rights (recommended)"))
                                    .desired_width(380.0),
                            )
                            .labelled_by(l);
                        });
                        form_row(ui, tr("Redact columns"), |ui, l| {
                            ui.add(TextEdit::singleline(&mut f.redact).desired_width(380.0)).labelled_by(l);
                        });
                    });
                    ui.add_space(8.0);
                    ui.label(widgets::muted(
                        t,
                        tr("Always: never DROP or TRUNCATE, at most 500 rows per answer, 30 s per query, passwords are never shown. Redacted columns appear as [redacted]."),
                    ));
                });
            }
        }
        ui.add_space(14.0);
        if let Some(r) = &f.test_result {
            ui.horizontal(|ui| {
                icons::show(ui, Icon::Warning, 14.0, t.warning);
                ui.label(RichText::new(r).color(t.warning));
            });
            ui.add_space(6.0);
        }
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            if widgets::secondary(ui, t, tr("Test connection")).clicked() {
                f.test_result = Some(tr("Clickdummy: no real connection is made yet (drivers come in M2).").into());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_save = !f.name.trim().is_empty() && !f.host.trim().is_empty();
                if ui
                    .add_enabled_ui(can_save, |ui| widgets::primary(ui, t, tr("Save")))
                    .inner
                    .clicked()
                {
                    self.save_connection(f);
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    fn save_connection(&mut self, f: &ConnForm) {
        let port = f.port.trim().parse().unwrap_or(f.kind.default_port());
        let folder = Some(f.folder.trim().to_string()).filter(|s| !s.is_empty());
        let ssh = if f.ssh {
            Some(f.ssh_host.clone()).filter(|s| !s.is_empty())
        } else {
            None
        };
        let agent = if f.production && f.agent == AgentAccess::ReadWrite {
            AgentAccess::ReadOnly
        } else {
            f.agent
        };
        match f.editing.and_then(|i| self.conns.get_mut(i)) {
            Some(c) => {
                c.name = f.name.clone();
                c.kind = f.kind;
                c.host = f.host.clone();
                c.port = port;
                c.user = f.user.clone();
                c.production = f.production;
                c.mark = f.mark;
                c.tls = f.tls != TlsMode::Off;
                c.ssh = ssh;
                c.folder = folder;
                c.agent = agent;
            }
            None => {
                let db = if f.database.trim().is_empty() {
                    "default".to_string()
                } else {
                    f.database.trim().to_string()
                };
                self.conns.push(Connection {
                    name: f.name.clone(),
                    kind: f.kind,
                    host: f.host.clone(),
                    port,
                    user: f.user.clone(),
                    version: match f.kind {
                        DbKind::MySql => "MySQL",
                        DbKind::MariaDb => "MariaDB",
                        DbKind::MsSql => "SQL Server",
                    }
                    .into(),
                    production: f.production,
                    mark: f.mark,
                    tls: f.tls != TlsMode::Off,
                    ssh,
                    online: false,
                    folder,
                    agent,
                    databases: vec![Database {
                        name: db,
                        schemas: vec![Schema {
                            name: if f.kind.has_schemas() {
                                "dbo".into()
                            } else {
                                String::new()
                            },
                            tables: vec![],
                            views: vec![],
                            procedures: vec![],
                            functions: vec![],
                            triggers: vec![],
                        }],
                    }],
                });
            }
        }
        self.notify(trf(
            "Connection {name} saved (not stored on disk in the clickdummy)",
            &[("name", &f.name)],
        ));
    }

    fn apply_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let (tab, sql, confirmed, design) = match d {
            Dialog::ApplyEdits { tab, sql, confirmed } => (*tab, sql.clone(), confirmed, false),
            Dialog::ApplyDesign { tab, sql, confirmed } => (*tab, sql.clone(), confirmed, true),
            _ => return Outcome::Close,
        };
        let Some(conn_i) = self.tabs.get(tab).map(Tab::conn) else {
            return Outcome::Close;
        };
        let Some(conn) = self.conns.get(conn_i).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_WIDE);
        let title = if design {
            tr("Save table design")
        } else {
            tr("Apply changes")
        };
        header(ui, t, Icon::Check, t.accent, title);
        let text = if design {
            trf(
                "These statements change the structure of the table on {conn}:",
                &[("conn", &conn.name)],
            )
        } else {
            trf(
                "{n} statements run in one transaction on {conn}:",
                &[("n", &sql.len().to_string()), ("conn", &conn.name)],
            )
        };
        ui.label(text);
        ui.add_space(6.0);
        sql_box(ui, t, &sql, conn.kind.dialect());
        ui.add_space(6.0);
        ui.label(
            widgets::muted(
                t,
                tr("Values are sent as parameters, not as SQL text; the preview shows them inline."),
            )
            .size(12.0),
        );
        if conn.production {
            ui.add_space(10.0);
            egui::Frame::new()
                .fill(t.danger.gamma_multiply(0.10))
                .corner_radius(t.r_small())
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        icons::show(ui, Icon::Warning, 16.0, t.danger);
                        ui.label(
                            RichText::new(tr("This is a production connection."))
                                .color(t.danger)
                                .strong(),
                        );
                    });
                    ui.checkbox(confirmed, tr("I have checked the statements"));
                });
        }
        ui.add_space(14.0);
        let ok_enabled = !conn.production || *confirmed;
        let mut out = Outcome::Keep;
        let mut apply = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if design { tr("Save") } else { tr("Apply") };
                if ui
                    .add_enabled_ui(ok_enabled, |ui| widgets::primary(ui, t, label))
                    .inner
                    .clicked()
                {
                    apply = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if ok_enabled && !conn.production && ui.input(|i| i.key_pressed(Key::Enter)) {
            apply = true;
        }
        if apply {
            match self.tabs.get_mut(tab) {
                Some(Tab::Data(dt)) => {
                    dt.edits.clear();
                    dt.new_rows.clear();
                    dt.deleted.clear();
                    dt.editing = None;
                }
                Some(Tab::Design(dt)) => dt.original.columns = dt.columns.clone(),
                _ => {}
            }
            self.notify(trf(
                "Simulated: {n} statements, nothing was written",
                &[("n", &sql.len().to_string())],
            ));
            out = Outcome::Close;
        }
        out
    }

    fn drop_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::Drop { obj, typed } = d else {
            return Outcome::Close;
        };
        let Some(conn) = self.conns.get(obj.conn).cloned() else {
            return Outcome::Close;
        };
        let dialect = conn.kind.dialect();
        ui.set_width(W_MEDIUM);
        header(
            ui,
            t,
            Icon::Warning,
            t.danger,
            &trf("Drop table {table}?", &[("table", &obj.table)]),
        );
        ui.label(trf(
            "The table and all its rows are deleted on {conn}. This cannot be undone.",
            &[("conn", &conn.name)],
        ));
        ui.add_space(8.0);
        let q = |s: &str| dbcraft_sql::quote_ident(s, dialect);
        let name = if obj.schema.is_empty() {
            format!("{}.{}", q(&obj.db), q(&obj.table))
        } else {
            format!("{}.{}.{}", q(&obj.db), q(&obj.schema), q(&obj.table))
        };
        sql_box(ui, t, &[format!("DROP TABLE {name}")], dialect);
        let mut ok = true;
        let mut confirm_label = None;
        if conn.production {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                confirm_label = Some(ui.label(trf("Type {table} to confirm:", &[("table", &obj.table)])).id);
            });
            let te = ui.add(
                TextEdit::singleline(typed)
                    .desired_width(f32::INFINITY)
                    .hint_text(obj.table.as_str()),
            );
            if let Some(l) = confirm_label {
                te.labelled_by(l);
            }
            ok = *typed == obj.table;
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(ok, |ui| widgets::danger(ui, t, tr("Drop table")))
                    .inner
                    .clicked()
                {
                    self.notify(tr("Simulated: the table was not dropped (clickdummy)"));
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    fn export_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::Export {
            obj,
            format,
            path,
            header: with_header,
        } = d
        else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(
            ui,
            t,
            Icon::Download,
            t.accent,
            &trf("Export {table}", &[("table", &obj.qualified())]),
        );
        egui::Grid::new("export")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                form_row(ui, tr("Format"), |ui, _| {
                    let mut f = *format;
                    if widgets::segmented(
                        ui,
                        t,
                        &mut f,
                        &[
                            (ExportFormat::Csv, "CSV"),
                            (ExportFormat::Json, "JSON"),
                            (ExportFormat::Sql, "SQL INSERT"),
                        ],
                    ) {
                        let ext = match f {
                            ExportFormat::Csv => "csv",
                            ExportFormat::Json => "json",
                            ExportFormat::Sql => "sql",
                        };
                        if let Some((stem, _)) = path.rsplit_once('.') {
                            *path = format!("{stem}.{ext}");
                        }
                        *format = f;
                    }
                });
                form_row(ui, tr("File"), |ui, l| {
                    ui.add(TextEdit::singleline(path).desired_width(360.0)).labelled_by(l);
                });
                form_row(ui, "", |ui, _| {
                    ui.add_enabled_ui(*format == ExportFormat::Csv, |ui| {
                        ui.checkbox(with_header, tr("Column names in the first row"));
                    });
                });
            });
        ui.add_space(6.0);
        ui.label(
            widgets::muted(
                t,
                tr("Rows are streamed, so large tables do not fill the memory. The export runs as a job."),
            )
            .size(12.0),
        );
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Export")).clicked() {
                    start = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if start {
            let fmt = match format {
                ExportFormat::Csv => "CSV",
                ExportFormat::Json => "JSON",
                ExportFormat::Sql => "SQL",
            };
            self.jobs.insert(
                0,
                Job {
                    label: trf(
                        "Export {table} to {format}",
                        &[("table", &obj.qualified()), ("format", fmt)],
                    ),
                    detail: trf("{path} (simulated, no file is written)", &[("path", path)]),
                    progress: 0.0,
                    speed: 0.25,
                    state: JobState::Running,
                },
            );
            self.bottom_open = true;
            self.bottom_tab = crate::app::BottomTab::Jobs;
            out = Outcome::Close;
        }
        out
    }
}

fn about(ui: &mut Ui, t: &Tokens) -> Outcome {
    ui.set_width(W_MEDIUM);
    header(ui, t, Icon::Database, t.accent, "DBCraft");
    ui.label(trf("Version {v} · clickdummy", &[("v", env!("CARGO_PKG_VERSION"))]));
    ui.add_space(6.0);
    ui.label(tr(
        "Native database client for MySQL, MariaDB and SQL Server. Pure Rust, every action also via CLI and MCP.",
    ));
    ui.add_space(6.0);
    ui.label(widgets::muted(t, "MIT OR Apache-2.0"));
    ui.add_space(14.0);
    let mut out = Outcome::Keep;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::primary(ui, t, tr("Close")).clicked() {
            out = Outcome::Close;
        }
    });
    out
}
