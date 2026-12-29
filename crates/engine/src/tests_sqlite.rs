//! SQLite from end to end: the commands the GUI, CLI and MCP use, on real files.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dbcraft_core::{AgentAccess, ConnConfig, DbKind};
use serde_json::{Value as Json, json};

use crate::agent::{Agent, AgentSource};
use crate::jobs::JobState;
use crate::tests_jobs::{exec, job};
use crate::{ReqState, Session};

type T = Result<(), String>;

fn empty_file(path: &Path) -> T {
    // An empty file is a valid empty database.
    std::fs::write(path, b"").map_err(|e| e.to_string())
}

fn session(file: &Path) -> Result<Session, String> {
    let mut s = Session::new();
    let mut c = ConnConfig::new(0, "file", DbKind::Sqlite, "", "");
    c.file = file.display().to_string();
    exec(&mut s, "conn.save", json!({ "config": c }))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    Ok(s)
}

/// Run a command that queues a request and wait for it.
fn request(s: &mut Session, id: &str, p: Json) -> Result<ReqState, String> {
    let r = exec(s, id, p)?;
    let req = r
        .get("request")
        .and_then(Json::as_u64)
        .ok_or(format!("{id}: no request in {r}"))?;
    s.wait(req, Duration::from_secs(20))
        .map(Clone::clone)
        .map_err(|e| e.to_string())
}

fn sql(s: &mut Session, text: &str) -> Result<String, String> {
    let state = request(s, "query.run", json!({"conn": 1, "sql": text}))?;
    Ok(format!("{state:?}"))
}

fn describe(s: &mut Session, table: &str) -> T {
    request(s, "table.describe", json!({"conn": 1, "db": "main", "table": table})).map(drop)
}

/// Finished, and every statement went through.
fn succeeded(state: &ReqState) -> bool {
    matches!(state, ReqState::Done(_)) && !format!("{state:?}").contains("Err(")
}

const SCHEMA: &str = "
CREATE TABLE people (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, age INTEGER, password TEXT);
CREATE TABLE pets (id INTEGER PRIMARY KEY, owner INTEGER REFERENCES people (id) ON DELETE CASCADE, name TEXT);
CREATE INDEX pets_owner ON pets (owner);
CREATE VIEW names AS SELECT name FROM people;
CREATE TRIGGER trim_name AFTER INSERT ON pets BEGIN UPDATE pets SET name = trim(name) WHERE id = new.id; END;
INSERT INTO people (name, age, password) VALUES ('Ada; O''Hara', 36, 'pw1'), ('Bo', NULL, 'pw2');
INSERT INTO pets VALUES (1, 1, ' rex '), (2, 1, x'00ff');
";

struct Db {
    dir: tempfile::TempDir,
    file: PathBuf,
}

fn db() -> Result<Db, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let file = dir.path().join("zoo.db");
    empty_file(&file)?;
    let mut s = session(&file)?;
    let state = request(&mut s, "query.run", json!({"conn": 1, "sql": SCHEMA}))?;
    assert!(succeeded(&state), "{state:?}");
    Ok(Db { dir, file })
}

#[test]
fn a_dump_restores_the_same_database() -> T {
    let db = db()?;
    let mut s = session(&db.file)?;
    let dump = db.dir.path().join("zoo.sql");
    let state = job(&mut s, "dump.run", json!({"conn": 1, "db": "main", "path": dump}))?;
    assert_eq!(state, JobState::Done);
    let text = std::fs::read_to_string(&dump).map_err(|e| e.to_string())?;
    assert!(text.contains("PRAGMA foreign_keys=OFF"), "{text}");
    assert!(!text.contains("NOT DUMPED"), "{text}");

    let copy = db.dir.path().join("copy.db");
    empty_file(&copy)?;
    let mut t = session(&copy)?;
    let state = job(&mut t, "sqlfile.run", json!({"conn": 1, "db": "main", "path": dump}))?;
    assert_eq!(state, JobState::Done);
    let again = db.dir.path().join("again.sql");
    let state = job(&mut t, "dump.run", json!({"conn": 1, "db": "main", "path": again}))?;
    assert_eq!(state, JobState::Done);
    let strip = |p: &Path| {
        std::fs::read_to_string(p).map_err(|e| e.to_string()).map(|t| {
            t.lines()
                .filter(|l| !l.starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    assert_eq!(strip(&dump)?, strip(&again)?);

    // Neither a dump nor an export may land on an open database file.
    for target in [db.file.clone(), PathBuf::from(format!("{}-wal", db.file.display()))] {
        let p = json!({"conn": 1, "db": "main", "path": target, "overwrite": true});
        assert!(exec(&mut s, "dump.run", p).is_err(), "{}", target.display());
    }
    Ok(())
}

#[test]
fn the_grid_changes_rows_and_the_designer_the_table() -> T {
    let db = db()?;
    let mut s = session(&db.file)?;
    describe(&mut s, "people")?;
    let target = json!({"conn": 1, "db": "main", "table": "people"});
    let apply = |changes: Json| {
        let mut p = target.clone();
        p["changes"] = changes;
        p
    };
    let state = request(
        &mut s,
        "data.apply",
        apply(json!({"updates": [{"key": {"id": 2}, "set": {"age": "41"}}]})),
    )?;
    assert!(succeeded(&state), "{state:?}");
    // Text in a number column is refused instead of stored.
    let text = apply(json!({"updates": [{"key": {"id": 2}, "set": {"age": "old"}}]}));
    assert!(exec(&mut s, "data.apply", text).is_err());

    let path = dbcraft_core::ObjectPath::new("main", "", "people");
    let info = serde_json::to_value(s.table(1, &path).ok_or("not described")?).map_err(|e| e.to_string())?;
    let mut columns = info["columns"].clone();
    for c in columns.as_array_mut().ok_or("columns")? {
        c["was"] = c["name"].clone();
    }
    columns[2]["ty"] = json!("TEXT");
    let design = json!({
        "path": info["path"], "columns": columns,
        "indexes": [], "foreignKeys": info["foreignKeys"], "checks": [], "comment": "",
    });
    let mut p = target.clone();
    p["design"] = design;
    p["preview"] = json!(true);
    let preview = exec(&mut s, "table.alter", p.clone())?;
    assert_eq!(preview["rebuild"], json!(true), "{preview}");
    assert_eq!(preview["problems"], json!([]), "{preview}");
    p["preview"] = json!(false);
    let state = request(&mut s, "table.alter", p)?;
    assert!(succeeded(&state), "{state:?}");
    let out = sql(
        &mut s,
        "SELECT typeof(age), (SELECT count(*) FROM pets) FROM people WHERE id = 2",
    )?;
    assert!(out.starts_with("Done") && !out.contains("Err("), "{out}");

    // A referenced table is not dropped: its pets would go with it.
    let drop = json!({"conn": 1, "db": "main", "table": "people", "confirmed": true});
    let state = request(&mut s, "table.drop", drop)?;
    assert!(format!("{state:?}").contains("reference"), "{state:?}");
    let count = sql(&mut s, "SELECT count(*) FROM pets")?;
    assert!(count.contains("Int(2)"), "{count}");
    assert!(exec(&mut s, "db.create", json!({"conn": 1, "name": "x"})).is_err());
    Ok(())
}

#[test]
fn an_import_refuses_text_in_number_columns() -> T {
    let db = db()?;
    let mut s = session(&db.file)?;
    let csv = db.dir.path().join("people.csv");
    std::fs::write(&csv, "name,age\nCy,7\nDi,many\n").map_err(|e| e.to_string())?;
    describe(&mut s, "people")?;
    let state = job(
        &mut s,
        "import.run",
        json!({"conn": 1, "db": "main", "table": "people", "path": csv}),
    )?;
    assert!(matches!(&state, JobState::Failed(e) if e.contains("many")), "{state:?}");
    Ok(())
}

#[test]
fn agents_get_rows_without_secrets_and_cannot_write() -> T {
    let db = db()?;
    let mut c = ConnConfig::new(1, "file", DbKind::Sqlite, "", "");
    c.file = db.file.display().to_string();
    c.agent = AgentAccess::ReadOnly;
    let agent = Agent::new(AgentSource::Fixed(vec![c]));
    let call = |tool: &str, args: Json| agent.call(tool, &args, &dbcraft_driver::CancelToken::new());
    let rows = call(
        "query",
        json!({"connection": "file", "sql": "SELECT name, age FROM people ORDER BY id"}),
    )?;
    assert!(rows.to_string().contains("Bo"), "{rows}");
    for sql in [
        "SELECT password FROM people",
        "SELECT p.'password' AS x FROM people p",
        "DELETE FROM people",
    ] {
        assert!(
            call("query", json!({"connection": "file", "sql": sql})).is_err(),
            "{sql}"
        );
    }
    let preview = call("preview_table", json!({"connection": "file", "table": "people"}))?;
    assert!(!preview.to_string().contains("pw1"), "{preview}");
    let plan = call(
        "explain",
        json!({"connection": "file", "sql": "SELECT name FROM people WHERE id = 1"}),
    )?;
    assert!(plan.to_string().contains("people"), "{plan}");
    Ok(())
}

/// SQLite ends a transaction on its own when a writing statement in it is cancelled; what
/// follows must not run in autocommit while the tab still shows a transaction.
#[test]
fn a_transaction_that_ended_is_noticed() -> T {
    let db = db()?;
    let mut s = session(&db.file)?;
    let session_id = exec(&mut s, "session.new", json!({"conn": 1}))?;
    let id = session_id["session"].clone();
    let run = |s: &mut Session, text: &str| {
        request(
            s,
            "query.run",
            json!({"conn": 1, "session": id, "autocommit": false, "sql": text}),
        )
    };
    let state = run(&mut s, "DELETE FROM pets WHERE id = 1")?;
    assert!(succeeded(&state), "{state:?}");
    assert_eq!(s.open_transactions(1).len(), 1);
    let state = run(&mut s, "ROLLBACK")?;
    assert!(succeeded(&state), "{state:?}");
    let start = std::time::Instant::now();
    while !s.open_transactions(1).is_empty() && start.elapsed() < Duration::from_secs(5) {
        s.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(s.open_transactions(1).is_empty());
    Ok(())
}
