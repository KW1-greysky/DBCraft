//! SQL dumps: on the demo session, and as a round trip (dump, restore into a second database,
//! compare) against real servers when `DBCRAFT_TEST_MYSQL` / `DBCRAFT_TEST_MSSQL` are set.

use dbcraft_core::{ConnConfig, DbKind, Limits, Outcome, Value};
use dbcraft_driver::CancelToken;
use serde_json::json;

use crate::demo;
use crate::jobs::{JobCtx, JobState};
use crate::tests_jobs::{exec, job};
use crate::tests_sqlfile::{run_file, target};

type T = Result<(), String>;

fn read(p: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| e.to_string())
}

#[test]
fn dump_on_demo_names_what_is_missing() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let f = dir.path().join("shop.sql");
    let state = job(&mut s, "dump.run", json!({"conn": 1, "db": "shop", "path": f}))?;
    assert_eq!(state, JobState::Done);
    let text = read(&f)?;
    assert!(
        text.starts_with("-- DBCraft SQL dump"),
        "{}",
        text.get(..200).unwrap_or("")
    );
    assert!(text.contains("CREATE TABLE `orders`"), "table DDL");
    assert!(text.contains("INSERT INTO `orders`"), "data");
    assert!(
        text.contains("SET FOREIGN_KEY_CHECKS = @OLD_FOREIGN_KEY_CHECKS;"),
        "footer"
    );
    let info = s.jobs.list.first().cloned().ok_or("no job")?;
    // The demo has views and routines without a text: never a silent success.
    if text.contains("NOT DUMPED") {
        assert!(text.contains("Dump INCOMPLETE"));
        assert!(info.summary.contains("not dumped"), "{}", info.summary);
        assert!(info.progress.errors > 0);
        assert!(std::path::Path::new(&info.error_log).exists(), "{}", info.error_log);
    }

    // One table, data only; an existing file is not replaced without asking.
    let r = exec(&mut s, "dump.run", json!({"conn": 1, "db": "shop", "path": f}))?;
    assert_eq!(r.get("exists"), Some(&json!(true)));
    let state = job(
        &mut s,
        "dump.run",
        json!({"conn": 1, "db": "shop", "table": "orders", "structure": false, "path": f, "overwrite": true}),
    )?;
    assert_eq!(state, JobState::Done);
    let text = read(&f)?;
    assert!(!text.contains("CREATE TABLE"), "no structure");
    assert!(!text.contains("customers"), "only orders");
    assert!(text.contains("INSERT INTO `orders`"));
    assert!(text.contains("Dump complete"));

    // Unknown tables and empty choices are errors.
    let state = job(
        &mut s,
        "dump.run",
        json!({"conn": 1, "db": "shop", "table": "nope", "path": f, "overwrite": true}),
    )?;
    assert!(matches!(&state, JobState::Failed(e) if e.contains("nope")), "{state:?}");
    assert!(
        exec(
            &mut s,
            "dump.run",
            json!({"conn": 1, "db": "shop", "path": f, "overwrite": true, "structure": false, "data": false})
        )
        .is_err()
    );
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

fn exec_sql(cfg: &ConnConfig, pass: &str, db: &str, list: &[&str]) -> T {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    for stmt in list {
        conn.execute(db, stmt, &[], &Limits::default(), &CancelToken::new())
            .map_err(|e| format!("{stmt}: {}", e.message))?;
    }
    Ok(())
}

fn rows(cfg: &ConnConfig, pass: &str, db: &str, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    match conn
        .execute(db, sql, &[], &Limits::default(), &CancelToken::new())
        .map_err(|e| format!("{sql}: {}", e.message))?
    {
        Outcome::Rows(r) => Ok(r.rows),
        other => Err(format!("no rows: {other:?}")),
    }
}

fn dump(cfg: &ConnConfig, pass: &str, db: &str, path: &std::path::Path, drop: bool) -> Result<String, String> {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    let dialect = if cfg.kind == DbKind::MsSql {
        dbcraft_sql::Dialect::MsSql
    } else {
        dbcraft_sql::Dialect::MySql
    };
    let spec = crate::dump::DumpSpec {
        db: db.into(),
        schema: String::new(),
        tables: Vec::new(),
        structure: true,
        data: true,
        drop,
        rows_per_statement: 2,
        path: path.to_path_buf(),
        overwrite: true,
        dialect,
        total_rows: None,
    };
    let done = crate::dump::work(spec)(conn.as_mut(), &JobCtx::new())?;
    Ok(done.summary)
}

/// Restore `file` into `db` and compare the queries in both databases.
fn restore_and_compare(
    cfg: &ConnConfig,
    pass: &str,
    file: &std::path::Path,
    from: &str,
    to: &str,
    checks: &[&str],
) -> T {
    let done = run_file(cfg, pass, file.to_path_buf(), to, false)?
        .map_err(|e| format!("restore: {e}\n{}", read(file).unwrap_or_default()))?;
    assert!(!done.summary.contains("failed"), "{}", done.summary);
    for q in checks {
        let a = rows(cfg, pass, from, q)?;
        let b = rows(cfg, pass, to, q)?;
        assert!(!a.is_empty(), "{q}: no rows in {from}");
        assert_eq!(a, b, "{q}");
    }
    Ok(())
}

#[test]
fn dump_round_trip_on_mysql() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MYSQL", DbKind::MariaDb);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (src, dst) = ("dbcraft_dump", "dbcraft_dump2");
    exec_sql(
        &cfg,
        &pass,
        "",
        &[
            "DROP DATABASE IF EXISTS dbcraft_dump",
            "DROP DATABASE IF EXISTS dbcraft_dump2",
            "CREATE DATABASE dbcraft_dump CHARACTER SET utf8mb4",
            "CREATE DATABASE dbcraft_dump2 CHARACTER SET utf8mb4",
        ],
    )?;
    exec_sql(
        &cfg,
        &pass,
        src,
        &[
            // child comes first by name and points at parent: needs FOREIGN_KEY_CHECKS = 0.
            "CREATE TABLE parent (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL, note TEXT NULL, \
             ts TIMESTAMP NULL, b VARBINARY(10) NULL, full_name VARCHAR(60) AS (CONCAT(name, '!')) VIRTUAL)",
            "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT NOT NULL, \
             CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES parent (id))",
            "CREATE TABLE audit (msg VARCHAR(100) NOT NULL)",
            "SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO')",
            "INSERT INTO parent (id, name, note, ts, b) VALUES (0, 'zero', NULL, '2026-01-02 03:04:05', X'00FF27'), \
             (1, 'it''s \\\\ back', '', NULL, X''), (2, 'ü€😀', 'line\\nbreak', '2026-07-01 12:00:00', NULL)",
            "CREATE TRIGGER trg_child AFTER INSERT ON child FOR EACH ROW INSERT INTO audit VALUES (CONCAT('child ', NEW.id))",
            "INSERT INTO child VALUES (10, 1), (11, 2), (12, 0)",
            // a_top reads z_base: the dump has to swap them.
            "CREATE VIEW z_base AS SELECT id, name FROM parent",
            "CREATE VIEW a_top AS SELECT id FROM z_base WHERE id > 0",
            "CREATE FUNCTION f_double(x INT) RETURNS INT DETERMINISTIC RETURN x * 2",
            "CREATE PROCEDURE p_semi() BEGIN SELECT 1; SELECT 2; END",
        ],
    )?;
    let f = dir.path().join("dump.sql");
    let summary = dump(&cfg, &pass, src, &f, false)?;
    assert!(
        !summary.contains("not dumped") && !summary.contains("snapshot"),
        "{summary}"
    );
    let text = read(&f)?;
    assert!(!text.contains("DEFINER="), "definers removed");
    let code: Vec<&str> = text.lines().filter(|l| !l.starts_with("--")).collect();
    assert!(
        !code.iter().any(|l| l.contains("dbcraft_dump")),
        "no database name in the statements"
    );
    let top = text.find("VIEW `a_top`").ok_or("a_top missing")?;
    let base = text.find("VIEW `z_base`").ok_or("z_base missing")?;
    assert!(base < top, "view order");
    let checks = [
        "SELECT id, name, note, CAST(ts AS CHAR), HEX(b), full_name FROM parent ORDER BY id",
        "SELECT * FROM child ORDER BY id",
        // The trigger came after the data: the restore did not fire it again.
        "SELECT msg FROM audit ORDER BY msg",
        "SELECT * FROM a_top ORDER BY id",
        "SELECT f_double(21)",
        "SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE()",
        "SELECT COUNT(*) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE()",
        "SELECT COUNT(*) FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = DATABASE()",
    ];
    restore_and_compare(&cfg, &pass, &f, src, dst, &checks)?;
    // With DROP: the same file runs again over the restored objects.
    let summary = dump(&cfg, &pass, src, &f, true)?;
    assert!(!summary.contains("not dumped"), "{summary}");
    restore_and_compare(&cfg, &pass, &f, src, dst, &checks)?;
    exec_sql(
        &cfg,
        &pass,
        "",
        &["DROP DATABASE dbcraft_dump", "DROP DATABASE dbcraft_dump2"],
    )
}

#[test]
fn dump_round_trip_on_mssql() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MSSQL", DbKind::MsSql);
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let (src, dst) = ("dbcraft_dump", "dbcraft_dump2");
    exec_sql(
        &cfg,
        &pass,
        "master",
        &[
            "IF DB_ID(N'dbcraft_dump') IS NOT NULL DROP DATABASE dbcraft_dump",
            "IF DB_ID(N'dbcraft_dump2') IS NOT NULL DROP DATABASE dbcraft_dump2",
            "CREATE DATABASE dbcraft_dump",
            "CREATE DATABASE dbcraft_dump2",
            "ALTER DATABASE dbcraft_dump SET ALLOW_SNAPSHOT_ISOLATION ON",
        ],
    )?;
    exec_sql(
        &cfg,
        &pass,
        src,
        &[
            "CREATE SCHEMA s2",
            "CREATE TABLE dbo.parent (id int IDENTITY(1,1) CONSTRAINT pk_parent PRIMARY KEY, name nvarchar(50) NOT NULL, \
             note nvarchar(max) NULL, b varbinary(10) NULL, rv rowversion, full_name AS (name + N'!'), d datetime2(3) NULL)",
            "CREATE TABLE s2.child (id int CONSTRAINT pk_child PRIMARY KEY, \
             parent_id int NOT NULL CONSTRAINT fk_child_parent REFERENCES dbo.parent (id))",
            "CREATE TABLE dbo.audit (msg nvarchar(100) NOT NULL)",
            "CREATE TRIGGER s2.trg_child ON s2.child AFTER INSERT AS \
             INSERT INTO dbo.audit SELECT N'child ' + CAST(id AS nvarchar(10)) FROM inserted",
            "CREATE FUNCTION dbo.f_double(@x int) RETURNS int AS BEGIN RETURN @x * 2 END",
            "CREATE VIEW dbo.v_base AS SELECT id, name FROM dbo.parent",
            "CREATE VIEW s2.v_top AS SELECT id FROM dbo.v_base WHERE id > 1",
            "CREATE PROCEDURE s2.p_semi AS BEGIN SELECT 1; SELECT 2; END",
            "INSERT INTO dbo.parent (name, note, b, d) VALUES (N'it''s', NULL, 0x00FF27, '2026-01-02 03:04:05.123'), \
             (N'ü€😀', N'', 0x, NULL), (N'x', N'line' + CHAR(10) + N'break', NULL, NULL)",
            "INSERT INTO s2.child VALUES (10, 1), (11, 2), (12, 3)",
        ],
    )?;
    let f = dir.path().join("dump.sql");
    let summary = dump(&cfg, &pass, src, &f, false)?;
    assert!(
        !summary.contains("not dumped") && !summary.contains("snapshot"),
        "{summary}"
    );
    let text = read(&f)?;
    let code: Vec<&str> = text.lines().filter(|l| !l.starts_with("--")).collect();
    assert!(
        !code.iter().any(|l| l.contains("dbcraft_dump")),
        "no database name in the statements"
    );
    let checks = [
        "SELECT id, name, note, b, full_name, d FROM dbo.parent ORDER BY id",
        "SELECT * FROM s2.child ORDER BY id",
        "SELECT msg FROM dbo.audit ORDER BY msg",
        "SELECT * FROM s2.v_top ORDER BY id",
        "SELECT dbo.f_double(21)",
        "SELECT COUNT(*) FROM sys.procedures",
        "SELECT COUNT(*) FROM sys.triggers",
        "SELECT name FROM sys.foreign_keys ORDER BY name",
        "SELECT IDENT_CURRENT('dbo.parent')",
    ];
    restore_and_compare(&cfg, &pass, &f, src, dst, &checks)?;
    let summary = dump(&cfg, &pass, src, &f, true)?;
    assert!(!summary.contains("not dumped"), "{summary}");
    restore_and_compare(&cfg, &pass, &f, src, dst, &checks)?;
    // Without SNAPSHOT isolation the file head says so.
    exec_sql(
        &cfg,
        &pass,
        "master",
        &["ALTER DATABASE dbcraft_dump2 SET ALLOW_SNAPSHOT_ISOLATION OFF"],
    )?;
    let summary = dump(&cfg, &pass, dst, &f, false)?;
    assert!(summary.contains("snapshot"), "{summary}");
    assert!(read(&f)?.contains("Snapshot: not a consistent snapshot"));
    exec_sql(
        &cfg,
        &pass,
        "master",
        &["DROP DATABASE dbcraft_dump", "DROP DATABASE dbcraft_dump2"],
    )
}
