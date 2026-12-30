//! Structure comparison: compare two databases on a real server, run the script, compare again.
//! Runs when `DBCRAFT_TEST_MYSQL` / `DBCRAFT_TEST_MSSQL` are set.

use dbcraft_core::{ConnConfig, DbKind, Limits, ObjectPath, TableInfo};
use dbcraft_driver::{CancelToken, Connection};
use dbcraft_sql::Dialect;
use dbcraft_sql::compare::{Status, compare, script};

use crate::tests_sqlfile::target;

type T = Result<(), String>;

fn run(conn: &mut dyn Connection, db: &str, sql: &str) -> T {
    conn.execute(db, sql, &[], &Limits::default(), &CancelToken::new())
        .map(|_| ())
        .map_err(|e| format!("{sql}: {}", e.message))
}

fn tables(conn: &mut dyn Connection, db: &str) -> Result<Vec<TableInfo>, String> {
    let mut out = Vec::new();
    for schema in conn.schemas(db).map_err(|e| e.message)? {
        for (name, _) in conn.objects(db, &schema).map_err(|e| e.message)?.tables {
            out.push(
                conn.describe(&ObjectPath::new(db, &schema, &name))
                    .map_err(|e| e.message)?,
            );
        }
    }
    Ok(out)
}

type Side<'a> = (&'a str, &'a [&'a str]);

const SOURCE: &[&str] = &[
    "CREATE TABLE coupons (id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, code VARCHAR(32) NOT NULL, UNIQUE KEY code (code))",
    "CREATE TABLE orders (id BIGINT NOT NULL PRIMARY KEY, coupon_id INT UNSIGNED NULL, currency CHAR(3) NOT NULL DEFAULT 'EUR', total DECIMAL(12,2) NOT NULL DEFAULT 0, state ENUM('new','paid') NOT NULL DEFAULT 'new', KEY idx_total (total, currency), CONSTRAINT fk_coupon FOREIGN KEY (coupon_id) REFERENCES coupons (id) ON DELETE SET NULL)",
    "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY, email VARCHAR(255) NOT NULL COMMENT 'login') COMMENT 'people'",
];

const TARGET: &[&str] = &[
    "CREATE TABLE legacy (id INT NOT NULL PRIMARY KEY)",
    "CREATE TABLE orders (id BIGINT NOT NULL PRIMARY KEY, currency CHAR(3) NOT NULL, total DECIMAL(10,2) NOT NULL DEFAULT 0, legacy_id INT NULL, CONSTRAINT fk_legacy FOREIGN KEY (legacy_id) REFERENCES legacy (id))",
    "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY, email VARCHAR(190) NOT NULL, fax VARCHAR(40) NULL)",
];

fn round_trip(cfg: &ConnConfig, pass: &str, d: Dialect, source: Side, target: Side) -> T {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    let conn = conn.as_mut();
    let (from, to) = (source.0, target.0);
    // A database cannot be dropped while the connection is in it (SQL Server).
    let admin = if d == Dialect::MsSql { "master" } else { "" };
    for (db, statements) in [source, target] {
        run(conn, admin, &format!("DROP DATABASE IF EXISTS {db}"))?;
        run(conn, admin, &format!("CREATE DATABASE {db}"))?;
        for sql in statements {
            run(conn, db, sql)?;
        }
    }
    let (source, target) = (tables(conn, from)?, tables(conn, to)?);
    let mut diff = compare(&source, &target, d);
    // Everything, removals too: afterwards nothing may differ.
    for t in &mut diff {
        t.set_all(true);
        assert!(t.problems(d).is_empty(), "{}", t.title());
    }
    let sql = script(&diff, to, d);
    for statement in &sql {
        run(conn, to, statement)?;
    }
    let after = compare(&source, &tables(conn, to)?, d);
    let left: Vec<_> = after.iter().filter(|t| t.status() != Status::Same).collect();
    assert!(
        left.is_empty(),
        "script:\n{}\nstill differs: {left:#?}",
        sql.join(";\n")
    );
    for db in [from, to] {
        run(conn, admin, &format!("DROP DATABASE {db}"))?;
    }
    Ok(())
}

#[test]
fn comparison_script_makes_mysql_databases_equal() -> T {
    let Some((cfg, pass)) = target("DBCRAFT_TEST_MYSQL", DbKind::MariaDb) else {
        eprintln!("skipped: DBCRAFT_TEST_MYSQL is not set");
        return Ok(());
    };
    round_trip(
        &cfg,
        &pass,
        Dialect::MySql,
        ("dbcraft_dump_cmp_a", SOURCE),
        ("dbcraft_dump_cmp_b", TARGET),
    )
}

const MS_SOURCE: &[&str] = &[
    "CREATE TABLE dbo.coupons (id INT IDENTITY(1,1) NOT NULL PRIMARY KEY, code NVARCHAR(32) NOT NULL UNIQUE)",
    "CREATE TABLE dbo.orders (id BIGINT NOT NULL PRIMARY KEY, coupon_id INT NULL CONSTRAINT fk_coupon REFERENCES dbo.coupons (id), currency CHAR(3) NOT NULL DEFAULT 'EUR', total DECIMAL(12,2) NOT NULL DEFAULT 0 CONSTRAINT ck_total CHECK (total >= 0))",
    "CREATE INDEX idx_total ON dbo.orders (total, currency)",
];

const MS_TARGET: &[&str] = &[
    "CREATE TABLE dbo.legacy (id INT NOT NULL PRIMARY KEY)",
    "CREATE TABLE dbo.orders (id BIGINT NOT NULL PRIMARY KEY, currency CHAR(3) NOT NULL, total DECIMAL(10,2) NOT NULL DEFAULT 0, legacy_id INT NULL CONSTRAINT fk_legacy REFERENCES dbo.legacy (id))",
];

#[test]
fn comparison_script_makes_sql_server_databases_equal() -> T {
    let Some((cfg, pass)) = target("DBCRAFT_TEST_MSSQL", DbKind::MsSql) else {
        eprintln!("skipped: DBCRAFT_TEST_MSSQL is not set");
        return Ok(());
    };
    round_trip(
        &cfg,
        &pass,
        Dialect::MsSql,
        ("dbcraft_dump_cmp_a", MS_SOURCE),
        ("dbcraft_dump_cmp_b", MS_TARGET),
    )
}
