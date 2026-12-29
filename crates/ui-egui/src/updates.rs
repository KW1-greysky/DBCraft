//! New releases: the consent question, what was found, and the restart into a new version.
//! Answering and installing happen only here, never through a command.

use dbcraft_engine::{InstallStatus, Session, UpdateStatus};
use dbcraft_i18n::{tr, trf};
use egui::{Align, Layout, Margin, RichText, Ui};
use serde_json::json;

use crate::app::{App, Dialog, Tab};
use crate::dialogs::{Outcome, header};
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets;

const W: f32 = 460.0;

/// Buttons at the right; the first one added is the rightmost.
fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), add);
    });
}

pub(crate) fn update_failed(ui: &mut Ui, t: &Tokens) -> Outcome {
    ui.set_width(W);
    header(ui, t, Icon::Warning, t.warning, tr("Update failed"));
    ui.label(tr("The update did not work. The previous version was started again."));
    ui.hyperlink_to(tr("Open download page"), dbcraft_engine::DOWNLOAD_PAGE);
    let mut out = Outcome::Keep;
    footer(ui, |ui| {
        if widgets::secondary(ui, t, tr("Close")).clicked() {
            out = Outcome::Close;
        }
    });
    out
}

impl App {
    /// Help > Check for updates. Looks at once only if the question was answered.
    pub(crate) fn show_updates(&mut self) {
        if matches!(self.s.update.status, UpdateStatus::Available { .. }) {
            self.dialog = Some(Dialog::Update);
            return;
        }
        self.dialog = Some(Dialog::Updates);
        if self.s.store.is_some() && self.s.update.prefs.consent.is_some() {
            self.exec("update.check", json!({}));
        }
    }

    /// Restart into the downloaded version. Goes through the normal quit, so unsaved changes
    /// and open transactions ask first; cancelling there cancels the restart too.
    pub(crate) fn restart_for_update(&mut self) {
        if self.s.update.install == InstallStatus::Ready {
            self.restart_pending = true;
            self.dialog = None;
            self.quit();
        }
    }

    pub(crate) fn update_consent_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        ui.set_width(W);
        header(ui, t, Icon::Refresh, t.accent, tr("Look for updates automatically?"));
        ui.label(tr(
            "DBCraft can ask GitHub once a day whether there is a new version. GitHub then sees your IP address; nothing else about you is sent.",
        ));
        ui.label(widgets::muted(t, tr("You can change this in the settings.")));
        let mut out = Outcome::Keep;
        // No default on Enter: this needs a deliberate answer.
        footer(ui, |ui| {
            if widgets::secondary(ui, t, tr("Yes, check automatically")).clicked() {
                self.s.update_consent(true);
                out = Outcome::Close;
            }
            if widgets::secondary(ui, t, tr("No")).clicked() {
                self.s.update_consent(false);
                out = Outcome::Close;
            }
        });
        out
    }

    pub(crate) fn update_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        let UpdateStatus::Available { version, date, notes } = self.s.update.status.clone() else {
            return Outcome::Close;
        };
        ui.set_width(W + 100.0);
        header(ui, t, Icon::Refresh, t.accent, tr("Update available"));
        ui.label(trf("DBCraft {version} is available", &[("version", &version)]));
        let current = trf("You have version {current}.", &[("current", Session::VERSION)]);
        ui.label(widgets::muted(t, format!("{current}  ·  {date}")));
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(t.surface_alt)
            .corner_radius(t.r_small())
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Plain text: release notes are never interpreted.
                    ui.label(notes);
                });
            });
        ui.add_space(6.0);
        let install = self.s.update.install.clone();
        let can_install = self.s.update_can_install();
        match &install {
            InstallStatus::Downloading { done, total } => {
                let part = if *total == 0 { 0.0 } else { *done as f32 / *total as f32 };
                ui.label(tr("Downloading …"));
                ui.add(egui::ProgressBar::new(part).show_percentage());
            }
            InstallStatus::Failed { message } => {
                ui.label(RichText::new(message).color(t.danger));
                ui.hyperlink_to(tr("Open download page"), dbcraft_engine::DOWNLOAD_PAGE);
            }
            InstallStatus::Ready => self.update_warnings(ui, t),
            InstallStatus::None if can_install => self.update_warnings(ui, t),
            InstallStatus::None => {}
        }
        let mut out = Outcome::Keep;
        footer(ui, |ui| match install {
            InstallStatus::Downloading { .. } => {
                if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                    self.s.update_cancel();
                }
            }
            InstallStatus::Ready => {
                if widgets::primary(ui, t, tr("Restart now")).clicked() {
                    self.restart_for_update();
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Later")).clicked() {
                    self.s.update_discard();
                    out = Outcome::Close;
                }
            }
            InstallStatus::None | InstallStatus::Failed { .. } => {
                if can_install {
                    if widgets::primary(ui, t, tr("Install and restart")).clicked() {
                        self.s.update_install();
                    }
                } else if widgets::primary(ui, t, tr("Open download page")).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(dbcraft_engine::DOWNLOAD_PAGE));
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Later")).clicked() {
                    out = Outcome::Close;
                }
                if widgets::secondary(ui, t, tr("Skip this version")).clicked() {
                    self.exec("update.skip", json!({}));
                    out = Outcome::Close;
                }
            }
        });
        out
    }

    /// What the user should know before the restart.
    fn update_warnings(&self, ui: &mut Ui, t: &Tokens) {
        let (open_tx, jobs) = self.s.update_at_risk();
        let unsaved = self.tabs.iter().filter(|tab| Tab::dirty(tab)).count();
        let mut warn = |text: String| {
            ui.label(RichText::new(text).color(t.warning));
        };
        if open_tx > 0 {
            warn(tr("A transaction is still open: you will be asked before the restart.").into());
        }
        if unsaved > 0 {
            warn(tr("Some tabs have unsaved changes: you will be asked before the restart.").into());
        }
        if jobs > 0 {
            warn(trf(
                "{count} jobs are not finished. The restart cancels them.",
                &[("count", &jobs.to_string())],
            ));
        }
        if self.s.update_server_work() {
            warn(tr("Something is still being done on a server.").into());
        }
        ui.label(
            widgets::muted(
                t,
                tr("Close other DBCraft windows first. macOS may ask again for access to saved passwords."),
            )
            .size(12.0),
        );
    }

    pub(crate) fn updates_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        ui.set_width(W);
        header(ui, t, Icon::Refresh, t.accent, tr("Updates"));
        ui.label(trf("You have version {current}.", &[("current", Session::VERSION)]));
        ui.add_space(6.0);
        self.update_settings(ui, t);
        let mut out = Outcome::Keep;
        footer(ui, |ui| {
            if widgets::primary(ui, t, tr("Close")).clicked() {
                out = Outcome::Close;
            }
        });
        // "Show" below switches to the found release.
        if matches!(self.dialog, Some(Dialog::Update)) {
            out = Outcome::Close;
        }
        out
    }

    /// The update rows of the settings, also shown by [`Self::updates_dialog`].
    pub(crate) fn update_settings(&mut self, ui: &mut Ui, t: &Tokens) {
        let demo = self.s.store.is_none();
        let mut automatic = self.s.update.prefs.consent == Some(true);
        if ui.checkbox(&mut automatic, tr("Check automatically")).changed() {
            self.s.update_consent(automatic);
        }
        ui.horizontal_wrapped(|ui| {
            let check = ui.add_enabled_ui(!demo, |ui| widgets::secondary(ui, t, tr("Check now")));
            if check.inner.clicked() {
                // Pressing the button is an answer too: without automatic checks.
                if self.s.update.prefs.consent.is_none() {
                    self.s.update_consent(false);
                }
                self.exec("update.check", json!({}));
            }
            let status = match &self.s.update.status {
                UpdateStatus::Idle => String::new(),
                UpdateStatus::Checking => tr("Checking …").into(),
                UpdateStatus::UpToDate => tr("DBCraft is up to date").into(),
                UpdateStatus::Available { version, .. } => {
                    trf("DBCraft {version} is available", &[("version", version)])
                }
                UpdateStatus::Failed { message } => message.clone(),
            };
            ui.label(widgets::muted(t, status).size(12.0));
            if matches!(self.s.update.status, UpdateStatus::Available { .. })
                && widgets::secondary(ui, t, tr("Show")).clicked()
            {
                self.dialog = Some(Dialog::Update);
            }
        });
        if matches!(self.s.update.status, UpdateStatus::Failed { .. }) {
            ui.hyperlink_to(tr("Open download page"), dbcraft_engine::DOWNLOAD_PAGE);
        }
    }
}
