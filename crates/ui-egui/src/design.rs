//! Table designer: columns are edited in place, the ALTER statements are shown live and run
//! only after a preview. (The DDL generator moves into `dbcraft-sql` in M4.)

use dbcraft_i18n::{tr, trf};
use dbcraft_sql::{Dialect, quote_ident};
use egui::{Align, Layout, Margin, RichText, TextEdit, Ui, vec2};

use crate::app::{App, DesignSection, DesignTab, Tab};
use crate::demo::{Column, Table};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::widgets;

fn qualified(d: &DesignTab, dialect: Dialect) -> String {
    let q = |s: &str| quote_ident(s, dialect);
    if d.obj.schema.is_empty() {
        q(&d.obj.table)
    } else {
        format!("{}.{}", q(&d.obj.schema), q(&d.obj.table))
    }
}

fn column_def(c: &Column, dialect: Dialect) -> String {
    let mut s = format!("{} {}", quote_ident(&c.name, dialect), c.ty);
    s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
    if c.auto {
        s.push_str(match dialect {
            Dialect::MySql => " AUTO_INCREMENT",
            Dialect::MsSql => " IDENTITY(1,1)",
        });
    }
    if !c.default.is_empty() && !(c.nullable && c.default == "NULL") {
        s.push_str(&format!(" DEFAULT {}", c.default));
    }
    if dialect == Dialect::MySql && !c.comment.is_empty() {
        s.push_str(&format!(" COMMENT '{}'", c.comment.replace('\'', "''")));
    }
    s
}

/// ALTER statements that turn the original columns into the edited ones. Columns are matched
/// by position (the clickdummy has no rename tracking yet); new ones are added at the end.
pub fn alter_sql(d: &DesignTab, dialect: Dialect) -> Vec<String> {
    let table = qualified(d, dialect);
    let q = |s: &str| quote_ident(s, dialect);
    let mut out = Vec::new();
    let orig = &d.original.columns;
    for (i, c) in d.columns.iter().enumerate() {
        match orig.get(i) {
            Some(o) if o == c => {}
            Some(o) => {
                if o.name != c.name {
                    out.push(match dialect {
                        Dialect::MySql => format!("ALTER TABLE {table} RENAME COLUMN {} TO {}", q(&o.name), q(&c.name)),
                        Dialect::MsSql => format!(
                            "EXEC sp_rename '{}.{}', '{}', 'COLUMN'",
                            d.obj.table.replace('\'', "''"),
                            o.name.replace('\'', "''"),
                            c.name.replace('\'', "''")
                        ),
                    });
                }
                if (o.ty.as_str(), o.nullable, o.default.as_str(), o.comment.as_str())
                    != (c.ty.as_str(), c.nullable, c.default.as_str(), c.comment.as_str())
                {
                    out.push(match dialect {
                        Dialect::MySql => format!("ALTER TABLE {table} MODIFY COLUMN {}", column_def(c, dialect)),
                        Dialect::MsSql => format!(
                            "ALTER TABLE {table} ALTER COLUMN {} {}{}",
                            q(&c.name),
                            c.ty,
                            if c.nullable { " NULL" } else { " NOT NULL" }
                        ),
                    });
                }
            }
            None => out.push(match dialect {
                Dialect::MySql => format!("ALTER TABLE {table} ADD COLUMN {}", column_def(c, dialect)),
                Dialect::MsSql => format!("ALTER TABLE {table} ADD {}", column_def(c, dialect)),
            }),
        }
    }
    for o in orig.iter().skip(d.columns.len()) {
        out.push(format!("ALTER TABLE {table} DROP COLUMN {}", q(&o.name)));
    }
    out
}

/// CREATE TABLE of the original table (DDL view).
pub fn create_sql(t: &Table, schema: &str, dialect: Dialect) -> String {
    let q = |s: &str| quote_ident(s, dialect);
    let name = if schema.is_empty() {
        q(&t.name)
    } else {
        format!("{}.{}", q(schema), q(&t.name))
    };
    let mut lines: Vec<String> = t
        .columns
        .iter()
        .map(|c| format!("  {}", column_def(c, dialect)))
        .collect();
    let pk: Vec<String> = t.columns.iter().filter(|c| c.pk).map(|c| q(&c.name)).collect();
    if !pk.is_empty() {
        lines.push(match dialect {
            Dialect::MySql => format!("  PRIMARY KEY ({})", pk.join(", ")),
            Dialect::MsSql => format!(
                "  CONSTRAINT {} PRIMARY KEY ({})",
                q(&format!("PK_{}", t.name)),
                pk.join(", ")
            ),
        });
    }
    for ix in t.indexes.iter().filter(|i| i.name != "PRIMARY") {
        if dialect == Dialect::MySql {
            let cols: Vec<String> = ix.columns.iter().map(|c| q(c)).collect();
            lines.push(format!(
                "  {}KEY {} ({})",
                if ix.unique { "UNIQUE " } else { "" },
                q(&ix.name),
                cols.join(", ")
            ));
        }
    }
    for fk in &t.foreign_keys {
        lines.push(format!(
            "  CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {}",
            q(&fk.name),
            q(&fk.column),
            q(&fk.ref_table),
            q(&fk.ref_column),
            fk.on_delete
        ));
    }
    let mut s = format!("CREATE TABLE {name} (\n{}\n)", lines.join(",\n"));
    match dialect {
        Dialect::MySql => {
            s.push_str(" ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci");
            if !t.comment.is_empty() {
                s.push_str(&format!(" COMMENT='{}'", t.comment.replace('\'', "''")));
            }
            s.push(';');
        }
        Dialect::MsSql => {
            s.push_str(";\nGO");
            for ix in t.indexes.iter().filter(|i| i.name != "PRIMARY") {
                let cols: Vec<String> = ix.columns.iter().map(|c| q(c)).collect();
                s.push_str(&format!(
                    "\nCREATE {}NONCLUSTERED INDEX {} ON {name} ({});",
                    if ix.unique { "UNIQUE " } else { "" },
                    q(&ix.name),
                    cols.join(", ")
                ));
            }
        }
    }
    s
}

pub fn design_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Design(d)) = app.tabs.get(i) else { return };
    let dialect = app.dialect(d.obj.conn);
    let production = app.conns.get(d.obj.conn).is_some_and(|c| c.production);

    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (icon, label, id) in [
                (Icon::Plus, tr("Column"), "design.addColumn"),
                (Icon::Minus, tr("Remove"), "design.removeColumn"),
            ] {
                if icons::tool(ui, t, icon, label, app.enabled(id)).clicked() {
                    app.run(id);
                }
            }
            widgets::vsep(ui, t);
            let changed = app.enabled("design.save");
            if changed {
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
    let preview = alter_sql(d, dialect);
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
                                    for ix in &d.original.indexes {
                                        ui.label(RichText::new(&ix.name).monospace());
                                        ui.label(RichText::new(ix.columns.join(", ")).monospace());
                                        ui.label(if ix.unique { tr("yes") } else { tr("no") });
                                        ui.end_row();
                                    }
                                });
                            if d.original.indexes.is_empty() {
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
                                    for fk in &d.original.foreign_keys {
                                        ui.label(RichText::new(&fk.name).monospace());
                                        ui.label(RichText::new(&fk.column).monospace());
                                        ui.label(
                                            RichText::new(format!("{}.{}", fk.ref_table, fk.ref_column)).monospace(),
                                        );
                                        ui.label(RichText::new(&fk.on_delete).monospace());
                                        ui.end_row();
                                    }
                                });
                            if d.original.foreign_keys.is_empty() {
                                ui.label(widgets::muted(t, tr("No foreign keys")));
                            }
                        }
                        DesignSection::Ddl => {
                            let sql = create_sql(&d.original, &d.obj.schema, dialect);
                            ui.horizontal(|ui| {
                                if widgets::secondary(ui, t, tr("Copy DDL")).clicked() {
                                    ui.ctx().copy_text(sql.clone());
                                }
                            });
                            ui.add_space(8.0);
                            sql_view(ui, t, &sql, dialect);
                        }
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
    let orig = d.original.columns.clone();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ObjRef;
    use crate::demo;

    fn tab(kind_ms: bool) -> DesignTab {
        let c = demo::connections();
        let (ci, db, schema) = if kind_ms {
            (2, "ErpShop", "dbo")
        } else {
            (1, "shop", "")
        };
        let t = c[ci].databases[0].schemas[0].tables[1].clone();
        DesignTab {
            obj: ObjRef {
                conn: ci,
                db: db.into(),
                schema: schema.into(),
                table: t.name.clone(),
            },
            columns: t.columns.clone(),
            original: t,
            section: DesignSection::Columns,
            selected: None,
        }
    }

    #[test]
    fn unchanged_design_has_no_statements() {
        assert!(alter_sql(&tab(false), Dialect::MySql).is_empty());
    }

    #[test]
    fn changes_become_alter_statements_per_dialect() {
        let mut d = tab(false);
        d.columns[7].ty = "varchar(500)".into();
        d.columns.push(Column {
            name: "tracking".into(),
            ty: "varchar(64)".into(),
            nullable: true,
            default: "NULL".into(),
            pk: false,
            auto: false,
            comment: String::new(),
        });
        let sql = alter_sql(&d, Dialect::MySql);
        assert_eq!(sql.len(), 2);
        assert!(sql[0].starts_with("ALTER TABLE `orders` MODIFY COLUMN `note` varchar(500) NULL"));
        assert_eq!(sql[1], "ALTER TABLE `orders` ADD COLUMN `tracking` varchar(64) NULL");

        let mut m = tab(true);
        m.columns.pop();
        let sql = alter_sql(&m, Dialect::MsSql);
        assert_eq!(sql, vec!["ALTER TABLE [dbo].[orders] DROP COLUMN [note]".to_string()]);
    }

    #[test]
    fn ddl_quotes_names_for_the_dialect() {
        let d = tab(true);
        let s = create_sql(&d.original, "dbo", Dialect::MsSql);
        assert!(s.starts_with("CREATE TABLE [dbo].[orders] ("));
        assert!(s.contains("IDENTITY(1,1)"));
    }
}
