//! Modal dialogs. Anything that changes data shows its SQL first; production connections
//! need an extra confirmation.

use dbcraft_i18n::{tr, trf};
use egui::{Align, Color32, Id, Key, Layout, Margin, RichText, TextEdit, Ui, vec2};

use dbcraft_core::{AgentAccess, Mark, SshAuth, TlsMode};
use dbcraft_sql::Dialect;
use serde_json::{Value as Json, json};

use crate::app::{
    AfterTx, App, BlobForm, ConnForm, ConnSection, Dialog, DumpContent, DumpForm, ExportForm, ExportFormat, Follow,
    ImportForm, ImportPreview, RunFileForm, StructOp, Tab,
};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::{kind_options, mark_color};
use crate::widgets;

pub(crate) enum Outcome {
    Keep,
    Close,
}

const W_MEDIUM: f32 = 520.0;
const W_WIDE: f32 = 640.0;

pub(crate) fn header(ui: &mut Ui, t: &Tokens, icon: Icon, color: Color32, title: &str) {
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

/// The one field of a small dialog gets the focus when the dialog opens; true when Enter was
/// pressed in it. Only then: taking it every frame would keep Tab from reaching the buttons and
/// would hide from `lost_focus` that Enter was pressed.
fn entered_or_focus(ui: &Ui, r: &egui::Response) -> bool {
    let pass = ui.ctx().cumulative_pass_nr();
    let before = ui.data_mut(|d| {
        let before = d.get_temp::<u64>(dialog_focus_id());
        d.insert_temp(dialog_focus_id(), pass);
        before
    });
    // Not drawn in the pass before: the dialog has just opened.
    if before.is_none_or(|b| b + 1 < pass) {
        r.request_focus();
    }
    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

fn dialog_focus_id() -> egui::Id {
    egui::Id::unique("dialog_focus")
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
            } else if matches!(d, Dialog::Structure { .. }) {
                self.structure_dialog(ui, t, &mut d)
            } else if matches!(d, Dialog::Unsaved { .. }) {
                self.unsaved_dialog(ui, t, &d)
            } else if let Dialog::Value(v) = &mut d {
                self.value_dialog(ui, t, v)
            } else if let Dialog::Export(f) = &mut d {
                self.export_dialog(ui, t, f)
            } else if let Dialog::RunFile(f) = &mut d {
                self.run_file_dialog(ui, t, f)
            } else if let Dialog::Dump(f) = &mut d {
                self.dump_dialog(ui, t, f)
            } else if let Dialog::Blob(f) = &mut d {
                self.blob_dialog(ui, t, f)
            } else if let Dialog::Import(f) = &mut d {
                self.import_dialog(ui, t, f)
            } else if matches!(d, Dialog::UpdateConsent) {
                self.update_consent_dialog(ui, t)
            } else if matches!(d, Dialog::Update) {
                self.update_dialog(ui, t)
            } else if matches!(d, Dialog::Updates) {
                self.updates_dialog(ui, t)
            } else if matches!(d, Dialog::CompareScript) {
                self.compare_script_dialog(ui, t)
            } else if matches!(d, Dialog::DataScript) {
                self.data_script_dialog(ui, t)
            } else if let Dialog::DataApply { typed } = &mut d {
                self.data_apply_dialog(ui, t, typed)
            } else if let Dialog::CompareApply { typed } = &mut d {
                self.compare_apply_dialog(ui, t, typed)
            } else if matches!(d, Dialog::UpdateFailed) {
                crate::updates::update_failed(ui, t)
            } else if matches!(d, Dialog::About) {
                about(ui, t)
            } else if matches!(d, Dialog::Password { .. }) {
                self.password_dialog(ui, t, &mut d)
            } else if let Dialog::HostKey(h) = &mut d {
                self.host_key_dialog(ui, t, h)
            } else if matches!(d, Dialog::ConfirmRun { .. }) {
                self.confirm_run_dialog(ui, t, &mut d)
            } else if matches!(d, Dialog::VaultUnlock { .. }) {
                self.vault_unlock_dialog(ui, t, &mut d)
            } else if let Dialog::Settings(f) = &mut d {
                self.settings_dialog(ui, t, f)
            } else if matches!(d, Dialog::OpenTransaction { .. }) {
                self.open_tx_dialog(ui, t, &d)
            } else if matches!(d, Dialog::SaveQuery { .. }) {
                self.save_query_dialog(ui, t, &mut d)
            } else {
                self.apply_dialog(ui, t, &mut d)
            };
        });
        if resp.should_close() {
            outcome = Outcome::Close;
        }
        if matches!(outcome, Outcome::Close) {
            // A dialog that follows at once takes the focus again.
            ui.ctx().data_mut(|d| d.remove::<u64>(dialog_focus_id()));
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if matches!(outcome, Outcome::Keep) && self.dialog.is_none() {
            self.dialog = Some(d);
        }
        // A connection dialog put aside for a host key question comes back.
        if self.dialog.is_none()
            && let Some(f) = self.parked_form.take()
        {
            self.dialog = Some(Dialog::Connection(f));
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
        // A SQLite database is a file: no server, so no TLS and no tunnel.
        let file = f.kind == dbcraft_core::DbKind::Sqlite;
        let mut section = f.section;
        let mut sections = vec![(ConnSection::General, tr("General"))];
        if !file {
            sections.push((ConnSection::Tls, "TLS"));
            sections.push((ConnSection::Ssh, tr("SSH tunnel")));
        }
        sections.push((ConnSection::Agents, tr("Agents")));
        if widgets::segmented(ui, t, &mut section, &sections) {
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
                        if file {
                            form_row(ui, tr("Database file"), |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.file)
                                        .hint_text(tr("full path of an existing file"))
                                        .desired_width(380.0),
                                )
                                .labelled_by(l);
                            });
                        } else {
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
                            let editing = f.editing.is_some();
                            form_row(ui, tr("Password"), |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.password)
                                        .password(true)
                                        .hint_text(if editing { tr("unchanged") } else { "" })
                                        .desired_width(240.0),
                                )
                                .labelled_by(l);
                                ui.checkbox(&mut f.save_password, tr("Save password"));
                            });
                            form_row(ui, tr("Database"), |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.database)
                                        .hint_text(tr("optional"))
                                        .desired_width(230.0),
                                )
                                .labelled_by(l);
                                let w = ui.label(tr("Wait")).id;
                                ui.add(TextEdit::singleline(&mut f.timeout).desired_width(36.0))
                                    .labelled_by(w)
                                    .on_hover_text(tr("Seconds to wait when connecting (SSH and database)"));
                                ui.label(tr("s"));
                            });
                        }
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
                // Radios under a heading: a multi-line cell inside a Grid row left a gap above.
                widgets::section_label(ui, t, tr("Encryption"));
                for (m, label) in [
                    (
                        TlsMode::Verify,
                        tr("Verify: certificate of a public authority or own CA (recommended)"),
                    ),
                    (TlsMode::Required, tr("Required: encrypted, certificate not checked")),
                    (
                        TlsMode::Preferred,
                        tr("Preferred: encrypted if the server can, not checked"),
                    ),
                    (TlsMode::Off, tr("Off (only for local servers)")),
                ] {
                    ui.radio_value(&mut f.tls, m, label);
                }
                if f.tls == TlsMode::Verify {
                    ui.add_space(6.0);
                    egui::Grid::new("conn_tls")
                        .num_columns(2)
                        .spacing(vec2(14.0, 10.0))
                        .show(ui, |ui| {
                            form_row(ui, tr("CA file"), |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.ca_file)
                                        .hint_text(tr("optional, PEM; empty = public authorities"))
                                        .desired_width(380.0),
                                )
                                .labelled_by(l);
                            });
                        });
                }
                ui.add_space(10.0);
                let warning = match f.tls {
                    TlsMode::Verify => None,
                    TlsMode::Required | TlsMode::Preferred => Some(tr(
                        "Encrypted, but the server is not checked: not protected against interception. Self-signed certificates (e.g. MariaDB's own) can only be used this way until pinning comes.",
                    )),
                    TlsMode::Off => Some(tr("Passwords and data travel unencrypted.")),
                };
                if let Some(w) = warning {
                    ui.horizontal_wrapped(|ui| {
                        icons::show(ui, Icon::Warning, 14.0, t.warning);
                        ui.label(RichText::new(w).color(t.warning));
                    });
                } else {
                    ui.label(widgets::muted(
                        t,
                        tr("The host name must match the certificate. For an own authority give its CA file."),
                    ));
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
                        let editing = f.editing.is_some();
                        let secret_label = match f.ssh_auth {
                            SshAuth::Password => Some(tr("SSH password")),
                            SshAuth::Key => Some(tr("Passphrase")),
                            SshAuth::Agent => None,
                        };
                        if let Some(label) = secret_label {
                            let hint = match (f.ssh_auth, editing) {
                                (_, true) => tr("unchanged"),
                                (SshAuth::Key, false) => tr("only for encrypted keys"),
                                _ => "",
                            };
                            form_row(ui, label, |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.ssh_secret)
                                        .password(true)
                                        .hint_text(hint)
                                        .desired_width(240.0),
                                )
                                .labelled_by(l);
                                ui.checkbox(&mut f.save_ssh_secret, tr("Save"));
                            });
                        }
                    });
                    ui.add_space(10.0);
                    ui.label(widgets::muted(
                        t,
                        tr("Host and port on the General page are seen from the SSH server (often 127.0.0.1). OpenSSH and PuTTY (.ppk) keys; the server's host key is shown on first contact and checked afterwards."),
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
                        tr("Read only: SELECT and EXPLAIN (recommended)"),
                    );
                    ui.add_enabled_ui(false, |ui| {
                        ui.radio_value(
                            &mut f.agent,
                            AgentAccess::ReadWrite,
                            tr("Read and write: not available yet (agents can only read)"),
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
                        if !file {
                            form_row(ui, tr("Agent login"), |ui, l| {
                                ui.add(
                                    TextEdit::singleline(&mut f.agent_login)
                                        .hint_text(tr("own database user with read rights (recommended)"))
                                        .desired_width(380.0),
                                )
                                .labelled_by(l);
                            });
                        }
                        form_row(ui, tr("Redact columns"), |ui, l| {
                            ui.add(TextEdit::singleline(&mut f.redact).desired_width(380.0)).labelled_by(l);
                        });
                    });
                    ui.add_space(8.0);
                    let limits = if file {
                        tr("Always: at most 500 rows per answer, 30 s per query. Agents get the file opened read only; redacted columns cannot be queried.")
                    } else {
                        tr("Always: at most 500 rows per answer, 30 s per query, no passwords of connections. Redacted columns cannot be queried. Only a database login without write rights is a hard limit.")
                    };
                    ui.label(widgets::muted(t, limits));
                });
            }
        }
        ui.add_space(14.0);
        // Result of a running test.
        if let Some(req) = f.test_req
            && let Some(r) = self.s.request(req)
        {
            match &r.state {
                dbcraft_engine::ReqState::Pending => {}
                dbcraft_engine::ReqState::Done(dbcraft_engine::Reply::Tested(info)) => {
                    let tls = match (&info.tls, info.tls_verified) {
                        (Some(v), true) => trf("{tls}, certificate checked", &[("tls", v)]),
                        (Some(v), false) => trf("{tls}, certificate not checked", &[("tls", v)]),
                        (None, _) => tr("unencrypted").to_string(),
                    };
                    f.test_result = Some(Ok(if f.kind == dbcraft_core::DbKind::Sqlite {
                        info.version.clone()
                    } else {
                        format!("{} · {tls}", info.version)
                    }));
                    f.test_req = None;
                }
                dbcraft_engine::ReqState::Failed(e) => {
                    f.test_result = Some(Err(e.clone()));
                    f.test_req = None;
                }
                dbcraft_engine::ReqState::Done(_) => f.test_req = None,
            }
        }
        if f.test_req.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr("Testing …"));
            });
            ui.add_space(6.0);
        } else if let Some(r) = &f.test_result {
            ui.horizontal_wrapped(|ui| {
                let (icon, col, text) = match r {
                    Ok(v) => (Icon::Check, t.success, trf("Connected: {server}", &[("server", v)])),
                    Err(e) => (Icon::Warning, t.danger, e.clone()),
                };
                icons::show(ui, icon, 14.0, col);
                ui.label(RichText::new(text).color(col));
            });
            ui.add_space(6.0);
        }
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            if ui
                .add_enabled_ui(f.test_req.is_none(), |ui| {
                    widgets::secondary(ui, t, tr("Test connection"))
                })
                .inner
                .clicked()
            {
                let mut p = json!({ "config": f.to_config() });
                if !file && !f.password.is_empty() {
                    p["password"] = json!(f.password);
                }
                if !file && f.ssh && !f.ssh_secret.is_empty() {
                    p["sshSecret"] = json!(f.ssh_secret);
                }
                f.test_result = None;
                match self.s.execute("conn.test", &p) {
                    Ok(r) => f.test_req = r.get("request").and_then(Json::as_u64),
                    Err(e) => f.test_result = Some(Err(e.0)),
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let target = if file { &f.file } else { &f.host };
                let can_save = !f.name.trim().is_empty() && (!target.trim().is_empty() || f.demo.is_some());
                if ui
                    .add_enabled_ui(can_save, |ui| widgets::primary(ui, t, tr("Save")))
                    .inner
                    .clicked()
                    && self.save_connection(f)
                {
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    /// Save through the engine. Returns whether it worked (errors stay visible as a notice).
    fn save_connection(&mut self, f: &ConnForm) -> bool {
        let cfg = f.to_config();
        let mut p = json!({ "config": cfg });
        // An empty password field when editing keeps the saved password.
        let server = f.kind != dbcraft_core::DbKind::Sqlite;
        if server && (!f.password.is_empty() || f.editing.is_none()) {
            p["password"] = json!(f.password);
            p["savePassword"] = json!(f.save_password);
        }
        if server && f.ssh && f.ssh_auth != SshAuth::Agent && !f.ssh_secret.is_empty() {
            p["sshSecret"] = json!(f.ssh_secret);
            p["saveSshSecret"] = json!(f.save_ssh_secret);
        }
        let Some(r) = self.exec("conn.save", p) else {
            return false;
        };
        if let Some(id) = r.get("id").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()) {
            self.tree_sel = Some(format!("c/{id}"));
        }
        let msg = if self.s.store.is_some() {
            trf("Connection {name} saved", &[("name", &cfg.name)])
        } else {
            trf(
                "Connection {name} kept for this session (demo: nothing is saved)",
                &[("name", &cfg.name)],
            )
        };
        self.notify(msg);
        true
    }

    fn open_tx_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &Dialog) -> Outcome {
        let Dialog::OpenTransaction { targets, then } = d else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::Warning, t.warning, tr("Transaction still open"));
        let names: Vec<String> = targets
            .iter()
            .map(|(c, _)| self.conn(*c).map(|c| c.name.clone()).unwrap_or_default())
            .collect();
        ui.label(trf(
            "Changes on {conns} are not committed yet. Commit or roll back?",
            &[("conns", &names.join(", "))],
        ));
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut decision = None;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Commit changes")).clicked() {
                    decision = Some("tx.commit");
                }
                if widgets::secondary(ui, t, tr("Discard changes")).clicked() {
                    decision = Some("tx.rollback");
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if let Some(cmd) = decision {
            let mut failed = None;
            for (conn, session) in targets.clone() {
                let db = self
                    .tabs
                    .iter()
                    .find_map(|t| match t {
                        Tab::Query(q) if q.conn == conn && q.session == session => Some(q.db.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let p = json!({"conn": conn, "session": session, "db": db});
                // Wait for the answer: the connection may close right after this.
                let done = match self.s.execute(cmd, &p) {
                    Ok(r) => match r.get("request").and_then(Json::as_u64) {
                        Some(req) => match self.s.wait(req, std::time::Duration::from_secs(15)) {
                            Ok(dbcraft_engine::ReqState::Done(dbcraft_engine::Reply::Statements(list))) => list
                                .iter()
                                .find_map(|s| s.outcome.as_ref().err().map(|e| e.message.clone())),
                            Ok(dbcraft_engine::ReqState::Failed(e)) => Some(e.clone()),
                            Ok(_) => None,
                            Err(e) => Some(e.0),
                        },
                        None => None,
                    },
                    Err(e) => Some(e.0),
                };
                if done.is_some() {
                    failed = done;
                }
            }
            if let Some(e) = failed {
                // Nothing closes when the transaction could not be ended.
                self.notify(trf("The transaction could not be ended: {error}", &[("error", &e)]));
                return Outcome::Close;
            }
            match *then {
                AfterTx::CloseTab(i) => self.close_tab_now(i),
                AfterTx::Disconnect(c) => {
                    self.tree_sel = Some(format!("c/{c}"));
                    self.run("conn.disconnect");
                }
                AfterTx::Quit => self.run("app.quit"),
            }
            out = Outcome::Close;
        }
        out
    }

    fn save_query_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::SaveQuery { tab, name } = d else {
            return Outcome::Close;
        };
        let tab = *tab;
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::Query, t.accent, tr("Save query"));
        let l = ui.label(tr("Name")).id;
        let r = ui
            .add(TextEdit::singleline(name).desired_width(f32::INFINITY))
            .labelled_by(l);
        let entered = entered_or_focus(ui, &r);
        ui.label(widgets::muted(
            t,
            tr("Saved queries appear in the tree below their connection."),
        ));
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut go = entered;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Save")).clicked() {
                    go = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if go && let Some(Tab::Query(q)) = self.tabs.get(tab) {
            let p = json!({"conn": q.conn, "name": name.trim(), "db": q.db, "sql": q.text});
            if let Some(id) = self
                .exec("saved.save", p)
                .and_then(|r| r.get("id").and_then(Json::as_u64))
                .and_then(|v| u32::try_from(v).ok())
            {
                let title = name.trim().to_string();
                if let Some(Tab::Query(q)) = self.tabs.get_mut(tab) {
                    q.saved_id = Some(id);
                    q.title = title.clone();
                    self.expanded.insert(format!("q/{}", q.conn));
                }
                self.notify(trf("Query {name} saved", &[("name", &title)]));
                out = Outcome::Close;
            }
        }
        out
    }

    fn password_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::Password {
            conn,
            password,
            save,
            ssh,
        } = d
        else {
            return Outcome::Close;
        };
        let conn = *conn;
        let ssh = *ssh;
        let Some(c) = self.conn(conn).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        let (title, target, field) = match (ssh, &c.ssh) {
            (Some(a), Some(sc)) if a.passphrase => (
                trf("Key passphrase for {name}", &[("name", &c.name)]),
                sc.key_file.clone(),
                tr("Passphrase"),
            ),
            (Some(_), Some(sc)) => (
                trf("SSH password for {name}", &[("name", &c.name)]),
                format!("ssh {}@{}:{}", sc.user, sc.host, sc.port),
                tr("SSH password"),
            ),
            _ => (
                trf("Password for {name}", &[("name", &c.name)]),
                format!("{}@{}:{}", c.user, c.host, c.port),
                tr("Password"),
            ),
        };
        header(ui, t, Icon::Key, t.accent, &title);
        ui.label(widgets::muted(t, target));
        if ssh.is_some_and(|a| a.wrong) {
            ui.label(RichText::new(tr("Not accepted; please try again.")).color(t.danger));
        }
        ui.add_space(8.0);
        let l = ui.label(field).id;
        let r = ui
            .add(
                TextEdit::singleline(password)
                    .password(true)
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(l);
        let entered = entered_or_focus(ui, &r);
        let store = match self.s.settings.password_store {
            dbcraft_engine::store::PasswordStore::Keychain => tr("Save in the system keychain"),
            dbcraft_engine::store::PasswordStore::Vault => tr("Save in the DBCraft vault"),
        };
        if self.s.store.is_some() {
            ui.checkbox(save, store);
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut go = entered;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Connect")).clicked() {
                    go = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if go {
            let p = match ssh {
                Some(_) => json!({"conn": conn, "sshSecret": password.as_str(), "saveSshSecret": *save}),
                None => json!({"conn": conn, "password": password.as_str(), "savePassword": *save}),
            };
            self.retry_loads(conn);
            self.exec("conn.connect", p);
            self.expanded.insert(format!("c/{conn}"));
            out = Outcome::Close;
        }
        out
    }

    /// Production: show the statements that may write and run them only after "checked".
    /// Never by Enter; the button is red.
    fn confirm_run_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::ConfirmRun {
            tab,
            params,
            statements,
            checked,
        } = d
        else {
            return Outcome::Close;
        };
        let conn = params
            .get("conn")
            .and_then(Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let Some(c) = self.conn(conn).cloned() else {
            return Outcome::Close;
        };
        let dialect: Dialect = c.kind.into();
        ui.set_width(W_WIDE);
        header(ui, t, Icon::Warning, t.danger, tr("Run on the production database?"));
        ui.horizontal_wrapped(|ui| {
            widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            ui.label(trf(
                "{name}: these statements may change data or structure:",
                &[("name", &c.name)],
            ));
        });
        ui.add_space(8.0);
        sql_box(ui, t, statements, dialect);
        ui.add_space(8.0);
        ui.checkbox(checked, tr("I have checked the statements"));
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut go = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(*checked, |ui| widgets::danger(ui, t, tr("Run on production")))
                    .inner
                    .clicked()
                {
                    go = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if go {
            let mut p = params.clone();
            p["confirmed"] = json!(true);
            let tab = *tab;
            self.send_query(tab, &p);
            out = Outcome::Close;
        }
        out
    }

    /// First contact with an SSH server, or its key changed: show the fingerprint and trust it
    /// only on request. A changed key needs "checked" ticked and never goes by Enter.
    fn host_key_dialog(&mut self, ui: &mut Ui, t: &Tokens, h: &mut crate::app::HostKeyAsk) -> Outcome {
        ui.set_width(W_WIDE);
        let changed = h.expected.is_some();
        let (icon, color, title) = if changed {
            (Icon::Warning, t.danger, tr("The SSH host key has changed"))
        } else {
            (Icon::Lock, t.accent, tr("Unknown SSH server"))
        };
        header(ui, t, icon, color, title);
        ui.label(trf(
            "{host}:{port} shows this {kind} key:",
            &[("host", &h.host), ("port", &h.port.to_string()), ("kind", &h.key_type)],
        ));
        ui.add_space(6.0);
        let mono = |text: &str| RichText::new(text.to_string()).monospace().size(13.0);
        egui::Frame::new()
            .fill(t.editor_bg)
            .stroke(egui::Stroke::new(1.0, t.border))
            .corner_radius(t.r_small())
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(mono(&h.fingerprint));
                if let Some(old) = &h.expected {
                    ui.add_space(4.0);
                    ui.label(widgets::muted(t, trf("trusted until now: {old}", &[("old", old)])));
                }
            });
        ui.add_space(8.0);
        if changed {
            ui.horizontal_wrapped(|ui| {
                icons::show(ui, Icon::Warning, 14.0, t.danger);
                ui.label(
                    RichText::new(tr(
                        "Someone may be intercepting the connection. Trust the new key only if the server administrator confirms it (e.g. the server was reinstalled).",
                    ))
                    .color(t.danger),
                );
            });
            ui.add_space(6.0);
            ui.checkbox(&mut h.checked, tr("I have checked the new key"));
        } else {
            ui.label(widgets::muted(
                t,
                tr("Compare it with the fingerprint from the server administrator (ssh-keygen -lf on the server). DBCraft remembers it and checks it on every connect."),
            ));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut trust = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if h.conn == 0 {
                    tr("Trust key")
                } else {
                    tr("Trust key and connect")
                };
                let button = if changed {
                    ui.add_enabled_ui(h.checked, |ui| widgets::danger(ui, t, label)).inner
                } else {
                    widgets::primary(ui, t, label)
                };
                if button.clicked() {
                    trust = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if trust {
            let p = json!({"host": h.host, "port": h.port, "fingerprint": h.fingerprint, "replace": changed});
            if self.exec("ssh.trust", p).is_some() {
                if h.conn != 0 {
                    self.retry_loads(h.conn);
                    self.exec("conn.connect", json!({"conn": h.conn}));
                    self.expanded.insert(format!("c/{}", h.conn));
                } else {
                    self.notify(tr("Key trusted; test the connection again."));
                }
            }
            out = Outcome::Close;
        }
        // The parked connection dialog comes back in dialogs().
        out
    }

    fn vault_unlock_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::VaultUnlock { conn, master, error } = d else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::Lock, t.accent, tr("Unlock the password vault"));
        ui.label(tr(
            "The saved password is in the DBCraft vault. Enter the master password.",
        ));
        ui.add_space(8.0);
        let l = ui.label(tr("Master password")).id;
        let r = ui
            .add(TextEdit::singleline(master).password(true).desired_width(f32::INFINITY))
            .labelled_by(l);
        let entered = entered_or_focus(ui, &r);
        if let Some(e) = error {
            ui.label(RichText::new(e.as_str()).color(t.danger));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut go = entered;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Unlock")).clicked() {
                    go = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if go {
            match self.s.execute("vault.unlock", &json!({"master": master.as_str()})) {
                Ok(_) => {
                    master.clear();
                    if let Some(c) = *conn {
                        self.retry_loads(c);
                        self.exec("conn.connect", json!({"conn": c}));
                        self.expanded.insert(format!("c/{c}"));
                    }
                    out = Outcome::Close;
                }
                Err(e) => {
                    master.clear();
                    *error = Some(e.0);
                }
            }
        }
        out
    }

    fn settings_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut crate::app::SettingsForm) -> Outcome {
        use dbcraft_engine::store::PasswordStore;
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::Gear, t.accent, tr("Settings"));
        widgets::section_label(ui, t, tr("Passwords"));
        ui.radio_value(
            &mut f.store,
            PasswordStore::Keychain,
            tr("System keychain (recommended)"),
        );
        ui.radio_value(
            &mut f.store,
            PasswordStore::Vault,
            tr("DBCraft vault with a master password"),
        );
        let (exists, unlocked) = self
            .s
            .vault
            .as_ref()
            .map_or((false, false), |v| (v.exists(), v.unlocked()));
        if f.store == PasswordStore::Vault && !exists {
            ui.add_space(6.0);
            ui.label(tr(
                "Create the vault: choose a master password (at least 8 characters).",
            ));
            egui::Grid::new("vault_new")
                .num_columns(2)
                .spacing(vec2(14.0, 8.0))
                .show(ui, |ui| {
                    form_row(ui, tr("Master password"), |ui, l| {
                        ui.add(
                            TextEdit::singleline(&mut f.new_master)
                                .password(true)
                                .desired_width(260.0),
                        )
                        .labelled_by(l);
                    });
                    form_row(ui, tr("Repeat"), |ui, l| {
                        ui.add(TextEdit::singleline(&mut f.repeat).password(true).desired_width(260.0))
                            .labelled_by(l);
                    });
                });
        } else if f.store == PasswordStore::Vault {
            ui.label(widgets::muted(
                t,
                if unlocked {
                    tr("The vault is unlocked.")
                } else {
                    tr("The vault is locked; it asks when a password is needed.")
                },
            ));
        }
        ui.label(widgets::muted(
            t,
            tr("Saved passwords are not moved when you switch; DBCraft asks again where one is missing."),
        ));
        ui.add_space(8.0);
        widgets::section_label(ui, t, tr("Query history"));
        ui.checkbox(
            &mut f.keep_history,
            tr("Keep the query history after closing (it may contain data)"),
        );
        if self.s.store.is_none() {
            ui.label(RichText::new(tr("Demo: settings are not saved.")).color(t.warning));
        }
        if let Some(e) = &f.error {
            ui.label(RichText::new(e.as_str()).color(t.danger));
        }
        ui.add_space(8.0);
        widgets::section_label(ui, t, tr("Updates"));
        self.update_settings(ui, t);
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut save = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Save")).clicked() {
                    save = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if save {
            if f.store == PasswordStore::Vault && !exists {
                if f.new_master != f.repeat {
                    f.error = Some(tr("The two master passwords differ").into());
                    return Outcome::Keep;
                }
                if let Err(e) = self.s.execute("vault.create", &json!({"master": f.new_master})) {
                    f.error = Some(e.0);
                    return Outcome::Keep;
                }
            }
            f.new_master.clear();
            f.repeat.clear();
            match self.s.execute(
                "settings.set",
                &json!({"passwordStore": f.store, "keepHistory": f.keep_history}),
            ) {
                Ok(_) => {
                    self.notify(tr("Settings saved"));
                    out = Outcome::Close;
                }
                Err(e) => f.error = Some(e.0),
            }
        }
        out
    }

    fn apply_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let (tab, sql, confirmed, design, dropped) = match d {
            Dialog::ApplyEdits { tab, sql, confirmed } => (*tab, sql.clone(), confirmed, false, Vec::new()),
            Dialog::ApplyDesign {
                tab,
                sql,
                confirmed,
                dropped,
            } => (*tab, sql.clone(), confirmed, true, dropped.clone()),
            _ => return Outcome::Close,
        };
        let destructive = !dropped.is_empty();
        let Some(conn_i) = self.tabs.get(tab).map(Tab::conn) else {
            return Outcome::Close;
        };
        let Some(conn) = self.conn(conn_i).cloned() else {
            return Outcome::Close;
        };
        let dialect = self.dialect(conn_i);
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
        sql_box(ui, t, &sql, dialect);
        ui.add_space(6.0);
        let note = if design && dialect == Dialect::MySql {
            tr("Structure changes take effect one by one; MySQL cannot roll them back.")
        } else if design && dialect == Dialect::Sqlite {
            tr("The change runs in one transaction: all of it or nothing.")
        } else if design {
            tr("The statements run one after the other and stop at the first error.")
        } else {
            tr("Values are sent as parameters, not as SQL text; the preview shows them inline.")
        };
        ui.label(widgets::muted(t, note).size(12.0));
        if destructive {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                icons::show(ui, Icon::Warning, 16.0, t.danger);
                ui.label(
                    RichText::new(trf(
                        "Removed with all their data: {cols}",
                        &[("cols", &dropped.join(", "))],
                    ))
                    .color(t.danger)
                    .strong(),
                );
            });
        }
        if design && !self.s.open_transactions(conn_i).is_empty() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                icons::show(ui, Icon::Warning, 16.0, t.warning);
                ui.label(
                    RichText::new(tr(
                        "A query tab has an open transaction on this connection; the change waits at most 8 seconds for it.",
                    ))
                    .color(t.warning),
                );
            });
        }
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
                let clicked = if destructive {
                    ui.add_enabled_ui(ok_enabled, |ui| widgets::danger(ui, t, tr("Save and delete columns")))
                        .inner
                        .clicked()
                } else {
                    let label = if design { tr("Save") } else { tr("Apply") };
                    ui.add_enabled_ui(ok_enabled, |ui| widgets::primary(ui, t, label))
                        .inner
                        .clicked()
                };
                apply |= clicked;
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        // Enter only when nothing is deleted.
        if ok_enabled && !conn.production && !destructive && ui.input(|i| i.key_pressed(Key::Enter)) {
            apply = true;
        }
        if apply {
            // Clicking the red button is the confirmation the engine asks for.
            let confirmed = *confirmed || destructive;
            let req = match self.tabs.get(tab) {
                Some(Tab::Data(_)) => self.pending_changes().and_then(|changes| {
                    let Some(Tab::Data(dt)) = self.tabs.get(tab) else {
                        return None;
                    };
                    let mut p = dt.obj.params();
                    p["changes"] = changes;
                    p["confirmed"] = json!(confirmed);
                    self.exec("data.apply", p)
                }),
                Some(Tab::Design(dt)) => {
                    // The engine generates the statements again from the design (the same as
                    // previewed) and runs them one by one.
                    let (cmd, mut p) = crate::design::save_params(dt, false);
                    p["confirmed"] = json!(confirmed);
                    self.exec(cmd, p)
                }
                _ => None,
            };
            let req = req.and_then(|r| r.get("request").and_then(Json::as_u64));
            match self.tabs.get_mut(tab) {
                Some(Tab::Data(dt)) => dt.apply_req = req,
                Some(Tab::Design(dt)) => dt.apply_req = req,
                _ => {}
            }
            out = Outcome::Close;
        }
        out
    }

    /// One cell in a large editor. Long values are loaded in full first; binary data is shown,
    /// not edited. "Apply" puts the value into the tab's pending changes.
    fn value_dialog(&mut self, ui: &mut Ui, t: &Tokens, v: &mut crate::app::ValueEdit) -> Outcome {
        ui.set_width(W_WIDE);
        header(
            ui,
            t,
            Icon::Design,
            t.accent,
            &trf("Value of {column}", &[("column", &v.column)]),
        );
        ui.label(widgets::muted(t, RichText::new(&v.ty).monospace().text()).size(12.0));
        ui.add_space(6.0);
        if let Some(e) = &v.error {
            ui.label(RichText::new(e).color(t.danger));
            ui.add_space(6.0);
        }
        let mut out = Outcome::Keep;
        if v.req.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr("Loading the full value …"));
            });
        } else if let Some((len, head)) = &v.blob {
            ui.label(trf(
                "Binary data, {n} bytes.",
                &[("n", &crate::view::group_digits(*len))],
            ));
            ui.add_space(6.0);
            let hex: String = head
                .chunks(16)
                .enumerate()
                .map(|(i, chunk)| {
                    let bytes: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
                    format!("{:08X}  {}\n", i * 16, bytes.join(" "))
                })
                .collect();
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                ui.label(RichText::new(hex.trim_end()).monospace().size(12.0));
            });
            if (head.len() as u64) < *len {
                ui.label(widgets::muted(t, tr("Only the beginning is shown.")).size(12.0));
            }
        } else {
            let json = v.ty.to_ascii_lowercase().contains("json")
                || matches!(v.text.trim_start().chars().next(), Some('{' | '['));
            if json && v.editable {
                ui.horizontal(|ui| {
                    if widgets::secondary(ui, t, tr("Format JSON")).clicked() {
                        match serde_json::from_str::<Json>(&v.text) {
                            Ok(j) => {
                                v.text = serde_json::to_string_pretty(&j).unwrap_or_else(|_| v.text.clone());
                                v.error = None;
                            }
                            Err(e) => v.error = Some(trf("Not valid JSON: {error}", &[("error", &e.to_string())])),
                        }
                    }
                });
                ui.add_space(4.0);
            }
            // A fixed width: INFINITY inside a scroll area would widen the dialog without end.
            let w = ui.available_width();
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                ui.add_enabled(
                    v.editable,
                    TextEdit::multiline(&mut v.text)
                        .font(egui::FontId::monospace(12.5))
                        .desired_width(w - 16.0)
                        .desired_rows(14),
                )
                .accessible_name(trf("Value of {column}", &[("column", &v.column)]));
            });
            ui.label(
                widgets::muted(
                    t,
                    trf(
                        "{n} characters",
                        &[("n", &crate::view::group_digits(v.text.chars().count() as u64))],
                    ),
                )
                .size(11.5),
            );
        }
        // Content to or from a file: saved rows of keyed tables, binary and text columns.
        use dbcraft_engine::csvimport::{Kind, kind};
        let file_kind = matches!(kind(&v.ty), Kind::Binary | Kind::Text);
        if let (Some(key), true, None) = (v.key.clone(), file_kind, v.req) {
            let pending_cell =
                matches!(self.tabs.get(v.tab), Some(Tab::Data(d)) if d.edits.contains_key(&(v.row, v.col)));
            let obj = match self.tabs.get(v.tab) {
                Some(Tab::Data(d)) => Some(d.obj.clone()),
                _ => None,
            };
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let has_value = v.blob.is_some() || !v.text.is_empty();
                let save = ui.add_enabled(has_value && !pending_cell, egui::Button::new(tr("Save to file…")));
                let load = ui
                    .add_enabled(v.writable && !pending_cell, egui::Button::new(tr("Load from file…")))
                    .on_disabled_hover_text(if pending_cell {
                        tr("Apply or discard the change of this cell first")
                    } else {
                        tr("This cell cannot be written")
                    });
                if let Some(obj) = obj {
                    let pick = if save.clicked() {
                        Some(false)
                    } else if load.clicked() {
                        Some(true)
                    } else {
                        None
                    };
                    if let Some(is_load) = pick {
                        let f = BlobForm::new(obj, key, &v.column, &v.ty, is_load);
                        self.dialog = Some(Dialog::Blob(Box::new(f)));
                        out = Outcome::Close;
                    }
                }
            });
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_text = v.editable && v.blob.is_none() && v.req.is_none();
                if can_text && widgets::primary(ui, t, tr("Apply")).clicked() {
                    let value = Some(v.text.clone());
                    self.set_cell(v.tab, v.row, v.col, value);
                    out = Outcome::Close;
                }
                // NULL works for binary data too (that needs no content).
                let null_ok = v.nullable && v.req.is_none() && (v.editable || v.blob.is_some());
                if null_ok && widgets::secondary(ui, t, tr("Set to NULL")).clicked() {
                    self.set_cell(v.tab, v.row, v.col, None);
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Close")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    /// Changes not applied or saved would be lost: discard them, look at them, or cancel.
    fn unsaved_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &Dialog) -> Outcome {
        let Dialog::Unsaved { tabs, then } = d else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::Warning, t.warning, tr("Unsaved changes"));
        let names: Vec<String> = tabs
            .iter()
            .filter_map(|i| self.tabs.get(*i))
            .map(|tab| {
                let n = match tab {
                    Tab::Data(d) => trf("{n} changes", &[("n", &d.pending().to_string())]),
                    _ => tr("design changed").to_string(),
                };
                format!("{} ({n})", tab.title())
            })
            .collect();
        ui.label(trf(
            "These tabs have changes that are not applied yet: {tabs}. They are lost if you go on.",
            &[("tabs", &names.join(", "))],
        ));
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::danger(ui, t, tr("Discard changes")).clicked() {
                    let (tabs, then) = (tabs.clone(), *then);
                    self.discard_and(&tabs, then);
                    out = Outcome::Close;
                }
                // One tab: show its preview (apply or save from there, then go on again).
                if let [one] = tabs.as_slice()
                    && widgets::secondary(ui, t, tr("Review and save…")).clicked()
                {
                    self.active = *one;
                    let cmd = match self.tabs.get(*one) {
                        Some(Tab::Design(_)) => "design.save",
                        _ => "data.apply",
                    };
                    out = Outcome::Close;
                    self.run(cmd);
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    fn structure_dialog(&mut self, ui: &mut Ui, t: &Tokens, d: &mut Dialog) -> Outcome {
        let Dialog::Structure { op, typed, checked } = d else {
            return Outcome::Close;
        };
        let Some(conn) = self.conn(op.conn()).cloned() else {
            return Outcome::Close;
        };
        let dialect = self.dialect(op.conn());
        ui.set_width(W_MEDIUM);
        let (icon, color, title, text, button) = match &*op {
            StructOp::DropTable(o) => (
                Icon::Warning,
                t.danger,
                trf("Drop table {table}?", &[("table", &o.table)]),
                trf(
                    "The table and all its rows are deleted on {conn}. This cannot be undone.",
                    &[("conn", &conn.name)],
                ),
                tr("Drop table"),
            ),
            StructOp::Truncate(o) => (
                Icon::Warning,
                t.danger,
                trf("Empty table {table}?", &[("table", &o.table)]),
                trf(
                    "All rows are deleted on {conn}; the table and its structure stay. This cannot be undone.",
                    &[("conn", &conn.name)],
                ),
                tr("Empty table"),
            ),
            StructOp::Rename { obj, .. } => (
                Icon::Design,
                t.accent,
                trf("Rename table {table}", &[("table", &obj.table)]),
                tr("Queries, views and code that use the old name do not follow the rename.").to_string(),
                tr("Rename"),
            ),
            StructOp::NewDb { .. } => (
                Icon::Database,
                t.accent,
                tr("New database").to_string(),
                trf("A new, empty database on {conn}.", &[("conn", &conn.name)]),
                tr("Create"),
            ),
            StructOp::DropDb { name, .. } => (
                Icon::Warning,
                t.danger,
                trf("Drop database {db}?", &[("db", name)]),
                trf(
                    "The database with all its tables and data is deleted on {conn}. This cannot be undone.",
                    &[("conn", &conn.name)],
                ),
                tr("Drop database"),
            ),
        };
        header(ui, t, icon, color, &title);
        ui.label(text);
        ui.add_space(8.0);
        // Inputs.
        let mono = egui::FontId::monospace(13.0);
        match op {
            StructOp::Rename { name, .. } => {
                let l = ui.label(tr("New name")).id;
                ui.add(
                    TextEdit::singleline(name)
                        .font(mono.clone())
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(l);
                ui.add_space(6.0);
            }
            StructOp::NewDb {
                name,
                charset,
                collation,
                ..
            } => {
                egui::Grid::new("new-db")
                    .num_columns(2)
                    .spacing(vec2(12.0, 8.0))
                    .show(ui, |ui| {
                        let l = ui.label(tr("Name")).id;
                        ui.add_sized([300.0, 24.0], TextEdit::singleline(name).font(mono.clone()))
                            .labelled_by(l);
                        ui.end_row();
                        if dialect == Dialect::MySql {
                            let l = ui.label(tr("Character set")).id;
                            ui.add_sized([300.0, 24.0], TextEdit::singleline(charset).font(mono.clone()))
                                .labelled_by(l);
                            ui.end_row();
                        }
                        let l = ui.label(tr("Collation")).id;
                        ui.add_sized([300.0, 24.0], TextEdit::singleline(collation).font(mono.clone()))
                            .labelled_by(l)
                            .on_hover_text(tr("Empty = the server's default"));
                        ui.end_row();
                    });
                ui.add_space(6.0);
            }
            _ => {}
        }
        // The statement the engine will run.
        let (cmd, p) = op.command(true);
        let sql: Vec<String> = match self.s.execute(cmd, &p) {
            Ok(r) => r
                .get("statements")
                .and_then(Json::as_array)
                .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            Err(e) => {
                ui.label(RichText::new(e.0).color(t.danger));
                Vec::new()
            }
        };
        if !sql.is_empty() {
            sql_box(ui, t, &sql, dialect);
        }
        let named = match &*op {
            StructOp::Rename { obj, name } => !name.trim().is_empty() && name.trim() != obj.table,
            StructOp::NewDb { name, .. } => !name.trim().is_empty(),
            _ => true,
        };
        let mut ok = named && !sql.is_empty();
        if conn.production && op.destructive() {
            ui.add_space(10.0);
            let target = op.target().to_string();
            let mut label = None;
            ui.horizontal(|ui| {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                label = Some(ui.label(trf("Type {table} to confirm:", &[("table", &target)])).id);
            });
            let te = ui.add(
                TextEdit::singleline(typed)
                    .desired_width(f32::INFINITY)
                    .hint_text(target.as_str()),
            );
            if let Some(l) = label {
                te.labelled_by(l);
            }
            ok &= *typed == target;
        } else if conn.production {
            // Renaming a live table breaks whatever uses it: checked by hand, like the designer.
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                ui.checkbox(checked, tr("I have checked the statements"));
            });
            ok &= *checked;
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut go = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clicked = if op.destructive() {
                    ui.add_enabled_ui(ok, |ui| widgets::danger(ui, t, button))
                        .inner
                        .clicked()
                } else {
                    ui.add_enabled_ui(ok, |ui| widgets::primary(ui, t, button))
                        .inner
                        .clicked()
                };
                go |= clicked;
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        // Enter only for changes that delete nothing, and never on production connections.
        if ok && !op.destructive() && !conn.production && ui.input(|i| i.key_pressed(Key::Enter)) {
            go = true;
        }
        if go {
            let (cmd, mut p) = op.command(false);
            p["confirmed"] = json!(true);
            if let Some(req) = self.exec(cmd, p).and_then(|r| r.get("request").and_then(Json::as_u64)) {
                self.follow.insert(req, Follow::Structure(op.clone()));
            }
            out = Outcome::Close;
        }
        out
    }

    fn export_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut ExportForm) -> Outcome {
        ui.set_width(W_MEDIUM);
        let title = match &f.table {
            Some(obj) => trf("Export {table}", &[("table", &obj.qualified())]),
            None => tr("Export query result").to_string(),
        };
        header(ui, t, Icon::Download, t.accent, &title);
        if f.table.is_none() {
            let shown: String = f.sql.chars().take(300).collect();
            let more = if shown.len() < f.sql.len() { " …" } else { "" };
            ui.add(egui::Label::new(RichText::new(format!("{shown}{more}")).monospace().size(12.0)).wrap());
            ui.add_space(6.0);
        } else if !f.filter.trim().is_empty() {
            ui.label(widgets::muted(t, trf("Only rows where {filter}", &[("filter", f.filter.trim())])).size(12.0));
            ui.add_space(6.0);
        }
        egui::Grid::new("export")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                form_row(ui, tr("Format"), |ui, _| {
                    let mut fmt = f.format;
                    if widgets::segmented(
                        ui,
                        t,
                        &mut fmt,
                        &[
                            (ExportFormat::Csv, "CSV"),
                            (ExportFormat::Json, "JSON"),
                            (ExportFormat::Sql, "SQL INSERT"),
                        ],
                    ) {
                        if let Some((stem, _)) = f.path.rsplit_once('.') {
                            f.path = format!("{stem}.{}", fmt.ext());
                        }
                        f.format = fmt;
                        f.overwrite = false;
                    }
                });
                form_row(ui, tr("File"), |ui, l| {
                    if ui
                        .add(TextEdit::singleline(&mut f.path).desired_width(360.0))
                        .labelled_by(l)
                        .changed()
                    {
                        f.overwrite = false;
                        f.error = None;
                    }
                });
                if f.format == ExportFormat::Csv {
                    form_row(ui, tr("Separator"), |ui, _| {
                        widgets::segmented(
                            ui,
                            t,
                            &mut f.delimiter,
                            &[(',', ","), (';', ";"), ('\t', tr("Tab")), ('|', "|")],
                        );
                    });
                    form_row(ui, "", |ui, _| {
                        ui.vertical(|ui| {
                            ui.checkbox(&mut f.header, tr("Column names in the first row"));
                            ui.checkbox(&mut f.bom, tr("Byte order mark (for Excel)"));
                            ui.checkbox(&mut f.guard, tr("Defuse spreadsheet formulas (adds ' in front)"));
                        });
                    });
                }
            });
        ui.add_space(6.0);
        let note = if f.table.is_none() {
            tr(
                "The statement runs again on a connection of its own and all rows are written. The export runs as a job.",
            )
        } else {
            tr("Rows are streamed, so large tables do not fill the memory. The export runs as a job.")
        };
        ui.add(egui::Label::new(widgets::muted(t, note).size(12.0)).wrap());
        if f.overwrite {
            ui.add_space(6.0);
            ui.label(
                RichText::new(trf(
                    "{path} exists already and will be replaced.",
                    &[("path", f.path.trim())],
                ))
                .color(t.warning),
            );
        }
        if let Some(e) = &f.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(t.danger));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if f.overwrite { tr("Replace") } else { tr("Export") };
                if widgets::primary(ui, t, label).clicked() {
                    start = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if start {
            match self.s.execute("export.run", &f.params()) {
                Ok(r) if r.get("exists").and_then(Json::as_bool) == Some(true) => f.overwrite = true,
                Ok(_) => {
                    self.show_bottom(crate::app::BottomTab::Jobs);
                    out = Outcome::Close;
                }
                Err(e) => f.error = Some(e.0),
            }
        }
        out
    }

    /// SQL dump of a database or one table, as a job. Reads only: no production check.
    fn dump_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut DumpForm) -> Outcome {
        let Some(c) = self.conn(f.conn).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(
            ui,
            t,
            Icon::Database,
            t.accent,
            &trf("SQL dump of {db}", &[("db", &f.db)]),
        );
        ui.label(RichText::new(&c.name).strong());
        ui.add_space(8.0);
        egui::Grid::new("dump")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                if let Some((_, table)) = f.table.clone() {
                    form_row(ui, tr("Scope"), |ui, _| {
                        let mut only = f.only_table;
                        let one = trf("Only {table}", &[("table", &table)]);
                        if widgets::segmented(ui, t, &mut only, &[(false, tr("Whole database")), (true, one.as_str())])
                        {
                            f.set_only_table(only);
                        }
                    });
                }
                form_row(ui, tr("Content"), |ui, _| {
                    widgets::segmented(
                        ui,
                        t,
                        &mut f.content,
                        &[
                            (DumpContent::Both, tr("Structure and data")),
                            (DumpContent::Structure, tr("Structure")),
                            (DumpContent::Data, tr("Data")),
                        ],
                    );
                });
                form_row(ui, tr("File"), |ui, l| {
                    if ui
                        .add(TextEdit::singleline(&mut f.path).desired_width(360.0))
                        .labelled_by(l)
                        .changed()
                    {
                        f.overwrite = false;
                        f.error = None;
                    }
                });
                if f.content != DumpContent::Data {
                    form_row(ui, "", |ui, _| {
                        ui.checkbox(
                            &mut f.drop,
                            tr("DROP … IF EXISTS before each CREATE (replaces existing objects)"),
                        );
                    });
                }
            });
        ui.add_space(6.0);
        let what = if f.only_table {
            tr("Only the table: views, routines and triggers are left out.")
        } else {
            tr("Tables, views, routines and triggers; triggers and (SQL Server) foreign keys come after the data.")
        };
        ui.add(egui::Label::new(widgets::muted(t, what).size(12.0)).wrap());
        ui.add(
            egui::Label::new(
                widgets::muted(
                    t,
                    tr("Not included: users, rights, CREATE DATABASE. Rows are read in one snapshot where the server allows it. The dump runs as a job."),
                )
                .size(12.0),
            )
            .wrap(),
        );
        if f.overwrite {
            ui.add_space(6.0);
            ui.label(
                RichText::new(trf(
                    "{path} exists already and will be replaced.",
                    &[("path", f.path.trim())],
                ))
                .color(t.warning),
            );
        }
        if let Some(e) = &f.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(t.danger));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if f.overwrite { tr("Replace") } else { tr("Dump") };
                if widgets::primary(ui, t, label).clicked() {
                    start = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if start {
            match self.s.execute("dump.run", &f.params()) {
                Ok(r) if r.get("exists").and_then(Json::as_bool) == Some(true) => f.overwrite = true,
                Ok(_) => {
                    self.show_bottom(crate::app::BottomTab::Jobs);
                    out = Outcome::Close;
                }
                Err(e) => f.error = Some(e.0),
            }
        }
        out
    }

    /// One cell to a file, or a file into one cell (one UPDATE, shown before it runs).
    fn blob_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut BlobForm) -> Outcome {
        let Some(c) = self.conn(f.obj.conn).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        let (icon, title) = if f.load {
            (Icon::Upload, trf("Load a file into {column}", &[("column", &f.column)]))
        } else {
            (Icon::Download, trf("Save {column} to a file", &[("column", &f.column)]))
        };
        header(ui, t, icon, t.accent, &title);
        ui.horizontal_wrapped(|ui| {
            if c.production && f.load {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            }
            let key: Vec<String> = f
                .key
                .as_object()
                .map(|m| m.iter().map(|(k, v)| format!("{k} = {v}")).collect())
                .unwrap_or_default();
            ui.label(RichText::new(format!("{} · {}", f.obj.qualified(), key.join(", "))).strong());
        });
        ui.label(widgets::muted(t, RichText::new(&f.ty).monospace().text()).size(12.0));
        ui.add_space(8.0);
        egui::Grid::new("blob")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                form_row(ui, tr("File"), |ui, l| {
                    if ui
                        .add(TextEdit::singleline(&mut f.path).desired_width(360.0))
                        .labelled_by(l)
                        .changed()
                    {
                        f.overwrite = false;
                        f.statement = None;
                        f.checked = false;
                        f.error = None;
                    }
                });
            });
        ui.add_space(6.0);
        let note = if f.load {
            tr(
                "At most 64 MB; text columns take UTF-8 files. The row is changed at once with one UPDATE (not a pending change).",
            )
        } else {
            tr("The full value is read from the server and written to the file (binary as it is, text as UTF-8).")
        };
        ui.add(egui::Label::new(widgets::muted(t, note).size(12.0)).wrap());
        if let Some(st) = &f.statement {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(t.surface_alt)
                .corner_radius(6)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| sql_view(ui, t, st, self.dialect(f.obj.conn)));
            if c.production {
                ui.add_space(6.0);
                ui.checkbox(
                    &mut f.checked,
                    tr("I have checked the statement: it runs on a production connection"),
                );
            }
        }
        if f.overwrite {
            ui.add_space(6.0);
            ui.label(
                RichText::new(trf(
                    "{path} exists already and will be replaced.",
                    &[("path", f.path.trim())],
                ))
                .color(t.warning),
            );
        }
        if let Some(e) = &f.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(t.danger));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match (f.load, f.statement.is_some(), f.overwrite) {
                    (true, false, _) => tr("Check"),
                    (true, true, _) => tr("Load"),
                    (false, _, true) => tr("Replace"),
                    (false, _, false) => tr("Save"),
                };
                let ready = !(f.load && f.statement.is_some() && c.production && !f.checked);
                let clicked = if f.load && f.statement.is_some() && c.production {
                    ui.add_enabled_ui(ready, |ui| widgets::danger(ui, t, label))
                        .inner
                        .clicked()
                } else {
                    widgets::primary(ui, t, label).clicked()
                };
                if clicked {
                    start = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if start {
            if f.load && f.statement.is_none() {
                let mut p = f.params();
                p["preview"] = json!(true);
                match self.s.execute("blob.load", &p) {
                    Ok(r) => {
                        f.statement = r.get("statement").and_then(Json::as_str).map(str::to_string);
                        f.error = None;
                    }
                    Err(e) => f.error = Some(e.0),
                }
            } else {
                let id = if f.load { "blob.load" } else { "blob.save" };
                match self.s.execute(id, &f.params()) {
                    Ok(r) if r.get("exists").and_then(Json::as_bool) == Some(true) => f.overwrite = true,
                    Ok(r) => {
                        if f.load
                            && let Some(job) = r.get("job").and_then(Json::as_u64)
                        {
                            self.blob_loads.insert(job, f.obj.clone());
                        }
                        self.show_bottom(crate::app::BottomTab::Jobs);
                        out = Outcome::Close;
                    }
                    Err(e) => f.error = Some(e.0),
                }
            }
        }
        out
    }

    /// Run an SQL file as a job. Production: one confirmation for the whole file (its
    /// statements are not known before it runs); the button is red then and Enter does nothing.
    fn run_file_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut RunFileForm) -> Outcome {
        let Some(c) = self.conn(f.conn).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_MEDIUM);
        header(ui, t, Icon::PlayAll, t.accent, tr("Import SQL file"));
        ui.horizontal_wrapped(|ui| {
            if c.production {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            }
            ui.label(RichText::new(&c.name).strong());
        });
        ui.add_space(8.0);
        egui::Grid::new("runfile")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                form_row(ui, tr("File"), |ui, l| {
                    if ui
                        .add(
                            TextEdit::singleline(&mut f.path)
                                .hint_text("~/Downloads/script.sql")
                                .desired_width(360.0),
                        )
                        .labelled_by(l)
                        .changed()
                    {
                        f.error = None;
                    }
                });
                form_row(ui, tr("Database"), |ui, l| {
                    ui.add(TextEdit::singleline(&mut f.db).desired_width(200.0))
                        .labelled_by(l);
                    ui.label(widgets::muted(t, tr("to start in; USE in the file switches")).size(12.0));
                });
                form_row(ui, tr("On error"), |ui, _| {
                    widgets::segmented(
                        ui,
                        t,
                        &mut f.continue_on_error,
                        &[(false, tr("Stop the job")), (true, tr("Go on and log"))],
                    );
                });
            });
        ui.add_space(6.0);
        let note = if f.continue_on_error {
            tr(
                "Statements run one by one and are committed at once (unless the file has its own transaction). Failed statements are written to <file>.errors.log next to the file.",
            )
        } else {
            tr(
                "Statements run one by one and are committed at once (unless the file has its own transaction). At the first error the job stops; what ran before stays.",
            )
        };
        ui.add(egui::Label::new(widgets::muted(t, note).size(12.0)).wrap());
        ui.add(
            egui::Label::new(
                widgets::muted(t, tr("UTF-8, or UTF-16 with byte order mark. The file runs as a job.")).size(12.0),
            )
            .wrap(),
        );
        if c.production {
            ui.add_space(8.0);
            ui.checkbox(
                &mut f.checked,
                tr("I have checked the file: it runs on a production connection"),
            );
        }
        if let Some(e) = &f.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(t.danger));
        }
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clicked = if c.production {
                    ui.add_enabled_ui(f.checked, |ui| widgets::danger(ui, t, tr("Run on production")))
                        .inner
                        .clicked()
                } else {
                    widgets::primary(ui, t, tr("Run")).clicked()
                };
                if clicked {
                    start = true;
                }
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        if start {
            match self.s.execute("sqlfile.run", &f.params()) {
                Ok(_) => {
                    self.show_bottom(crate::app::BottomTab::Jobs);
                    out = Outcome::Close;
                }
                Err(e) => f.error = Some(e.0),
            }
        }
        out
    }
}

impl App {
    /// Read the file's start again (`import.preview`). A mapping the user chose stays, also
    /// when the engine refuses it (the error says why).
    fn import_refresh(&mut self, f: &mut ImportForm) {
        match self.s.execute("import.preview", &f.params()) {
            Ok(r) => {
                let mut pv = ImportPreview::from_json(&r);
                if f.mapped
                    && pv.error.is_some()
                    && let Some(old) = &f.preview
                {
                    pv.columns = old.columns.clone();
                }
                f.preview = Some(pv);
                f.error = None;
            }
            Err(e) => {
                f.preview = None;
                f.error = Some(e.0);
            }
        }
    }

    /// Import a CSV file into an existing table: file and format, then a preview of the
    /// mapping and the first rows, then the job. Production: one confirmation, red button.
    fn import_dialog(&mut self, ui: &mut Ui, t: &Tokens, f: &mut ImportForm) -> Outcome {
        let Some(c) = self.conn(f.table.conn).cloned() else {
            return Outcome::Close;
        };
        ui.set_width(W_WIDE);
        let name = if f.table.schema.is_empty() {
            f.table.table.clone()
        } else {
            format!("{}.{}", f.table.schema, f.table.table)
        };
        header(
            ui,
            t,
            Icon::Upload,
            t.accent,
            &trf("Import CSV into {table}", &[("table", &name)]),
        );
        ui.horizontal_wrapped(|ui| {
            if c.production {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            }
            ui.label(RichText::new(format!("{} · {}", c.name, f.table.db)).strong());
        });
        ui.add_space(8.0);
        let mut reload = false;
        egui::Grid::new("import")
            .num_columns(2)
            .spacing(vec2(14.0, 10.0))
            .show(ui, |ui| {
                form_row(ui, tr("File"), |ui, l| {
                    let r = ui
                        .add(
                            TextEdit::singleline(&mut f.path)
                                .hint_text("~/Downloads/data.csv")
                                .desired_width(400.0),
                        )
                        .labelled_by(l);
                    if r.changed() {
                        f.preview = None;
                        f.mapped = false;
                        f.error = None;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        reload = true;
                    }
                    if widgets::secondary(ui, t, tr("Preview")).clicked() {
                        reload = true;
                    }
                });
                form_row(ui, tr("Separator"), |ui, _| {
                    if widgets::segmented(
                        ui,
                        t,
                        &mut f.delimiter,
                        &[
                            (None, tr("Auto")),
                            (Some(','), ","),
                            (Some(';'), ";"),
                            (Some('\t'), tr("Tab")),
                            (Some('|'), "|"),
                        ],
                    ) {
                        f.mapped = false;
                        reload |= f.preview.is_some();
                    }
                });
                form_row(ui, "", |ui, _| {
                    ui.vertical(|ui| {
                        if ui
                            .checkbox(&mut f.header, tr("Column names in the first row"))
                            .changed()
                        {
                            f.mapped = false;
                            reload |= f.preview.is_some();
                        }
                        ui.checkbox(
                            &mut f.empty_is_null,
                            tr("Empty fields are NULL (\"\" stays empty text)"),
                        );
                    });
                });
                form_row(ui, tr("Transaction"), |ui, _| {
                    widgets::segmented(
                        ui,
                        t,
                        &mut f.blocks,
                        &[(false, tr("One for the whole file")), (true, tr("Blocks of 1000 rows"))],
                    );
                });
            });
        ui.add_space(6.0);
        let note = if f.blocks {
            tr(
                "Every 1000 rows are committed. A block with an error is rolled back and its lines are written to <file>.errors.log; the import goes on.",
            )
        } else {
            tr("Any error rolls back the whole import: either all rows arrive or none.")
        };
        ui.add(egui::Label::new(widgets::muted(t, note).size(12.0)).wrap());
        ui.add(
            egui::Label::new(
                widgets::muted(
                    t,
                    tr("UTF-8, or UTF-16 with byte order mark. Values are sent as parameters. The import runs as a job."),
                )
                .size(12.0),
            )
            .wrap(),
        );
        if reload {
            self.import_refresh(f);
        }
        let mut remap = false;
        if let Some(pv) = &mut f.preview {
            ui.add_space(10.0);
            ui.label(RichText::new(tr("Columns")).strong());
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("import-map")
                .max_height(110.0)
                .show(ui, |ui| {
                    egui::Grid::new("import-map-grid")
                        .num_columns(3)
                        .spacing(vec2(12.0, 6.0))
                        .show(ui, |ui| {
                            for (i, src) in pv.source.iter().enumerate() {
                                let l = ui.label(RichText::new(src).monospace()).id;
                                icons::show(ui, Icon::ChevronRight, 14.0, t.text_muted);
                                let Some(cur) = pv.columns.get_mut(i) else {
                                    ui.end_row();
                                    continue;
                                };
                                let shown = cur.clone().unwrap_or_else(|| tr("not imported").to_string());
                                let mut pick = cur.clone();
                                egui::ComboBox::from_id_salt(("import-col", i))
                                    .selected_text(RichText::new(shown).monospace())
                                    .width(200.0)
                                    .height(300.0)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut pick, None, tr("not imported"));
                                        for col in &pv.table_columns {
                                            ui.selectable_value(&mut pick, Some(col.clone()), col);
                                        }
                                    })
                                    .response
                                    .labelled_by(l);
                                if pick != *cur {
                                    *cur = pick;
                                    remap = true;
                                }
                                ui.end_row();
                            }
                        });
                });
            if let Some(e) = &pv.error {
                ui.add_space(4.0);
                ui.label(RichText::new(e).color(t.danger));
            }
            if let Some(col) = &pv.identity {
                ui.add_space(6.0);
                ui.checkbox(
                    &mut f.identity_insert,
                    trf(
                        "Write the file's values into the identity column {name} (IDENTITY_INSERT)",
                        &[("name", col)],
                    ),
                );
                if !f.identity_insert {
                    ui.label(
                        widgets::muted(
                            t,
                            tr("Or set this column to \"not imported\": the server numbers the rows."),
                        )
                        .size(12.0),
                    );
                }
            }
            ui.add_space(10.0);
            let n = pv.rows.len().to_string();
            let what = if pv.more {
                trf("First {n} rows", &[("n", &n)])
            } else {
                trf("All {n} rows", &[("n", &n)])
            };
            ui.label(RichText::new(what).strong());
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(t.surface_alt)
                .corner_radius(t.r_small())
                .inner_margin(6.0)
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("import-rows")
                        .max_height(120.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            egui::Grid::new("import-rows-grid")
                                .num_columns(pv.source.len())
                                .spacing(vec2(14.0, 3.0))
                                .striped(true)
                                .show(ui, |ui| {
                                    for (i, src) in pv.source.iter().enumerate() {
                                        let used = pv.columns.get(i).is_some_and(Option::is_some);
                                        let text = RichText::new(src).monospace().strong().size(12.0);
                                        ui.label(if used { text } else { text.color(t.text_muted) });
                                    }
                                    ui.end_row();
                                    for row in &pv.rows {
                                        for (i, cell) in row.iter().enumerate() {
                                            let mut s: String = cell
                                                .chars()
                                                .take(40)
                                                .map(|ch| if ch.is_control() { ' ' } else { ch })
                                                .collect();
                                            if cell.chars().count() > 40 {
                                                s.push('…');
                                            }
                                            let used = pv.columns.get(i).is_some_and(Option::is_some);
                                            let text = RichText::new(s).monospace().size(12.0);
                                            ui.label(if used { text } else { text.color(t.text_muted) });
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                });
        }
        if remap {
            f.mapped = true;
            self.import_refresh(f);
        }
        if c.production {
            ui.add_space(8.0);
            ui.checkbox(
                &mut f.checked,
                tr("I have checked file and columns: the rows go into a production database"),
            );
        }
        if let Some(e) = &f.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e).color(t.danger));
        }
        let ready = f
            .preview
            .as_ref()
            .is_some_and(|pv| pv.error.is_none() && (pv.identity.is_none() || f.identity_insert))
            && (!c.production || f.checked);
        ui.add_space(14.0);
        let mut out = Outcome::Keep;
        let mut start = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clicked = if c.production {
                    ui.add_enabled_ui(ready, |ui| widgets::danger(ui, t, tr("Import into production")))
                        .inner
                        .clicked()
                } else {
                    ui.add_enabled_ui(ready, |ui| widgets::primary(ui, t, tr("Import")))
                        .inner
                        .clicked()
                };
                start |= clicked;
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    out = Outcome::Close;
                }
                if f.preview.is_none() {
                    ui.label(widgets::muted(t, tr("Preview the file first")).size(12.0));
                }
            });
        });
        if start {
            match self.s.execute("import.run", &f.params()) {
                Ok(r) if r.get("identity").is_some_and(|v| !v.is_null()) => {
                    // The mapping changed since the preview; show the question.
                    self.import_refresh(f);
                }
                Ok(_) => {
                    self.show_bottom(crate::app::BottomTab::Jobs);
                    out = Outcome::Close;
                }
                Err(e) => f.error = Some(e.0),
            }
        }
        out
    }
}

fn about(ui: &mut Ui, t: &Tokens) -> Outcome {
    ui.set_width(W_MEDIUM);
    header(ui, t, Icon::Database, t.accent, "DBCraft");
    ui.label(trf("Version {v}", &[("v", env!("CARGO_PKG_VERSION"))]));
    ui.add_space(6.0);
    ui.label(tr(
        "Native database client for MySQL, MariaDB and SQL Server, written in Rust. Scriptable from the command line; AI agents can read via MCP.",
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
