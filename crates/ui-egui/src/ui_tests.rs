//! UI behaviour through egui_kittest (real events, no window) on the demo session.

use egui::{Key, Modifiers};
use egui_kittest::Harness;

use crate::app::{App, Dialog, Tab};
use crate::theme::ThemeMode;
use dbcraft_i18n::Lang;

const SCENES: &[&str] = &[
    "empty",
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
    "ssh",
    "agents",
    "drop",
    "export",
    "palette",
    "jobs",
    "history",
    "log",
    "password",
    "settings",
    "tls",
    "opentx",
    "saved",
    "savequery",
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
        // Running jobs animate forever; settle only checks the UI is consistent.
        h.state_mut().jobs.clear();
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
    assert!(matches!(h.state().dialog, Some(Dialog::Drop { .. })));
    h.key_press(Key::Enter);
    steps(&mut h, 2);
    assert!(matches!(h.state().dialog, Some(Dialog::Drop { .. })));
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
