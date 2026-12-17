//! Table designer: columns are edited in place, the ALTER statements (from `dbcraft-sql`) are
//! shown live and run only after a preview. The DDL comes from the server.

use dbcraft_i18n::{tr, trf};
use egui::{Align, Layout, Margin, RichText, TextEdit, Ui, vec2};

use crate::app::{App, DesignSection, DesignTab, Tab};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::widgets;

pub fn design_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Design(d)) = app.tabs.get(i) else { return };
    let dialect = app.dialect(d.obj.conn);
    let production = app.conn(d.obj.conn).is_some_and(|c| c.production);
    let saving = d.apply_req.is_some();

    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (icon, label, id) in [
                (Icon::Plus, tr("Column"), "design.addColumn"),
                (Icon::Minus, tr("Remove"), "design.removeColumn"),
            ] {
                if icons::tool(ui, t, icon, label, app.enabled(id) && !saving).clicked() {
                    app.run(id);
                }
            }
            widgets::vsep(ui, t);
            if saving {
                ui.spinner();
                ui.label(widgets::muted(t, tr("Saving …")).size(12.0));
            } else if app.enabled("design.save") {
                ui.add_space(4.0);
                if widgets::primary(ui, t, tr("Save…")).clicked() {
                    app.run("design.save");
                }
                ui.add_space(4.0);
                if widgets::secondary(ui, t, tr("Discard")).clicked() {
                    app.run("design.discard");
                }
            } else {
                ui.label(widgets::muted(t, tr("No changes")).size(12.0));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(Tab::Design(d)) = app.tabs.get_mut(i) {
                    let mut s = d.section;
                    // Listed backwards: this layout runs right to left.
                    let opts = [
                        (DesignSection::Ddl, "DDL"),
                        (DesignSection::ForeignKeys, tr("Foreign keys")),
                        (DesignSection::Indexes, tr("Indexes")),
                        (DesignSection::Columns, tr("Columns")),
                    ];
                    if widgets::segmented(ui, t, &mut s, &opts) {
                        d.section = s;
                    }
                }
                if production {
                    ui.add_space(8.0);
                    widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                }
            });
        });
    });

    let Some(Tab::Design(d)) = app.tabs.get_mut(i) else {
        return;
    };
    let Some(original) = d.original.clone() else {
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.spinner();
            ui.label(tr("Loading …"));
        });
        return;
    };
    let preview = dbcraft_sql::generate::alter_columns(&d.obj.path(), dialect, &original.columns, &d.columns);
    let preview_h = if d.section == DesignSection::Columns {
        150.0
    } else {
        0.0
    };
    let body_h = (ui.available_height() - preview_h).max(80.0);
    ui.allocate_ui(vec2(ui.available_width(), body_h), |ui| {
        egui::ScrollArea::both()
            .id_salt(("design", i))
            .auto_shrink(false)
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| match d.section {
                        DesignSection::Columns => columns_grid(ui, t, d),
                        DesignSection::Indexes => {
                            egui::Grid::new(("ix", i))
                                .num_columns(3)
                                .spacing(vec2(24.0, 8.0))
                                .show(ui, |ui| {
                                    for h in [tr("Name"), tr("Columns"), tr("Unique")] {
                                        ui.label(widgets::muted(t, h).strong().size(12.0));
                                    }
                                    ui.end_row();
                                    for ix in &original.indexes {
                                        ui.label(RichText::new(&ix.name).monospace());
                                        ui.label(RichText::new(ix.columns.join(", ")).monospace());
                                        ui.label(if ix.unique { tr("yes") } else { tr("no") });
                                        ui.end_row();
                                    }
                                });
                            if original.indexes.is_empty() {
                                ui.label(widgets::muted(t, tr("No indexes")));
                            }
                            ui.add_space(10.0);
                            ui.label(widgets::muted(t, tr("Editing indexes comes in M4.")).size(12.0));
                        }
                        DesignSection::ForeignKeys => {
                            egui::Grid::new(("fk", i))
                                .num_columns(4)
                                .spacing(vec2(24.0, 8.0))
                                .show(ui, |ui| {
                                    for h in [tr("Name"), tr("Column"), tr("References"), tr("On delete")] {
                                        ui.label(widgets::muted(t, h).strong().size(12.0));
                                    }
                                    ui.end_row();
                                    for fk in &original.foreign_keys {
                                        ui.label(RichText::new(&fk.name).monospace());
                                        ui.label(RichText::new(&fk.column).monospace());
                                        ui.label(
                                            RichText::new(format!("{}.{}", fk.ref_table, fk.ref_column)).monospace(),
                                        );
                                        ui.label(RichText::new(&fk.on_delete).monospace());
                                        ui.end_row();
                                    }
                                });
                            if original.foreign_keys.is_empty() {
                                ui.label(widgets::muted(t, tr("No foreign keys")));
                            }
                        }
                        DesignSection::Ddl => match &d.ddl {
                            Some(sql) => {
                                let sql = sql.clone();
                                ui.horizontal(|ui| {
                                    if widgets::secondary(ui, t, tr("Copy DDL")).clicked() {
                                        ui.ctx().copy_text(sql.clone());
                                    }
                                });
                                ui.add_space(8.0);
                                sql_view(ui, t, &sql, dialect);
                            }
                            None => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(tr("Loading …"));
                                });
                            }
                        },
                    });
            });
    });
    if d.section == DesignSection::Columns {
        egui::Frame::new()
            .fill(t.surface_alt)
            .inner_margin(Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), preview_h - 16.0));
                widgets::section_label(ui, t, tr("SQL preview"));
                egui::ScrollArea::vertical()
                    .id_salt(("alter", i))
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        if preview.is_empty() {
                            ui.label(widgets::muted(
                                t,
                                tr("No changes. Edited columns show their ALTER statements here."),
                            ));
                        } else {
                            let text: String = preview.iter().map(|s| format!("{s};\n")).collect();
                            sql_view(ui, t, text.trim_end(), dialect);
                        }
                    });
            });
    }
}

fn columns_grid(ui: &mut Ui, t: &Tokens, d: &mut DesignTab) {
    let orig = d.original.as_ref().map(|o| o.columns.clone()).unwrap_or_default();
    egui::Grid::new(("cols", d.obj.qualified()))
        .num_columns(8)
        .spacing(vec2(10.0, 6.0))
        .min_row_height(28.0)
        .show(ui, |ui| {
            ui.label("");
            for h in [
                tr("Name"),
                tr("Type"),
                tr("Not null"),
                tr("Default"),
                tr("Key"),
                tr("Auto"),
                tr("Comment"),
            ] {
                ui.label(widgets::muted(t, h).strong().size(12.0));
            }
            ui.end_row();
            for (k, c) in d.columns.iter_mut().enumerate() {
                let state = match orig.get(k) {
                    None => Some((Icon::Plus, t.success, tr("new"))),
                    Some(o) if o != c => Some((Icon::Design, t.warning, tr("changed"))),
                    _ => None,
                };
                ui.horizontal(|ui| {
                    let sel = d.selected == Some(k);
                    if ui
                        .add(egui::Button::selectable(
                            sel,
                            RichText::new(format!("{}", k + 1)).size(11.5),
                        ))
                        .on_hover_text(tr("Select column"))
                        .clicked()
                    {
                        d.selected = Some(k);
                    }
                    if let Some((icon, col, text)) = state {
                        icons::show(ui, icon, 12.0, col).on_hover_text(text);
                    }
                });
                // Fixed widths: inside a Grid, TextEdit::desired_width alone is not kept.
                let n = (k + 1).to_string();
                let mono = egui::FontId::monospace(12.5);
                ui.add_sized([150.0, 24.0], TextEdit::singleline(&mut c.name).font(mono.clone()))
                    .accessible_name(trf("Name of column {n}", &[("n", &n)]));
                ui.add_sized([200.0, 24.0], TextEdit::singleline(&mut c.ty).font(mono.clone()))
                    .accessible_name(trf("Type of column {n}", &[("n", &n)]));
                let mut not_null = !c.nullable;
                if ui
                    .checkbox(&mut not_null, "")
                    .accessible_name(tr("Not null"))
                    .on_hover_text(tr("Not null"))
                    .changed()
                {
                    c.nullable = !not_null;
                }
                ui.add_sized([150.0, 24.0], TextEdit::singleline(&mut c.default).font(mono))
                    .accessible_name(trf("Default of column {n}", &[("n", &n)]));
                ui.horizontal(|ui| {
                    if c.pk {
                        icons::show(ui, Icon::Key, 14.0, t.warning).on_hover_text(tr("Primary key"));
                    }
                });
                ui.add_enabled(false, egui::Checkbox::new(&mut c.auto, ""))
                    .accessible_name(tr("Auto increment"))
                    .on_disabled_hover_text(tr("Auto increment"));
                ui.add_sized([280.0, 24.0], TextEdit::singleline(&mut c.comment))
                    .accessible_name(trf("Comment of column {n}", &[("n", &n)]));
                ui.end_row();
            }
        });
    ui.add_space(10.0);
    ui.label(
        widgets::muted(
            t,
            trf(
                "{n} columns. Changes are not saved until you confirm the SQL preview.",
                &[("n", &d.columns.len().to_string())],
            ),
        )
        .size(12.0),
    );
}
