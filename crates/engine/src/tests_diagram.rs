//! The kept state of ER diagrams: encrypted on disk, updated when the database changed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dbcraft_core::{ConnConfig, DbKind};
use serde_json::json;

use crate::diagram_cache::Place;
use crate::local_key::KeySource;
use crate::store::Store;
use crate::tests_jobs::exec;
use crate::{Opening, ReqState, Session};

type T = Result<(), String>;

const KEY: [u8; 32] = [7; 32];

struct Setup {
    dir: tempfile::TempDir,
    config: PathBuf,
    db: PathBuf,
}

fn setup() -> Result<Setup, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (config, db) = (dir.path().join("config"), dir.path().join("shop.db"));
    // An empty file is a valid empty database.
    std::fs::write(&db, b"").map_err(|e| e.to_string())?;
    let mut s = start(&config, KeySource::Fixed(KEY));
    let mut c = ConnConfig::new(0, "shop", DbKind::Sqlite, "", "");
    c.file = db.display().to_string();
    exec(&mut s, "conn.save", json!({ "config": c }))?;
    sql(
        &mut s,
        "CREATE TABLE secretcustomers (id INTEGER PRIMARY KEY, name TEXT DEFAULT 'hidden-default')",
    )?;
    sql(
        &mut s,
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, c INTEGER REFERENCES secretcustomers (id))",
    )?;
    Ok(Setup { dir, config, db })
}

fn start(config: &Path, source: KeySource) -> Session {
    Session::load_with(Store::new(config.to_path_buf()), source, Opening::Normal)
}

fn connected(config: &Path, source: KeySource) -> Result<Session, String> {
    let mut s = start(config, source);
    connect(&mut s)?;
    Ok(s)
}

/// Connect and wait until the connection is open.
fn connect(s: &mut Session) -> T {
    exec(s, "conn.connect", json!({"conn": 1}))?;
    let started = std::time::Instant::now();
    while !s.is_open(1) {
        if started.elapsed() > Duration::from_secs(20) {
            return Err("not connected".into());
        }
        s.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn request(s: &mut Session, id: &str, p: serde_json::Value) -> T {
    let r = exec(s, id, p)?;
    let req = r.get("request").and_then(|v| v.as_u64()).ok_or("no request")?;
    match s.wait(req, Duration::from_secs(20)).map_err(|e| e.to_string())? {
        ReqState::Done(reply) if !format!("{reply:?}").contains("Err(") => Ok(()),
        other => Err(format!("{id}: {other:?}")),
    }
}

fn sql(s: &mut Session, text: &str) -> T {
    request(s, "query.run", json!({"conn": 1, "sql": text}))
}

fn load(s: &mut Session) -> T {
    request(s, "diagram.load", json!({"conn": 1, "db": "main"}))
}

fn tables(s: &mut Session) -> Option<Vec<String>> {
    let kept = s.cached_diagram(1, "main", "")?;
    Some(kept.data.tables.iter().map(|t| t.name.clone()).collect())
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.path() {
            p if p.is_dir() => out.extend(files(&p)),
            p => out.push(p),
        }
    }
    out
}

fn contains(bytes: &[u8], needle: &str) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[test]
fn the_diagram_survives_a_restart_encrypted() -> T {
    let t = setup()?;
    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    assert_eq!(tables(&mut s), None);
    load(&mut s)?;
    let place = json!([
        {"schema": "", "table": "orders", "x": 40.0, "y": 50.0},
        {"schema": "", "table": "nosuchtable", "x": 1.0, "y": 1.0},
    ]);
    exec(
        &mut s,
        "diagram.layout",
        json!({"conn": 1, "db": "main", "places": place}),
    )?;

    let written = files(&t.config.join("diagram-cache"));
    assert_eq!(written.len(), 1, "{written:?}");
    let bytes = std::fs::read(&written[0]).map_err(|e| e.to_string())?;
    for plain in ["secretcustomers", "orders", "hidden-default"] {
        assert!(!contains(&bytes, plain), "{plain}");
    }

    let mut again = connected(&t.config, KeySource::Fixed(KEY))?;
    let kept = again.cached_diagram(1, "main", "").ok_or("nothing kept")?;
    assert_eq!(kept.data.tables.len(), 2);
    let want = Place {
        schema: String::new(),
        table: "orders".into(),
        x: 40.0,
        y: 50.0,
    };
    assert_eq!(kept.places, vec![want]);
    Ok(())
}

#[test]
fn changes_replace_the_kept_state_and_keep_the_positions() -> T {
    let t = setup()?;
    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    load(&mut s)?;
    let place = json!([{"schema": "", "table": "orders", "x": 40.0, "y": 50.0}]);
    exec(
        &mut s,
        "diagram.layout",
        json!({"conn": 1, "db": "main", "places": place}),
    )?;
    sql(&mut s, "DROP TABLE orders")?;
    sql(&mut s, "CREATE TABLE orders (id INTEGER PRIMARY KEY, total REAL)")?;
    sql(&mut s, "CREATE TABLE extra (id INTEGER PRIMARY KEY)")?;
    load(&mut s)?;
    let mut again = connected(&t.config, KeySource::Fixed(KEY))?;
    let kept = again.cached_diagram(1, "main", "").ok_or("nothing kept")?;
    assert_eq!(kept.data.tables.len(), 3);
    assert_eq!(kept.places.len(), 1);
    Ok(())
}

#[test]
fn without_the_right_key_nothing_is_read_or_written() -> T {
    let t = setup()?;
    let mut s = connected(&t.config, KeySource::Off)?;
    load(&mut s)?;
    assert!(tables(&mut s).is_some(), "kept in memory");
    assert!(files(&t.config.join("diagram-cache")).is_empty());

    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    load(&mut s)?;
    let written = files(&t.config.join("diagram-cache"));
    let path = written.first().ok_or("no file")?;
    let mut bytes = std::fs::read(path).map_err(|e| e.to_string())?;

    let mut other = connected(&t.config, KeySource::Fixed([8; 32]))?;
    assert_eq!(tables(&mut other), None);
    // A changed file is ignored, and so is a cut one.
    if let Some(last) = bytes.last_mut() {
        *last ^= 1;
    }
    for damaged in [&bytes[..], &bytes[..10]] {
        std::fs::write(path, damaged).map_err(|e| e.to_string())?;
        let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
        assert_eq!(tables(&mut s), None);
    }
    // Not connected: nothing of the schema is shown.
    let mut closed = start(&t.config, KeySource::Fixed(KEY));
    assert_eq!(tables(&mut closed), None);
    Ok(())
}

#[test]
fn a_deleted_or_redirected_connection_takes_its_diagrams_along() -> T {
    let t = setup()?;
    let cache = t.config.join("diagram-cache");
    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    load(&mut s)?;
    let mut moved = s.conns.first().cloned().ok_or("no connection")?;
    moved.name = "renamed".into();
    exec(&mut s, "conn.save", json!({ "config": moved }))?;
    assert_eq!(files(&cache).len(), 1, "a new name is the same database");

    let other = t.dir.path().join("other.db");
    std::fs::copy(&t.db, &other).map_err(|e| e.to_string())?;
    moved.file = other.display().to_string();
    exec(&mut s, "conn.save", json!({ "config": moved }))?;
    assert!(files(&cache).is_empty());
    connect(&mut s)?;
    assert_eq!(tables(&mut s), None);
    load(&mut s)?;
    exec(&mut s, "conn.delete", json!({"conn": 1}))?;
    assert!(files(&cache).is_empty());
    Ok(())
}

fn save_query(s: &mut Session, name: &str) -> T {
    let p = json!({"conn": 1, "name": name, "sql": format!("SELECT '{name}-quietmarker'")});
    exec(s, "saved.save", p).map(drop)
}

fn names(s: &Session) -> Vec<(u32, String)> {
    s.saved.iter().map(|q| (q.id, q.name.clone())).collect()
}

#[test]
fn history_and_saved_queries_are_encrypted_and_plain_files_are_taken_over() -> T {
    let t = setup()?;
    let (plain, enc) = (t.config.join("queries.json"), t.config.join("queries.enc"));
    // What an older version wrote: it knows nothing of the encrypted files.
    std::fs::remove_file(t.config.join("history.enc")).map_err(|e| e.to_string())?;
    let mut old = connected(&t.config, KeySource::Off)?;
    save_query(&mut old, "first")?;
    sql(&mut old, "SELECT 'history-quietmarker'")?;
    old.flush_history(true);
    assert!(plain.exists() && t.config.join("history.json").exists());

    let s = start(&t.config, KeySource::Fixed(KEY));
    assert_eq!(names(&s), vec![(1, "first".to_string())]);
    assert!(s.history.iter().any(|h| h.sql.contains("history-quietmarker")));
    assert!(!plain.exists() && !t.config.join("history.json").exists());
    for file in ["queries.enc", "history.enc"] {
        let bytes = std::fs::read(t.config.join(file)).map_err(|e| e.to_string())?;
        assert!(!contains(&bytes, "quietmarker"), "{file}");
    }

    // Back to an older version and forward again: both sets of queries stay.
    let mut old = connected(&t.config, KeySource::Off)?;
    assert!(names(&old).is_empty());
    assert!(save_query(&mut old, "second").is_err(), "not over the encrypted file");
    std::fs::remove_file(&enc).map_err(|e| e.to_string())?;
    let mut newer = connected(&t.config, KeySource::Fixed(KEY))?;
    save_query(&mut newer, "third")?;
    let kept = std::fs::read(&enc).map_err(|e| e.to_string())?;
    std::fs::remove_file(&enc).map_err(|e| e.to_string())?;
    let mut old = connected(&t.config, KeySource::Off)?;
    save_query(&mut old, "second")?;
    std::fs::write(&enc, kept).map_err(|e| e.to_string())?;
    let s = start(&t.config, KeySource::Fixed(KEY));
    assert_eq!(names(&s), vec![(1, "third".to_string()), (2, "second".to_string())]);
    assert!(!plain.exists());
    Ok(())
}

#[test]
fn a_missing_or_wrong_key_never_destroys_anything() -> T {
    let t = setup()?;
    let enc = t.config.join("queries.enc");
    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    save_query(&mut s, "keep")?;
    let before = std::fs::read(&enc).map_err(|e| e.to_string())?;

    let mut locked = connected(&t.config, KeySource::Off)?;
    assert!(save_query(&mut locked, "other").is_err());
    assert_eq!(std::fs::read(&enc).map_err(|e| e.to_string())?, before);

    let other = start(&t.config, KeySource::Fixed([8; 32]));
    assert!(names(&other).is_empty());
    let aside = files(&t.config)
        .into_iter()
        .find(|p| p.to_string_lossy().contains("queries.unreadable-"))
        .ok_or("not set aside")?;
    assert_eq!(std::fs::read(aside).map_err(|e| e.to_string())?, before);
    Ok(())
}

/// An old version's plain queries next to nothing else.
fn old_queries(t: &Setup) -> T {
    std::fs::remove_file(t.config.join("history.enc")).map_err(|e| e.to_string())?;
    let mut old = connected(&t.config, KeySource::Off)?;
    save_query(&mut old, "first")?;
    save_query(&mut old, "second")
}

#[test]
fn a_failed_takeover_does_not_bring_deleted_queries_back() -> T {
    let t = setup()?;
    old_queries(&t)?;
    let (plain, enc) = (t.config.join("queries.json"), t.config.join("queries.enc"));
    // The encrypted file cannot be written: a folder is in the way of its temporary file.
    let blocker = t.config.join("queries.tmp");
    std::fs::create_dir(&blocker).map_err(|e| e.to_string())?;
    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    assert!(plain.exists() && !enc.exists());
    std::fs::remove_dir(&blocker).map_err(|e| e.to_string())?;
    exec(&mut s, "saved.delete", json!({"id": 1}))?;
    assert!(!plain.exists() && enc.exists());
    let s = start(&t.config, KeySource::Fixed(KEY));
    assert_eq!(names(&s), vec![(2, "second".to_string())]);
    Ok(())
}

#[test]
fn right_after_an_update_the_old_files_stay_until_it_is_confirmed() -> T {
    let t = setup()?;
    old_queries(&t)?;
    let (plain, enc) = (t.config.join("queries.json"), t.config.join("queries.enc"));
    let store = Store::new(t.config.clone());
    let mut s = Session::load_with(store, KeySource::Fixed(KEY), Opening::Unconfirmed);
    assert_eq!(names(&s).len(), 2);
    assert!(plain.exists() && !enc.exists());
    s.release_private_data();
    assert!(!plain.exists() && enc.exists());
    Ok(())
}

#[test]
fn agents_leave_the_private_files_alone_and_clearing_removes_every_copy() -> T {
    let t = setup()?;
    old_queries(&t)?;
    let plain = t.config.join("queries.json");
    let before = std::fs::read(&plain).map_err(|e| e.to_string())?;
    let store = Store::new(t.config.clone());
    let agent = Session::load_with(store, KeySource::Fixed(KEY), Opening::Agent);
    assert!(agent.saved.is_empty() && agent.history.is_empty());
    assert_eq!(std::fs::read(&plain).map_err(|e| e.to_string())?, before);

    let mut s = connected(&t.config, KeySource::Fixed(KEY))?;
    sql(&mut s, "SELECT 'quietmarker'")?;
    s.flush_history(true);
    for copy in ["history.json.before-rollback", "history.unreadable-1-2"] {
        std::fs::write(t.config.join(copy), b"quietmarker").map_err(|e| e.to_string())?;
    }
    exec(&mut s, "history.clear", json!({}))?;
    let left = files(&t.config);
    assert!(
        !left.iter().any(|p| p.to_string_lossy().contains("history.")),
        "{left:?}"
    );
    Ok(())
}
