//! Tests against a real MariaDB/MySQL. They run only with `DBCRAFT_TEST_MYSQL` set
//! (`script/test-mariadb.sh test` starts a throwaway server and sets it); otherwise each test
//! prints that it was skipped and passes.

use std::time::{Duration, Instant};

use dbcraft_core::{ConnConfig, DbKind, DiagramTable, Limits, ObjectPath, Outcome, ResultSet, TlsMode, Value};

use crate::mysql::MySqlConn;
use crate::{CancelToken, Connection, ErrorKind};

type T = Result<(), String>;

/// `mysql://user:pass@host:port/db` from the environment.
fn target() -> Option<(ConnConfig, String)> {
    let url = std::env::var("DBCRAFT_TEST_MYSQL").ok()?;
    let rest = url.strip_prefix("mysql://")?;
    let (auth, hostpart) = rest.split_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.split_once(':').unwrap_or((hostport, "3306"));
    let mut c = ConnConfig::new(1, "test", DbKind::MariaDb, host, user);
    c.port = port.parse().ok()?;
    c.database = db.into();
    c.tls = TlsMode::Required;
    Some((c, pass.to_string()))
}

macro_rules! need_server {
    () => {
        match target() {
            Some(t) => t,
            None => {
                eprintln!("skipped: DBCRAFT_TEST_MYSQL is not set (script/test-mariadb.sh test)");
                return Ok(());
            }
        }
    };
}

fn open(cfg: &ConnConfig, pass: &str) -> Result<MySqlConn, String> {
    MySqlConn::connect(cfg, Some(pass)).map_err(|e| e.message)
}

fn run(c: &mut MySqlConn, sql: &str, params: &[Value]) -> Result<Outcome, String> {
    c.execute("dbcraft_test", sql, params, &Limits::default(), &CancelToken::new())
        .map_err(|e| format!("{sql}: {}", e.message))
}

fn rows(c: &mut MySqlConn, sql: &str, params: &[Value]) -> Result<ResultSet, String> {
    match run(c, sql, params)? {
        Outcome::Rows(r) => Ok(r),
        other => Err(format!("{sql}: expected rows, got {other:?}")),
    }
}

fn first(r: &ResultSet) -> Vec<Value> {
    r.rows.first().cloned().unwrap_or_default()
}

/// Streams: many rows, complete big values, a failing sink and a cancel stop the statement and
/// leave the connection usable.
#[test]
fn mysql_streams_rows_with_complete_values() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let none = CancelToken::new();
    let mut sink = crate::TestSink::new();
    let n = c
        .stream(
            "dbcraft_test",
            "SELECT seq, REPEAT('x', 100) AS t FROM seq_1_to_50000",
            &[],
            &none,
            &mut sink,
        )
        .map_err(|e| e.message)?;
    assert_eq!((n, sink.rows), (50_000, 50_000));
    assert_eq!(sink.columns, vec!["seq".to_string(), "t".to_string()]);

    let mut sink = crate::TestSink::new();
    c.stream(
        "dbcraft_test",
        "SELECT CAST(REPEAT('a', 300000) AS BINARY) AS b",
        &[],
        &none,
        &mut sink,
    )
    .map_err(|e| e.message)?;
    assert_eq!(
        sink.sizes,
        vec![300_000],
        "binary value complete, not cut to the preview"
    );

    let mut sink = crate::TestSink::new();
    sink.fail_after = Some(10);
    let r = c.stream(
        "dbcraft_test",
        "SELECT seq FROM seq_1_to_5000000",
        &[],
        &none,
        &mut sink,
    );
    assert!(r.is_err_and(|e| e.message == "disk full"));
    assert!(sink.rows < 1_000_000, "stopped early: {}", sink.rows);
    assert_eq!(first(&rows(&mut c, "SELECT 7", &[])?), vec![Value::Int(7)]);

    let cancel = CancelToken::new();
    let mut sink = crate::TestSink::new();
    sink.cancel_after = Some((100, cancel.clone()));
    let started = Instant::now();
    let r = c.stream(
        "dbcraft_test",
        "SELECT seq FROM seq_1_to_50000000",
        &[],
        &cancel,
        &mut sink,
    );
    assert!(r.is_err_and(|e| e.kind == ErrorKind::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(first(&rows(&mut c, "SELECT 8", &[])?), vec![Value::Int(8)]);
    Ok(())
}

#[test]
fn mysql_connects_with_each_tls_mode_and_says_what_it_checked() -> T {
    let (mut cfg, pass) = need_server!();
    let c = open(&cfg, &pass)?;
    assert!(c.info().version.starts_with("MariaDB "), "{}", c.info().version);
    assert!(
        c.info().tls.as_deref().is_some_and(|t| t.starts_with("TLS 1.")),
        "{:?}",
        c.info().tls
    );
    assert!(!c.info().tls_verified, "Required does not check the certificate");
    assert!(!c.info().demo);

    cfg.tls = TlsMode::Off;
    let c = open(&cfg, &pass)?;
    assert_eq!(c.info().tls, None);

    cfg.tls = TlsMode::Preferred;
    let c = open(&cfg, &pass)?;
    assert!(c.info().tls.is_some());

    // MariaDB's own certificate is self-signed: checking it must fail with a clear hint.
    cfg.tls = TlsMode::Verify;
    match MySqlConn::connect(&cfg, Some(&pass)) {
        Ok(_) => return Err("Verify accepted a self-signed certificate".into()),
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Connect);
            assert!(e.message.contains("Required"), "{}", e.message);
        }
    }
    Ok(())
}

#[test]
fn mysql_wrong_password_is_a_connect_error() -> T {
    let (cfg, _) = need_server!();
    match MySqlConn::connect(&cfg, Some("wrong")) {
        Ok(_) => Err("connected with a wrong password".into()),
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Connect, "{}", e.message);
            assert!(
                !e.message.contains("wrong"),
                "the password must not appear in the message"
            );
            Ok(())
        }
    }
}

/// Checks belong to their table (MariaDB names the JSON check after the column, so two tables
/// share the name), and ON UPDATE, generated columns and collations survive a designer round
/// trip without any statement.
#[test]
fn mysql_describe_reads_what_alter_must_keep() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    run(&mut c, "DROP TABLE IF EXISTS dbc_j1, dbc_j2", &[])?;
    for t in ["dbc_j1", "dbc_j2"] {
        run(
            &mut c,
            &format!(
                "CREATE TABLE {t} (id INT PRIMARY KEY, data JSON NULL, a INT NOT NULL DEFAULT 1, \
                 doubled INT AS (a * 2) STORED, code VARCHAR(10) COLLATE utf8mb4_bin NOT NULL DEFAULT '', \
                 changed TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)"
            ),
            &[],
        )?;
    }
    let t = c
        .describe(&ObjectPath::new("dbcraft_test", "", "dbc_j1"))
        .map_err(|e| e.message)?;
    let json_checks = t.checks.iter().filter(|k| k.expr.contains("json_valid")).count();
    assert!(json_checks <= 1, "only this table's check: {:?}", t.checks);
    let col = |n: &str| t.columns.iter().find(|c| c.name == n).cloned().unwrap_or_default();
    assert!(!col("changed").on_update.is_empty(), "{:?}", col("changed"));
    assert!(
        col("doubled").generated.contains('a') && col("doubled").stored,
        "{:?}",
        col("doubled")
    );
    assert_eq!(col("code").collation, "utf8mb4_bin");
    let same = dbcraft_sql::ddl::alter(
        &t,
        &dbcraft_core::TableDesign::from_table(&t),
        dbcraft_sql::Dialect::MySql,
    );
    assert!(same.is_empty(), "{same:?}");
    // Changing one column keeps everything else of it.
    let mut d = dbcraft_core::TableDesign::from_table(&t);
    if let Some(c) = d.columns.iter_mut().find(|c| c.column.name == "changed") {
        c.column.comment = "last change".into();
    }
    for sql in dbcraft_sql::ddl::alter(&t, &d, dbcraft_sql::Dialect::MySql) {
        run(&mut c, &sql, &[])?;
    }
    let t2 = c
        .describe(&ObjectPath::new("dbcraft_test", "", "dbc_j1"))
        .map_err(|e| e.message)?;
    let changed = t2
        .columns
        .iter()
        .find(|c| c.name == "changed")
        .cloned()
        .unwrap_or_default();
    assert!(
        !changed.on_update.is_empty() && changed.comment == "last change",
        "{changed:?}"
    );
    run(&mut c, "DROP TABLE dbc_j1, dbc_j2", &[])?;
    Ok(())
}

#[test]
fn mysql_schema_browsing() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let dbs = c.databases().map_err(|e| e.message)?;
    assert!(dbs.contains(&"dbcraft_test".to_string()) && dbs.contains(&"dbcraft_other".to_string()));
    assert_eq!(c.schemas("dbcraft_test").ok(), Some(vec![String::new()]));
    let o = c.objects("dbcraft_test", "").map_err(|e| e.message)?;
    // Other tests (running at the same time) create scratch tables named dbc_…
    let tables: Vec<&str> = o
        .tables
        .iter()
        .map(|(t, _)| t.as_str())
        .filter(|t| !t.starts_with("dbc_"))
        .collect();
    assert_eq!(tables, vec!["blobs", "customers", "log_no_key", "numbers", "orders"]);
    assert_eq!(o.views, vec!["v_paid"]);
    assert_eq!(o.functions, vec!["add_tax"]);
    assert_eq!(o.procedures, vec!["noop"]);
    assert_eq!(o.triggers, vec!["trg_orders_bi"]);

    let t = c
        .describe(&ObjectPath::new("dbcraft_test", "", "customers"))
        .map_err(|e| e.message)?;
    assert_eq!(t.key_columns(), vec![0]);
    let id = t.columns.first().ok_or("no columns")?;
    assert!(id.pk && id.auto && id.ty == "int(10) unsigned", "{id:?}");
    assert!(
        t.columns
            .iter()
            .any(|c| c.name == "name" && c.comment == "Display name")
    );
    assert!(t.columns.iter().any(|c| c.name == "note" && c.nullable));
    assert!(
        t.indexes
            .iter()
            .any(|i| i.name == "uq_customers_email" && i.unique && !i.primary)
    );
    assert_eq!(t.comment, "Test customers");

    let o = c
        .describe(&ObjectPath::new("dbcraft_test", "", "orders"))
        .map_err(|e| e.message)?;
    assert!(
        o.foreign_keys
            .iter()
            .any(|f| f.columns == ["customer_id"] && f.ref_table == "customers" && f.on_delete == "RESTRICT")
    );
    let k = c
        .describe(&ObjectPath::new("dbcraft_test", "", "log_no_key"))
        .map_err(|e| e.message)?;
    assert!(k.key_columns().is_empty());
    let missing = c.describe(&ObjectPath::new("dbcraft_test", "", "nope"));
    assert!(matches!(missing, Err(e) if e.kind == ErrorKind::NotFound));
    let ddl = c
        .ddl(&ObjectPath::new("dbcraft_test", "", "orders"))
        .map_err(|e| e.message)?;
    assert!(
        ddl.starts_with("CREATE TABLE `orders`") && ddl.contains("fk_orders_customer"),
        "{ddl}"
    );
    Ok(())
}

#[test]
fn mysql_values_keep_their_types() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let r = rows(
        &mut c,
        "SELECT id, email, name, balance, created_at, note FROM customers ORDER BY id",
        &[],
    )?;
    assert_eq!(r.types.first().map(String::as_str), Some("int unsigned"));
    assert_eq!(
        first(&r),
        vec![
            Value::Int(1),
            Value::Text("anna@example.org".into()),
            Value::Text("Anna Müller".into()),
            Value::Dec("12.50".into()),
            Value::DateTime("2026-12-01 10:00:00".into()),
            Value::Null,
        ]
    );
    let ben = r.rows.get(1).cloned().unwrap_or_default();
    assert_eq!(ben.get(5), Some(&Value::Text("Grüße, „Zitat“ & 'Apostroph'".into())));
    let r = rows(&mut c, "SELECT big, shipped, total FROM orders WHERE id = 1", &[])?;
    assert_eq!(
        first(&r),
        vec![
            Value::UInt(18_446_744_073_709_551_615),
            Value::DateTime("2026-12-05".into()),
            Value::Dec("19.90".into())
        ]
    );
    let r = rows(&mut c, "SELECT data, flag, t, j FROM blobs WHERE id = 1", &[])?;
    let v = first(&r);
    assert!(
        matches!(v.first(), Some(Value::Bytes { len: 8, head }) if head.first() == Some(&0x89)),
        "{v:?}"
    );
    assert_eq!(v.get(1), Some(&Value::Int(1)));
    assert_eq!(v.get(2), Some(&Value::DateTime("-01:30:15".into())));
    assert!(matches!(v.get(3), Some(Value::Text(j)) if j.contains("\"a\"")));
    // The binary protocol (with parameters) gives the same values.
    let r = rows(
        &mut c,
        "SELECT balance, created_at, note FROM customers WHERE id = ?",
        &[Value::Int(1)],
    )?;
    assert_eq!(
        first(&r),
        vec![
            Value::Dec("12.50".into()),
            Value::DateTime("2026-12-01 10:00:00".into()),
            Value::Null
        ]
    );
    Ok(())
}

#[test]
fn mysql_parameters_are_never_sql_text() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let evil = Value::Text("x' OR '1'='1".into());
    let r = rows(&mut c, "SELECT COUNT(*) FROM customers WHERE email = ?", &[evil])?;
    assert_eq!(first(&r), vec![Value::Int(0)]);
    Ok(())
}

#[test]
fn mysql_writes_inside_a_transaction_can_be_rolled_back() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    run(&mut c, "START TRANSACTION", &[])?;
    let o = run(
        &mut c,
        "UPDATE `customers` SET `balance` = ? WHERE `id` = ?",
        &[Value::Dec("1.23".into()), Value::Int(3)],
    )?;
    assert_eq!(o, Outcome::Affected { rows: 1 });
    run(&mut c, "ROLLBACK", &[])?;
    let r = rows(&mut c, "SELECT balance FROM customers WHERE id = 3", &[])?;
    assert_eq!(first(&r), vec![Value::Dec("99999999.99".into())]);
    Ok(())
}

#[test]
fn mysql_row_limit_stops_early_and_the_connection_stays_usable() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let lim = Limits {
        max_rows: 10,
        max_cell_bytes: 4,
        timeout_ms: 0,
    };
    let start = Instant::now();
    let o = c
        .execute(
            "dbcraft_test",
            "SELECT n, 'abcdefgh' FROM numbers",
            &[],
            &lim,
            &CancelToken::new(),
        )
        .map_err(|e| e.message)?;
    let Outcome::Rows(r) = o else {
        return Err("rows expected".into());
    };
    assert_eq!(r.rows.len(), 10);
    assert!(r.truncated && r.cells_cut);
    assert!(start.elapsed() < Duration::from_secs(10));
    let r = rows(&mut c, "SELECT 1", &[])?;
    assert_eq!(first(&r), vec![Value::Int(1)]);
    Ok(())
}

#[test]
fn mysql_cancel_and_time_limit_stop_a_slow_statement() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let token = CancelToken::new();
    let t2 = token.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        t2.cancel();
    });
    let start = Instant::now();
    let r = c.execute("dbcraft_test", "SELECT SLEEP(20)", &[], &Limits::default(), &token);
    let _ = canceller.join();
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "cancel took {:?}",
        start.elapsed()
    );
    // MariaDB ends SLEEP() early with result 1 instead of an error; either way it stopped.
    match r {
        Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled),
        Ok(Outcome::Rows(rs)) => assert_eq!(first(&rs), vec![Value::Int(1)]),
        Ok(o) => return Err(format!("unexpected {o:?}")),
    }

    let lim = Limits {
        timeout_ms: 400,
        ..Limits::default()
    };
    let start = Instant::now();
    let _ = c.execute("dbcraft_test", "SELECT SLEEP(20)", &[], &lim, &CancelToken::new());
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "time limit took {:?}",
        start.elapsed()
    );
    let r = rows(&mut c, "SELECT 2", &[])?;
    assert_eq!(first(&r), vec![Value::Int(2)]);
    Ok(())
}

#[test]
fn mysql_switches_databases_and_reports_server_errors() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let o = c
        .execute(
            "dbcraft_other",
            "SELECT DATABASE()",
            &[],
            &Limits::default(),
            &CancelToken::new(),
        )
        .map_err(|e| e.message)?;
    assert!(matches!(o, Outcome::Rows(r) if first(&r) == vec![Value::Text("dbcraft_other".into())]));
    let e = c.execute("dbcraft_test", "SELEC 1", &[], &Limits::default(), &CancelToken::new());
    assert!(matches!(e, Err(e) if e.kind == ErrorKind::Query && e.message.contains("1064")));
    let e = c.execute(
        "dbcraft_test",
        "SELECT * FROM nope",
        &[],
        &Limits::default(),
        &CancelToken::new(),
    );
    assert!(matches!(e, Err(e) if e.kind == ErrorKind::NotFound));
    // The user may only read dbcraft_other.
    let e = c.execute(
        "dbcraft_other",
        "CREATE TABLE x (a int)",
        &[],
        &Limits::default(),
        &CancelToken::new(),
    );
    assert!(e.is_err());
    Ok(())
}

/// The cancel watcher must not add its 40 ms tick to each statement (100 would take 4 s).
#[test]
fn mysql_short_statements_do_not_wait_for_the_cancel_watcher() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let started = Instant::now();
    for _ in 0..100 {
        rows(&mut c, "SELECT 1", &[])?;
    }
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    Ok(())
}

/// The bulk read of the ER diagram says the same as reading table by table.
#[test]
fn mysql_reads_the_diagram_like_table_by_table() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let names: Vec<String> = ["erd_line", "erd_order", "erd_bare"].map(String::from).to_vec();
    // A database of its own: other tests list the tables of the shared one while this runs.
    let db = "dbcraft_dump_erd";
    let exec = |c: &mut MySqlConn, in_db: &str, sql: &str| -> T {
        c.execute(in_db, sql, &[], &Limits::default(), &CancelToken::new())
            .map(|_| ())
            .map_err(|e| format!("{sql}: {}", e.message))
    };
    let home = "dbcraft_test";
    exec(&mut c, home, &format!("DROP DATABASE IF EXISTS {db}"))?;
    exec(&mut c, home, &format!("CREATE DATABASE {db}"))?;
    for sql in [
        "CREATE TABLE erd_order (shop int NOT NULL, no int NOT NULL, note varchar(40) NULL, PRIMARY KEY (shop, no))",
        "CREATE TABLE erd_line (id int NOT NULL PRIMARY KEY, shop int NOT NULL, no int NOT NULL, \
         price decimal(10,2) NULL, parent int NULL, \
         CONSTRAINT erd_line_order FOREIGN KEY (shop, no) REFERENCES erd_order (shop, no) ON DELETE CASCADE, \
         CONSTRAINT erd_line_self FOREIGN KEY (parent) REFERENCES erd_line (id))",
        "CREATE TABLE erd_bare (x int NULL)",
    ] {
        exec(&mut c, db, sql)?;
    }
    let bulk = c.diagram_tables(db, "", &names).map_err(|e| e.message)?;
    let mut single = Vec::new();
    for name in &names {
        let path = ObjectPath::new(db, "", name);
        single.push(DiagramTable::from(c.describe(&path).map_err(|e| e.message)?));
    }
    exec(&mut c, home, &format!("DROP DATABASE {db}"))?;
    assert_eq!(bulk, single);
    assert_eq!(bulk.first().map(|t| t.foreign_keys.len()), Some(2));
    Ok(())
}
