//! Structure comparison of two databases of the same type.
//!
//! CLICK DUMMY: example data only. It compares and changes nothing; it exists to agree on how
//! the feature is used before the engine part is written.

use dbcraft_i18n::{tr, trf};
use dbcraft_sql::Dialect;
use egui::{
    Align, Checkbox, ComboBox, CornerRadius, Id, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit,
    Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use crate::app::{App, Dialog, Tab};
use crate::dialogs::{Outcome, header};
use crate::editor::sql_view;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::view::group_digits;
use crate::widgets;

/// Databases the dummy offers: connection, database, production.
const ENDPOINTS: [(&str, &str, bool); 3] = [
    ("Shop Staging", "shop", false),
    ("Shop Live", "shop", true),
    ("Lokal", "shop_dev", false),
];

const HEADER_H: f32 = 76.0;
const FOOTER_H: f32 = 46.0;
const LIST_W: f32 = 290.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Column,
    Index,
    ForeignKey,
}

impl Part {
    fn label(self) -> &'static str {
        match self {
            Self::Column => tr("Column"),
            Self::Index => tr("Index"),
            Self::ForeignKey => tr("Foreign key"),
        }
    }
}

/// A column, index or key with its definition on both sides.
pub struct Element {
    pub part: Part,
    pub name: &'static str,
    pub source: Option<&'static str>,
    pub target: Option<&'static str>,
    /// Applying it in this direction can lose data.
    pub risk: bool,
    pub on: bool,
}

impl Element {
    fn differs(&self) -> bool {
        self.source != self.target
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Only in the source: will be created.
    New,
    Changed,
    /// Only in the target: would be dropped.
    Extra,
    Same,
}

pub struct Table {
    pub name: &'static str,
    pub rows: u64,
    pub elements: Vec<Element>,
}

impl Table {
    pub fn status(&self) -> Status {
        if self.elements.iter().all(|e| e.target.is_none()) {
            Status::New
        } else if self.elements.iter().all(|e| e.source.is_none()) {
            Status::Extra
        } else if self.elements.iter().any(Element::differs) {
            Status::Changed
        } else {
            Status::Same
        }
    }

    fn selected(&self) -> usize {
        self.elements.iter().filter(|e| e.differs() && e.on).count()
    }

    fn differences(&self) -> usize {
        self.elements.iter().filter(|e| e.differs()).count()
    }

    /// A new or extra table is created or dropped as a whole.
    fn whole(&self) -> bool {
        matches!(self.status(), Status::New | Status::Extra)
    }

    fn set_all(&mut self, on: bool) {
        for e in &mut self.elements {
            e.on = on;
        }
    }

    /// Additions and changes are preselected, anything that removes is not.
    fn default_selection(&mut self) {
        for e in &mut self.elements {
            e.on = e.source.is_some() && !e.risk;
        }
    }

    fn risks(&self) -> usize {
        self.elements.iter().filter(|e| e.differs() && e.on && e.risk).count()
    }

    fn sql(&self) -> Vec<String> {
        let name = self.name;
        let picked = self.elements.iter().filter(|e| e.differs() && e.on);
        match self.status() {
            Status::Same => Vec::new(),
            _ if self.selected() == 0 => Vec::new(),
            Status::Extra => vec![format!("DROP TABLE `{name}`")],
            Status::New => {
                let lines: Vec<String> = picked
                    .filter_map(|e| {
                        let def = e.source?;
                        Some(match e.part {
                            Part::Column => format!("  `{}` {def}", e.name),
                            Part::Index if e.name == "PRIMARY" => format!("  PRIMARY KEY {def}"),
                            Part::Index => format!("  KEY `{}` {def}", e.name),
                            Part::ForeignKey => format!("  CONSTRAINT `{}` FOREIGN KEY {def}", e.name),
                        })
                    })
                    .collect();
                vec![format!("CREATE TABLE `{name}` (\n{}\n)", lines.join(",\n"))]
            }
            Status::Changed => {
                let lines: Vec<String> = picked
                    .map(|e| {
                        let n = e.name;
                        let drop = match e.part {
                            Part::Column => "DROP COLUMN",
                            Part::Index => "DROP INDEX",
                            Part::ForeignKey => "DROP FOREIGN KEY",
                        };
                        match (e.part, e.source, e.target) {
                            (_, None, _) => format!("  {drop} `{n}`"),
                            (Part::Column, Some(s), None) => format!("  ADD COLUMN `{n}` {s}"),
                            (Part::Column, Some(s), Some(_)) => format!("  MODIFY COLUMN `{n}` {s}"),
                            (Part::Index, Some(s), None) => format!("  ADD KEY `{n}` {s}"),
                            (Part::Index, Some(s), Some(_)) => format!("  DROP INDEX `{n}`,\n  ADD KEY `{n}` {s}"),
                            (Part::ForeignKey, Some(s), _) => format!("  ADD CONSTRAINT `{n}` FOREIGN KEY {s}"),
                        }
                    })
                    .collect();
                vec![format!("ALTER TABLE `{name}`\n{}", lines.join(",\n"))]
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Differences,
    New,
    Changed,
    Extra,
    All,
}

impl Filter {
    fn shows(self, s: Status) -> bool {
        match self {
            Self::Differences => s != Status::Same,
            Self::New => s == Status::New,
            Self::Changed => s == Status::Changed,
            Self::Extra => s == Status::Extra,
            Self::All => true,
        }
    }
}

pub struct CompareTab {
    pub source: usize,
    pub target: usize,
    /// `None` until "Compare" was pressed for the chosen pair.
    pub tables: Option<Vec<Table>>,
    pub filter: Filter,
    pub selected: usize,
    pub show_unchanged: bool,
}

impl Default for CompareTab {
    fn default() -> Self {
        Self {
            source: 0,
            target: 1,
            tables: None,
            filter: Filter::Differences,
            selected: 0,
            show_unchanged: false,
        }
    }
}

impl CompareTab {
    pub fn compare(&mut self) {
        let mut tables = example();
        for t in &mut tables {
            t.default_selection();
        }
        self.tables = Some(tables);
        self.filter = Filter::Differences;
        self.selected = 0;
    }

    fn swap(&mut self) {
        std::mem::swap(&mut self.source, &mut self.target);
        if let Some(tables) = &mut self.tables {
            for t in tables {
                for e in &mut t.elements {
                    std::mem::swap(&mut e.source, &mut e.target);
                    // Example data: what only the other side has would now be removed.
                    e.risk = e.differs() && (e.source.is_none() || e.name == "note");
                }
                t.default_selection();
            }
        }
    }

    fn count(&self, filter: Filter) -> usize {
        self.tables
            .iter()
            .flatten()
            .filter(|t| filter.shows(t.status()))
            .count()
    }

    /// (changes, tables touched, changes that can lose data)
    fn totals(&self) -> (usize, usize, usize) {
        self.tables.iter().flatten().fold((0, 0, 0), |(c, n, r), t| {
            let s = t.selected();
            // A new or dropped table counts as one change.
            let changes = if t.whole() { s.min(1) } else { s };
            (c + changes, n + usize::from(s > 0), r + t.risks())
        })
    }

    fn script(&self) -> Vec<String> {
        self.tables.iter().flatten().flat_map(Table::sql).collect()
    }
}

fn column(name: &'static str, source: Option<&'static str>, target: Option<&'static str>) -> Element {
    Element {
        part: Part::Column,
        name,
        source,
        target,
        risk: source.is_none() && target.is_some(),
        on: false,
    }
}

fn index(name: &'static str, source: Option<&'static str>, target: Option<&'static str>) -> Element {
    Element {
        part: Part::Index,
        risk: false,
        ..column(name, source, target)
    }
}

fn both(name: &'static str, def: &'static str) -> Element {
    column(name, Some(def), Some(def))
}

fn example() -> Vec<Table> {
    let new = |name, def| column(name, Some(def), None);
    let narrower = Element {
        risk: true,
        ..column("note", Some("varchar(500) NULL"), Some("text NULL"))
    };
    vec![
        Table {
            name: "coupons",
            rows: 0,
            elements: vec![
                new("id", "int unsigned NOT NULL AUTO_INCREMENT"),
                new("code", "varchar(32) NOT NULL"),
                new("percent", "decimal(5,2) NOT NULL"),
                new("valid_until", "date NULL"),
                index("PRIMARY", Some("(`id`)"), None),
                index("code", Some("(`code`)"), None),
            ],
        },
        Table {
            name: "orders",
            rows: 48_213,
            elements: vec![
                both("id", "bigint unsigned NOT NULL"),
                both("customer_id", "int unsigned NOT NULL"),
                new("coupon_id", "int unsigned NULL"),
                column(
                    "currency",
                    Some("char(3) NOT NULL DEFAULT 'EUR'"),
                    Some("char(3) NOT NULL"),
                ),
                narrower,
                index("idx_status_created", Some("(`status`, `created_at`)"), None),
                Element {
                    part: Part::ForeignKey,
                    ..index(
                        "fk_orders_coupon",
                        Some("(`coupon_id`) REFERENCES `coupons` (`id`)"),
                        None,
                    )
                },
            ],
        },
        Table {
            name: "customers",
            rows: 18_204,
            elements: vec![
                both("id", "int unsigned NOT NULL"),
                column("email", Some("varchar(255) NOT NULL"), Some("varchar(190) NOT NULL")),
                column("fax", None, Some("varchar(40) NULL")),
            ],
        },
        Table {
            name: "tmp_import_2024",
            rows: 1_377,
            elements: vec![
                column("line", None, Some("int NULL")),
                column("raw", None, Some("text NULL")),
            ],
        },
        Table {
            name: "products",
            rows: 2_315,
            elements: vec![both("id", "int unsigned NOT NULL")],
        },
        Table {
            name: "order_items",
            rows: 131_877,
            elements: vec![both("id", "bigint unsigned NOT NULL")],
        },
    ]
}

fn status_text(t: &Table, tokens: &Tokens) -> (String, egui::Color32) {
    match t.status() {
        Status::New => (tr("new").into(), tokens.success),
        Status::Changed => {
            let n = t.differences();
            let text = if n == 1 {
                tr("1 difference").into()
            } else {
                trf("{n} differences", &[("n", &n.to_string())])
            };
            (text, tokens.warning)
        }
        Status::Extra => (tr("only in target").into(), tokens.danger),
        Status::Same => (tr("identical").into(), tokens.text_muted),
    }
}

fn endpoint_name(i: usize) -> String {
    ENDPOINTS
        .get(i)
        .map(|(c, d, _)| format!("{c} · {d}"))
        .unwrap_or_default()
}

fn production(i: usize) -> bool {
    ENDPOINTS.get(i).is_some_and(|e| e.2)
}

fn endpoint_picker(ui: &mut Ui, t: &Tokens, label: &str, id: &str, value: &mut usize, other: usize) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        let l = ui.label(widgets::muted(t, label).size(11.5)).id;
        ui.horizontal(|ui| {
            ComboBox::from_id_salt(id)
                .width(210.0)
                .selected_text(endpoint_name(*value))
                .show_ui(ui, |ui| {
                    for i in 0..ENDPOINTS.len() {
                        if i != other && ui.selectable_value(value, i, endpoint_name(i)).changed() {
                            changed = true;
                        }
                    }
                })
                .response
                .labelled_by(l);
            if production(*value) {
                widgets::badge(ui, t, tr("PRODUCTION"), t.danger);
            }
        });
    });
    changed
}

fn chooser(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let (source, target) = (c.source, c.target);
        let mut changed = endpoint_picker(
            ui,
            t,
            tr("Source: this is how it should be"),
            "compare_source",
            &mut c.source,
            target,
        );
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.add_space(16.0);
            if widgets::secondary(ui, t, tr("Swap"))
                .on_hover_text(tr("Swap source and target"))
                .clicked()
            {
                c.swap();
            }
        });
        ui.add_space(4.0);
        changed |= endpoint_picker(
            ui,
            t,
            tr("Target: this will be changed"),
            "compare_target",
            &mut c.target,
            source,
        );
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.add_space(16.0);
            let label = if c.tables.is_some() {
                tr("Compare again")
            } else {
                tr("Compare")
            };
            if widgets::primary(ui, t, label).clicked() {
                c.compare();
                changed = false;
            }
        });
        // A result belongs to the pair it was read for.
        if changed {
            c.tables = None;
        }
    });
}

fn start_page(ui: &mut Ui, t: &Tokens) {
    ui.add_space(ui.available_height() * 0.22);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(tr("Bring one database up to the structure of another"))
                .size(17.0)
                .strong(),
        );
        ui.add_space(14.0);
        for step in [
            tr("1. Choose source and target above, then press Compare."),
            tr("2. Tick the differences you want to take over."),
            tr("3. Check the SQL, then apply it to the target."),
        ] {
            ui.label(step);
            ui.add_space(4.0);
        }
        ui.add_space(10.0);
        ui.label(widgets::muted(
            t,
            tr("Only databases of the same type can be compared. Nothing is changed before you confirm."),
        ));
    });
}

fn table_list(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let filter = c.filter;
    let mut selected = c.selected;
    let Some(tables) = &mut c.tables else { return };
    ScrollArea::vertical().id_salt("compare_list").show(ui, |ui| {
        for (i, table) in tables.iter_mut().enumerate() {
            if !filter.shows(table.status()) {
                continue;
            }
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            let name = table.name;
            resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, name));
            if resp.clicked() {
                selected = i;
            }
            if selected == i {
                ui.painter().rect_filled(row, t.r_small(), t.row_selected);
            } else if resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(row, t.r_small(), t.row_hover);
            }
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(row.shrink2(vec2(8.0, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    let differences = table.differences();
                    let picked = table.selected();
                    let mut on = picked > 0 && picked == differences;
                    let r = ui.add_enabled(
                        differences > 0,
                        Checkbox::new(&mut on, "").indeterminate(picked > 0 && picked < differences),
                    );
                    r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, true, on, name));
                    if r.changed() {
                        table.set_all(on);
                        selected = i;
                    }
                    icons::show(ui, Icon::Table, 14.0, t.object);
                    ui.add(egui::Label::new(name).selectable(false).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (text, color) = status_text(table, t);
                        ui.add(egui::Label::new(RichText::new(text).size(11.5).color(color)).selectable(false));
                    });
                },
            );
        }
    });
    c.selected = selected;
}

fn detail(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let filter = c.filter;
    let target = endpoint_name(c.target);
    let selected = c.selected;
    let show_unchanged = &mut c.show_unchanged;
    let Some(tables) = &mut c.tables else { return };
    let Some(table) = tables.get_mut(selected).filter(|x| filter.shows(x.status())) else {
        ui.add_space(20.0);
        ui.label(widgets::muted(t, tr("Choose a table on the left.")));
        return;
    };
    ScrollArea::vertical().id_salt("compare_detail").show(ui, |ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(table.name).size(16.0).strong());
        let rows = group_digits(table.rows);
        let explain = match table.status() {
            Status::New => trf(
                "Only in the source. It will be created in {target}.",
                &[("target", &target)],
            ),
            Status::Changed => trf(
                "Differs. {target} has about {rows} rows in this table.",
                &[("target", &target), ("rows", &rows)],
            ),
            Status::Extra => trf(
                "Only in {target}, with about {rows} rows. Tick it only if the table should be deleted.",
                &[("target", &target), ("rows", &rows)],
            ),
            Status::Same => tr("The same on both sides.").into(),
        };
        ui.label(widgets::muted(t, explain));
        ui.add_space(8.0);

        let unchanged = table.elements.len() - table.differences();
        if unchanged > 0 && table.status() == Status::Changed {
            let label = trf("Show unchanged ({n})", &[("n", &unchanged.to_string())]);
            ui.checkbox(show_unchanged, label);
            ui.add_space(6.0);
        }
        element_grid(ui, t, table, *show_unchanged);
        ui.add_space(14.0);
        widgets::section_label(ui, t, tr("SQL for this table"));
        let sql = table.sql();
        if sql.is_empty() {
            ui.label(widgets::muted(t, tr("Nothing selected: this table stays as it is.")));
        } else {
            let text: String = sql.iter().map(|s| format!("{s};\n")).collect();
            sql_view(ui, t, text.trim_end(), Dialect::MySql);
        }
    });
}

/// One row per column, index or key: what the target has today beside what the source says.
fn element_grid(ui: &mut Ui, t: &Tokens, table: &mut Table, show_unchanged: bool) {
    const TAKE: f32 = 96.0;
    const WHAT: f32 = 150.0;
    const GAP: f32 = 14.0;
    // Fixed widths: a grid sizing itself squeezes the definitions into narrow columns.
    let side = ((ui.available_width() - TAKE - WHAT - 3.0 * GAP - 8.0) / 2.0).max(150.0);
    let whole = table.whole();
    let cell = |ui: &mut Ui, width: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.vertical(|ui| {
            ui.set_width(width);
            add(ui);
        });
    };
    egui::Grid::new("compare_elements")
        .num_columns(4)
        .striped(true)
        .spacing(vec2(GAP, 8.0))
        .show(ui, |ui| {
            for (width, head) in [
                (TAKE, tr("Take over")),
                (WHAT, tr("What")),
                (side, tr("Target today")),
                (side, tr("Source")),
            ] {
                cell(ui, width, &mut |ui| {
                    ui.label(widgets::muted(t, head).size(11.5));
                });
            }
            ui.end_row();
            for e in &mut table.elements {
                let differs = e.differs();
                if !differs && !show_unchanged {
                    continue;
                }
                cell(ui, TAKE, &mut |ui| {
                    if !differs {
                        ui.label(widgets::muted(t, "="));
                        return;
                    }
                    let (mark, color) = match (e.source, e.target) {
                        (Some(_), None) => (tr("+ add"), t.success),
                        (None, _) => (tr("− remove"), t.danger),
                        _ => (tr("~ change"), t.warning),
                    };
                    ui.horizontal(|ui| {
                        let name = e.name;
                        let r = ui.add_enabled(!whole, Checkbox::new(&mut e.on, ""));
                        let on = e.on;
                        r.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, !whole, on, name));
                        ui.label(RichText::new(mark).color(color).size(12.0));
                    });
                });
                cell(ui, WHAT, &mut |ui| {
                    ui.add(egui::Label::new(RichText::new(e.name).monospace()).wrap());
                    ui.label(widgets::muted(t, e.part.label()).size(11.0));
                });
                cell(ui, side, &mut |ui| {
                    let today = e.target.unwrap_or("—");
                    ui.add(egui::Label::new(widgets::muted(t, today).monospace()).wrap());
                });
                cell(ui, side, &mut |ui| {
                    let text = RichText::new(e.source.unwrap_or("—")).monospace();
                    let text = if differs && e.on {
                        text.strong()
                    } else {
                        text.color(t.text_muted)
                    };
                    ui.add(egui::Label::new(text).wrap());
                    if differs && e.risk {
                        ui.horizontal(|ui| {
                            icons::show(ui, Icon::Warning, 12.0, t.warning);
                            ui.label(RichText::new(tr("Data can be lost")).color(t.warning).size(11.5));
                        });
                    }
                });
                ui.end_row();
            }
        });
}

fn filters(ui: &mut Ui, t: &Tokens, c: &mut CompareTab) {
    let options: Vec<(Filter, String)> = [
        (Filter::Differences, tr("Differences")),
        (Filter::New, tr("New")),
        (Filter::Changed, tr("Changed")),
        (Filter::Extra, tr("Only in target")),
        (Filter::All, tr("All tables")),
    ]
    .into_iter()
    .map(|(f, label)| (f, format!("{label} ({})", c.count(f))))
    .collect();
    let options: Vec<(Filter, &str)> = options.iter().map(|(f, l)| (*f, l.as_str())).collect();
    if widgets::segmented(ui, t, &mut c.filter, &options) {
        // Keep the detail in step with the list.
        let filter = c.filter;
        if let Some(i) = c.tables.iter().flatten().position(|x| filter.shows(x.status())) {
            c.selected = i;
        }
    }
}

pub(crate) fn compare_tab(app: &mut App, ui: &mut Ui, t: &Tokens) {
    let i = app.active;
    let mut open = None;
    let Some(Tab::Compare(c)) = app.tabs.get_mut(i) else {
        return;
    };
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        icons::show(ui, Icon::Warning, 13.0, t.warning);
        ui.label(
            RichText::new(tr("Click dummy: example data. Nothing is compared or changed."))
                .color(t.warning)
                .size(12.0),
        );
    });
    ui.add_space(4.0);
    ui.allocate_ui(vec2(ui.available_width(), HEADER_H), |ui| chooser(ui, t, c));
    if c.tables.is_none() {
        start_page(ui, t);
        return;
    }
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        filters(ui, t, c);
    });
    ui.add_space(6.0);

    let mut middle = ui.available_rect_before_wrap();
    middle.max.y -= FOOTER_H;
    let footer = Rect::from_min_max(pos2(middle.left(), middle.bottom()), ui.max_rect().max);
    let line = Stroke::new(1.0, t.border);
    ui.painter().line_segment([middle.left_top(), middle.right_top()], line);
    let split = middle.left() + LIST_W;
    ui.painter()
        .line_segment([pos2(split, middle.top()), pos2(split, middle.bottom())], line);
    let list = Rect::from_min_max(middle.min, pos2(split, middle.bottom())).shrink(6.0);
    let right = Rect::from_min_max(pos2(split + 14.0, middle.top()), middle.max - vec2(8.0, 6.0));
    ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
        ui.set_clip_rect(list);
        table_list(ui, t, c);
    });
    ui.scope_builder(UiBuilder::new().max_rect(right), |ui| {
        ui.set_clip_rect(right);
        detail(ui, t, c);
    });

    ui.painter().line_segment([footer.left_top(), footer.right_top()], line);
    ui.painter()
        .rect_filled(footer.shrink2(vec2(1.0, 1.0)), CornerRadius::ZERO, t.surface);
    let (changes, tables, risks) = c.totals();
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(footer.shrink2(vec2(12.0, 6.0)))
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.label(trf(
                "Selected: {changes} changes in {tables} tables",
                &[("changes", &changes.to_string()), ("tables", &tables.to_string())],
            ));
            if risks > 0 {
                ui.add_space(10.0);
                icons::show(ui, Icon::Warning, 13.0, t.warning);
                ui.label(RichText::new(trf("{n} can lose data", &[("n", &risks.to_string())])).color(t.warning));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(changes > 0, |ui| {
                    if widgets::primary(ui, t, tr("Apply to target…")).clicked() {
                        open = Some(Dialog::CompareApply {
                            typed: String::new(),
                            done: false,
                        });
                    }
                    if widgets::secondary(ui, t, tr("Show whole SQL script…")).clicked() {
                        open = Some(Dialog::CompareScript);
                    }
                });
            });
        },
    );
    if open.is_some() {
        app.dialog = open;
    }
}

impl App {
    fn compare_of_active(&self) -> Option<&CompareTab> {
        match self.active_tab() {
            Some(Tab::Compare(c)) => Some(c),
            _ => None,
        }
    }

    pub(crate) fn compare_script_dialog(&mut self, ui: &mut Ui, t: &Tokens) -> Outcome {
        ui.set_width(620.0);
        let Some(c) = self.compare_of_active() else {
            return Outcome::Close;
        };
        let text: String = c.script().iter().map(|s| format!("{s};\n\n")).collect();
        header(ui, t, Icon::Query, t.accent, tr("SQL script for the target"));
        ui.label(widgets::muted(t, endpoint_name(c.target)));
        ui.add_space(6.0);
        ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
            sql_view(ui, t, text.trim_end(), Dialect::MySql);
        });
        ui.add_space(12.0);
        let mut out = Outcome::Keep;
        ui.horizontal(|ui| {
            if widgets::secondary(ui, t, tr("Copy")).clicked() {
                ui.ctx().copy_text(text.clone());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::primary(ui, t, tr("Close")).clicked() {
                    out = Outcome::Close;
                }
            });
        });
        out
    }

    pub(crate) fn compare_apply_dialog(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        typed: &mut String,
        done: &mut bool,
    ) -> Outcome {
        ui.set_width(460.0);
        let Some(c) = self.compare_of_active() else {
            return Outcome::Close;
        };
        let (changes, tables, risks) = c.totals();
        let target = c.target;
        let database = ENDPOINTS.get(target).map(|e| e.1).unwrap_or_default();
        let mut out = Outcome::Keep;
        if *done {
            header(ui, t, Icon::Check, t.success, tr("That is where it would run"));
            ui.label(tr("Click dummy: example data. Nothing is compared or changed."));
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                if widgets::primary(ui, t, tr("Close")).clicked() {
                    out = Outcome::Close;
                }
            });
            return out;
        }
        header(
            ui,
            t,
            Icon::Warning,
            t.warning,
            &trf("Change {target}?", &[("target", &endpoint_name(target))]),
        );
        ui.label(trf(
            "Selected: {changes} changes in {tables} tables",
            &[("changes", &changes.to_string()), ("tables", &tables.to_string())],
        ));
        if risks > 0 {
            ui.label(RichText::new(trf("{n} can lose data", &[("n", &risks.to_string())])).color(t.danger));
        }
        ui.label(widgets::muted(
            t,
            tr("Structure changes cannot be undone. Make a backup first if in doubt."),
        ));
        // Production, or anything that deletes: typing the name is the confirmation.
        let needs_name = production(target) || risks > 0;
        if needs_name {
            ui.add_space(8.0);
            let l = ui
                .label(trf("Type the database name to confirm: {name}", &[("name", database)]))
                .id;
            egui::Frame::new().inner_margin(Margin::symmetric(0, 4)).show(ui, |ui| {
                ui.add(
                    TextEdit::singleline(typed)
                        .id(Id::unique("compare_confirm"))
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(l);
            });
        }
        ui.add_space(12.0);
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            ui.add_enabled_ui(!needs_name || typed.as_str() == database, |ui| {
                if widgets::danger(ui, t, tr("Apply")).clicked() {
                    *done = true;
                }
            });
            if widgets::secondary(ui, t, tr("Cancel")).clicked() {
                out = Outcome::Close;
            }
        });
        out
    }
}
