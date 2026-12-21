//! Jobs (export, import, dump, SQL file) against the demo session.

use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::jobs::{JobId, JobState};
use crate::{Session, demo};

type T = Result<(), String>;

pub(crate) fn exec(s: &mut Session, id: &str, p: Json) -> Result<Json, String> {
    s.execute(id, &p).map_err(|e| format!("{id}: {e}"))
}

/// Start a job command and wait until the job ended.
pub(crate) fn job(s: &mut Session, id: &str, p: Json) -> Result<JobState, String> {
    let r = exec(s, id, p)?;
    let j = r
        .get("job")
        .and_then(Json::as_u64)
        .ok_or(format!("{id}: no job in {r}"))?;
    wait_job(s, j)
}

fn wait_job(s: &mut Session, j: JobId) -> Result<JobState, String> {
    let start = Instant::now();
    loop {
        s.tick();
        let state = s.jobs.get(j).map(|x| x.state.clone()).ok_or("job gone")?;
        if !state.is_active() {
            return Ok(state);
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!("job {j} still {state:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn read(p: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| e.to_string())
}

#[test]
fn export_table_to_csv_json_and_sql() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let csv = dir.path().join("orders.csv");
    let state = job(
        &mut s,
        "export.run",
        json!({"conn": 1, "db": "shop", "table": "orders", "path": csv, "format": "csv", "delimiter": ";", "bom": true}),
    )?;
    assert_eq!(state, JobState::Done);
    let text = read(&csv)?;
    assert!(
        text.starts_with("\u{FEFF}id;"),
        "BOM and header: {}",
        text.get(..40).unwrap_or("")
    );
    let lines = text.lines().count();
    assert!(lines > 10, "rows written: {lines}");
    let info = s.jobs.list.first().cloned().ok_or("no job")?;
    assert!(
        info.summary.contains(&format!("{} rows", lines - 1)),
        "{}",
        info.summary
    );
    assert!(!dir.path().join("orders.csv.part").exists());

    // An existing file is not overwritten without asking.
    let r = exec(
        &mut s,
        "export.run",
        json!({"conn": 1, "db": "shop", "table": "orders", "path": csv, "format": "json"}),
    )?;
    assert_eq!(r.get("exists"), Some(&json!(true)));
    let json_path = dir.path().join("o.json");
    let state = job(
        &mut s,
        "export.run",
        json!({"conn": 1, "db": "shop", "table": "orders", "path": json_path, "format": "json", "where": "id <= 3", "orderBy": "id"}),
    )?;
    assert_eq!(state, JobState::Done);
    let parsed: Json = serde_json::from_str(&read(&json_path)?).map_err(|e| e.to_string())?;
    assert_eq!(parsed.as_array().map(Vec::len), Some(3));

    let sql_path = dir.path().join("o.sql");
    let state = job(
        &mut s,
        "export.run",
        json!({"conn": 3, "db": "ErpShop", "schema": "dbo", "table": "orders", "path": sql_path, "format": "sql", "rowsPerStatement": 5}),
    )?;
    assert_eq!(state, JobState::Done);
    let text = read(&sql_path)?;
    assert!(
        text.contains("INSERT INTO [dbo].[orders] ("),
        "{}",
        text.get(..200).unwrap_or("")
    );
    Ok(())
}

#[test]
fn query_export_is_read_only_and_jobs_report_failures() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let p = dir.path().join("x.csv");
    let refused = exec(
        &mut s,
        "export.run",
        json!({"conn": 1, "db": "shop", "sql": "DELETE FROM orders", "path": p, "format": "csv"}),
    );
    assert!(refused.is_err());
    let state = job(
        &mut s,
        "export.run",
        json!({"conn": 1, "db": "shop", "sql": "SELECT * FROM no_such_table", "path": p, "format": "csv"}),
    )?;
    assert!(matches!(state, JobState::Failed(_)), "{state:?}");
    assert!(!p.exists() && !dir.path().join("x.csv.part").exists(), "no half file");
    // A folder that does not exist is refused at once.
    let missing = dir.path().join("nope").join("x.csv");
    assert!(
        exec(
            &mut s,
            "export.run",
            json!({"conn": 1, "db": "shop", "table": "orders", "path": missing, "format": "csv"})
        )
        .is_err()
    );
    let list = exec(&mut s, "job.list", json!({}))?;
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    exec(&mut s, "job.clear", json!({}))?;
    assert!(s.jobs.list.is_empty());
    Ok(())
}

#[test]
fn at_most_two_jobs_run_and_queued_ones_can_be_cancelled() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let mut ids = Vec::new();
    for i in 0..4 {
        let p = dir.path().join(format!("{i}.json"));
        let r = exec(
            &mut s,
            "export.run",
            json!({"conn": 1, "db": "shop", "table": "orders", "path": p, "format": "json"}),
        )?;
        ids.push(r.get("job").and_then(Json::as_u64).ok_or("no job")?);
    }
    let running = s.jobs.list.iter().filter(|j| j.state == JobState::Running).count();
    assert!(running <= crate::jobs::MAX_RUNNING, "{running} running");
    let last = *ids.last().ok_or("no ids")?;
    let r = exec(&mut s, "job.cancel", json!({"job": last}))?;
    assert_eq!(r.get("cancelled"), Some(&json!(true)));
    for id in &ids {
        wait_job(&mut s, *id)?;
    }
    assert_eq!(s.jobs.get(last).map(|j| j.state.clone()), Some(JobState::Cancelled));
    assert!(!dir.path().join("3.json").exists());
    assert_eq!(s.jobs.list.iter().filter(|j| j.state == JobState::Done).count(), 3);
    Ok(())
}
