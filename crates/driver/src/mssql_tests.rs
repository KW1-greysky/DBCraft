//! Tests against a real SQL Server. They run only with `DBCRAFT_TEST_MSSQL` set
//! (`script/test-mssql.sh test` starts a throwaway server in Podman and sets it); otherwise each
//! test prints that it was skipped and passes.

use std::time::{Duration, Instant};

use dbcraft_core::{
    ConnConfig, DbKind, DiagramTable, Limits, ObjectPath, Outcome, ResultSet, TableDesign, TlsMode, Value,
};
use dbcraft_sql::Dialect;

use crate::mssql::MsSqlConn;
use crate::{CancelToken, Connection, ErrorKind};

type T = Result<(), String>;

const DB: &str = "dbcraft_test";

/// `mssql://user:pass@host:port/db` from the environment.
fn target() -> Option<(ConnConfig, String)> {
    let url = std::env::var("DBCRAFT_TEST_MSSQL").ok()?;
    let rest = url.strip_prefix("mssql://")?;
    let (auth, hostpart) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.split_once(':').unwrap_or((hostport, "1433"));
    let mut c = ConnConfig::new(1, "test", DbKind::MsSql, host, user);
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
                eprintln!("skipped: DBCRAFT_TEST_MSSQL is not set (script/test-mssql.sh test)");
                return Ok(());
            }
        }
    };
}

fn open(cfg: &ConnConfig, pass: &str) -> Result<MsSqlConn, String> {
    MsSqlConn::connect(cfg, Some(pass)).map_err(|e| e.message)
}

fn all(c: &mut MsSqlConn, sql: &str, params: &[Value], limits: &Limits) -> Result<Vec<Outcome>, String> {
    c.execute_all(DB, sql, params, limits, &CancelToken::new())
        .into_iter()
        .map(|r| r.map_err(|e| format!("{sql}: {}", e.message)))
        .collect()
}

fn run(c: &mut MsSqlConn, sql: &str, params: &[Value]) -> Result<Outcome, String> {
    all(c, sql, params, &Limits::default())?
        .into_iter()
        .next()
        .ok_or_else(|| format!("{sql}: no outcome"))
}

fn rows(c: &mut MsSqlConn, sql: &str, params: &[Value]) -> Result<ResultSet, String> {
    match run(c, sql, params)? {
        Outcome::Rows(r) => Ok(r),
        other => Err(format!("{sql}: expected rows, got {other:?}")),
    }
}

fn first(r: &ResultSet) -> Vec<Value> {
    r.rows.first().cloned().unwrap_or_default()
}

const MANY: &str = "SELECT TOP (@P1) a.object_id AS id FROM sys.all_objects a CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c";

/// Streams: many rows, complete big values, a failing sink, a cancel and further result sets
/// stop the batch and leave the connection usable.
#[test]
fn mssql_streams_rows_with_complete_values() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let none = CancelToken::new();
    let mut sink = crate::TestSink::new();
    let n = c
        .stream(DB, MANY, &[Value::Int(50_000)], &none, &mut sink)
        .map_err(|e| e.message)?;
    assert_eq!((n, sink.rows), (50_000, 50_000));

    let mut sink = crate::TestSink::new();
    c.stream(
        DB,
        "SELECT CAST(REPLICATE(CAST('a' AS varchar(max)), 300000) AS varbinary(max)) AS b",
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
    let r = c.stream(DB, MANY, &[Value::Int(5_000_000)], &none, &mut sink);
    assert!(r.is_err_and(|e| e.message == "disk full"));
    assert_eq!(first(&rows(&mut c, "SELECT 7", &[])?), vec![Value::Int(7)]);

    let cancel = CancelToken::new();
    let mut sink = crate::TestSink::new();
    sink.cancel_after = Some((100, cancel.clone()));
    let r = c.stream(DB, MANY, &[Value::Int(50_000_000)], &cancel, &mut sink);
    assert!(r.is_err_and(|e| e.kind == ErrorKind::Cancelled));
    assert_eq!(first(&rows(&mut c, "SELECT 8", &[])?), vec![Value::Int(8)]);

    // Only the first result set; the rest of the batch is stopped.
    let mut sink = crate::TestSink::new();
    let n = c
        .stream(DB, "SELECT 1 AS a; SELECT 2 AS b", &[], &none, &mut sink)
        .map_err(|e| e.message)?;
    assert_eq!((n, sink.columns.clone()), (1, vec!["a".to_string()]));
    assert_eq!(first(&rows(&mut c, "SELECT 9", &[])?), vec![Value::Int(9)]);
    Ok(())
}

#[test]
fn mssql_connects_with_each_tls_mode_and_says_what_it_checked() -> T {
    let (mut cfg, pass) = need_server!();
    let c = open(&cfg, &pass)?;
    assert!(c.info().version.starts_with("SQL Server "), "{}", c.info().version);
    assert_eq!(c.info().tls.as_deref(), Some("TLS"));
    assert!(!c.info().tls_verified, "Required does not check the certificate");

    cfg.tls = TlsMode::Off;
    let c = open(&cfg, &pass)?;
    assert_eq!(c.info().tls, None, "Off encrypts only the login");

    // Preferred: encrypted in practice; shown as such only when the server confirms it.
    cfg.tls = TlsMode::Preferred;
    let c = open(&cfg, &pass)?;
    assert!(!c.info().tls_verified);

    // The container's certificate is self-signed: checking it must fail with a clear hint.
    cfg.tls = TlsMode::Verify;
    match MsSqlConn::connect(&cfg, Some(&pass)) {
        Ok(_) => return Err("Verify accepted a self-signed certificate".into()),
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Connect);
            assert!(e.message.contains("Required"), "{}", e.message);
        }
    }
    Ok(())
}

#[test]
fn mssql_wrong_password_is_a_connect_error() -> T {
    let (cfg, _) = need_server!();
    match MsSqlConn::connect(&cfg, Some("wrong-Pa55word")) {
        Ok(_) => Err("connected with a wrong password".into()),
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Connect, "{}", e.message);
            assert!(!e.message.contains("wrong-Pa55word"), "the password must not appear");
            Ok(())
        }
    }
}

#[test]
fn mssql_values_arrive_exactly() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let r = rows(
        &mut c,
        "SELECT CAST(12345678901234567.89 AS decimal(19,2)) AS d, CAST(-0.005 AS numeric(5,3)) AS n, \
                CAST(9223372036854775807 AS bigint) AS b, CAST(1 AS bit) AS f, N'Grüße' AS s, \
                CAST(NULL AS int) AS z, CAST(123.4567 AS money) AS m, \
                CAST('2024-02-29T12:34:56.1234567' AS datetime2(7)) AS dt2, \
                CAST('2024-02-29' AS date) AS da, CAST('13:14:15.5' AS time(1)) AS ti, \
                CAST('2024-02-29T23:30:00+02:00' AS datetimeoffset(0)) AS dto, \
                CAST('2024-02-29T12:00:00.997' AS datetime) AS dtm, \
                CAST('6F9619FF-8B86-D011-B42D-00C04FC964FF' AS uniqueidentifier) AS g, \
                0x00FF10 AS bin, CAST(1.5 AS float) AS fl",
        &[],
    )?;
    assert_eq!(
        first(&r),
        vec![
            Value::Dec("12345678901234567.89".into()),
            Value::Dec("-0.005".into()),
            Value::Int(i64::MAX),
            Value::Bool(true),
            Value::Text("Grüße".into()),
            Value::Null,
            Value::Dec("123.4567".into()),
            Value::DateTime("2024-02-29 12:34:56.1234567".into()),
            Value::DateTime("2024-02-29".into()),
            Value::DateTime("13:14:15.5".into()),
            Value::DateTime("2024-02-29 23:30:00 +02:00".into()),
            Value::DateTime("2024-02-29 12:00:00.997".into()),
            Value::Text("6F9619FF-8B86-D011-B42D-00C04FC964FF".into()),
            Value::Bytes {
                len: 3,
                head: vec![0, 255, 16]
            },
            Value::Float(1.5),
        ]
    );
    assert_eq!(r.types.first().map(String::as_str), Some("decimal"));
    Ok(())
}

/// A batch keeps its variables, gives every result, and data changes report their row count.
#[test]
fn mssql_batches_give_all_results_and_row_counts() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let list = all(
        &mut c,
        "DECLARE @x int = 5;\nSELECT @x AS x;\nSELECT 2 AS y, 3 AS z",
        &[],
        &Limits::default(),
    )?;
    assert_eq!(list.len(), 2, "{list:?}");
    run(&mut c, "DROP TABLE IF EXISTS dbc_rc", &[])?;
    run(
        &mut c,
        "CREATE TABLE dbc_rc (id int PRIMARY KEY, v nvarchar(10) NULL)",
        &[],
    )?;
    assert_eq!(
        run(&mut c, "INSERT INTO dbc_rc VALUES (1, N'a'), (2, N'b'), (3, NULL)", &[])?,
        Outcome::Affected { rows: 3 }
    );
    assert_eq!(
        run(
            &mut c,
            "UPDATE dbc_rc SET v = @P1 WHERE id > @P2",
            &[Value::Null, Value::Int(1)]
        )?,
        Outcome::Affected { rows: 2 }
    );
    assert_eq!(run(&mut c, "SET NOCOUNT OFF", &[])?, Outcome::Ok);
    let r = rows(&mut c, "SELECT COUNT(*) FROM dbc_rc WHERE v IS NULL", &[])?;
    assert_eq!(first(&r), vec![Value::Int(2)]);
    run(&mut c, "DROP TABLE dbc_rc", &[])?;
    Ok(())
}

/// Session settings and USE outlive the statement (plain batches, not sp_executesql).
#[test]
fn mssql_session_settings_stay() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    run(&mut c, "SET LOCK_TIMEOUT 1234", &[])?;
    let r = rows(&mut c, "SELECT @@LOCK_TIMEOUT", &[])?;
    assert_eq!(first(&r), vec![Value::Int(1234)]);
    let r = c
        .execute(
            "master",
            "SELECT DB_NAME()",
            &[],
            &Limits::default(),
            &CancelToken::new(),
        )
        .map_err(|e| e.message)?;
    match r {
        Outcome::Rows(r) => assert_eq!(first(&r), vec![Value::Text("master".into())]),
        other => return Err(format!("{other:?}")),
    }
    Ok(())
}

#[test]
fn mssql_time_limit_and_cancel_stop_the_server_and_keep_the_connection() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let limits = Limits {
        timeout_ms: 1000,
        ..Limits::default()
    };
    let t = Instant::now();
    let r = c.execute(DB, "WAITFOR DELAY '00:00:30'", &[], &limits, &CancelToken::new());
    assert!(t.elapsed() < Duration::from_secs(8), "took {:?}", t.elapsed());
    match r {
        Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message),
        Ok(o) => return Err(format!("not stopped: {o:?}")),
    }
    // Still usable.
    let r = rows(&mut c, "SELECT 1", &[])?;
    assert_eq!(first(&r), vec![Value::Int(1)]);

    let cancel = CancelToken::new();
    let other = cancel.clone();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        other.cancel();
    });
    let t = Instant::now();
    let r = c.execute(DB, "WAITFOR DELAY '00:00:30'", &[], &Limits::default(), &cancel);
    let _ = h.join();
    assert!(t.elapsed() < Duration::from_secs(8));
    assert!(matches!(r, Err(ref e) if e.kind == ErrorKind::Cancelled), "{r:?}");
    let r = rows(&mut c, "SELECT 2", &[])?;
    assert_eq!(first(&r), vec![Value::Int(2)]);
    Ok(())
}

#[test]
fn mssql_row_limit_truncates_and_the_connection_goes_on() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let limits = Limits {
        max_rows: 10,
        ..Limits::default()
    };
    let list = all(
        &mut c,
        "SELECT a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b",
        &[],
        &limits,
    )?;
    match list.first() {
        Some(Outcome::Rows(r)) => {
            assert_eq!(r.rows.len(), 10);
            assert!(r.truncated);
        }
        other => return Err(format!("{other:?}")),
    }
    let r = rows(&mut c, "SELECT 3", &[])?;
    assert_eq!(first(&r), vec![Value::Int(3)]);
    Ok(())
}

/// The designer's T-SQL against the server: create, change, describe again – and the described
/// table must give no statement any more.
#[test]
fn mssql_designer_round_trip() -> T {
    use dbcraft_core::{CheckInfo, ColumnInfo, DesignColumn, ForeignKeyInfo, IndexInfo};
    use dbcraft_sql::ddl;
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let exec = |c: &mut MsSqlConn, list: &[String]| -> T {
        for sql in list {
            run(c, sql, &[])?;
        }
        Ok(())
    };
    for sql in [
        "IF OBJECT_ID(N'sales.dbc_design') IS NOT NULL DROP TABLE sales.dbc_design",
        "IF OBJECT_ID(N'dbo.dbc_ref') IS NOT NULL DROP TABLE dbo.dbc_ref",
        "CREATE TABLE dbo.dbc_ref (id int NOT NULL PRIMARY KEY)",
    ] {
        run(&mut c, sql, &[])?;
    }
    let path = ObjectPath::new(DB, "sales", "dbc_design");
    let col = |name: &str, ty: &str| DesignColumn {
        was: None,
        column: ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable: true,
            ..ColumnInfo::default()
        },
    };
    let mut design = TableDesign::new_table(path.clone());
    let mut id = col("id", "int");
    id.column.pk = true;
    id.column.auto = true;
    id.column.nullable = false;
    let mut code = col("code", "nvarchar(20)");
    code.column.nullable = false;
    code.column.default = "N'x'".into();
    code.column.comment = "Short code".into();
    let mut qty = col("qty", "int");
    qty.column.default = "0".into();
    let mut twice = col("twice", "int");
    twice.column.generated = "[qty]*(2)".into();
    design.columns = vec![id, code, qty, twice, col("ref_id", "int")];
    design.indexes.push(IndexInfo {
        name: "uq_dbc_code".into(),
        columns: vec!["code".into()],
        unique: true,
        kind: "UNIQUE CONSTRAINT".into(),
        ..IndexInfo::default()
    });
    design.foreign_keys.push(ForeignKeyInfo {
        name: "fk_dbc_ref".into(),
        columns: vec!["ref_id".into()],
        ref_table: "dbc_ref".into(),
        ref_columns: vec!["id".into()],
        on_delete: "CASCADE".into(),
        on_update: String::new(),
        ref_schema: "dbo".into(),
    });
    design.checks.push(CheckInfo {
        column: false,
        name: "ck_dbc_qty".into(),
        expr: "[qty]>=(0)".into(),
    });
    design.comment = "Design test".into();
    exec(&mut c, &ddl::create_design(&design, Dialect::MsSql))?;
    let t = c.describe(&path).map_err(|e| e.message)?;
    let again = ddl::alter(&t, &TableDesign::from_table(&t), Dialect::MsSql);
    assert!(again.is_empty(), "after create: {again:?}");
    assert_eq!(t.comment, "Design test");
    let find = |t: &dbcraft_core::TableInfo, n: &str| t.columns.iter().find(|c| c.name == n).cloned();
    let code = find(&t, "code").unwrap_or_default();
    assert_eq!((code.default.as_str(), code.comment.as_str()), ("N'x'", "Short code"));
    assert!(!code.default_name.is_empty());
    assert_eq!(
        t.indexes
            .iter()
            .find(|i| i.name == "uq_dbc_code")
            .map(|i| i.kind.as_str()),
        Some("UNIQUE CONSTRAINT")
    );
    assert_eq!(t.foreign_keys.first().map(|f| f.ref_schema.as_str()), Some("dbo"));

    // Change: wider type for code (its default must go first), new default for qty, a new
    // expression for the computed column, rename ref_id, drop the unique key, a new column with
    // a comment, a new table comment.
    let pos = |d: &TableDesign, n: &str| d.columns.iter().position(|c| c.column.name == n).unwrap_or(0);
    let mut d = TableDesign::from_table(&t);
    let k = pos(&d, "ref_id");
    d.columns[k].column.name = "parent_id".into();
    d.foreign_keys[0].columns = vec!["parent_id".into()];
    let k = pos(&d, "code");
    d.columns[k].column.ty = "nvarchar(40)".into();
    d.columns[k].column.comment = "Code".into();
    let k = pos(&d, "qty");
    d.columns[k].column.default = "1".into();
    let k = pos(&d, "twice");
    d.columns[k].column.generated = "[qty]*(3)".into();
    d.indexes.clear();
    let mut note = col("note", "nvarchar(max)");
    note.column.comment = "Free text".into();
    d.columns.push(note);
    d.comment = "Design test 2".into();
    assert!(ddl::alter_problems(&t, &d, Dialect::MsSql).is_empty());
    exec(&mut c, &ddl::alter(&t, &d, Dialect::MsSql))?;
    let t2 = c.describe(&path).map_err(|e| e.message)?;
    let again = ddl::alter(&t2, &TableDesign::from_table(&t2), Dialect::MsSql);
    assert!(again.is_empty(), "after alter: {again:?}");
    let code = find(&t2, "code").unwrap_or_default();
    assert_eq!((code.ty.as_str(), code.default.as_str()), ("nvarchar(40)", "N'x'"));
    assert_eq!(code.comment, "Code");
    assert_eq!(find(&t2, "qty").map(|c| c.default), Some("1".into()));
    assert_eq!(find(&t2, "twice").map(|c| c.generated), Some("[qty]*(3)".into()));
    assert_eq!(find(&t2, "note").map(|c| c.comment), Some("Free text".into()));
    assert!(t2.indexes.iter().all(|i| i.name != "uq_dbc_code"));
    assert_eq!(t2.comment, "Design test 2");

    // Removing a column with a default, and comments going away.
    let mut d = TableDesign::from_table(&t2);
    d.columns.remove(pos(&d, "twice"));
    d.checks.clear();
    d.columns.remove(pos(&d, "qty"));
    let k = pos(&d, "note");
    d.columns[k].column.comment = String::new();
    d.comment = String::new();
    exec(&mut c, &ddl::alter(&t2, &d, Dialect::MsSql))?;
    let t3 = c.describe(&path).map_err(|e| e.message)?;
    assert!(find(&t3, "qty").is_none());
    assert_eq!(find(&t3, "note").map(|c| c.comment), Some(String::new()));
    assert_eq!(t3.comment, "");
    assert!(ddl::alter(&t3, &TableDesign::from_table(&t3), Dialect::MsSql).is_empty());

    // What SQL Server cannot do is refused before anything runs.
    let mut d = TableDesign::from_table(&t3);
    d.columns.swap(0, 1);
    assert_eq!(
        ddl::alter_problems(&t3, &d, Dialect::MsSql),
        vec![ddl::Problem::ColumnOrder]
    );

    // Rename, truncate, drop.
    run(&mut c, &ddl::rename_table(&path, "dbc_design2", Dialect::MsSql), &[])?;
    let p2 = ObjectPath::new(DB, "sales", "dbc_design2");
    run(&mut c, &ddl::truncate_table(&p2, Dialect::MsSql), &[])?;
    run(&mut c, &ddl::drop_table(&p2, Dialect::MsSql), &[])?;
    run(&mut c, "DROP TABLE dbo.dbc_ref", &[])?;
    Ok(())
}

#[test]
fn mssql_create_and_drop_database() -> T {
    use dbcraft_sql::ddl;
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let _ = c.execute(
        "master",
        "IF DB_ID(N'dbcraft_scratch') IS NOT NULL DROP DATABASE dbcraft_scratch",
        &[],
        &Limits::default(),
        &CancelToken::new(),
    );
    let ok = |r: crate::Result<Outcome>| r.map(|_| ()).map_err(|e| e.message);
    ok(c.execute(
        "master",
        &ddl::create_database(
            "dbcraft_scratch",
            "",
            "Latin1_General_100_CI_AS_SC_UTF8",
            Dialect::MsSql,
        ),
        &[],
        &Limits::default(),
        &CancelToken::new(),
    ))?;
    // In use by this very connection: dropping works from master.
    ok(c.execute(
        "dbcraft_scratch",
        "SELECT 1",
        &[],
        &Limits::default(),
        &CancelToken::new(),
    ))?;
    ok(c.execute(
        "master",
        &ddl::drop_database("dbcraft_scratch", Dialect::MsSql),
        &[],
        &Limits::default(),
        &CancelToken::new(),
    ))?;
    assert!(
        !c.databases()
            .map_err(|e| e.message)?
            .iter()
            .any(|d| d == "dbcraft_scratch")
    );
    Ok(())
}

#[test]
fn mssql_tree_and_describe() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    assert!(c.databases().map_err(|e| e.message)?.iter().any(|d| d == DB));
    let schemas = c.schemas(DB).map_err(|e| e.message)?;
    assert_eq!(schemas.first().map(String::as_str), Some("dbo"), "{schemas:?}");
    for sql in [
        "DROP TABLE IF EXISTS dbc_child",
        "DROP TABLE IF EXISTS dbc_parent",
        "CREATE TABLE dbc_parent (id int IDENTITY(1,1) NOT NULL CONSTRAINT pk_dbc_parent PRIMARY KEY, \
           code nvarchar(20) NOT NULL CONSTRAINT df_dbc_code DEFAULT (N'x'), \
           price decimal(10,2) NULL, amount AS (price * 2) PERSISTED, \
           CONSTRAINT ck_dbc_price CHECK (price >= 0))",
        "CREATE UNIQUE INDEX ux_dbc_code ON dbc_parent (code)",
        "CREATE TABLE dbc_child (id int NOT NULL PRIMARY KEY, parent int NULL, \
           CONSTRAINT fk_dbc_child FOREIGN KEY (parent) REFERENCES dbc_parent (id) ON DELETE CASCADE)",
    ] {
        run(&mut c, sql, &[])?;
    }
    let objs = c.objects(DB, "dbo").map_err(|e| e.message)?;
    assert!(objs.tables.iter().any(|(t, _)| t == "dbc_parent"));
    let t = c
        .describe(&ObjectPath::new(DB, "dbo", "dbc_parent"))
        .map_err(|e| e.message)?;
    let col = |n: &str| t.columns.iter().find(|c| c.name == n).cloned().unwrap_or_default();
    assert!(col("id").auto && col("id").pk && !col("id").nullable);
    assert_eq!(col("code").ty, "nvarchar(20)");
    assert_eq!(col("code").default, "N'x'");
    assert_eq!(col("price").ty, "decimal(10,2)");
    assert_eq!(col("amount").generated, "[price]*(2)");
    assert!(col("amount").stored);
    assert_eq!(t.checks.first().map(|c| c.expr.as_str()), Some("[price]>=(0)"));
    assert!(
        t.indexes
            .iter()
            .any(|i| i.name == "ux_dbc_code" && i.unique && !i.primary)
    );
    assert!(t.indexes.iter().any(|i| i.name == "pk_dbc_parent" && i.primary));
    let child = c
        .describe(&ObjectPath::new(DB, "dbo", "dbc_child"))
        .map_err(|e| e.message)?;
    let fk = child.foreign_keys.first().cloned().unwrap_or_default();
    assert_eq!(
        (fk.ref_table.as_str(), fk.on_delete.as_str()),
        ("dbc_parent", "CASCADE")
    );
    // Nothing changed in the designer = no statement.
    let again = dbcraft_sql::ddl::alter(&t, &TableDesign::from_table(&t), Dialect::MsSql);
    assert!(again.is_empty(), "{again:?}");
    let ddl = c
        .ddl(&ObjectPath::new(DB, "dbo", "dbc_parent"))
        .map_err(|e| e.message)?;
    assert!(ddl.contains("IDENTITY(1,1)"), "{ddl}");
    run(&mut c, "DROP TABLE dbc_child", &[])?;
    run(&mut c, "DROP TABLE dbc_parent", &[])?;
    Ok(())
}

/// The bulk read of the ER diagram says the same as reading table by table.
#[test]
fn mssql_reads_the_diagram_like_table_by_table() -> T {
    let (cfg, pass) = need_server!();
    let mut c = open(&cfg, &pass)?;
    let names: Vec<String> = ["erd_line", "erd_order", "erd_bare"].map(String::from).to_vec();
    // A database of its own: other tests list the tables of the shared one while this runs.
    let db = "dbcraft_dump_erd";
    let exec = |c: &mut MsSqlConn, in_db: &str, sql: &str| -> T {
        c.execute(in_db, sql, &[], &Limits::default(), &CancelToken::new())
            .map(|_| ())
            .map_err(|e| format!("{sql}: {}", e.message))
    };
    let home = DB;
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
    let bulk = c.diagram_tables(db, "dbo", &names).map_err(|e| e.message)?;
    let mut single = Vec::new();
    for name in &names {
        let path = ObjectPath::new(db, "dbo", name);
        single.push(DiagramTable::from(c.describe(&path).map_err(|e| e.message)?));
    }
    exec(&mut c, home, &format!("DROP DATABASE {db}"))?;
    assert_eq!(bulk, single);
    assert_eq!(bulk.first().map(|t| t.foreign_keys.len()), Some(2));
    Ok(())
}
