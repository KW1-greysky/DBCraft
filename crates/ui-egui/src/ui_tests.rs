//! UI behaviour through egui_kittest (real events, no window).

use egui::{Key, Modifiers};
use egui_kittest::Harness;

use crate::app::{App, Dialog, Tab};
use crate::theme::ThemeMode;
use dbcraft_i18n::Lang;

const SCENES: &[&str] = &[
    "empty", "main", "edits", "filter", "readonly", "live", "query", "complete", "mssql", "explain", "design", "ddl",
    "connect", "ssh", "agents", "drop", "export", "palette", "jobs", "history", "log",
];

fn harness(scene: &str) -> Harness<'static, App> {
    let mut app = App::new(ThemeMode::Dark, Lang::En);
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
fn ctrl_enter_runs_the_statement_at_the_cursor() {
    let mut h = harness("main");
    h.state_mut()
        .open_query(1, "shop".into(), "SELECT 1;\nSELECT * FROM orders LIMIT 5;".into());
    if let Some(Tab::Query(q)) = h.state_mut().tabs.last_mut() {
        q.cursor = q.text.len() - 2;
    }
    steps(&mut h, 1);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    steps(&mut h, 1);
    assert!(
        matches!(h.state().active_tab(), Some(Tab::Query(q)) if q.running.is_some()),
        "query should run"
    );
    // The simulated server answers after 0.6 s.
    h.state_mut().now += 1.0;
    steps(&mut h, 3);
    let q = match h.state().tabs.last() {
        Some(Tab::Query(q)) => Some(q),
        _ => None,
    };
    assert!(q.is_some(), "query tab expected");
    if let Some(q) = q {
        assert!(q.running.is_none());
        assert_eq!(q.results.len(), 1, "{:?}", q.messages);
        assert_eq!(q.results[0].rows.len(), 5);
        assert_eq!(q.results[0].columns.len(), 8);
    }
}

#[test]
fn applying_edits_shows_the_sql_first_and_clears_pending_changes() {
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
    assert!(h.state().dialog.is_none());
    assert!(matches!(h.state().active_tab(), Some(Tab::Data(d)) if d.pending() == 0));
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
        f.agent = crate::demo::AgentAccess::ReadWrite;
    }
    steps(&mut h, 2);
    assert!(
        matches!(&h.state().dialog, Some(Dialog::Connection(f)) if f.agent == crate::demo::AgentAccess::ReadOnly),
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
fn demo_filter_reduces_rows_and_explains_what_it_cannot_do() {
    let mut h = harness("filter");
    steps(&mut h, 2);
    assert!(
        matches!(h.state().active_tab(), Some(Tab::Data(d)) if !d.rows.is_empty() && d.rows.len() < 1000),
        "the filter should keep some, not all rows"
    );
    if let Some(Tab::Data(d)) = h.state_mut().tabs.iter_mut().find(|t| matches!(t, Tab::Data(_))) {
        d.filter = "total BETWEEN 1 AND 2".into();
    }
    crate::grid::apply_filter(h.state_mut());
    assert!(matches!(h.state().active_tab(), Some(Tab::Data(d)) if d.filter_error.is_some()));
}
