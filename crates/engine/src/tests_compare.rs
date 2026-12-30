//! Structure comparison: compare two databases on a real server, run the script, compare again.
//! Runs when `DBCRAFT_TEST_MYSQL` is set.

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
    let list = conn.objects(db, "").map_err(|e| e.message)?.tables;
    list.iter()
        .map(|(name, _)| conn.describe(&ObjectPath::new(db, "", name)).map_err(|e| e.message))
        .collect()
}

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

fn round_trip(cfg: &ConnConfig, pass: &str, from: &str, to: &str) -> T {
    let mut conn = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
    let conn = conn.as_mut();
    for (db, statements) in [(from, SOURCE), (to, TARGET)] {
        run(conn, "", &format!("DROP DATABASE IF EXISTS {db}"))?;
        run(conn, "", &format!("CREATE DATABASE {db}"))?;
        for sql in statements {
            run(conn, db, sql)?;
        }
    }
    let (source, target) = (tables(conn, from)?, tables(conn, to)?);
    let mut diff = compare(&source, &target, Dialect::MySql);
    // Everything, removals too: afterwards nothing may differ.
    for t in &mut diff {
        t.set_all(true);
        assert!(t.problems(Dialect::MySql).is_empty(), "{}", t.title());
    }
    let sql = script(&diff, to, Dialect::MySql);
    for statement in &sql {
        run(conn, to, statement)?;
    }
    let after = compare(&source, &tables(conn, to)?, Dialect::MySql);
    let left: Vec<_> = after.iter().filter(|t| t.status() != Status::Same).collect();
    assert!(
        left.is_empty(),
        "script:\n{}\nstill differs: {left:#?}",
        sql.join(";\n")
    );
    for db in [from, to] {
        run(conn, "", &format!("DROP DATABASE {db}"))?;
    }
    Ok(())
}

#[test]
fn comparison_script_makes_mysql_databases_equal() -> T {
    let Some((cfg, pass)) = target("DBCRAFT_TEST_MYSQL", DbKind::MariaDb) else {
        eprintln!("skipped: DBCRAFT_TEST_MYSQL is not set");
        return Ok(());
    };
    round_trip(&cfg, &pass, "dbcraft_dump_cmp_a", "dbcraft_dump_cmp_b")
}
