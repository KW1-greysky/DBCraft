//! Against real database files in a temporary folder.

use dbcraft_core::{ColumnInfo, ConnConfig, DbKind, DesignColumn, Limits, ObjectPath, Outcome, TableDesign, Value};
use dbcraft_sql::sqlite::plan;

use super::SqliteConn;
use crate::{CancelToken, Connection, ErrorKind, SchemaChange};

struct File {
    _dir: tempfile::TempDir,
    cfg: ConnConfig,
}

fn file(setup: &str) -> File {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("a db #1 ä.db");
    let db = rusqlite::Connection::open(&path).expect("create");
    db.execute_batch(setup).expect("setup");
    let mut cfg = ConnConfig::new(1, "t", DbKind::Sqlite, "", "");
    cfg.file = path.display().to_string();
    File { _dir: dir, cfg }
}

fn run(c: &mut SqliteConn, sql: &str) -> crate::Result<Outcome> {
    c.execute("main", sql, &[], &Limits::default(), &CancelToken::new())
}

/// The result as text, one line per row.
fn text(c: &mut SqliteConn, sql: &str) -> String {
    match run(c, sql) {
        Ok(Outcome::Rows(rs)) => rs
            .rows
            .iter()
            .map(|r| r.iter().map(Value::display).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join("\n"),
        other => format!("{other:?}"),
    }
}

fn path(table: &str) -> ObjectPath {
    ObjectPath::new("main", "", table)
}

const SHOP: &str = "
CREATE TABLE customers (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL COLLATE NOCASE,
    age int, password text, secret_len AS (length(password)), UNIQUE (name), CHECK (age > 0));
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer INTEGER REFERENCES customers ON DELETE CASCADE, note);
CREATE INDEX by_age ON customers (age) WHERE age > 10;
CREATE TABLE log (line TEXT);
CREATE TRIGGER added AFTER INSERT ON customers BEGIN INSERT INTO log (line) VALUES (new.name); END;
CREATE VIEW people AS SELECT id, name, password AS hidden FROM customers;
INSERT INTO customers (name, age, password) VALUES ('Ada', 36, 's3cret'), ('Bo', 20, 'x'), ('Cy', 30, 'y');
DELETE FROM customers WHERE name = 'Cy';
INSERT INTO orders VALUES (1, 1, 'first'), (2, 2, x'00ff');
";

#[test]
fn only_an_existing_file_given_by_its_full_path_opens() {
    let f = file(SHOP);
    for bad in ["", "relative.db", ":memory:", "file:x?mode=memory"] {
        let mut cfg = f.cfg.clone();
        cfg.file = bad.into();
        assert!(SqliteConn::open(&cfg).is_err(), "{bad}");
    }
    let mut cfg = f.cfg.clone();
    cfg.file.push_str(".typo");
    assert!(SqliteConn::open(&cfg).is_err());
    assert!(!std::path::Path::new(&cfg.file).exists(), "nothing is created");
    assert!(SqliteConn::open(&f.cfg).is_ok());
}

#[test]
fn the_catalog_describes_keys_indexes_and_generated_columns() {
    let f = file(SHOP);
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let list = c.objects("main", "").expect("objects");
    let tables: Vec<&str> = list.tables.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(tables, ["customers", "log", "orders"]);
    assert_eq!(
        (list.views, list.triggers),
        (vec!["people".into()], vec!["added".into()])
    );
    let t = c.describe(&path("customers")).expect("describe");
    assert_eq!(t.rebuild_blocked, "");
    let id = &t.columns[0];
    assert!(id.pk && id.auto && !id.nullable);
    assert_eq!(t.columns[1].collation, "NOCASE");
    assert_eq!(t.columns[4].generated, "length(password)");
    assert_eq!(t.checks[0].expr, "age > 0");
    let kinds: Vec<&str> = t.indexes.iter().map(|i| i.kind.as_str()).collect();
    assert_eq!(kinds, ["", "UNIQUE CONSTRAINT", "SPECIAL"]);
    let o = c.describe(&path("orders")).expect("describe");
    assert_eq!(o.foreign_keys[0].ref_columns, ["id"]);
    assert_eq!(o.foreign_keys[0].on_delete, "CASCADE");
}

#[test]
fn values_stay_what_they_are_and_one_statement_runs() {
    let f = file("CREATE TABLE v (a, d DATETIME)");
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let insert = c.execute(
        "main",
        "INSERT INTO v VALUES (?, ?)",
        &[
            Value::Bytes {
                len: 2,
                head: vec![0, 255],
            },
            Value::Text("2026-01-02 03:04:05".into()),
        ],
        &Limits::default(),
        &CancelToken::new(),
    );
    assert_eq!(insert.expect("insert"), Outcome::Affected { rows: 1 });
    assert_eq!(text(&mut c, "SELECT typeof(a), d FROM v"), "blob|2026-01-02 03:04:05");
    let e = run(&mut c, "SELECT 1; PRAGMA user_version = 7").expect_err("two statements");
    assert_eq!(e.message, "Only one statement at a time");
    assert_eq!(text(&mut c, "PRAGMA user_version"), "0");
    // A long text is cut for the grid, on a character boundary.
    let limits = Limits {
        max_cell_bytes: 3,
        ..Limits::default()
    };
    let out = c.execute("main", "SELECT 'ääää'", &[], &limits, &CancelToken::new());
    assert!(matches!(out, Ok(Outcome::Rows(rs)) if rs.cells_cut && rs.rows[0][0] == Value::Text("ä…".into())));
}

#[test]
fn a_statement_stops_at_its_time_limit() {
    let f = file("CREATE TABLE t (a)");
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let limits = Limits {
        timeout_ms: 50,
        ..Limits::default()
    };
    let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n";
    let e = c
        .execute("main", endless, &[], &limits, &CancelToken::new())
        .expect_err("stopped");
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(e.message.contains("time limit"), "{}", e.message);
}

#[test]
fn agents_read_and_never_see_redacted_columns() {
    let f = file(SHOP);
    let mut a = SqliteConn::open_agent(&f.cfg).expect("open");
    let mut ask = |sql: &str| a.execute_single("main", sql, &Limits::default(), &CancelToken::new());
    assert!(ask("SELECT id, name FROM customers").is_ok());
    assert!(ask("SELECT count(*) FROM orders").is_ok());
    for sql in [
        "SELECT password FROM customers",
        "SELECT u.'password' AS x FROM customers u",
        "SELECT hidden FROM people",
        "SELECT secret_len FROM customers",
        "SELECT id FROM customers WHERE password LIKE 's%'",
        "SELECT * FROM customers",
        "SELECT sql FROM sqlite_schema",
        "SELECT * FROM pragma_table_info('customers')",
        "ATTACH ':memory:' AS x",
        "PRAGMA query_only = OFF",
        "DELETE FROM log",
        "EXPLAIN PRAGMA query_only = OFF",
        "BEGIN",
    ] {
        assert!(ask(sql).is_err(), "{sql}");
    }
    // Outside agent statements the catalog still works, and nothing can be written.
    assert!(a.describe(&path("customers")).is_ok());
    assert!(run(&mut a, "DELETE FROM log").is_err());
}

/// The design of a table as the designer would send it, after `change`.
fn change(c: &mut SqliteConn, table: &str, edit: impl FnOnce(&mut TableDesign)) -> crate::Result<()> {
    let old = c.describe(&path(table))?;
    let mut design = TableDesign::from_table(&old);
    edit(&mut design);
    let plan = plan(&old, &design);
    c.change_schema(&SchemaChange::Alter {
        expected: Box::new(old),
        plan,
    })
}

#[test]
fn native_changes_need_no_rebuild() {
    let f = file(SHOP);
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let old = c.describe(&path("log")).expect("describe");
    let mut design = TableDesign::from_table(&old);
    design.columns[0].column.name = "text".into();
    design.columns.push(DesignColumn {
        was: None,
        column: ColumnInfo {
            name: "level".into(),
            ty: "int".into(),
            nullable: false,
            default: "0".into(),
            ..ColumnInfo::default()
        },
    });
    design.path.table = "messages".into();
    let p = plan(&old, &design);
    assert!(p.rebuild.is_none(), "{p:?}");
    c.change_schema(&SchemaChange::Alter {
        expected: Box::new(old),
        plan: p,
    })
    .expect("apply");
    assert_eq!(text(&mut c, "SELECT text, level FROM messages"), "Ada|0\nBo|0\nCy|0");
    // The trigger followed the new names.
    run(&mut c, "INSERT INTO customers (name) VALUES ('Di')").expect("insert");
    assert_eq!(text(&mut c, "SELECT count(*) FROM messages"), "4");
}

#[test]
fn a_rebuild_keeps_rows_references_triggers_indexes_and_ids() {
    let f = file(SHOP);
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    change(&mut c, "customers", |d| d.columns[2].column.ty = "bigint".into()).expect("rebuild");
    assert_eq!(text(&mut c, "SELECT count(*) FROM orders"), "2", "no cascade");
    assert_eq!(
        text(&mut c, "SELECT name, password, secret_len FROM customers"),
        "Ada|s3cret|6\nBo|x|1"
    );
    assert_eq!(text(&mut c, "SELECT name FROM people WHERE name = 'ada'"), "Ada");
    let ddl = c.ddl(&path("customers")).expect("ddl");
    for kept in [
        "COLLATE NOCASE",
        "UNIQUE (\"name\")",
        "CHECK (age > 0)",
        "WHERE age > 10",
        "TRIGGER added",
    ] {
        assert!(ddl.contains(kept), "{kept}: {ddl}");
    }
    // Id 3 was deleted: it is not handed out again.
    run(&mut c, "INSERT INTO customers (name) VALUES ('Di')").expect("insert");
    assert_eq!(text(&mut c, "SELECT id FROM customers WHERE name = 'Di'"), "4");
    assert_eq!(text(&mut c, "PRAGMA foreign_keys"), "1");
    // Renaming a column of a rebuilt table carries it into view, trigger and index.
    change(&mut c, "customers", |d| {
        d.columns[1].column.name = "full_name".into();
        d.columns[2].column.name = "years".into();
        d.columns[2].column.ty = "int".into();
        // The designer renames the columns in its indexes too.
        for c in d.indexes.iter_mut().flat_map(|i| &mut i.columns) {
            *c = match c.as_str() {
                "name" => "full_name".into(),
                "age" => "years".into(),
                other => other.into(),
            };
        }
        d.path.table = "clients".into();
    })
    .expect("rename and rebuild");
    assert_eq!(text(&mut c, "SELECT full_name FROM people WHERE id = 1"), "Ada");
    assert_eq!(text(&mut c, "SELECT count(*) FROM orders"), "2");
}

#[test]
fn a_change_that_cannot_keep_everything_changes_nothing() {
    let f = file(SHOP);
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let before = (
        c.ddl(&path("customers")).expect("ddl"),
        text(&mut c, "SELECT * FROM customers"),
    );
    // Rows violate the new definition; a view reads a column that goes away.
    assert!(
        change(&mut c, "customers", |d| d.columns[2].column.ty =
            "int CHECK (age > 25)".into())
        .is_err()
    );
    assert!(
        change(&mut c, "customers", |d| {
            d.columns.remove(1);
            d.indexes.retain(|i| i.columns != ["name"]);
        })
        .is_err()
    );
    assert_eq!(
        before,
        (
            c.ddl(&path("customers")).expect("ddl"),
            text(&mut c, "SELECT * FROM customers")
        )
    );
    assert_eq!(text(&mut c, "PRAGMA foreign_keys"), "1");
    assert_eq!(c.in_transaction(), Some(false));
    // Referenced tables are neither dropped nor emptied.
    for keep_table in [false, true] {
        let e = c
            .change_schema(&SchemaChange::Remove {
                table: "customers".into(),
                keep_table,
            })
            .expect_err("referenced");
        assert!(e.message.contains("orders"), "{}", e.message);
    }
    // A definition with something unknown is not rebuilt.
    let f = file("CREATE TABLE s (a int) STRICT");
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    let e = change(&mut c, "s", |d| d.columns[0].column.ty = "text".into()).expect_err("blocked");
    assert_eq!(e.kind, ErrorKind::Unsupported);
}

#[test]
fn a_replaced_file_is_noticed() {
    let f = file("CREATE TABLE t (a)");
    let mut c = SqliteConn::open(&f.cfg).expect("open");
    assert!(c.ping().is_ok());
    std::fs::remove_file(&f.cfg.file).expect("remove");
    assert!(c.ping().is_err());
}
