//! Tests return `Result` instead of panicking (the workspace lints forbid unwrap/panic).

use dbcraft_core::{DbKind, Limits, ObjectPath, Outcome, ResultSet, Value};

use super::MemoryDb;
use crate::{CancelToken, Connection, ErrorKind};

type T = Result<(), String>;

fn db(set: &str, kind: DbKind) -> Result<MemoryDb, String> {
    MemoryDb::open(set, kind).map_err(|e| e.message)
}

fn rows(c: &mut MemoryDb, db_name: &str, sql: &str, params: &[Value]) -> Result<ResultSet, String> {
    match c.execute(db_name, sql, params, &Limits::default(), &CancelToken::new()) {
        Ok(Outcome::Rows(r)) => Ok(r),
        other => Err(format!("{sql}: expected rows, got {other:?}")),
    }
}

fn error(c: &mut MemoryDb, sql: &str) -> Result<ErrorKind, String> {
    match c.execute("shop", sql, &[], &Limits::default(), &CancelToken::new()) {
        Err(e) => Ok(e.kind),
        Ok(o) => Err(format!("{sql}: expected an error, got {o:?}")),
    }
}

fn first_col(r: &ResultSet) -> Vec<Value> {
    r.rows.iter().filter_map(|row| row.first().cloned()).collect()
}

#[test]
fn schema_browsing() -> T {
    let mut c = db("erp", DbKind::MsSql)?;
    assert_eq!(c.databases().ok(), Some(vec!["ErpShop".to_string()]));
    assert_eq!(
        c.schemas("ErpShop").ok(),
        Some(vec!["dbo".to_string(), "sales".to_string()])
    );
    let o = c.objects("ErpShop", "dbo").map_err(|e| e.message)?;
    assert!(o.tables.iter().any(|(t, n)| t == "orders" && *n == 48_213));
    let t = c
        .describe(&ObjectPath::new("ErpShop", "dbo", "orders"))
        .map_err(|e| e.message)?;
    assert_eq!((t.columns.len(), t.key_columns()), (8, vec![0]));
    let ddl = c
        .ddl(&ObjectPath::new("ErpShop", "dbo", "orders"))
        .map_err(|e| e.message)?;
    assert!(ddl.contains("IDENTITY(1,1)"));
    assert!(c.info().demo);
    Ok(())
}

#[test]
fn pages_in_key_order_without_scanning() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let r = rows(
        &mut c,
        "shop",
        "SELECT * FROM `audit_log` LIMIT 1000 OFFSET 2000000",
        &[],
    )?;
    assert_eq!(r.rows.len(), 1000);
    let r = rows(&mut c, "shop", "SELECT * FROM `orders` ORDER BY `id` DESC LIMIT 3", &[])?;
    assert_eq!(
        first_col(&r),
        vec![Value::Int(48_213), Value::Int(48_212), Value::Int(48_211)]
    );
    Ok(())
}

#[test]
fn where_order_limit_and_tsql_paging() -> T {
    let mut c = db("erp", DbKind::MsSql)?;
    let r = rows(
        &mut c,
        "ErpShop",
        "SELECT [id], [status] FROM [dbo].[orders] WHERE [status] = N'cancelled' ORDER BY [id] OFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY",
        &[],
    )?;
    assert_eq!(r.rows.len(), 5);
    assert!(
        r.rows
            .iter()
            .all(|row| row.get(1) == Some(&Value::Text("cancelled".into())))
    );
    let r = rows(
        &mut c,
        "ErpShop",
        "SELECT TOP 3 total FROM dbo.orders ORDER BY total DESC",
        &[],
    )?;
    let t: Vec<f64> = first_col(&r).iter().filter_map(|v| v.display().parse().ok()).collect();
    assert_eq!(t.len(), 3);
    assert!(t.windows(2).all(|w| w.first() >= w.get(1)));
    Ok(())
}

#[test]
fn parameters_like_in_and_null_checks() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let r = rows(&mut c, "shop", "SELECT id FROM orders WHERE id = ?", &[Value::Int(42)])?;
    assert_eq!(r.rows, vec![vec![Value::Int(42)]]);
    let r = rows(
        &mut c,
        "shop",
        "SELECT email FROM customers WHERE email LIKE 'anna.%' LIMIT 5",
        &[],
    )?;
    assert!(!r.rows.is_empty() && first_col(&r).iter().all(|x| x.display().starts_with("anna.")));
    let r = rows(
        &mut c,
        "shop",
        "SELECT shipped_at FROM orders WHERE shipped_at IS NULL LIMIT 5",
        &[],
    )?;
    assert!(!r.rows.is_empty() && first_col(&r).iter().all(Value::is_null));
    let r = rows(
        &mut c,
        "shop",
        "SELECT status FROM orders WHERE status IN ('new', 'paid') AND total >= 100 LIMIT 50",
        &[],
    )?;
    assert!(
        first_col(&r)
            .iter()
            .all(|x| matches!(x.display().as_str(), "new" | "paid"))
    );
    Ok(())
}

#[test]
fn group_by_join_and_explain() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let r = rows(
        &mut c,
        "shop",
        "SELECT status, COUNT(*) AS n, SUM(total) AS revenue FROM orders GROUP BY status",
        &[],
    )?;
    assert_eq!(r.columns, vec!["status", "n", "revenue"]);
    assert_eq!(r.rows.len(), 4);
    let r = rows(
        &mut c,
        "shop",
        "SELECT o.id, c.email FROM orders o JOIN customers c ON c.id = o.customer_id LIMIT 2",
        &[],
    )?;
    assert!(
        r.rows
            .iter()
            .all(|x| x.get(1).is_some_and(|v| v.display().ends_with("@example.org")))
    );
    let r = rows(
        &mut c,
        "shop",
        "EXPLAIN SELECT * FROM orders WHERE customer_id = 42",
        &[],
    )?;
    assert!(
        r.rows
            .iter()
            .flatten()
            .any(|v| *v == Value::Text("ix_orders_customer".into()))
    );
    Ok(())
}

#[test]
fn limits_cut_rows_and_cells() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let lim = Limits {
        max_rows: 10,
        max_cell_bytes: 8,
        timeout_ms: 0,
    };
    let out = c.execute("shop", "SELECT email FROM customers", &[], &lim, &CancelToken::new());
    assert!(
        matches!(&out, Ok(Outcome::Rows(r)) if r.rows.len() == 10 && r.truncated && r.cells_cut),
        "{out:?}"
    );
    Ok(())
}

#[test]
fn writes_report_rows_and_store_nothing() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let lim = Limits::default();
    let tok = CancelToken::new();
    let upd = c.execute(
        "shop",
        "UPDATE `orders` SET `note` = ? WHERE `id` = ?",
        &[Value::Text("x".into()), Value::Int(3)],
        &lim,
        &tok,
    );
    assert_eq!(upd.ok(), Some(Outcome::Affected { rows: 1 }));
    let ins = c.execute(
        "shop",
        "INSERT INTO orders (a, b) VALUES (1, 2), (3, 4)",
        &[],
        &lim,
        &tok,
    );
    assert_eq!(ins.ok(), Some(Outcome::Affected { rows: 2 }));
    let r = rows(&mut c, "shop", "SELECT note FROM orders WHERE id = 3", &[])?;
    assert_ne!(r.rows, vec![vec![Value::Text("x".into())]]);
    Ok(())
}

#[test]
fn unknown_tables_and_unsupported_sql_are_errors_not_silence() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    assert_eq!(error(&mut c, "SELECT * FROM nope")?, ErrorKind::NotFound);
    assert_eq!(
        error(&mut c, "SELECT * FROM orders WHERE id = 1 OR id = 2")?,
        ErrorKind::Unsupported
    );
    assert_eq!(error(&mut c, "SELECT nope FROM orders")?, ErrorKind::Query);
    assert_eq!(error(&mut c, "VACUUM")?, ErrorKind::Unsupported);
    Ok(())
}

#[test]
fn a_cancelled_token_stops_the_statement() -> T {
    let mut c = db("shop_staging", DbKind::MariaDb)?;
    let t = CancelToken::new();
    t.cancel();
    let r = c.execute("shop", "SELECT * FROM orders", &[], &Limits::default(), &t);
    assert!(matches!(r, Err(e) if e.kind == ErrorKind::Cancelled));
    Ok(())
}
