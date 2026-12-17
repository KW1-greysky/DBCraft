//! UI behaviour through egui_kittest (real events, no window) on the demo session.

use egui::{Key, Modifiers};
use egui_kittest::Harness;

use crate::app::{App, Dialog, Tab};
use crate::theme::ThemeMode;
use dbcraft_i18n::Lang;

const SCENES: &[&str] = &[
    "empty", "main", "edits", "filter", "readonly", "live", "query", "complete", "mssql", "explain", "design", "ddl",
    "connect", "ssh", "agents", "drop", "export", "palette", "jobs", "history", "log", "password", "settings", "tls",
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
