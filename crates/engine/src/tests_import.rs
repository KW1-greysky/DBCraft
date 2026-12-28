//! CSV import: on the demo session, and against real servers when `DBCRAFT_TEST_MYSQL` /
//! `DBCRAFT_TEST_MSSQL` are set (script/test-mariadb.sh test, script/test-mssql.sh test).

use std::path::PathBuf;
use std::time::Duration;

use dbcraft_core::{ConnConfig, DbKind, Limits, ObjectPath};
use dbcraft_driver::CancelToken;
use dbcraft_sql::Dialect;
use serde_json::{Value as Json, json};

use crate::csvimport::{ImportSpec, Kind, kind, value};
use crate::jobs::{Finished, JobCtx, JobState};
use crate::sqlfile::log_path;
use crate::tests_jobs::{exec, job};
use crate::tests_sqlfile::{scalar, target, write};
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

#[test]
fn values_follow_the_column_kind() {
    use dbcraft_core::Value as V;
    use dbcraft_sql::csv::Field;
    let f = |t: &str, quoted: bool| Field { text: t.into(), quoted };
    assert_eq!(kind("varchar(20)"), Kind::Text);
    assert_eq!(kind("int(11) unsigned"), Kind::Other);
    assert_eq!(kind("tinyint(1)"), Kind::Bit);
    assert_eq!(kind("varbinary(max)"), Kind::Binary);
    // Empty: NULL unless quoted text; never '' for numbers or dates.
    assert_eq!(value(&f("", false), Kind::Text, true), V::Null);
    assert_eq!(value(&f("", true), Kind::Text, true), V::Text(String::new()));
    assert_eq!(value(&f("", false), Kind::Text, false), V::Text(String::new()));
    assert_eq!(value(&f("", true), Kind::Other, false), V::Null);
    assert_eq!(
        value(&f("0xAB01", false), Kind::Binary, true),
        V::Bytes {
            len: 2,
            head: vec![0xAB, 0x01]
        }
    );
    assert_eq!(value(&f("0xZZ", false), Kind::Binary, true), V::Text("0xZZ".into()));
    assert_eq!(value(&f("TRUE", false), Kind::Bit, true), V::Bool(true));
    assert_eq!(value(&f("1", false), Kind::Bit, true), V::UInt(1));
    assert_eq!(value(&f("12.50", false), Kind::Other, true), V::Text("12.50".into()));
}

#[test]
fn import_preview_maps_by_header_and_runs_as_job() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut s = demo::session();
    let table = json!({"conn": 2, "db": "shop", "table": "orders"});
    let f = dir.path().join("orders.csv");
    write(
        &f,
        "\u{FEFF}ID;customer_id;status;note;extra\r\n1;5;paid;\"a;b\";x\r\n2;6;new;;y\r\n3;7;paid;\"\";z\r\n"
            .as_bytes(),
    )?;
    let with = |extra: Json| {
        let mut p = table.clone();
        p["path"] = json!(f);
        if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        p
    };
    // The table must be described first.
    assert!(exec(&mut s, "import.preview", with(json!({}))).is_err());
    describe(&mut s, table.clone())?;
    let pv = exec(&mut s, "import.preview", with(json!({})))?;
    assert_eq!(pv["delimiter"], json!(";"));
    assert_eq!(
        pv["columns"],
        json!(["id", "customer_id", "status", "note", null]),
        "{pv}"
    );
    assert_eq!(pv["rows"].as_array().map(Vec::len), Some(3));
    assert_eq!(pv["rows"][0][3], json!("a;b"));
    assert_eq!(pv["identity"], json!(null));
    assert_eq!(pv["more"], json!(false));

    let state = job(&mut s, "import.run", with(json!({})))?;
    assert_eq!(state, JobState::Done);
    let info = s.jobs.list.last().cloned().ok_or("no job")?;
    assert!(info.summary.contains("3 rows imported"), "{}", info.summary);
    assert_eq!(info.kind, "import");

    // An explicit list must cover every file column; unknown columns are refused.
    let bad = exec(&mut s, "import.run", with(json!({"columns": ["id"]})));
    assert!(bad.is_err_and(|e| e.contains("1 columns")));
    let bad = exec(
        &mut s,
        "import.run",
        with(json!({"columns": ["id", "nope", null, null, null]})),
    );
    assert!(bad.is_err_and(|e| e.contains("nope")));

    // A row with too few fields: one transaction stops, blocks log it and go on.
    let g = dir.path().join("short.csv");
    write(&g, b"id,status\n1,new\n2\n3,paid\n")?;
    let mut p = table.clone();
    p["path"] = json!(g);
    match job(&mut s, "import.run", p.clone())? {
        JobState::Failed(e) => assert!(e.contains("Line 3") && e.contains("rolled back"), "{e}"),
        other => return Err(format!("expected a failure, got {other:?}")),
    }
    assert!(!log_path(&g).exists());
    p["blocks"] = json!(true);
    assert_eq!(job(&mut s, "import.run", p)?, JobState::Done);
    let info = s.jobs.list.last().cloned().ok_or("no job")?;
    assert!(
        info.summary.contains("2 rows imported") && info.summary.contains("1 rows failed"),
        "{}",
        info.summary
    );
    assert_eq!(info.progress.errors, 1);
    let log = std::fs::read_to_string(log_path(&g)).map_err(|e| e.to_string())?;
    assert!(log.contains("line 3: 1 fields, expected 2"), "{log}");

    // Production asks first.
    let mut p = json!({"conn": 1, "db": "shop", "table": "orders", "path": f});
    assert!(exec(&mut s, "import.run", p.clone()).is_err_and(|e| e.contains("confirm")));
    p["confirmed"] = json!(true);
    assert_eq!(job(&mut s, "import.run", p)?, JobState::Done);

    // SQL Server identity column: asked for, then allowed.
    let mt = json!({"conn": 3, "db": "ErpShop", "schema": "dbo", "table": "orders"});
    describe(&mut s, mt.clone())?;
    let mut p = mt.clone();
    p["path"] = json!(f);
    p["confirmed"] = json!(true);
    let pv = exec(&mut s, "import.preview", p.clone())?;
    assert_eq!(pv["identity"], json!("id"));
    assert_eq!(exec(&mut s, "import.run", p.clone())?, json!({"identity": "id"}));
    p["identityInsert"] = json!(true);
    assert_eq!(job(&mut s, "import.run", p)?, JobState::Done);
    // Without a header: by position, first column = id.
    let mut p = mt;
    p["path"] = json!(f);
    p["header"] = json!(false);
    let pv = exec(&mut s, "import.preview", p)?;
    assert_eq!(pv["source"][0], json!("Column 1"));
    assert_eq!(pv["columns"][0], json!("id"));
    assert_eq!(pv["rows"].as_array().map(Vec::len), Some(4));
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

fn sql(cfg: &ConnConfig, pass: &str, db: &str, stmt: &str) -> T {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    conn.execute(db, stmt, &[], &Limits::default(), &CancelToken::new())
        .map(|_| ())
        .map_err(|e| format!("{stmt}: {}", e.message))
}

fn spec(cfg: &ConnConfig, path: PathBuf, table: ObjectPath) -> ImportSpec {
    ImportSpec {
        path,
        table,
        dialect: if cfg.kind == DbKind::MsSql {
            Dialect::MsSql
        } else {
            Dialect::MySql
        },
        delimiter: None,
        header: true,
        columns: None,
        empty_is_null: true,
        blocks: false,
        identity_insert: false,
    }
}

fn import(cfg: &ConnConfig, pass: &str, spec: ImportSpec) -> Result<Result<Finished, String>, String> {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    Ok(crate::csvimport::work(spec)(conn.as_mut(), &JobCtx::new()))
}

#[test]
fn csv_import_on_mysql_types_transactions_blocks_and_round_trip() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MYSQL", DbKind::MariaDb);
    let db = "dbcraft_test";
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    sql(&cfg, &pass, db, "DROP TABLE IF EXISTS dbc_imp_t")?;
    sql(
        &cfg,
        &pass,
        db,
        "CREATE TABLE dbc_imp_t (id INT PRIMARY KEY, note VARCHAR(20) NULL, amount DECIMAL(14,2) NULL, \
         data VARBINARY(10) NULL, flag TINYINT(1) NULL, made DATETIME NULL, \
         twice INT AS (id * 2) VIRTUAL)",
    )?;
    let table = ObjectPath::new(db, "", "dbc_imp_t");
    let f = dir.path().join("t.csv");
    write(
        &f,
        "id,note,amount,data,flag,made,twice\r\n1,\"a,b \"\"ü\"\"\",123456789012.25,0xAB01,true,2024-01-31 12:00:00,99\r\n\
         2,,,,,,\r\n3,\"\",0.50,,false,,\r\n"
            .as_bytes(),
    )?;
    let done = import(&cfg, &pass, spec(&cfg, f.clone(), table.clone()))??;
    assert!(done.summary.contains("3 rows imported"), "{}", done.summary);
    let q = |s: &str| scalar(&cfg, &pass, db, s);
    assert_eq!(q("SELECT note FROM dbc_imp_t WHERE id = 1")?, "a,b \"ü\"");
    assert_eq!(q("SELECT amount FROM dbc_imp_t WHERE id = 1")?, "123456789012.25");
    assert_eq!(q("SELECT HEX(data) FROM dbc_imp_t WHERE id = 1")?, "AB01");
    assert_eq!(q("SELECT flag + 0 FROM dbc_imp_t WHERE id = 1")?, "1");
    assert_eq!(
        q("SELECT COUNT(*) FROM dbc_imp_t WHERE id = 2 AND note IS NULL AND amount IS NULL")?,
        "1"
    );
    assert_eq!(q("SELECT COUNT(*) FROM dbc_imp_t WHERE id = 3 AND note = ''")?, "1");
    assert_eq!(
        q("SELECT twice FROM dbc_imp_t WHERE id = 1")?,
        "2",
        "generated column skipped"
    );

    // One transaction: a duplicate key rolls back the whole file.
    let g = dir.path().join("dup.csv");
    write(&g, b"id,note\n10,x\n11,y\n1,dup\n")?;
    let failed = import(&cfg, &pass, spec(&cfg, g.clone(), table.clone()))?;
    assert!(
        failed
            .as_ref()
            .is_err_and(|e| e.contains("rolled back") && e.contains("Lines 2-4")),
        "{failed:?}"
    );
    assert_eq!(q("SELECT COUNT(*) FROM dbc_imp_t")?, "3");
    // Strict mode: a bad number is an error, not a 0.
    write(&g, b"id,amount\n12,abc\n")?;
    assert!(import(&cfg, &pass, spec(&cfg, g.clone(), table.clone()))?.is_err());

    // Blocks: the block with the bad row is rolled back and logged, the others stay.
    let mut text = String::from("id;amount\n");
    for i in 0..2500 {
        let amount = if i == 1500 {
            "oops".to_string()
        } else {
            format!("{i}.5")
        };
        text.push_str(&format!("{};{amount}\n", 1000 + i));
    }
    write(&g, text.as_bytes())?;
    let mut sp = spec(&cfg, g.clone(), table.clone());
    sp.blocks = true;
    let done = import(&cfg, &pass, sp)??;
    assert!(
        done.summary.contains("1500 rows imported") && done.summary.contains("1000 rows failed"),
        "{}",
        done.summary
    );
    assert_eq!(q("SELECT COUNT(*) FROM dbc_imp_t")?, "1503");
    let log = std::fs::read_to_string(log_path(&g)).map_err(|e| e.to_string())?;
    assert!(log.contains("lines 1002-2001"), "{log}");
    assert!(!log.contains("1999.5"), "rows are not copied into the log: {log}");

    // Round trip: export to CSV, empty the table, import again.
    let out = dir.path().join("export.csv");
    let ex = crate::export::ExportSpec {
        source: crate::export::Source::Table {
            path: table.clone(),
            filter: String::new(),
            order: None,
        },
        format: crate::export::FileFormat::Csv {
            delimiter: ';',
            header: true,
            bom: true,
            raw: false,
        },
        path: out.clone(),
        overwrite: false,
        dialect: Dialect::MySql,
        total_rows: None,
    };
    let mut conn = dbcraft_driver::connect(&cfg, Some(&pass)).map_err(|e| e.message)?;
    crate::export::work(ex)(conn.as_mut(), &JobCtx::new())?;
    let sum = "SELECT CONCAT(COUNT(*), '/', SUM(amount), '/', SUM(note = ''), '/', SUM(note IS NULL), '/', HEX(MAX(data)), '/', SUM(flag), '/', MAX(made)) FROM dbc_imp_t";
    let before = q(sum)?;
    sql(&cfg, &pass, db, "DELETE FROM dbc_imp_t")?;
    let done = import(&cfg, &pass, spec(&cfg, out, table.clone()))??;
    assert!(done.summary.contains("1503 rows imported"), "{}", done.summary);
    assert_eq!(q(sum)?, before);

    // Cancel inside one transaction: nothing stays.
    sql(&cfg, &pass, db, "DELETE FROM dbc_imp_t")?;
    let mut text = String::from("id,note\n");
    for i in 0..200_000 {
        text.push_str(&format!("{i},n{i}\n"));
    }
    write(&g, text.as_bytes())?;
    let mut conn = dbcraft_driver::connect(&cfg, Some(&pass)).map_err(|e| e.message)?;
    let ctx = JobCtx::new();
    let result = std::thread::scope(|sc| {
        let c = ctx.clone();
        sc.spawn(move || {
            for _ in 0..2000 {
                if c.progress().rows >= 2000 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            c.cancel.cancel();
        });
        crate::csvimport::work(spec(&cfg, g.clone(), table.clone()))(conn.as_mut(), &ctx)
    });
    assert!(result.is_err(), "{result:?}");
    assert_eq!(q("SELECT COUNT(*) FROM dbc_imp_t")?, "0");
    sql(&cfg, &pass, db, "DROP TABLE dbc_imp_t")?;
    Ok(())
}

#[test]
fn csv_import_on_mssql_identity_types_and_rollback() -> T {
    let (cfg, pass) = need_server!("DBCRAFT_TEST_MSSQL", DbKind::MsSql);
    let db = "dbcraft_test";
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    sql(
        &cfg,
        &pass,
        db,
        "IF OBJECT_ID('dbo.dbc_imp_t') IS NOT NULL DROP TABLE dbo.dbc_imp_t",
    )?;
    sql(
        &cfg,
        &pass,
        db,
        "CREATE TABLE dbo.dbc_imp_t (id int IDENTITY PRIMARY KEY, note nvarchar(20) NULL, amount money NULL, \
         data varbinary(10) NULL, flag bit NULL, made datetime NULL, d2 datetime2 NULL, g uniqueidentifier NULL, \
         n decimal(20,4) NULL, qty int NULL, rv rowversion)",
    )?;
    let table = ObjectPath::new(db, "dbo", "dbc_imp_t");
    let f = dir.path().join("t.csv");
    let mut text = String::from("id\tnote\tamount\tdata\tflag\tmade\td2\tg\tn\tqty\n");
    text.push_str("1\tGrüße\t12.34\t0xAB01\ttrue\t2024-01-31 12:00:00\t2024-01-31 12:00:00.1234567\t6F9619FF-8B86-D011-B42D-00C04FC964FF\t1234567890123456.1234\t\n");
    for i in 2..=500 {
        text.push_str(&format!("{i}\tn{i}\t{i}.5\t\tfalse\t\t\t\t{i}\t{i}\n"));
    }
    write(&f, text.as_bytes())?;
    // The identity column needs permission.
    let refused = import(&cfg, &pass, spec(&cfg, f.clone(), table.clone()))?;
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("IDENTITY_INSERT")),
        "{refused:?}"
    );
    let mut sp = spec(&cfg, f.clone(), table.clone());
    sp.identity_insert = true;
    let done = import(&cfg, &pass, sp)??;
    assert!(done.summary.contains("500 rows imported"), "{}", done.summary);
    let q = |s: &str| scalar(&cfg, &pass, db, s);
    assert_eq!(q("SELECT COUNT(*) FROM dbo.dbc_imp_t")?, "500");
    assert_eq!(q("SELECT note FROM dbo.dbc_imp_t WHERE id = 1")?, "Grüße");
    assert_eq!(
        q("SELECT CONVERT(varchar(10), data, 1) FROM dbo.dbc_imp_t WHERE id = 1")?,
        "0xAB01"
    );
    assert_eq!(
        q("SELECT CAST(amount AS varchar(20)) FROM dbo.dbc_imp_t WHERE id = 1")?,
        "12.34"
    );
    assert_eq!(
        q("SELECT CONVERT(varchar(19), made, 120) FROM dbo.dbc_imp_t WHERE id = 1")?,
        "2024-01-31 12:00:00"
    );
    assert_eq!(
        q("SELECT CAST(n AS varchar(30)) FROM dbo.dbc_imp_t WHERE id = 1")?,
        "1234567890123456.1234"
    );
    assert_eq!(
        q("SELECT CAST(g AS varchar(36)) FROM dbo.dbc_imp_t WHERE id = 1")?,
        "6F9619FF-8B86-D011-B42D-00C04FC964FF"
    );
    // Empty fields of non-text columns are NULL, not 0.
    assert_eq!(
        q("SELECT COUNT(*) FROM dbo.dbc_imp_t WHERE id = 1 AND qty IS NULL")?,
        "1"
    );
    assert_eq!(q("SELECT COUNT(*) FROM dbo.dbc_imp_t WHERE flag = 0")?, "499");

    // Without the id column: no question; one transaction rolls back on a conversion error.
    let g = dir.path().join("bad.csv");
    write(&g, b"note,qty\na,1\nb,notanumber\n")?;
    let failed = import(&cfg, &pass, spec(&cfg, g.clone(), table.clone()))?;
    assert!(failed.as_ref().is_err_and(|e| e.contains("rolled back")), "{failed:?}");
    assert_eq!(q("SELECT COUNT(*) FROM dbo.dbc_imp_t")?, "500");
    write(&g, b"note,qty\na,1\nb,2\n")?;
    let done = import(&cfg, &pass, spec(&cfg, g, table))??;
    assert!(done.summary.contains("2 rows imported"), "{}", done.summary);
    sql(&cfg, &pass, db, "DROP TABLE dbo.dbc_imp_t")?;
    Ok(())
}
