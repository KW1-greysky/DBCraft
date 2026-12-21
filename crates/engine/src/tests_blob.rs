//! One cell to and from a file: on the demo session, and against real servers when
//! `DBCRAFT_TEST_MYSQL` / `DBCRAFT_TEST_MSSQL` are set.

use std::path::Path;
use std::time::Duration;

use dbcraft_core::{ConnConfig, DbKind, Limits, ObjectPath, Value};
use dbcraft_driver::CancelToken;
use dbcraft_sql::Dialect;
use serde_json::{Value as Json, json};

use crate::blob::{BlobSpec, load_work, save_work};
use crate::jobs::{JobCtx, JobState};
use crate::tests_jobs::{exec, job};
use crate::tests_sqlfile::target;
use crate::{ReqState, Session, demo};

type T = Result<(), String>;

fn describe(s: &mut Session, p: Json) -> T {
    let r = exec(s, "table.describe", p)?;
    let req = r.get("request").and_then(Json::as_u64).ok_or("no request")?;
    match s.wait(req, Duration::from_secs(10)).map_err(|e| e.0)? {
        ReqState::Done(_) => Ok(()),
        other => Err(format!("describe: {other:?}")),
    }
}

fn write(p: &Path, b: &[u8]) -> T {
    std::fs::write(p, b).map_err(|e| e.to_string())
}

#[test]
fn blob_commands_on_demo() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let table = json!({"conn": 2, "db": "shop", "table": "products"});
    describe(&mut s, table.clone())?;
    let f = dir.path().join("img.png");
    write(&f, b"\x89PNG\r\n\x1a\n-demo-")?;
    let mut p = table.clone();
    p["key"] = json!({"id": 2});
    p["column"] = json!("image");
    p["path"] = json!(f);
    // Preview: the statement names the file, not its bytes.
    p["preview"] = json!(true);
    let r = exec(&mut s, "blob.load", p.clone())?;
    let st = r.get("statement").and_then(Json::as_str).unwrap_or("");
    assert!(st.contains("<img.png, 14 B>") && st.contains("UPDATE"), "{st}");
    p["preview"] = json!(false);
    assert_eq!(job(&mut s, "blob.load", p.clone())?, JobState::Done);
    // Back to a file: the demo keeps no new content, but never writes half a value.
    let out = dir.path().join("out.bin");
    p["path"] = json!(out);
    let state = job(&mut s, "blob.save", p.clone())?;
    match state {
        JobState::Done => assert!(out.exists()),
        JobState::Failed(e) => {
            assert!(e.contains("not read completely"), "{e}");
            assert!(!out.exists());
        }
        other => return Err(format!("{other:?}")),
    }
    // Wrong key, wrong column kind, production needs a confirmation.
    let mut bad = p.clone();
    bad["key"] = json!({"sku": "x"});
    assert!(exec(&mut s, "blob.save", bad).is_err());
    let mut num = p.clone();
    num["column"] = json!("price");
    num["path"] = json!(f);
    num["preview"] = json!(true);
    assert!(exec(&mut s, "blob.load", num).is_err_and(|e| e.contains("binary and text")));
    describe(&mut s, json!({"conn": 1, "db": "shop", "table": "products"}))?;
    let mut prod = p.clone();
    prod["conn"] = json!(1);
    prod["path"] = json!(f);
    assert!(exec(&mut s, "blob.load", prod).is_err_and(|e| e.contains("confirm")));
    Ok(())
}

// ---- real servers ------------------------------------------------------------------------------

macro_rules! need_server {
    ($var:literal, $kind:expr) => {
        match target($var, $kind) {
            Some(t) => t,
            None => {
                eprintln!("skipped: {} is not set", $var);
                return Ok(());
            }
        }
    };
}

fn sql(cfg: &ConnConfig, pass: &str, db: &str, list: &[&str]) -> T {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    for st in list {
        conn.execute(db, st, &[], &Limits::default(), &CancelToken::new())
            .map_err(|e| format!("{st}: {}", e.message))?;
    }
    Ok(())
}

struct Cell<'a> {
    cfg: &'a ConnConfig,
    pass: &'a str,
    table: ObjectPath,
    d: Dialect,
}

impl Cell<'_> {
    fn spec(&self, id: i64, column: &str, ty: &str, path: &Path) -> BlobSpec {
        BlobSpec {
            table: self.table.clone(),
            column: column.into(),
            ty: ty.into(),
            key: vec![("id".into(), Value::Int(id))],
            path: path.to_path_buf(),
            overwrite: true,
            dialect: self.d,
        }
    }

    fn load(&self, id: i64, column: &str, ty: &str, path: &Path) -> Result<Result<String, String>, String> {
        let mut c = dbcraft_driver::connect(self.cfg, Some(self.pass)).map_err(|e| e.message)?;
        Ok(load_work(self.spec(id, column, ty, path))(c.as_mut(), &JobCtx::new()).map(|f| f.summary))
    }

    fn save(&self, id: i64, column: &str, path: &Path) -> Result<Result<String, String>, String> {
        let mut c = dbcraft_driver::connect(self.cfg, Some(self.pass)).map_err(|e| e.message)?;
        Ok(save_work(self.spec(id, column, "", path))(c.as_mut(), &JobCtx::new()).map(|f| f.summary))
    }
}

/// Round trips and refusals, the same on both servers.
fn round_trip(cell: &Cell, bin: &str, text: &str, small: &str) -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let read = |p: &Path| std::fs::read(p).map_err(|e| e.to_string());
    // 3 MB with every byte value (0x00, quote, backslash …).
    let data: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i * 7 % 251) as u8).collect();
    let f = dir.path().join("in.bin");
    write(&f, &data)?;
    let done = cell.load(1, "b", bin, &f)??;
    assert!(done.contains("3.0 MB"), "{done}");
    let back = dir.path().join("back.bin");
    cell.save(1, "b", &back)??;
    assert!(read(&back)? == data, "binary round trip");

    let t = dir.path().join("in.txt");
    write(&t, "\u{FEFF}ü€😀 'x' \\ \n zweite Zeile".as_bytes())?;
    cell.load(1, "t", text, &t)??;
    let tb = dir.path().join("back.txt");
    cell.save(1, "t", &tb)??;
    assert_eq!(read(&tb)?, "ü€😀 'x' \\ \n zweite Zeile".as_bytes(), "text without BOM");

    // Refused before anything is written.
    let five = dir.path().join("five.bin");
    write(&five, b"12345")?;
    let e = cell.load(1, "small", small, &five)?;
    assert!(e.as_ref().is_err_and(|m| m.contains("at most 4 bytes")), "{e:?}");
    let latin = dir.path().join("latin1.txt");
    write(&latin, b"Gr\xfc\xdfe")?;
    let e = cell.load(1, "t", text, &latin)?;
    assert!(e.as_ref().is_err_and(|m| m.contains("UTF-8")), "{e:?}");
    let e = cell.load(99, "b", bin, &five)?;
    assert!(e.as_ref().is_err_and(|m| m.contains("not found")), "{e:?}");
    let null = dir.path().join("null.bin");
    let e = cell.save(2, "b", &null)?;
    assert!(e.as_ref().is_err_and(|m| m.contains("NULL")), "{e:?}");
    assert!(!null.exists());
    // The value from before is still there.
    cell.save(1, "b", &back)??;
    assert!(read(&back)? == data);
    Ok(())
}

#[test]
fn blob_files_on_mysql() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MYSQL", DbKind::MariaDb);
    let db = "dbcraft_test";
    sql(
        &cfg,
        &pass,
        db,
        &[
            "DROP TABLE IF EXISTS dbc_blob_t",
            "CREATE TABLE dbc_blob_t (id INT PRIMARY KEY, b LONGBLOB NULL, t MEDIUMTEXT NULL, small VARBINARY(4) NULL)",
            "INSERT INTO dbc_blob_t (id) VALUES (1), (2)",
        ],
    )?;
    let cell = Cell {
        cfg: &cfg,
        pass: &pass,
        table: ObjectPath::new(db, "", "dbc_blob_t"),
        d: Dialect::MySql,
    };
    round_trip(&cell, "longblob", "mediumtext", "varbinary(4)")?;
    // Bigger than max_allowed_packet: a clear message, nothing sent.
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let packet = crate::tests_sqlfile::scalar(&cfg, &pass, db, "SELECT @@max_allowed_packet")?;
    let size: usize = packet.parse::<usize>().map_err(|e| e.to_string())? + 1;
    if (size as u64) < crate::blob::MAX_FILE {
        let big = dir.path().join("big.bin");
        write(&big, &vec![7u8; size])?;
        let e = cell.load(1, "b", "longblob", &big)?;
        assert!(e.as_ref().is_err_and(|m| m.contains("max_allowed_packet")), "{e:?}");
    }
    sql(&cfg, &pass, db, &["DROP TABLE dbc_blob_t"])
}

#[test]
fn blob_files_on_mssql() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MSSQL", DbKind::MsSql);
    let db = "dbcraft_test";
    sql(
        &cfg,
        &pass,
        db,
        &[
            "DROP TABLE IF EXISTS dbo.dbc_blob_t",
            "CREATE TABLE dbo.dbc_blob_t (id int PRIMARY KEY, b varbinary(max) NULL, t nvarchar(max) NULL, small varbinary(4) NULL)",
            "INSERT INTO dbo.dbc_blob_t (id) VALUES (1), (2)",
        ],
    )?;
    let cell = Cell {
        cfg: &cfg,
        pass: &pass,
        table: ObjectPath::new(db, "dbo", "dbc_blob_t"),
        d: Dialect::MsSql,
    };
    round_trip(&cell, "varbinary(max)", "nvarchar(max)", "varbinary(4)")?;
    sql(&cfg, &pass, db, &["DROP TABLE dbo.dbc_blob_t"])
}
