//! Table designer: columns, indexes, foreign keys, checks and table options are edited in
//! place. The statements (from `dbcraft_sql::ddl`) are shown live together with what the
//! server would refuse; they run through the engine (`table.alter` / `table.create`) only
//! after a preview. The DDL tab shows the server's own CREATE statement.

use dbcraft_core::{CheckInfo, ColumnInfo, DesignColumn, ForeignKeyInfo, IndexInfo};
use dbcraft_i18n::{tr, trf};
use dbcraft_sql::Dialect;
use egui::{Align, Layout, Margin, RichText, TextEdit, Ui, vec2};
use serde_json::{Value as Json, json};

use crate::app::{App, DesignSection, DesignTab, ObjRef, Tab};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::widgets;

// ---- types --------------------------------------------------------------------------------

const MYSQL_TYPES: &[&str] = &[
    "int",
    "int unsigned",
    "bigint",
    "bigint unsigned",
    "smallint",
    "tinyint",
    "decimal",
    "double",
    "float",
    "bit",
    "varchar",
    "char",
    "text",
    "mediumtext",
    "longtext",
    "json",
    "enum",
    "set",
    "date",
    "datetime",
    "timestamp",
    "time",
    "year",
    "binary",
    "varbinary",
    "blob",
    "mediumblob",
    "longblob",
];

const MSSQL_TYPES: &[&str] = &[
    "int",
    "bigint",
    "smallint",
    "tinyint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "float",
    "real",
    "nvarchar",
    "varchar",
    "nchar",
    "char",
    "date",
    "datetime2",
    "datetime",
    "datetimeoffset",
    "time",
    "uniqueidentifier",
    "varbinary",
    "xml",
];

/// SQLite takes any type name; these are the usual ones.
const SQLITE_TYPES: &[&str] = &[
    "INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC", "BOOLEAN", "DATE", "DATETIME", "DECIMAL", "VARCHAR",
];

fn types(d: Dialect) -> &'static [&'static str] {
    match d {
        Dialect::MySql => MYSQL_TYPES,
        Dialect::MsSql => MSSQL_TYPES,
        Dialect::Sqlite => SQLITE_TYPES,
    }
}

/// `decimal(10,2) unsigned` → (`decimal unsigned`, `10,2`). Types without `(...)` have no length.
pub fn split_type(ty: &str) -> (String, String) {
    let ty = ty.trim();
    match (ty.find('('), ty.rfind(')')) {
        (Some(a), Some(b)) if b > a => {
            let base = format!(
                "{} {}",
                ty.get(..a).unwrap_or("").trim(),
                ty.get(b + 1..).unwrap_or("").trim()
            );
            (base.trim().to_string(), ty.get(a + 1..b).unwrap_or("").to_string())
        }
        _ => (ty.to_string(), String::new()),
    }
}

/// The inverse of [`split_type`]: the length goes after the first word (`int(11) unsigned`).
pub fn join_type(base: &str, len: &str) -> String {
    let (base, len) = (base.trim(), len.trim());
    if len.is_empty() {
        return base.to_string();
    }
    match base.split_once(' ') {
        Some((first, rest)) => format!("{first}({len}) {rest}"),
        None => format!("{base}({len})"),
    }
}

/// The usual key column of a new table.
pub fn id_column(d: Dialect) -> ColumnInfo {
    ColumnInfo {
        name: "id".into(),
        ty: match d {
            Dialect::MySql => "int unsigned".into(),
            Dialect::MsSql => "int".into(),
            Dialect::Sqlite => "INTEGER".into(),
        },
        nullable: false,
        pk: true,
        // SQLite numbers an INTEGER primary key without AUTOINCREMENT.
        auto: d != Dialect::Sqlite,
        ..ColumnInfo::default()
    }
}

fn unique_name(prefix: &str, taken: &[String]) -> String {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|n| !taken.iter().any(|t| t.eq_ignore_ascii_case(n)))
        .unwrap_or_else(|| prefix.to_string())
}

// ---- row commands (toolbar, palette) ------------------------------------------------------

/// Add a row to the current section (after the selected one) and select it.
pub fn add_row(d: &mut DesignTab, dialect: Dialect) {
    let at = d.selected.map_or(d.rows(), |s| (s + 1).min(d.rows()));
    let table = if d.design.path.table.is_empty() {
        "table".to_string()
    } else {
        d.design.path.table.clone()
    };
    let columns: Vec<String> = d.design.columns.iter().map(|c| c.column.name.clone()).collect();
    match d.section {
        DesignSection::Columns => {
            let name = unique_name("column_", &columns);
            d.design.columns.insert(
                at,
                DesignColumn {
                    was: None,
                    column: ColumnInfo {
                        name,
                        ty: match dialect {
                            Dialect::MySql => "varchar(100)".into(),
                            Dialect::MsSql => "nvarchar(100)".into(),
                            Dialect::Sqlite => "TEXT".into(),
                        },
                        nullable: true,
                        ..ColumnInfo::default()
                    },
                },
            );
        }
        DesignSection::Indexes => {
            let taken: Vec<String> = d.design.indexes.iter().map(|i| i.name.clone()).collect();
            d.design.indexes.insert(
                at,
                IndexInfo {
                    name: unique_name(&format!("ix_{table}_"), &taken),
                    ..IndexInfo::default()
                },
            );
        }
        DesignSection::ForeignKeys => {
            let taken: Vec<String> = d.design.foreign_keys.iter().map(|f| f.name.clone()).collect();
            let action = match dialect {
                Dialect::MySql => "RESTRICT",
                Dialect::MsSql | Dialect::Sqlite => "NO ACTION",
            };
            d.design.foreign_keys.insert(
                at,
                ForeignKeyInfo {
                    name: unique_name(&format!("fk_{table}_"), &taken),
                    on_delete: action.into(),
                    on_update: action.into(),
                    ..ForeignKeyInfo::default()
                },
            );
        }
        DesignSection::Checks => {
            let taken: Vec<String> = d.design.checks.iter().map(|c| c.name.clone()).collect();
            d.design.checks.insert(
                at,
                CheckInfo {
                    column: false,
                    name: unique_name(&format!("chk_{table}_"), &taken),
                    expr: String::new(),
                },
            );
        }
        DesignSection::Options | DesignSection::Ddl => return,
    }
    d.selected = Some(at);
}

/// Remove the selected row. A removed column also leaves the indexes and keys that use it.
pub fn remove_row(d: &mut DesignTab) {
    let Some(i) = d.selected.filter(|i| *i < d.rows()) else {
        return;
    };
    match d.section {
        DesignSection::Columns => {
            let gone = d.design.columns.remove(i).column.name;
            for ix in &mut d.design.indexes {
                ix.columns.retain(|c| *c != gone);
            }
            d.design.indexes.retain(|ix| !ix.columns.is_empty());
            d.design.foreign_keys.retain(|f| !f.columns.contains(&gone));
        }
        DesignSection::Indexes => {
            d.design.indexes.remove(i);
        }
        DesignSection::ForeignKeys => {
            d.design.foreign_keys.remove(i);
        }
        DesignSection::Checks => {
            d.design.checks.remove(i);
        }
        DesignSection::Options | DesignSection::Ddl => {}
    }
    d.selected = (d.rows() > 0).then(|| i.min(d.rows() - 1));
}

/// Move the selected row (column order matters; for the rest it is only tidiness).
pub fn move_row(d: &mut DesignTab, up: bool) {
    let Some(i) = d.selected.filter(|i| *i < d.rows()) else {
        return;
    };
    let j = if up {
        i.checked_sub(1)
    } else {
        Some(i + 1).filter(|j| *j < d.rows())
    };
    let Some(j) = j else { return };
    match d.section {
        DesignSection::Columns => d.design.columns.swap(i, j),
        DesignSection::Indexes => d.design.indexes.swap(i, j),
        DesignSection::ForeignKeys => d.design.foreign_keys.swap(i, j),
        DesignSection::Checks => d.design.checks.swap(i, j),
        DesignSection::Options | DesignSection::Ddl => return,
    }
    d.selected = Some(j);
}

/// Engine command and parameters that preview or save the design.
pub fn save_params(d: &DesignTab, preview: bool) -> (&'static str, Json) {
    let design = serde_json::to_value(&d.design).unwrap_or(Json::Null);
    if d.is_new {
        (
            "table.create",
            json!({"conn": d.obj.conn, "design": design, "preview": preview}),
        )
    } else {
        let mut p = d.obj.params();
        p["design"] = design;
        p["preview"] = json!(preview);
        ("table.alter", p)
    }
}

// ---- the tab ------------------------------------------------------------------------------

pub fn design_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let Some(Tab::Design(d)) = app.tabs.get(i) else { return };
    let dialect = app.dialect(d.obj.conn);
    let production = app.conn(d.obj.conn).is_some_and(|c| c.production);
    let saving = d.apply_req.is_some();
    let section = d.section;
    // Tables of the database (for foreign keys) and the columns of referenced tables.
    let tables: Vec<String> = app
        .s
        .cache
        .objects
        .get(&(d.obj.conn, d.obj.db.clone(), d.obj.schema.clone()))
        .map(|o| o.tables.iter().map(|(name, _)| name.clone()).collect())
        .unwrap_or_default();
    let refs: Vec<ObjRef> = d
        .design
        .foreign_keys
        .iter()
        .filter(|f| !f.ref_table.is_empty())
        .map(|f| ObjRef::new(d.obj.conn, &d.obj.db, &d.obj.schema, &f.ref_table))
        .collect();
    let mut ref_cols: Vec<(String, Vec<String>)> = Vec::new();
    for r in refs {
        match app.table(&r) {
            Some(tb) => ref_cols.push((r.table.clone(), tb.columns.iter().map(|c| c.name.clone()).collect())),
            None => app.describe(&r),
        }
    }

    toolbar(app, ui, t, i, section, saving, production);

    let Some(Tab::Design(d)) = app.tabs.get_mut(i) else {
        return;
    };
    if d.original.is_none() && !d.is_new {
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.spinner();
            ui.label(tr("Loading …"));
        });
        return;
    }
    let preview: Vec<String> = match (&d.original, d.is_new) {
        (_, true) => dbcraft_sql::ddl::create_design(&d.design, dialect),
        (Some(o), false) => dbcraft_sql::ddl::alter(o, &d.design, dialect),
        (None, false) => Vec::new(),
    };
    let mut found = dbcraft_sql::ddl::problems(&d.design, dialect);
    if let (Some(o), false) = (&d.original, d.is_new) {
        found.extend(dbcraft_sql::ddl::alter_problems(o, &d.design, dialect));
    }
    let mut problems: Vec<String> = found.iter().map(dbcraft_engine::cmd::problem_text).collect();
    // SQLite changes some things only by copying the table; a table with parts that would get
    // lost on the way is refused (the engine says the same when saving).
    let original = d.original.as_ref().filter(|_| dialect == Dialect::Sqlite && !d.is_new);
    let rebuild = original.is_some_and(|o| dbcraft_sql::sqlite::plan(o, &d.design).rebuild.is_some());
    if let Some(o) = original.filter(|o| rebuild && !o.rebuild_blocked.is_empty()) {
        problems.push(trf(
            "This change needs the table rebuilt, which is not safe here: {why}",
            &[("why", &dbcraft_engine::cmd::blocked_text(&o.rebuild_blocked))],
        ));
    }
    let show_preview = section != DesignSection::Ddl;
    let preview_h = if show_preview { 170.0 } else { 0.0 };
    let body_h = (ui.available_height() - preview_h).max(80.0);
    ui.allocate_ui(vec2(ui.available_width(), body_h), |ui| {
        egui::ScrollArea::both()
            .id_salt(("design", i))
            .auto_shrink(false)
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| match section {
                        DesignSection::Columns => columns_grid(ui, t, d, dialect),
                        DesignSection::Indexes => indexes_grid(ui, t, d, dialect),
                        DesignSection::ForeignKeys => fks_grid(ui, t, d, dialect, &tables, &ref_cols),
                        DesignSection::Checks => checks_grid(ui, t, d),
                        DesignSection::Options => options(ui, t, d, dialect),
                        DesignSection::Ddl => ddl_view(ui, t, d, dialect, &preview),
                    });
            });
    });
    if show_preview {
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
                        for p in &problems {
                            ui.horizontal(|ui| {
                                icons::show(ui, Icon::Warning, 13.0, t.danger);
                                ui.label(RichText::new(p).color(t.danger).size(12.5));
                            });
                        }
                        if preview.is_empty() {
                            ui.label(widgets::muted(
                                t,
                                tr("No changes. Edited columns, keys and checks show their statements here."),
                            ));
                        } else {
                            let text: String = preview.iter().map(|s| format!("{s};\n")).collect();
                            // Above the statements: they are long and would push it out of sight.
                            if rebuild {
                                ui.label(
                                    widgets::muted(
                                        t,
                                        tr("SQLite rebuilds the table for this: the rows are copied into a new one, all in one transaction."),
                                    )
                                    .size(11.5),
                                );
                            }
                            sql_view(ui, t, text.trim_end(), dialect);
                            if dialect == Dialect::MySql && !d.is_new {
                                ui.label(
                                    widgets::muted(
                                        t,
                                        tr("MySQL applies structure changes at once; there is no rollback."),
                                    )
                                    .size(11.5),
                                );
                            }
                        }
                    });
            });
    }
}

fn toolbar(app: &mut App, ui: &mut Ui, t: &Tokens, i: usize, section: DesignSection, saving: bool, production: bool) {
    let what = match section {
        DesignSection::Columns => tr("Column"),
        DesignSection::Indexes => tr("Index"),
        DesignSection::ForeignKeys => tr("Foreign key"),
        DesignSection::Checks => tr("Check"),
        DesignSection::Options | DesignSection::Ddl => "",
    };
    egui::Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if !what.is_empty() {
                if icons::tool(ui, t, Icon::Plus, what, app.enabled("design.add") && !saving).clicked() {
                    app.run("design.add");
                }
                let ok = app.enabled("design.remove") && !saving;
                if icons::button_ex(ui, t, Icon::Minus, tr("Remove the selected row"), false, ok).clicked() {
                    app.run("design.remove");
                }
                if icons::button_ex(ui, t, Icon::ChevronUp, tr("Move up"), false, ok).clicked() {
                    app.run("design.moveUp");
                }
                if icons::button_ex(ui, t, Icon::ChevronDown, tr("Move down"), false, ok).clicked() {
                    app.run("design.moveDown");
                }
                widgets::vsep(ui, t);
            }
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
                        (DesignSection::Options, tr("Options")),
                        (DesignSection::Checks, tr("Checks")),
                        (DesignSection::ForeignKeys, tr("Foreign keys")),
                        (DesignSection::Indexes, tr("Indexes")),
                        (DesignSection::Columns, tr("Columns")),
                    ];
                    if widgets::segmented(ui, t, &mut s, &opts) && s != d.section {
                        d.section = s;
                        d.selected = None;
                    }
                }
                if production {
                    ui.add_space(8.0);
                    widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
                }
            });
        });
    });
}

/// Row number that selects the row, plus a marker for new and changed rows.
fn row_head(ui: &mut Ui, t: &Tokens, selected: &mut Option<usize>, k: usize, state: Option<bool>) {
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::selectable(
                *selected == Some(k),
                RichText::new(format!("{}", k + 1)).size(11.5),
            ))
            .on_hover_text(tr("Select row"))
            .clicked()
        {
            *selected = Some(k);
        }
        match state {
            Some(true) => {
                icons::show(ui, Icon::Plus, 12.0, t.success).on_hover_text(tr("new"));
            }
            Some(false) => {
                icons::show(ui, Icon::Design, 12.0, t.warning).on_hover_text(tr("changed"));
            }
            None => {}
        }
    });
}

fn header(ui: &mut Ui, t: &Tokens, heads: &[&str]) {
    ui.label("");
    for h in heads {
        ui.label(widgets::muted(t, *h).strong().size(12.0));
    }
    ui.end_row();
}

fn columns_grid(ui: &mut Ui, t: &Tokens, d: &mut DesignTab, dialect: Dialect) {
    let orig: Vec<ColumnInfo> = d.original.as_ref().map(|o| o.columns.clone()).unwrap_or_default();
    let mono = egui::FontId::monospace(12.5);
    let mut renamed: Option<(String, String)> = None;
    // SQLite has no comments on tables or columns.
    let comments = dialect != Dialect::Sqlite;
    let DesignTab { design, selected, .. } = d;
    egui::Grid::new("design-columns")
        .num_columns(10)
        .spacing(vec2(8.0, 6.0))
        .min_row_height(28.0)
        .show(ui, |ui| {
            header(
                ui,
                t,
                &[
                    tr("Name"),
                    tr("Type"),
                    tr("Length"),
                    tr("Not null"),
                    tr("Default"),
                    tr("Key"),
                    tr("Auto"),
                    if comments { tr("Comment") } else { "" },
                ],
            );
            for (k, dc) in design.columns.iter_mut().enumerate() {
                let state = match dc.was.as_ref().and_then(|w| orig.iter().find(|o| &o.name == w)) {
                    None => Some(true),
                    Some(o) if *o != dc.column => Some(false),
                    _ => None,
                };
                row_head(ui, t, selected, k, state);
                let n = (k + 1).to_string();
                let c = &mut dc.column;
                // Fixed widths: inside a Grid, TextEdit::desired_width alone is not kept.
                let before = c.name.clone();
                ui.add_sized([150.0, 24.0], TextEdit::singleline(&mut c.name).font(mono.clone()))
                    .accessible_name(trf("Name of column {n}", &[("n", &n)]));
                if c.name != before {
                    renamed = Some((before, c.name.clone()));
                }
                let (mut base, mut len) = split_type(&c.ty);
                let (b0, l0) = (base.clone(), len.clone());
                egui::ComboBox::from_id_salt(("design-type", k))
                    .selected_text(RichText::new(&base).monospace())
                    .width(140.0)
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        if !types(dialect).contains(&base.as_str()) {
                            let current = base.clone();
                            ui.selectable_value(&mut base, current.clone(), current);
                        }
                        for ty in types(dialect) {
                            ui.selectable_value(&mut base, (*ty).to_string(), *ty);
                        }
                    })
                    .response
                    .on_hover_text(trf("Type of column {n}", &[("n", &n)]));
                ui.add_sized([80.0, 24.0], TextEdit::singleline(&mut len).font(mono.clone()))
                    .accessible_name(trf("Length of column {n}", &[("n", &n)]))
                    .on_hover_text(tr("Length or precision, e.g. 255 or 10,2; values for ENUM"));
                if base != b0 || len != l0 {
                    c.ty = join_type(&base, &len);
                }
                let mut not_null = !c.nullable;
                if ui
                    .checkbox(&mut not_null, "")
                    .accessible_name(trf("Column {n} not null", &[("n", &n)]))
                    .on_hover_text(tr("Not null"))
                    .changed()
                {
                    c.nullable = !not_null;
                }
                if c.generated.is_empty() {
                    ui.add_sized([150.0, 24.0], TextEdit::singleline(&mut c.default).font(mono.clone()))
                        .accessible_name(trf("Default of column {n}", &[("n", &n)]))
                        .on_hover_text(tr("SQL expression, e.g. 'text', 0, NULL, CURRENT_TIMESTAMP"));
                } else {
                    ui.add_sized(
                        [150.0, 24.0],
                        egui::Label::new(
                            RichText::new(format!("AS ({})", c.generated))
                                .monospace()
                                .color(t.text_muted),
                        )
                        .truncate(),
                    )
                    .on_hover_text(tr("Generated column: the server computes the value"));
                }
                ui.checkbox(&mut c.pk, "")
                    .accessible_name(trf("Column {n} in the primary key", &[("n", &n)]))
                    .on_hover_text(tr("Primary key"));
                ui.checkbox(&mut c.auto, "")
                    .accessible_name(trf("Column {n} auto increment", &[("n", &n)]))
                    .on_hover_text(tr("Auto increment"));
                if comments {
                    ui.add_sized([240.0, 24.0], TextEdit::singleline(&mut c.comment))
                        .accessible_name(trf("Comment of column {n}", &[("n", &n)]));
                }
                ui.end_row();
            }
        });
    // A renamed column stays in its indexes and keys.
    if let Some((old, new)) = renamed {
        for ix in &mut d.design.indexes {
            for c in ix.columns.iter_mut().filter(|c| **c == old) {
                c.clone_from(&new);
            }
        }
        for f in &mut d.design.foreign_keys {
            for c in f.columns.iter_mut().filter(|c| **c == old) {
                c.clone_from(&new);
            }
        }
    }
    ui.add_space(10.0);
    ui.label(
        widgets::muted(
            t,
            trf(
                "{n} columns. Nothing is changed until you confirm the SQL preview.",
                &[("n", &d.design.columns.len().to_string())],
            ),
        )
        .size(12.0),
    );
}

/// Chips for the chosen columns (click removes) and a menu to add one.
fn column_picker(ui: &mut Ui, id: (&str, usize), chosen: &mut Vec<String>, all: &[String], what: &str) {
    // One line: wrapping inside an egui Grid overlaps the next row.
    ui.horizontal(|ui| {
        ui.set_min_width(240.0);
        let mut remove = None;
        for (k, c) in chosen.iter().enumerate() {
            if ui
                .small_button(format!("{c}  ×"))
                .on_hover_text(trf("Remove {column}", &[("column", c)]))
                .clicked()
            {
                remove = Some(k);
            }
        }
        if let Some(k) = remove {
            chosen.remove(k);
        }
        let mut add: Option<String> = None;
        egui::ComboBox::from_id_salt(id)
            .selected_text(tr("+ column"))
            .width(90.0)
            .show_ui(ui, |ui| {
                for c in all.iter().filter(|c| !chosen.contains(c)) {
                    if ui.selectable_label(false, c).clicked() {
                        add = Some(c.clone());
                    }
                }
            })
            .response
            .on_hover_text(what);
        if let Some(c) = add {
            chosen.push(c);
        }
    });
}

fn indexes_grid(ui: &mut Ui, t: &Tokens, d: &mut DesignTab, dialect: Dialect) {
    let all: Vec<String> = d.design.columns.iter().map(|c| c.column.name.clone()).collect();
    let orig: Vec<IndexInfo> = d.original.as_ref().map(|o| o.indexes.clone()).unwrap_or_default();
    let DesignTab { design, selected, .. } = d;
    egui::Grid::new("design-indexes")
        .num_columns(5)
        .spacing(vec2(10.0, 6.0))
        .min_row_height(28.0)
        .show(ui, |ui| {
            header(ui, t, &[tr("Name"), tr("Columns"), tr("Unique"), tr("Kind")]);
            for (k, ix) in design.indexes.iter_mut().enumerate() {
                let state = match orig.iter().find(|o| o.name == ix.name) {
                    None => Some(true),
                    Some(o) if o != ix => Some(false),
                    _ => None,
                };
                row_head(ui, t, selected, k, state);
                let n = (k + 1).to_string();
                ui.add_sized(
                    [230.0, 24.0],
                    TextEdit::singleline(&mut ix.name).font(egui::FontId::monospace(12.5)),
                )
                .accessible_name(trf("Name of index {n}", &[("n", &n)]));
                column_picker(
                    ui,
                    ("design-ix-cols", k),
                    &mut ix.columns,
                    &all,
                    &trf("Add a column to index {n}", &[("n", &n)]),
                );
                ui.checkbox(&mut ix.unique, "")
                    .accessible_name(trf("Index {n} unique", &[("n", &n)]))
                    .on_hover_text(tr("Unique"));
                if dialect == Dialect::MySql {
                    let label = if ix.kind.is_empty() {
                        tr("normal")
                    } else {
                        ix.kind.as_str()
                    };
                    egui::ComboBox::from_id_salt(("design-ix-kind", k))
                        .selected_text(label.to_string())
                        .width(100.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut ix.kind, String::new(), tr("normal"));
                            ui.selectable_value(&mut ix.kind, "FULLTEXT".into(), "FULLTEXT");
                            ui.selectable_value(&mut ix.kind, "SPATIAL".into(), "SPATIAL");
                        })
                        .response
                        .on_hover_text(trf("Kind of index {n}", &[("n", &n)]));
                } else {
                    ui.label("");
                }
                ui.end_row();
            }
        });
    if d.design.indexes.is_empty() {
        ui.label(widgets::muted(t, tr("No indexes besides the primary key.")));
    }
    ui.add_space(10.0);
    ui.label(widgets::muted(t, tr("The primary key is set in the Key column of the columns.")).size(12.0));
}

fn actions(d: Dialect) -> &'static [&'static str] {
    match d {
        Dialect::MySql => &["RESTRICT", "CASCADE", "SET NULL", "NO ACTION"],
        Dialect::MsSql => &["NO ACTION", "CASCADE", "SET NULL", "SET DEFAULT"],
        Dialect::Sqlite => &["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
    }
}

fn fks_grid(
    ui: &mut Ui,
    t: &Tokens,
    d: &mut DesignTab,
    dialect: Dialect,
    tables: &[String],
    ref_cols: &[(String, Vec<String>)],
) {
    let all: Vec<String> = d.design.columns.iter().map(|c| c.column.name.clone()).collect();
    let orig: Vec<ForeignKeyInfo> = d.original.as_ref().map(|o| o.foreign_keys.clone()).unwrap_or_default();
    let own = d.design.path.table.clone();
    let DesignTab { design, selected, .. } = d;
    egui::Grid::new("design-fks")
        .num_columns(7)
        .spacing(vec2(10.0, 6.0))
        .min_row_height(28.0)
        .show(ui, |ui| {
            header(
                ui,
                t,
                &[
                    tr("Name"),
                    tr("Columns"),
                    tr("References"),
                    tr("Referenced columns"),
                    tr("On delete"),
                    tr("On update"),
                ],
            );
            for (k, f) in design.foreign_keys.iter_mut().enumerate() {
                let state = match orig.iter().find(|o| o.name == f.name) {
                    None => Some(true),
                    Some(o) if o != f => Some(false),
                    _ => None,
                };
                row_head(ui, t, selected, k, state);
                let n = (k + 1).to_string();
                ui.add_sized(
                    [170.0, 24.0],
                    TextEdit::singleline(&mut f.name).font(egui::FontId::monospace(12.5)),
                )
                .accessible_name(trf("Name of foreign key {n}", &[("n", &n)]));
                column_picker(
                    ui,
                    ("design-fk-cols", k),
                    &mut f.columns,
                    &all,
                    &trf("Add a column to foreign key {n}", &[("n", &n)]),
                );
                let shown = if f.ref_table.is_empty() {
                    tr("choose …").to_string()
                } else {
                    f.ref_table.clone()
                };
                let before = f.ref_table.clone();
                egui::ComboBox::from_id_salt(("design-fk-table", k))
                    .selected_text(shown)
                    .width(150.0)
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        // The table itself too: self references (parent_id → id).
                        let mut list: Vec<String> = tables.to_vec();
                        if !own.is_empty() && !list.contains(&own) {
                            list.push(own.clone());
                        }
                        for tb in list {
                            ui.selectable_value(&mut f.ref_table, tb.clone(), tb);
                        }
                    })
                    .response
                    .on_hover_text(trf("Referenced table of foreign key {n}", &[("n", &n)]));
                if f.ref_table != before {
                    f.ref_columns.clear();
                    // The list holds tables of the own schema.
                    f.ref_schema.clear();
                }
                let targets: Vec<String> = if f.ref_table == own {
                    all.clone()
                } else {
                    ref_cols
                        .iter()
                        .find(|(tb, _)| *tb == f.ref_table)
                        .map(|(_, c)| c.clone())
                        .unwrap_or_default()
                };
                column_picker(
                    ui,
                    ("design-fk-refs", k),
                    &mut f.ref_columns,
                    &targets,
                    &trf("Add a referenced column to foreign key {n}", &[("n", &n)]),
                );
                for (field, salt, label) in [
                    (&mut f.on_delete, "design-fk-del", tr("On delete")),
                    (&mut f.on_update, "design-fk-upd", tr("On update")),
                ] {
                    egui::ComboBox::from_id_salt((salt, k))
                        .selected_text(if field.is_empty() {
                            "—".to_string()
                        } else {
                            field.clone()
                        })
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for a in actions(dialect) {
                                ui.selectable_value(field, (*a).to_string(), *a);
                            }
                        })
                        .response
                        .on_hover_text(format!("{label} ({n})"));
                }
                ui.end_row();
            }
        });
    if d.design.foreign_keys.is_empty() {
        ui.label(widgets::muted(t, tr("No foreign keys")));
    }
}

fn checks_grid(ui: &mut Ui, t: &Tokens, d: &mut DesignTab) {
    let orig: Vec<CheckInfo> = d.original.as_ref().map(|o| o.checks.clone()).unwrap_or_default();
    let mono = egui::FontId::monospace(12.5);
    let DesignTab { design, selected, .. } = d;
    egui::Grid::new("design-checks")
        .num_columns(3)
        .spacing(vec2(10.0, 6.0))
        .min_row_height(28.0)
        .show(ui, |ui| {
            header(ui, t, &[tr("Name"), tr("Expression")]);
            for (k, c) in design.checks.iter_mut().enumerate() {
                let state = match orig.iter().find(|o| o.name == c.name) {
                    None => Some(true),
                    Some(o) if o != c => Some(false),
                    _ => None,
                };
                row_head(ui, t, selected, k, state);
                let n = (k + 1).to_string();
                ui.add_sized([200.0, 24.0], TextEdit::singleline(&mut c.name).font(mono.clone()))
                    .accessible_name(trf("Name of check {n}", &[("n", &n)]));
                ui.add_sized([520.0, 24.0], TextEdit::singleline(&mut c.expr).font(mono.clone()))
                    .accessible_name(trf("Expression of check {n}", &[("n", &n)]))
                    .on_hover_text(tr("SQL condition, e.g. total >= 0"));
                ui.end_row();
            }
        });
    if d.design.checks.is_empty() {
        ui.label(widgets::muted(t, tr("No checks")));
    }
}

fn options(ui: &mut Ui, t: &Tokens, d: &mut DesignTab, dialect: Dialect) {
    let mono = egui::FontId::monospace(13.0);
    egui::Grid::new("design-options")
        .num_columns(2)
        .spacing(vec2(14.0, 10.0))
        .show(ui, |ui| {
            let l = ui.label(tr("Table name")).id;
            ui.add_sized(
                [320.0, 26.0],
                TextEdit::singleline(&mut d.design.path.table).font(mono.clone()),
            )
            .labelled_by(l);
            ui.end_row();
            if dialect != Dialect::Sqlite {
                let l = ui.label(tr("Comment")).id;
                ui.add_sized([520.0, 60.0], TextEdit::multiline(&mut d.design.comment))
                    .labelled_by(l);
                ui.end_row();
            }
        });
    ui.add_space(10.0);
    let where_ = if d.obj.schema.is_empty() {
        d.obj.db.clone()
    } else {
        format!("{}.{}", d.obj.db, d.obj.schema)
    };
    ui.label(widgets::muted(t, trf("Database: {db}", &[("db", &where_)])).size(12.0));
    if !d.is_new {
        ui.label(widgets::muted(t, tr("A different name renames the table when saving.")).size(12.0));
    }
    if dialect == Dialect::MsSql {
        ui.label(
            widgets::muted(
                t,
                tr("SQL Server keeps comments as the extended property MS_Description."),
            )
            .size(12.0),
        );
    }
}

fn ddl_view(ui: &mut Ui, t: &Tokens, d: &DesignTab, dialect: Dialect, preview: &[String]) {
    // A new table has no DDL on the server yet: show what will be created.
    let sql = if d.is_new {
        Some(preview.iter().map(|s| format!("{s};\n")).collect::<String>())
    } else {
        d.ddl.clone()
    };
    match sql {
        Some(sql) => {
            ui.horizontal(|ui| {
                if widgets::secondary(ui, t, tr("Copy DDL")).clicked() {
                    ui.ctx().copy_text(sql.clone());
                }
            });
            ui.add_space(8.0);
            sql_view(ui, t, sql.trim_end(), dialect);
        }
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr("Loading …"));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_split_and_join_back() {
        for ty in [
            "int",
            "varchar(255)",
            "decimal(10,2)",
            "int(11) unsigned",
            "enum('a','b')",
            "int unsigned",
        ] {
            let (b, l) = split_type(ty);
            assert_eq!(join_type(&b, &l), ty, "{ty} -> {b} / {l}");
        }
        assert_eq!(split_type("int(11) unsigned"), ("int unsigned".into(), "11".into()));
        assert_eq!(join_type("varchar", "64"), "varchar(64)");
    }
}
