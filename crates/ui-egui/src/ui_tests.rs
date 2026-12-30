//! UI behaviour through egui_kittest (real events, no window) on the demo session.

use egui::{Key, Modifiers};
use egui_kittest::Harness;

use crate::app::{App, Dialog, Tab};
use crate::theme::ThemeMode;
use dbcraft_i18n::Lang;

const SCENES: &[&str] = &[
    "empty",
    "comparestart",
    "compare",
    "compareapply",
    "datasyncstart",
    "datasync",
    "datasyncapply",
    "main",
    "edits",
    "filter",
    "readonly",
    "live",
    "query",
    "complete",
    "mssql",
    "explain",
    "design",
    "ddl",
    "connect",
    "sqlite",
    "ssh",
    "agents",
    "drop",
    "export",
    "runfile",
    "blobload",
    "dump",
    "import",
    "palette",
    "jobs",
    "history",
    "log",
    "password",
    "sshpassword",
    "hostkey",
    "hostkeychanged",
    "prodrun",
    "settings",
    "tls",
    "opentx",
    "saved",
    "savequery",
    "newrow",
    "designix",
    "designfk",
    "designms",
    "newtable",
    "newdb",
    "rename",
    "value",
    "blob",
    "updateconsent",
    "update",
    "updateready",
    "updates",
    "updatefailed",
];

fn harness(scene: &str) -> Harness<'static, App> {
    let mut app = App::new(dbcraft_engine::demo::session(), ThemeMode::Dark, Lang::En);
    app.apply_scene(scene);
    app.custom_frame = false;
    Harness::builder()
        .with_size((1440.0, 900.0))
        .build_ui_state(|ui, app: &mut App| app.show(ui), app)
}

fn steps(h: &mut Harness<'static, App>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

/// Let the engine finish, then draw again.
fn settle(h: &mut Harness<'static, App>) {
    h.state_mut().pump();
    steps(h, 2);
}

/// Every scene renders, and egui_kittest finds an accessible name for every widget.
#[test]
fn every_scene_renders_and_every_widget_has_a_name() {
    for scene in SCENES {
        let mut h = harness(scene);
        steps(&mut h, 3);
        assert!(h.try_run().is_ok(), "{scene}: the UI should settle");
    }
}

#[test]
fn scenes_load_their_data_through_the_engine() {
    let h = harness("main");
    let app = h.state();
    assert!(app.s.is_open(2), "the demo connection should be open");
    assert!(
        matches!(app.active_tab(), Some(Tab::Data(d)) if d.page_rows() == 1000 && d.sql.contains("LIMIT 1000")),
        "the orders page should be loaded"
    );
    assert!(
        app.s
            .cache
            .objects
            .contains_key(&(2, "shop".to_string(), String::new()))
    );
}

#[test]
fn ctrl_enter_runs_the_statement_at_the_cursor() {
    let mut h = harness("main");
    h.state_mut()
        .open_query(2, "shop".into(), "SELECT 1;\nSELECT * FROM orders LIMIT 5;".into());
    if let Some(Tab::Query(q)) = h.state_mut().tabs.last_mut() {
        q.cursor = q.text.len() - 2;
    }
    steps(&mut h, 1);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    steps(&mut h, 1);
    settle(&mut h);
    let q = match h.state().tabs.last() {
        Some(Tab::Query(q)) => Some(q),
        _ => None,
    };
    assert!(q.is_some(), "query tab expected");
    if let Some(q) = q {
        assert!(q.req.is_none());
        assert_eq!(q.results.len(), 1, "{:?}", q.messages);
        assert_eq!(q.results[0].rows.rows.len(), 5);
        assert_eq!(q.results[0].rows.columns.len(), 8);
    }
    assert!(h.state().s.history.iter().any(|e| e.sql.contains("LIMIT 5")));
}

#[test]
fn applying_edits_shows_the_engine_preview_and_clears_pending_changes() {
    let mut h = harness("edits");
    steps(&mut h, 2);
    let sql = match &h.state().dialog {
        Some(Dialog::ApplyEdits { sql, .. }) => sql.clone(),
        _ => Vec::new(),
    };
    assert!(!sql.is_empty(), "apply dialog expected");
    assert!(
        sql.iter()
            .any(|s| s.starts_with("UPDATE `orders` SET `status` = 'shipped'"))
    );
    assert!(sql.iter().any(|s| s.starts_with("INSERT INTO `orders`")));
    assert!(sql.iter().any(|s| s == "DELETE FROM `orders` WHERE `id` = 7"));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(matches!(h.state().active_tab(), Some(Tab::Data(d)) if d.pending() == 0 && d.apply_req.is_none()));
    // Sent with placeholders inside one transaction.
    let log: Vec<&str> = h.state().s.log.iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"START TRANSACTION"));
    assert!(log.iter().any(|l| l.starts_with("UPDATE `orders` SET `status` = ?")));
}

#[test]
fn dropping_a_production_table_needs_its_name() {
    let mut h = harness("drop");
    steps(&mut h, 2);
    // The scene has typed only "ord": the button stays disabled, the dialog stays open.
    assert!(matches!(h.state().dialog, Some(Dialog::Structure { .. })));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::Structure { .. })));
}

#[test]
fn production_connections_never_get_write_access_for_agents() {
    let mut h = harness("agents");
    if let Some(Dialog::Connection(f)) = h.state_mut().dialog.as_mut() {
        assert!(f.production);
        f.agent = dbcraft_core::AgentAccess::ReadWrite;
    }
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::Connection(f)) if f.agent == dbcraft_core::AgentAccess::ReadOnly),
        "agent access must fall back to read only"
    );
}

#[test]
fn tables_without_a_key_are_read_only() {
    let h = harness("readonly");
    assert!(!h.state().enabled("data.addRow"));
    assert!(!h.state().enabled("data.deleteRow"));
}

#[test]
fn the_server_filters_and_explains_what_it_cannot_do() {
    let mut h = harness("filter");
    steps(&mut h, 2);
    // The server filters the whole table: the page holds only matching rows.
    assert!(
        matches!(h.state().active_tab(), Some(Tab::Data(d))
            if d.sql.contains("WHERE status = 'cancelled'")
            && d.page_rows() > 0
            && d.rows.as_ref().is_some_and(|rs| rs.rows.iter().all(|r| r.get(2).is_some_and(|v| v.display() == "cancelled")))),
        "the page should hold only cancelled orders"
    );
    if let Some(Tab::Data(d)) = h.state_mut().tabs.iter_mut().find(|t| matches!(t, Tab::Data(_))) {
        d.filter = "total BETWEEN 1 AND 2".into();
    }
    crate::grid::apply_filter(h.state_mut());
    settle(&mut h);
    assert!(
        matches!(h.state().active_tab(), Some(Tab::Data(d)) if d.error.as_deref().is_some_and(|e| e.contains("AND")))
    );
}

#[test]
fn saving_a_connection_goes_through_the_engine() {
    let mut h = harness("connect");
    let before = h.state().s.conns.len();
    if let Some(Dialog::Connection(f)) = h.state().dialog.as_ref() {
        let cfg = f.to_config();
        assert_eq!((cfg.kind, cfg.port), (dbcraft_core::DbKind::MsSql, 1433));
    }
    // Press "Save" through its accessible name.
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Save").click();
    steps(&mut h, 2);
    assert_eq!(h.state().s.conns.len(), before + 1);
    assert!(h.state().dialog.is_none());
}

fn data_tab<'a>(h: &'a Harness<'static, App>) -> Option<&'a crate::app::DataTab> {
    match h.state().active_tab() {
        Some(Tab::Data(d)) => Some(d),
        _ => None,
    }
}

fn start_edit(h: &mut Harness<'static, App>, cell: (usize, usize), typed: &str) {
    if let Some(Tab::Data(d)) = h.state_mut().tabs.iter_mut().find(|t| matches!(t, Tab::Data(_))) {
        d.cursor = Some(cell);
    }
    steps(h, 1);
    h.key_press(Key::Enter);
    steps(h, 2);
    assert!(data_tab(h).is_some_and(|d| d.editing.is_some()), "Enter starts editing");
    h.event(egui::Event::Text(typed.into()));
    steps(h, 2);
}

fn click_at(h: &mut Harness<'static, App>, x: f32, y: f32) {
    let pos = egui::pos2(x, y);
    h.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    steps(h, 3);
}

/// Enter keeps the value, a click on another cell keeps it too, Escape drops it.
#[test]
fn cell_edits_end_with_enter_or_a_click_and_escape_drops_them() {
    let mut h = harness("main");
    steps(&mut h, 2);
    assert!(data_tab(&h).is_some_and(|d| d.pending() == 0));

    start_edit(&mut h, (0, 2), "X");
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    let d = data_tab(&h);
    assert!(d.is_some_and(|d| d.editing.is_none()), "Enter ends editing");
    assert!(
        d.is_some_and(|d| d
            .edits
            .get(&(0, 2))
            .is_some_and(|v| v.as_deref().is_some_and(|v| v.ends_with('X')))),
        "Enter keeps the value"
    );

    // Row 2, same column; then a click on row 4 (rows are 24 px from y = 217).
    start_edit(&mut h, (1, 2), "Y");
    click_at(&mut h, 600.0, 289.0);
    let d = data_tab(&h);
    assert!(
        d.is_some_and(|d| d
            .edits
            .get(&(1, 2))
            .is_some_and(|v| v.as_deref().is_some_and(|v| v.ends_with('Y')))),
        "a click elsewhere keeps the value"
    );
    assert!(d.is_some_and(|d| d.editing.is_none() && d.cursor == Some((3, 2))));

    start_edit(&mut h, (2, 2), "Z");
    h.key_press(Key::Escape);
    steps(&mut h, 2);
    let d = data_tab(&h);
    assert!(d.is_some_and(|d| d.editing.is_none() && !d.edits.contains_key(&(2, 2))));
    assert!(d.is_some_and(|d| d.pending() == 2));
}

fn type_and(h: &mut Harness<'static, App>, text: &str, key: Key, modifiers: Modifiers) {
    h.event(egui::Event::Text(text.into()));
    steps(h, 1);
    h.key_press_modifiers(modifiers, key);
    steps(h, 2);
}

/// Tab moves through the cells of a new row (it used to jump to the menu bar), and cells
/// left alone stay out of the INSERT so the server fills in auto values and defaults.
#[test]
fn tab_walks_a_new_row_and_unset_cells_get_server_defaults() {
    let mut h = harness("main");
    steps(&mut h, 2);
    h.state_mut().run("data.addRow");
    let n = data_tab(&h).map_or(0, |d| d.page_rows());
    start_edit(&mut h, (n, 1), "42");
    h.key_press(Key::Tab);
    steps(&mut h, 2);
    assert!(
        data_tab(&h).is_some_and(|d| d.editing.as_ref().is_some_and(|(r, c, _)| (*r, *c) == (n, 2))),
        "Tab continues in the next cell"
    );
    type_and(&mut h, "new", Key::Tab, Modifiers::NONE);
    // Shift+Tab goes back, Tab forward again; the typed values stay.
    h.key_press_modifiers(Modifiers::SHIFT, Key::Tab);
    steps(&mut h, 2);
    assert!(data_tab(&h).is_some_and(|d| d.editing.as_ref().is_some_and(|(_, c, s)| *c == 2 && s == "new")));
    h.key_press(Key::Tab);
    steps(&mut h, 2);
    type_and(&mut h, "19.90", Key::Enter, Modifiers::NONE);
    let row = data_tab(&h)
        .and_then(|d| d.new_rows.first().cloned())
        .unwrap_or_default();
    assert_eq!(row.get(1), Some(&Some(Some("42".to_string()))));
    assert_eq!(row.get(2), Some(&Some(Some("new".to_string()))));
    assert_eq!(row.get(3), Some(&Some(Some("19.90".to_string()))));
    assert_eq!(row.first(), Some(&None), "id was never typed: auto value");

    let changes = h.state().pending_changes().unwrap_or_default();
    let insert = &changes["inserts"][0];
    assert!(insert.is_object(), "{changes}");
    assert!(
        insert.get("id").is_none() && insert.get("created_at").is_none(),
        "{insert}"
    );
    assert_eq!(insert["customer_id"], "42");
    // The preview shows only the set columns, and the demo database accepts the INSERT.
    h.state_mut().run("data.apply");
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::ApplyEdits { sql, .. })
            if sql.iter().any(|s| s.starts_with("INSERT INTO `orders` (`customer_id`, `status`, `total`) VALUES"))),
        "{:?}",
        h.state().dialog.as_ref().map(|_| "other dialog")
    );
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(data_tab(&h).is_some_and(|d| d.pending() == 0 && d.new_rows.is_empty()));
    assert!(
        !h.state().s.log.iter().any(|l| l.text.contains("cannot be null")),
        "no NULL sent for defaulted columns"
    );
}

#[test]
fn date_cells_get_a_calendar_that_keeps_the_time() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness("main");
    steps(&mut h, 2);
    // Column 5 of orders is created_at (DATETIME).
    let before = data_tab(&h)
        .and_then(|d| d.rows.as_ref())
        .and_then(|rs| rs.rows.first())
        .and_then(|r| r.get(5))
        .map(|v| v.display())
        .unwrap_or_default();
    start_edit(&mut h, (0, 5), "");
    assert!(h.query_by_label("Now").is_some(), "the calendar is open");
    // A real mouse click on the day (the field loses focus to the calendar and gets it back).
    let day = h.get_by_label("15").rect().center();
    click_at(&mut h, day.x, day.y);
    let editing = data_tab(&h).and_then(|d| d.editing.clone());
    assert!(
        editing.as_ref().is_some_and(|(_, _, s)| s.get(7..11) == Some("-15 ")),
        "picking a day keeps the edit open and sets the day: {editing:?} (button at {day:?})"
    );
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    let v = data_tab(&h)
        .and_then(|d| d.edits.get(&(0, 5)).cloned())
        .flatten()
        .unwrap_or_default();
    let state = data_tab(&h).map(|d| (d.editing.clone(), d.edits.clone()));
    assert_eq!(v.get(8..10), Some("15"), "Enter keeps the picked day: {v} {state:?}");
    assert_eq!(v.get(..8), before.get(..8), "same month as before: {v} / {before}");
    assert_eq!(v.get(10..), before.get(10..), "the time stays: {v} / {before}");
}

#[test]
fn refreshing_a_database_loads_its_objects_again() {
    let mut h = harness("main");
    let key = (2, "shop".to_string(), String::new());
    assert!(h.state().s.cache.objects.contains_key(&key));
    h.state_mut().refresh_db(2, "shop");
    assert!(!h.state().s.cache.objects.contains_key(&key));
    steps(&mut h, 1);
    settle(&mut h);
    assert!(
        h.state().s.cache.objects.contains_key(&key),
        "the open tree node loads it again"
    );
}

fn design_tab<'a>(h: &'a Harness<'static, App>) -> Option<&'a crate::app::DesignTab> {
    match h.state().active_tab() {
        Some(Tab::Design(d)) => Some(d),
        _ => None,
    }
}

fn design_sql(h: &Harness<'static, App>) -> Vec<String> {
    match &h.state().dialog {
        Some(Dialog::ApplyDesign { sql, .. }) => sql.clone(),
        _ => Vec::new(),
    }
}

/// The designer changes only what was edited: a new column in the middle and a unique index,
/// previewed, confirmed and saved through the engine.
#[test]
fn the_designer_saves_only_what_changed() {
    let mut h = harness("design");
    steps(&mut h, 2);
    h.state_mut().run("design.save");
    steps(&mut h, 1);
    let sql = design_sql(&h);
    let alter = sql.first().cloned().unwrap_or_default();
    assert!(
        alter.contains("ADD COLUMN `tracking_code` varchar(64) NULL AFTER `shipped_at`"),
        "{sql:?}"
    );
    assert!(alter.contains("CHANGE COLUMN `note` `note` varchar(500)"), "{sql:?}");
    assert!(alter.contains("ADD UNIQUE INDEX `uq_orders_tracking` (`tracking_code`)"));
    // Nothing else is touched.
    assert_eq!(alter.matches("CHANGE COLUMN").count(), 1, "{alter}");
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(design_tab(&h).is_some_and(|d| !d.changed() && d.apply_req.is_none()));
}

/// After a structure change the open data tab of that connection describes and loads again
/// (the engine drops its schema cache after DDL).
#[test]
fn data_tabs_load_again_after_a_structure_change() {
    let mut h = harness("design");
    steps(&mut h, 2);
    h.state_mut().run("design.save");
    steps(&mut h, 1);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    let orders = crate::app::ObjRef::new(2, "shop", "", "orders");
    let data = h
        .state()
        .tabs
        .iter()
        .position(|t| matches!(t, Tab::Data(d) if d.obj == orders));
    assert!(data.is_some(), "the scene has the orders data tab");
    h.state_mut().active = data.unwrap_or(0);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().table(&orders).is_some(), "described again");
    assert!(
        data_tab(&h).is_some_and(|d| d.page_rows() > 0 && d.req.is_none()),
        "the grid shows rows"
    );
}

/// Removing a column in the middle drops only that column (it used to rename all after it).
#[test]
fn removing_a_middle_column_drops_only_that_column() {
    let mut h = harness("main");
    h.state_mut()
        .open_design(crate::app::ObjRef::new(2, "shop", "", "orders"));
    settle(&mut h);
    let active = h.state().active;
    if let Some(Tab::Design(d)) = h.state_mut().tabs.get_mut(active) {
        d.selected = d.design.columns.iter().position(|c| c.column.name == "currency");
    }
    h.state_mut().run("design.remove");
    h.state_mut().run("design.save");
    steps(&mut h, 1);
    let sql = design_sql(&h);
    assert_eq!(sql, vec!["ALTER TABLE `orders`\n  DROP COLUMN `currency`".to_string()]);
    // Data goes with it: Enter does nothing, the red button saves.
    assert!(matches!(&h.state().dialog, Some(Dialog::ApplyDesign { dropped, .. }) if dropped == &["currency"]));
    steps(&mut h, 1);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_some(), "Enter does not delete a column");
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Save and delete columns").click();
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(
        h.state()
            .notice
            .as_ref()
            .is_some_and(|(n, _)| n.starts_with("Design saved")),
        "{:?}",
        h.state().notice
    );
}

/// Closing a tab, sorting and quitting with pending changes ask first; Cancel keeps them,
/// "Discard changes" goes on without them.
#[test]
fn unsaved_changes_are_never_lost_silently() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness("edits");
    steps(&mut h, 2);
    h.state_mut().dialog = None;
    let tab = h.state().active;
    let pending = data_tab(&h).map_or(0, |d| d.pending());
    assert!(pending > 0);

    // Sorting loads other rows.
    h.state_mut().guarded(crate::app::AfterUnsaved::Sort {
        tab,
        sort: Some((2, true)),
    });
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved { .. })));
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert!(data_tab(&h).is_some_and(|d| d.pending() == pending && d.sort.is_none()));

    // Quitting.
    h.state_mut().run("app.quit");
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved { .. })));
    assert!(!h.state().quit_requested);
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);

    // Closing the tab: discard, and the tab goes.
    let tabs = h.state().tabs.len();
    h.state_mut().close_tab(tab);
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::Unsaved { .. })));
    assert_eq!(h.state().tabs.len(), tabs, "nothing closed before the answer");
    h.get_by_label("Discard changes").click();
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().tabs.len(), tabs - 1);
}

/// Binary data opens in a read-only view (it showed as "[BLOB n B]" text that would have been
/// written back); text opens in the editor and lands in the pending changes.
#[test]
fn the_value_editor_protects_binary_data_and_edits_text() {
    let mut h = harness("empty");
    h.state_mut().connect(2);
    settle(&mut h);
    h.state_mut()
        .open_data(crate::app::ObjRef::new(2, "shop", "", "products"));
    settle(&mut h);
    steps(&mut h, 2);
    let blob_row = data_tab(&h).and_then(|d| d.rows.as_ref()).and_then(|rs| {
        rs.rows
            .iter()
            .position(|r| matches!(r.get(6), Some(dbcraft_core::Value::Bytes { .. })))
    });
    assert!(blob_row.is_some(), "the demo products have images");
    let row = blob_row.unwrap_or(0);
    // Enter on the BLOB cell opens the view, never the in-place editor.
    if let Some(Tab::Data(d)) = h.state_mut().tabs.last_mut() {
        d.cursor = Some((row, 6));
    }
    steps(&mut h, 1);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(data_tab(&h).is_some_and(|d| d.editing.is_none()));
    let state = (
        h.state().dialog.is_some(),
        data_tab(&h).map(|d| d.cursor),
        h.state().tabs.len(),
        h.state().active,
    );
    assert!(
        matches!(&h.state().dialog, Some(Dialog::Value(v)) if v.blob.is_some() && !v.editable),
        "binary data is only shown: {state:?}"
    );
    h.state_mut().dialog = None;

    // Text (name, column 2) in the editor: Apply puts it into the pending changes.
    let active = h.state().active;
    h.state_mut().open_value(active, 0, 2);
    if let Some(Dialog::Value(v)) = h.state_mut().dialog.as_mut() {
        assert!(v.editable && v.blob.is_none());
        v.text = "Zweizeilig\nBeschreibung".into();
    }
    // The dialog fades in; clicks count once it is there.
    steps(&mut h, 3);
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Apply").click();
    steps(&mut h, 2);
    let state = (
        matches!(&h.state().dialog, Some(Dialog::Value(_))),
        data_tab(&h).map(|d| d.edits.clone()),
        h.state().notice.clone(),
    );
    assert!(h.state().dialog.is_none(), "{state:?}");
    assert!(data_tab(&h).is_some_and(|d| d.edits.get(&(0, 2)) == Some(&Some("Zweizeilig\nBeschreibung".to_string()))));
    // A value with several lines is not edited in place: Enter opens the editor again.
    if let Some(Tab::Data(d)) = h.state_mut().tabs.last_mut() {
        d.cursor = Some((0, 2));
    }
    steps(&mut h, 1);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(data_tab(&h).is_some_and(|d| d.editing.is_none()));
    assert!(matches!(&h.state().dialog, Some(Dialog::Value(v)) if v.text.contains('\n')));
}

/// "Refresh" in the tree (or DDL on another table) drops the table description: a data tab
/// with pending changes describes again but keeps its page, so the changes stay on their rows.
#[test]
fn pending_changes_keep_their_page_when_the_schema_reloads() {
    let mut h = harness("edits");
    steps(&mut h, 2);
    h.state_mut().dialog = None;
    let before = data_tab(&h).map(|d| (d.edits.clone(), d.new_rows.len(), d.deleted.clone()));
    let pages = |h: &Harness<'static, App>| {
        h.state()
            .s
            .log
            .iter()
            .filter(|l| l.text.starts_with("SELECT * FROM `orders`"))
            .count()
    };
    let loaded = pages(&h);
    assert!(loaded > 0, "page loads show in the log (else this test proves nothing)");
    h.state_mut().refresh_db(2, "shop");
    steps(&mut h, 2);
    settle(&mut h);
    let orders = crate::app::ObjRef::new(2, "shop", "", "orders");
    assert!(h.state().table(&orders).is_some(), "described again");
    assert_eq!(pages(&h), loaded, "no new page under pending changes");
    let after = data_tab(&h).map(|d| (d.edits.clone(), d.new_rows.len(), d.deleted.clone()));
    assert_eq!(after, before);
}

/// Pending grid changes are kept by column position: no structure change under them.
#[test]
fn structure_changes_wait_for_pending_grid_changes() {
    let mut h = harness("edits");
    steps(&mut h, 2);
    h.state_mut().dialog = None;
    let orders = crate::app::ObjRef::new(2, "shop", "", "orders");
    h.state_mut().tree_sel = Some(App::table_key(&orders));
    h.state_mut().run("table.rename");
    assert!(h.state().dialog.is_none());
    assert!(
        h.state()
            .notice
            .as_ref()
            .is_some_and(|(n, _)| n.contains("data tab first"))
    );
}

#[test]
fn a_new_table_is_created_with_its_key_and_index() {
    let mut h = harness("newtable");
    steps(&mut h, 2);
    assert!(design_tab(&h).is_some_and(|d| d.is_new && d.changed()));
    h.state_mut().run("design.save");
    steps(&mut h, 1);
    let sql = design_sql(&h).join("\n");
    assert!(
        sql.starts_with("CREATE TABLE `tags` (\n  `id` int unsigned NOT NULL AUTO_INCREMENT"),
        "{sql}"
    );
    assert!(sql.contains("PRIMARY KEY (`id`)") && sql.contains("UNIQUE INDEX `uq_tags_label` (`label`)"));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(
        design_tab(&h).is_some_and(|d| !d.is_new && d.obj.table == "tags"),
        "the tab now shows the created table"
    );
}

#[test]
fn designer_problems_stop_saving() {
    let mut h = harness("newtable");
    let active = h.state().active;
    if let Some(Tab::Design(d)) = h.state_mut().tabs.get_mut(active) {
        d.design.columns[1].column.name = "ID".into(); // duplicate of id
    }
    h.state_mut().run("design.save");
    steps(&mut h, 1);
    assert!(
        h.state().dialog.is_none(),
        "no preview for a design the server would refuse"
    );
    assert!(h.state().notice.as_ref().is_some_and(|(n, _)| n.contains("twice")));
}

/// Rename from the tree: preview through the engine, Enter runs it, the data tab follows.
#[test]
fn renaming_a_table_from_the_tree() {
    let mut h = harness("rename");
    steps(&mut h, 2);
    use egui_kittest::kittest::Queryable;
    assert!(h.query_by_label("Rename").is_some());
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(
        h.state()
            .notice
            .as_ref()
            .is_some_and(|(n, _)| n.contains("renamed to orders_2026")),
        "{:?}",
        h.state().notice
    );
}

/// On a production connection a rename needs the checkbox; Enter does nothing.
#[test]
fn renaming_on_production_needs_the_check() {
    let mut h = harness("main");
    h.state_mut().structure(crate::app::StructOp::Rename {
        obj: crate::app::ObjRef::new(1, "shop", "", "orders"),
        name: "orders_old".into(),
    });
    steps(&mut h, 3);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(
        matches!(h.state().dialog, Some(Dialog::Structure { .. })),
        "Enter does not rename on production"
    );
    use egui_kittest::kittest::Queryable;
    h.get_by_label("I have checked the statements").click();
    steps(&mut h, 2);
    h.get_by_label("Rename").click();
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(
        h.state()
            .notice
            .as_ref()
            .is_some_and(|(n, _)| n.contains("renamed to orders_old")),
        "{:?}",
        h.state().notice
    );
}

#[test]
fn dropping_a_database_needs_a_click_not_enter() {
    let mut h = harness("main");
    h.state_mut().tree_sel = Some("c/2/shop".into());
    h.state_mut().run("db.drop");
    steps(&mut h, 2);
    assert!(matches!(
        &h.state().dialog,
        Some(Dialog::Structure { op: crate::app::StructOp::DropDb { name, .. }, .. }) if name == "shop"
    ));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_some(), "Enter does not drop a database");
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Drop database").click();
    steps(&mut h, 2);
    settle(&mut h);
    assert!(h.state().dialog.is_none());
    assert!(
        h.state()
            .notice
            .as_ref()
            .is_some_and(|(n, _)| n.contains("Database shop dropped")),
        "{:?}",
        h.state().notice
    );
}

#[test]
fn every_query_tab_has_its_own_session() {
    let mut h = harness("main");
    h.state_mut().open_query(2, "shop".into(), "SELECT 1".into());
    h.state_mut().open_query(2, "shop".into(), "SELECT 2".into());
    let sessions: Vec<u32> = h
        .state()
        .tabs
        .iter()
        .filter_map(|t| match t {
            Tab::Query(q) => Some(q.session),
            _ => None,
        })
        .collect();
    assert!(sessions.len() >= 3 && !sessions.contains(&0), "{sessions:?}");
    let mut unique = sessions.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), sessions.len());
}

#[test]
fn closing_a_tab_with_an_open_transaction_asks_and_rolls_back() {
    let mut h = harness("opentx");
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::OpenTransaction { targets, .. }) if targets.len() == 1),
        "the tab must not close silently"
    );
    let tabs_before = h.state().tabs.len();
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Discard changes").click();
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().tabs.len(), tabs_before - 1);
    assert!(h.state().all_open_transactions().is_empty());
    assert!(h.state().s.log.iter().any(|l| l.text.starts_with("ROLLBACK")));
}

#[test]
fn a_selection_runs_on_its_own() {
    let mut h = harness("main");
    let text = "SELECT 1;\nSELECT id FROM orders LIMIT 3;\nSELECT 3;";
    h.state_mut().open_query(2, "shop".into(), text.into());
    if let Some(Tab::Query(q)) = h.state_mut().tabs.last_mut() {
        let a = text.find("SELECT id").unwrap_or(0);
        let b = text.find("SELECT 3").unwrap_or(0) - 1;
        q.selection = Some((a, b));
    }
    h.state_mut().run("query.run");
    settle(&mut h);
    assert!(
        matches!(h.state().tabs.last(), Some(Tab::Query(q)) if q.results.len() == 1 && q.results[0].rows.rows.len() == 3),
        "only the selected statement runs"
    );
}

#[test]
fn ctrl_s_saves_a_query_and_the_tree_shows_it() {
    let mut h = harness("savequery");
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::SaveQuery { .. })));
    if let Some(Dialog::SaveQuery { name, .. }) = h.state_mut().dialog.as_mut() {
        *name = "Kunden in Österreich".into();
    }
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Save").click();
    steps(&mut h, 3);
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().s.saved.len(), 1);
    assert!(
        matches!(h.state().active_tab(), Some(Tab::Query(q)) if q.saved_id.is_some() && q.title == "Kunden in Österreich")
    );
    // The tree lists it below the connection.
    assert!(h.query_by_label("Kunden in Österreich").is_some());
    // A second Ctrl+S updates instead of asking again.
    let active = h.state().active;
    if let Some(Tab::Query(q)) = h.state_mut().tabs.get_mut(active) {
        q.text = "SELECT 2".into();
    }
    h.state_mut().run("app.save");
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none());
    assert_eq!(h.state().s.saved.first().map(|q| q.sql.as_str()), Some("SELECT 2"));
}

#[test]
fn completion_loads_the_columns_of_tables_in_the_text() {
    let mut h = harness("empty");
    h.state_mut().connect(2);
    settle(&mut h);
    h.state_mut().open_query(
        2,
        "shop".into(),
        "SELECT em FROM products p JOIN customers c ON 1 = 1".into(),
    );
    settle(&mut h);
    let app = h.state();
    assert!(
        app.table(&crate::app::ObjRef::new(2, "shop", "", "customers"))
            .is_some()
    );
    assert!(app.table(&crate::app::ObjRef::new(2, "shop", "", "products")).is_some());
    let names = app.completion_names();
    assert!(names.iter().any(|(n, k)| n == "email" && *k == "column"));
}

fn click_first_data_cell(h: &mut Harness<'static, App>) {
    if let Some(Tab::Data(d)) = h.state_mut().tabs.iter_mut().find(|t| matches!(t, Tab::Data(_))) {
        d.cursor = Some((0, 0));
    }
    steps(h, 2);
}

fn cursor(h: &Harness<'static, App>) -> Option<(usize, usize)> {
    match h.state().active_tab() {
        Some(Tab::Data(d)) => d.cursor,
        _ => None,
    }
}

#[test]
fn tab_moves_the_cell_cursor_without_editing() {
    let mut h = harness("main");
    settle(&mut h);
    click_first_data_cell(&mut h);
    h.key_press(Key::Tab);
    steps(&mut h, 2);
    assert_eq!(cursor(&h), Some((0, 1)));
    h.key_press_modifiers(egui::Modifiers::SHIFT, Key::Tab);
    steps(&mut h, 2);
    assert_eq!(cursor(&h), Some((0, 0)));
    assert!(matches!(h.state().active_tab(), Some(Tab::Data(d)) if d.editing.is_none()));
}

#[test]
fn the_cell_editor_fits_into_its_row() {
    let mut h = harness("main");
    // The app's spacing: its controls are higher than a grid row.
    crate::theme::install(&h.ctx, ThemeMode::Dark);
    settle(&mut h);
    click_first_data_cell(&mut h);
    h.key_press(Key::ArrowRight);
    steps(&mut h, 1);
    h.key_press(Key::Enter);
    steps(&mut h, 3);
    let focused = h.ctx.memory(|m| m.focused());
    let rect = focused.and_then(|id| h.ctx.read_response(id)).map(|r| r.rect);
    let height = rect.map_or(f32::MAX, |r| r.height());
    assert!(height <= crate::grid::ROW_H, "editor is {height} high");
}

#[test]
fn a_dragged_tab_moves_and_stays_active() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness("main");
    steps(&mut h, 2);
    h.state_mut().run("query.new");
    h.state_mut().run("query.new");
    steps(&mut h, 2);
    let titles = |h: &Harness<'static, App>| h.state().tabs.iter().map(Tab::title).collect::<Vec<_>>();
    let before = titles(&h);
    let active = before.get(h.state().active).cloned();
    let n = before.len();
    h.state_mut().move_tab(0, n);
    assert_eq!(titles(&h).last(), before.first());
    assert_eq!(titles(&h).get(h.state().active).cloned(), active);
    h.state_mut().move_tab(n - 1, 0);
    assert_eq!(titles(&h), before);

    // With the mouse: the first tab onto the right end of the bar.
    steps(&mut h, 2);
    let from = h.get_by_label(&tab_label(&h, 0)).rect().center();
    let to = h.get_by_label(&tab_label(&h, n - 1)).rect().right_center();
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    steps(&mut h, 1);
    h.event(egui::Event::PointerMoved(to));
    steps(&mut h, 2);
    h.event(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    steps(&mut h, 2);
    assert_eq!(titles(&h).last(), before.first(), "the dragged tab is last now");
}

fn tab_label(h: &Harness<'static, App>, i: usize) -> String {
    let app = h.state();
    app.tabs.get(i).map_or_else(String::new, |t| match app.conn(t.conn()) {
        Some(c) => format!("{} ({})", t.title(), c.name),
        None => t.title(),
    })
}

#[test]
fn the_where_field_suggests_columns_and_tab_or_enter_takes_the_first() {
    let mut h = harness("main");
    steps(&mut h, 2);
    h.state_mut().run("data.filter");
    steps(&mut h, 2);
    let filter = |h: &Harness<'static, App>| data_tab(h).map(|d| d.filter.clone()).unwrap_or_default();
    let offered = |h: &Harness<'static, App>| {
        data_tab(h)
            .and_then(|d| d.completion.as_ref())
            .and_then(|c| c.items.first())
            .map(|(n, _)| n.clone())
    };
    let columns: Vec<String> = data_tab(&h)
        .and_then(|d| d.rows.as_ref())
        .map(|rs| rs.columns.clone())
        .unwrap_or_default();
    let column = columns.get(1).cloned().unwrap_or_default();
    let typed: String = column.chars().take(2).collect();
    h.event(egui::Event::Text(typed.clone()));
    steps(&mut h, 2);
    let first = offered(&h).unwrap_or_default();
    assert!(columns.contains(&first), "a column is offered for {typed:?}: {first:?}");
    h.key_press(Key::Tab);
    steps(&mut h, 2);
    assert_eq!(filter(&h), first);
    assert_eq!(offered(&h), None);

    // Typing goes on in the same field; Enter takes the suggestion, the next Enter applies.
    h.event(egui::Event::Text(" IS NOT NU".into()));
    steps(&mut h, 2);
    assert_eq!(offered(&h).as_deref(), Some("NULL"));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    let text = format!("{first} IS NOT NULL");
    assert_eq!(filter(&h), text);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert_eq!(data_tab(&h).map(|d| d.applied_filter.clone()), Some(text));
}

#[test]
fn typing_in_the_sql_editor_suggests_names_and_tab_takes_one() {
    let mut h = harness("main");
    steps(&mut h, 2);
    h.state_mut().run("query.new");
    steps(&mut h, 2);
    let query = |h: &Harness<'static, App>| match h.state().active_tab() {
        Some(Tab::Query(q)) => Some((q.text.clone(), q.completion.is_some())),
        _ => None,
    };
    use egui_kittest::kittest::Queryable;
    h.get_by_label("SQL editor").focus();
    steps(&mut h, 2);
    h.event(egui::Event::Text("SELE".into()));
    steps(&mut h, 2);
    assert_eq!(query(&h), Some(("SELE".into(), true)));
    h.key_press(Key::Tab);
    steps(&mut h, 2);
    assert_eq!(query(&h), Some(("SELECT".into(), false)));
}

#[test]
fn the_er_diagram_shows_every_table_and_a_double_click_or_enter_opens_it() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness("main");
    steps(&mut h, 2);
    h.state_mut().run("db.diagram");
    steps(&mut h, 2);
    settle(&mut h);
    let tables = |h: &Harness<'static, App>| match h.state().active_tab() {
        Some(Tab::Diagram(d)) => d.data.as_ref().map(|d| d.tables.len()),
        _ => None,
    };
    assert_eq!(tables(&h), Some(5));

    // Dragging moves the box only.
    let before = h.get_by_label("Table products").rect();
    let from = before.center();
    let to = from + egui::vec2(40.0, 30.0);
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    steps(&mut h, 1);
    h.event(egui::Event::PointerMoved(to));
    steps(&mut h, 2);
    h.event(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    steps(&mut h, 2);
    let after = h.get_by_label("Table products").rect();
    assert!((after.min - before.min).length() > 20.0, "{before:?} {after:?}");

    h.get_by_label("Table products").focus();
    steps(&mut h, 2);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert_eq!(data_tab(&h).map(|d| d.obj.table.clone()), Some("products".into()));
}

#[test]
fn enter_confirms_the_password_dialogs() {
    // The demo session has no vault: unlocking answers with an error, which shows that it ran.
    let mut h = harness("main");
    h.state_mut().dialog = Some(Dialog::VaultUnlock {
        conn: None,
        master: String::new(),
        error: None,
    });
    steps(&mut h, 3);
    h.event(egui::Event::Text("master-pw".into()));
    steps(&mut h, 2);
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::VaultUnlock { error: Some(_), .. })),
        "Enter should try to unlock"
    );

    for scene in ["password", "sshpassword", "savequery"] {
        let mut h = harness(scene);
        steps(&mut h, 3);
        assert!(h.state().dialog.is_some(), "{scene}: dialog open");
        h.key_press(Key::Enter);
        steps(&mut h, 2);
        assert!(h.state().dialog.is_none(), "{scene}: Enter should confirm");
    }
}

#[test]
fn tab_leaves_the_field_of_a_password_dialog() {
    // Field, Unlock, Cancel: Enter on Cancel closes; Unlock would keep the dialog with an error.
    let mut h = harness("main");
    h.state_mut().dialog = Some(Dialog::VaultUnlock {
        conn: None,
        master: String::new(),
        error: None,
    });
    steps(&mut h, 3);
    for _ in 0..2 {
        h.key_press(Key::Tab);
        steps(&mut h, 2);
    }
    h.event(egui::Event::Text("zz".into()));
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::VaultUnlock { master, .. }) if master.is_empty()),
        "the field should have lost the focus"
    );
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(h.state().dialog.is_none(), "Cancel by keyboard");

    // Opened again, the field has the focus again.
    h.state_mut().dialog = Some(Dialog::VaultUnlock {
        conn: None,
        master: String::new(),
        error: None,
    });
    steps(&mut h, 3);
    h.event(egui::Event::Text("zz".into()));
    steps(&mut h, 2);
    assert!(matches!(&h.state().dialog, Some(Dialog::VaultUnlock { master, .. }) if master == "zz"));
}

#[cfg(target_os = "macos")]
#[test]
fn the_fonts_have_the_mac_key_symbols() {
    let mut h = harness("main");
    crate::theme::install(&h.ctx, ThemeMode::Dark);
    steps(&mut h, 3);
    let font = egui::FontId::proportional(13.0);
    assert!(h.ctx.fonts_mut(|f| f.has_glyphs(&font, "⌘⇧⌃")));
}

/// A SQLite connection needs a name and a file, nothing else; it opens the real file.
#[test]
fn a_sqlite_file_is_added_through_the_dialog_and_opened() {
    use egui_kittest::kittest::Queryable;
    let file = std::env::temp_dir().join(format!("dbcraft-ui-{}.sqlite", std::process::id()));
    // An empty file is an empty database.
    assert!(std::fs::write(&file, b"").is_ok());
    let mut h = harness("sqlite");
    steps(&mut h, 3);
    assert!(h.query_by_label("Database file").is_some());
    assert!(h.query_by_label("Host").is_none(), "a file has no server");
    assert!(h.query_by_label("TLS").is_none());
    if let Some(Dialog::Connection(f)) = &mut h.state_mut().dialog {
        f.file = file.to_string_lossy().into_owned();
    }
    steps(&mut h, 2);
    h.get_by_label("Save").click();
    steps(&mut h, 3);
    let app = h.state_mut();
    let id = app.s.conns.iter().find(|c| c.name == "Notes").map(|c| c.id);
    assert!(id.is_some(), "the connection was saved");
    let id = id.unwrap_or_default();
    app.connect(id);
    for _ in 0..200 {
        app.pump();
        if app.s.is_open(id) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.s.is_open(id), "the file opens");
    app.tree_sel = Some(format!("c/{id}"));
    assert!(!app.enabled("db.new"), "one file: no databases to create");
    steps(&mut h, 3);
    // Without statistics the number of rows is unknown: paging must still work.
    let app = h.state_mut();
    let setup = [
        "CREATE TABLE many (id INTEGER PRIMARY KEY)",
        "INSERT INTO many WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500) SELECT i FROM n",
    ];
    for sql in setup {
        let r = app
            .s
            .execute("query.run", &serde_json::json!({"conn": id, "db": "main", "sql": sql}));
        let req = r
            .ok()
            .and_then(|r| r.get("request").and_then(serde_json::Value::as_u64));
        assert!(
            req.is_some_and(|r| app.s.wait(r, std::time::Duration::from_secs(10)).is_ok()),
            "{sql}"
        );
    }
    app.open_data(crate::app::ObjRef::new(id, "main", "", "many"));
    let rows = |app: &App| match app.active_tab() {
        Some(Tab::Data(d)) => d.page_rows(),
        _ => 0,
    };
    for want in [1000, 500] {
        for _ in 0..500 {
            h.state_mut().pump();
            h.step();
            if rows(h.state()) == want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(rows(h.state()), want);
        if want == 1000 {
            h.get_by_label("Next page").click();
        }
    }
    drop(h);
    let _ = std::fs::remove_file(&file);
}

#[test]
fn a_restart_for_an_update_asks_about_unsaved_changes_and_can_be_cancelled() {
    let mut h = harness("edits");
    steps(&mut h, 3);
    let app = h.state_mut();
    app.s.update.install = dbcraft_engine::InstallStatus::Ready;
    app.restart_for_update();
    assert!(matches!(app.dialog, Some(Dialog::Unsaved { .. })), "it asks first");
    assert!(!app.quit_requested);
    steps(&mut h, 2);
    h.key_press(Key::Escape);
    steps(&mut h, 3);
    let app = h.state();
    assert!(app.dialog.is_none() && !app.quit_requested);
    assert!(!app.restart_pending, "no restart later by surprise");
}

#[test]
fn the_update_question_has_no_default_answer() {
    let mut h = harness("updateconsent");
    steps(&mut h, 3);
    h.key_press(Key::Enter);
    steps(&mut h, 3);
    assert!(matches!(h.state().dialog, Some(Dialog::UpdateConsent)));
    assert_eq!(h.state().s.update.prefs.consent, None);
}

/// The demo databases are alike: compare them for real, then pretend the source had one more
/// column and apply that, through the engine, to the production demo connection.
#[test]
fn structure_comparison_reads_and_applies_through_the_engine() {
    use crate::compare::{Comparison, Side};
    let mut h = harness("main");
    let app = h.state_mut();
    app.connect(1);
    app.pump();
    app.open_compare();
    let index = app.active;
    if let Some(Tab::Compare(c)) = app.tabs.get_mut(index) {
        c.source = Side {
            conn: Some(2),
            db: "shop".into(),
        };
        c.target = Side {
            conn: Some(1),
            db: "shop".into(),
        };
    }
    app.start_compare(index);
    app.pump();
    let Some(Tab::Compare(c)) = app.tabs.get_mut(index) else {
        assert!(app.tabs.is_empty(), "comparison tab gone");
        return;
    };
    assert_eq!(c.error, None);
    assert!(c.result.as_ref().is_some_and(|r| !r.tables.is_empty()));
    if let Some(r) = c.result.take() {
        let mut source = r.source.clone();
        for t in source.iter_mut().take(1) {
            let mut extra = t.columns.first().cloned().unwrap_or_default();
            extra.name = "added".into();
            extra.pk = false;
            extra.auto = false;
            t.columns.push(extra);
        }
        c.show(Comparison::new(source, r.target, r.dialect));
    }
    app.apply_compare();
    app.pump();
    let Some(Tab::Compare(c)) = app.tabs.get(index) else {
        return;
    };
    assert_eq!(c.error, None);
    let report = c.report.as_ref().map(|r| (r.done, r.total, r.failed.clone()));
    assert_eq!(report, Some((1, 1, None)));
}

/// What was compared is not what the target looks like now: nothing may run.
#[test]
fn structure_comparison_does_not_apply_to_a_changed_target() {
    let mut h = harness("compare");
    let app = h.state_mut();
    app.connect(1);
    app.pump();
    app.apply_compare();
    app.pump();
    let Some(Tab::Compare(c)) = app.active_tab() else {
        assert!(app.tabs.is_empty(), "comparison tab gone");
        return;
    };
    assert!(c.error.is_some());
    assert!(c.report.is_none() && c.apply_req.is_none());
}

/// The whole way through the window on a real server (`DBCRAFT_TEST_MYSQL`): compare, apply,
/// compare again. The demo connections cannot stream rows.
#[test]
fn data_comparison_applies_and_compares_again_on_a_server() -> Result<(), String> {
    use crate::compare::Side;
    use dbcraft_core::{ConnConfig, DbKind, TlsMode};
    let Ok(url) = std::env::var("DBCRAFT_TEST_MYSQL") else {
        return Ok(());
    };
    // mysql://user:password@host:port/database
    let (auth, server) = url
        .split_once("://")
        .and_then(|(_, rest)| rest.rsplit_once('@'))
        .ok_or("URL")?;
    let (user, password) = auth.split_once(':').ok_or("URL")?;
    let (host, port) = server.split('/').next().and_then(|h| h.split_once(':')).ok_or("URL")?;
    let mut config = ConnConfig::new(0, "server", DbKind::MariaDb, host, user);
    config.port = port.parse().map_err(|_| "port")?;
    config.tls = TlsMode::Required;

    let mut app = App::new(dbcraft_engine::Session::new(), ThemeMode::Dark, Lang::En);
    let run = |app: &mut App, id: &str, p| app.s.execute(id, &p).map_err(|e| format!("{id}: {e}"));
    run(&mut app, "conn.save", serde_json::json!({ "config": config }))?;
    run(
        &mut app,
        "conn.connect",
        serde_json::json!({"conn": 1, "password": password}),
    )?;
    app.pump();
    let (from, to) = ("dbcraft_dump_ui_a", "dbcraft_dump_ui_b");
    let mut server = dbcraft_driver::connect(&config, Some(password)).map_err(|e| e.message)?;
    let mut sql = |db: &str, text: &str| {
        server
            .execute(db, text, &[], &Default::default(), &dbcraft_driver::CancelToken::new())
            .map_err(|e| format!("{text}: {}", e.message))
    };
    for db in [from, to] {
        sql("", &format!("DROP DATABASE IF EXISTS {db}"))?;
        sql("", &format!("CREATE DATABASE {db}"))?;
        sql(db, "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, v INT NOT NULL)")?;
    }
    sql(from, "INSERT INTO t VALUES (1, 10), (2, 20)")?;
    sql(to, "INSERT INTO t VALUES (2, 0), (3, 30)")?;

    app.open_data_sync();
    let index = app.active;
    if let Some(Tab::DataSync(c)) = app.tabs.get_mut(index) {
        c.source = Side {
            conn: Some(1),
            db: from.into(),
        };
        c.target = Side {
            conn: Some(1),
            db: to.into(),
        };
    }
    app.start_data_compare(index);
    let mut h = Harness::builder()
        .with_size((1440.0, 900.0))
        .build_ui_state(|ui, app: &mut App| app.show(ui), app);
    let wait = |h: &mut Harness<'static, App>, done: &dyn Fn(&crate::datasync::DataSyncTab) -> bool| {
        for _ in 0..1000 {
            h.state_mut().pump();
            h.step();
            if matches!(h.state().active_tab(), Some(Tab::DataSync(c)) if done(c)) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err("the job did not finish".to_string())
    };
    wait(&mut h, &|c| c.result.is_some())?;
    let Some(Tab::DataSync(c)) = h.state().active_tab() else {
        return Err("tab gone".into());
    };
    // New and changed rows ticked, the deletion not.
    assert_eq!(c.takes, [[true, true, false]]);
    h.state_mut().start_data_sync();
    wait(&mut h, &|c| c.report.is_some() && c.result.is_some())?;
    let Some(Tab::DataSync(c)) = h.state().active_tab() else {
        return Err("tab gone".into());
    };
    assert!(c.report.as_ref().is_some_and(|(r, _)| r.changed == [1, 1, 0]));
    let left = c
        .result
        .as_ref()
        .and_then(|r| r.tables.first())
        .and_then(|t| t.result.as_ref().ok());
    assert_eq!(left.map(|d| d.counts), Some([0, 0, 1]));
    for db in [from, to] {
        sql("", &format!("DROP DATABASE {db}"))?;
    }
    Ok(())
}
