//! SQL file jobs: on the demo session, and against real servers when `DBCRAFT_TEST_MYSQL` /
//! `DBCRAFT_TEST_MSSQL` are set (script/test-mariadb.sh test, script/test-mssql.sh test).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dbcraft_core::{ConnConfig, DbKind, Limits, Outcome, TlsMode, Value};
use dbcraft_driver::CancelToken;
use dbcraft_sql::Dialect;
use serde_json::json;

use crate::demo;
use crate::jobs::{Finished, JobCtx, JobState};
use crate::sqlfile::{SqlFileSpec, log_path};
use crate::tests_jobs::{exec, job};

type T = Result<(), String>;

pub(crate) fn write(p: &Path, bytes: &[u8]) -> T {
    std::fs::write(p, bytes).map_err(|e| e.to_string())
}

fn utf16le(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[test]
fn sql_file_stops_or_goes_on_and_asks_on_production() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let f = dir.path().join("script.sql");
    write(
        &f,
        b"INSERT INTO orders (id) VALUES (1), (2);\n-- note; not a statement\nUPDATE orders SET status = 'a;b' WHERE id = 1;\nFROBNICATE x;\nINSERT INTO orders (id) VALUES (3);\n",
    )?;
    // Stop at the first error (default): the message says where and what ran before.
    match job(&mut s, "sqlfile.run", json!({"conn": 2, "path": f}))? {
        JobState::Failed(e) => assert!(e.contains("Statement 3 (line 4)") && e.contains("2 statements"), "{e}"),
        other => return Err(format!("expected a failure, got {other:?}")),
    }
    assert!(!log_path(&f).exists(), "no log when stopping");
    // Go on: the job ends, counts the error and writes the log.
    let state = job(
        &mut s,
        "sqlfile.run",
        json!({"conn": 2, "path": f, "continueOnError": true}),
    )?;
    assert_eq!(state, JobState::Done);
    let info = s.jobs.list.last().cloned().ok_or("no job")?;
    assert!(
        info.summary.contains("4 statements") && info.summary.contains("1 failed"),
        "{}",
        info.summary
    );
    assert_eq!(info.progress.errors, 1);
    assert_eq!(info.progress.rows, 4);
    assert_eq!(info.error_log, log_path(&f).display().to_string());
    let log = std::fs::read_to_string(log_path(&f)).map_err(|e| e.to_string())?;
    assert!(
        log.contains("statement 3, line 4") && log.contains("FROBNICATE x"),
        "{log}"
    );

    // Production: the whole file needs one confirmation. UTF-16 and DELIMITER work.
    let p = dir.path().join("proc.sql");
    write(
        &p,
        &utf16le("DELIMITER //\r\nCREATE PROCEDURE p() BEGIN SELECT 'ü;'; END//\r\nDELIMITER ;\r\nCALL p();\r\n"),
    )?;
    let refused = exec(&mut s, "sqlfile.run", json!({"conn": 1, "path": p}));
    assert!(refused.is_err_and(|e| e.contains("confirm")));
    let state = job(&mut s, "sqlfile.run", json!({"conn": 1, "path": p, "confirmed": true}))?;
    assert_eq!(state, JobState::Done);
    let info = s.jobs.list.last().cloned().ok_or("no job")?;
    assert!(info.summary.contains("2 statements"), "{}", info.summary);

    // Not a file; not UTF-8.
    assert!(exec(&mut s, "sqlfile.run", json!({"conn": 2, "path": dir.path()})).is_err());
    let bad = dir.path().join("ansi.sql");
    write(&bad, b"SELECT 'Gr\xFC\xDFe';")?;
    match job(&mut s, "sqlfile.run", json!({"conn": 2, "path": bad}))? {
        JobState::Failed(e) => assert!(e.contains("not UTF-8"), "{e}"),
        other => return Err(format!("expected a failure, got {other:?}")),
    }
    Ok(())
}

// ---- real servers ------------------------------------------------------------------------------

/// `scheme://user:pass@host:port/db` from the environment.
pub(crate) fn target(var: &str, kind: DbKind) -> Option<(ConnConfig, String)> {
    let url = std::env::var(var).ok()?;
    let (_, rest) = url.split_once("://")?;
    let (auth, hostpart) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let default_port = if kind == DbKind::MsSql { "1433" } else { "3306" };
    let (host, port) = hostport.split_once(':').unwrap_or((hostport, default_port));
    let mut c = ConnConfig::new(1, "test", kind, host, user);
    c.port = port.parse().ok()?;
    c.database = db.into();
    c.tls = TlsMode::Required;
    Some((c, pass.to_string()))
}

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

/// Run `bytes` as an SQL file on a connection of its own, starting in `db`.
pub(crate) fn run_file(
    cfg: &ConnConfig,
    pass: &str,
    path: PathBuf,
    db: &str,
    continue_on_error: bool,
) -> Result<Result<Finished, String>, String> {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    let dialect = if cfg.kind == DbKind::MsSql {
        Dialect::MsSql
    } else {
        Dialect::MySql
    };
    let spec = SqlFileSpec {
        path,
        db: db.into(),
        dialect,
        continue_on_error,
    };
    Ok(crate::sqlfile::work(spec)(conn.as_mut(), &JobCtx::new()))
}

pub(crate) fn scalar(cfg: &ConnConfig, pass: &str, db: &str, sql: &str) -> Result<String, String> {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    match conn
        .execute(db, sql, &[], &Limits::default(), &CancelToken::new())
        .map_err(|e| e.message)?
    {
        Outcome::Rows(r) => match r.rows.first().and_then(|row| row.first()) {
            Some(Value::Int(i)) => Ok(i.to_string()),
            Some(Value::UInt(u)) => Ok(u.to_string()),
            Some(Value::Text(t) | Value::Dec(t)) => Ok(t.clone()),
            other => Ok(format!("{other:?}")),
        },
        other => Err(format!("no rows: {other:?}")),
    }
}

#[test]
fn sql_file_on_mysql_with_delimiter_use_utf16_errors_and_cancel() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MYSQL", DbKind::MariaDb);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    // Starts in dbcraft_other (read only): the CREATE works only if the file's USE holds.
    let f = dir.path().join("setup.sql");
    write(
        &f,
        &utf16le(
            "USE dbcraft_test;\nDROP TABLE IF EXISTS dbc_file_t;\nDROP PROCEDURE IF EXISTS dbc_file_p;\n\
             CREATE TABLE dbc_file_t (id INT PRIMARY KEY, note VARCHAR(20));\n\
             /*!40101 SET @dbc_x = 1 */;\n\
             DELIMITER //\nCREATE PROCEDURE dbc_file_p() BEGIN\n  INSERT INTO dbc_file_t VALUES (1, 'a;b');\n  INSERT INTO dbc_file_t VALUES (2, 'ü');\nEND//\nDELIMITER ;\n\
             CALL dbc_file_p();\n",
        ),
    )?;
    let done = run_file(&cfg, &pass, f, "dbcraft_other", false)??;
    assert!(done.summary.contains("7 statements"), "{}", done.summary);
    assert_eq!(
        scalar(&cfg, &pass, "dbcraft_test", "SELECT COUNT(*) FROM dbc_file_t")?,
        "2"
    );
    assert_eq!(
        scalar(&cfg, &pass, "dbcraft_test", "SELECT note FROM dbc_file_t WHERE id = 2")?,
        "ü"
    );

    // Stop at the first error, or go on and log it.
    let e = dir.path().join("errors.sql");
    write(
        &e,
        b"SELECT 1;\nSELECT * FROM dbc_no_such_table;\nUPDATE dbc_file_t SET note = 'x' WHERE id = 1;\n",
    )?;
    let stopped = run_file(&cfg, &pass, e.clone(), "dbcraft_test", false)?;
    assert!(
        stopped
            .as_ref()
            .is_err_and(|m| m.contains("Statement 2 (line 2)") && m.contains("dbc_no_such_table")),
        "{stopped:?}"
    );
    let went_on = run_file(&cfg, &pass, e.clone(), "dbcraft_test", true)??;
    assert!(
        went_on.summary.contains("3 statements") && went_on.summary.contains("1 failed"),
        "{}",
        went_on.summary
    );
    assert!(log_path(&e).exists());
    let _ = run_file(
        &cfg,
        &pass,
        {
            let c = dir.path().join("cleanup.sql");
            write(&c, b"DROP TABLE dbc_file_t;\nDROP PROCEDURE dbc_file_p;")?;
            c
        },
        "dbcraft_test",
        false,
    )??;

    // Stop: a long statement ends soon after the cancel.
    let slow = dir.path().join("slow.sql");
    write(&slow, b"SELECT 1;\nSELECT SLEEP(20);\nSELECT 2;")?;
    let mut conn = dbcraft_driver::connect(&cfg, Some(&pass)).map_err(|e| e.message)?;
    let ctx = JobCtx::new();
    let spec = SqlFileSpec {
        path: slow,
        db: "dbcraft_test".into(),
        dialect: Dialect::MySql,
        continue_on_error: true,
    };
    let start = Instant::now();
    let result = std::thread::scope(|sc| {
        let c = ctx.clone();
        sc.spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            c.cancel.cancel();
        });
        crate::sqlfile::work(spec)(conn.as_mut(), &ctx)
    });
    assert!(result.is_err(), "{result:?}");
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    Ok(())
}

#[test]
fn sql_file_on_mssql_with_go_count_declare_and_use() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MSSQL", DbKind::MsSql);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    // Starts in dbcraft_other (read only): the CREATE works only if the file's USE holds.
    let f = dir.path().join("setup.sql");
    write(
        &f,
        "USE dbcraft_test;\r\nGO\r\n\
         IF OBJECT_ID('dbo.dbc_file_t') IS NOT NULL DROP TABLE dbo.dbc_file_t;\r\n\
         CREATE TABLE dbo.dbc_file_t (id int IDENTITY PRIMARY KEY, note nvarchar(20));\r\nGO\r\n\
         INSERT INTO dbo.dbc_file_t (note) VALUES (N'go;3');\r\nGO 3\r\n\
         DECLARE @n int = 2;\r\nINSERT INTO dbo.dbc_file_t (note) VALUES (N'ü');\r\nSET @n = @n - 1;\r\n\
         INSERT INTO dbo.dbc_file_t (note) VALUES (CAST(@n AS nvarchar(20)));\r\nGO\r\n\
         CREATE OR ALTER PROCEDURE dbo.dbc_file_p AS\r\nSET NOCOUNT ON;\r\nSELECT COUNT(*) FROM dbo.dbc_file_t;\r\nGO\r\n\
         EXEC dbo.dbc_file_p;\r\n"
            .as_bytes(),
    )?;
    let done = run_file(&cfg, &pass, f, "dbcraft_other", false)??;
    assert!(done.summary.contains("9 statements"), "{}", done.summary);
    assert_eq!(
        scalar(&cfg, &pass, "dbcraft_test", "SELECT COUNT(*) FROM dbo.dbc_file_t")?,
        "5"
    );
    assert_eq!(
        scalar(
            &cfg,
            &pass,
            "dbcraft_test",
            "SELECT note FROM dbo.dbc_file_t WHERE id = 5"
        )?,
        "1"
    );
    // An error inside a batch is seen, also when it is not the first result.
    let e = dir.path().join("errors.sql");
    write(
        &e,
        b"SELECT 1; SELECT 2\nGO\nSELECT 1 SELECT * FROM dbo.dbc_no_such_table\nGO\n",
    )?;
    let stopped = run_file(&cfg, &pass, e, "dbcraft_test", false)?;
    assert!(
        stopped
            .as_ref()
            .is_err_and(|m| m.contains("Statement 3 (line 3)") && m.contains("dbc_no_such_table")),
        "{stopped:?}"
    );
    let c = dir.path().join("cleanup.sql");
    write(&c, b"DROP PROCEDURE dbo.dbc_file_p;\nDROP TABLE dbo.dbc_file_t;")?;
    let _ = run_file(&cfg, &pass, c, "dbcraft_test", false)??;
    Ok(())
}
