//! Data comparison and synchronisation on real servers. Runs when `DBCRAFT_TEST_MYSQL` /
//! `DBCRAFT_TEST_MSSQL` are set.

use std::time::{Duration, Instant};

use dbcraft_core::{ConnConfig, DbKind, Limits, Outcome, Value};
use dbcraft_driver::{CancelToken, Connection};
use serde_json::{Value as Json, json};

use crate::Session;
use crate::datasync::{Comparison, DELETE, INSERT, Reason, UPDATE};
use crate::jobs::JobState;
use crate::tests_jobs::exec;
use crate::tests_sqlfile::target;

type T = Result<(), String>;

struct Bench {
    s: Session,
    server: Box<dyn Connection>,
    /// Database to run setup statements from.
    admin: &'static str,
    from: String,
    to: String,
}

impl Bench {
    fn new(cfg: &ConnConfig, pass: &str, name: &str) -> Result<Self, String> {
        let admin = if cfg.kind == DbKind::MsSql { "master" } else { "" };
        let server = dbcraft_driver::connect(cfg, Some(pass)).map_err(|e| e.message)?;
        let mut s = Session::new();
        let mut c = cfg.clone();
        c.id = 0;
        exec(&mut s, "conn.save", json!({ "config": c }))?;
        exec(&mut s, "conn.connect", json!({"conn": 1, "password": pass}))?;
        let mut bench = Self {
            s,
            server,
            admin,
            from: format!("dbcraft_dump_data_{name}_a"),
            to: format!("dbcraft_dump_data_{name}_b"),
        };
        for db in [bench.from.clone(), bench.to.clone()] {
            bench.sql(admin, &format!("DROP DATABASE IF EXISTS {db}"))?;
            bench.sql(admin, &format!("CREATE DATABASE {db}"))?;
        }
        Ok(bench)
    }

    fn sql(&mut self, db: &str, sql: &str) -> Result<Outcome, String> {
        self.server
            .execute(db, sql, &[], &Limits::default(), &CancelToken::new())
            .map_err(|e| format!("{sql}: {}", e.message))
    }

    fn both(&mut self, statements: &[&str]) -> T {
        for db in [self.from.clone(), self.to.clone()] {
            for sql in statements {
                self.sql(&db, sql)?;
            }
        }
        Ok(())
    }

    fn source(&mut self, sql: &str) -> T {
        let db = self.from.clone();
        self.sql(&db, sql).map(|_| ())
    }

    fn target(&mut self, sql: &str) -> T {
        let db = self.to.clone();
        self.sql(&db, sql).map(|_| ())
    }

    /// The first value of a query on the server.
    fn one(&mut self, sql: &str) -> Result<String, String> {
        match self.sql(self.admin, sql)? {
            Outcome::Rows(rs) => Ok(rs
                .rows
                .first()
                .and_then(|r| r.first())
                .map(Value::display)
                .unwrap_or_default()),
            _ => Err(format!("{sql}: no rows")),
        }
    }

    fn job(&mut self, command: &str, p: Json) -> Result<(u64, JobState), String> {
        let r = exec(&mut self.s, command, p)?;
        let id = r.get("job").and_then(Json::as_u64).ok_or("no job")?;
        let start = Instant::now();
        loop {
            self.s.tick();
            let state = self.s.jobs.get(id).map(|j| j.state.clone()).ok_or("job gone")?;
            if !state.is_active() {
                return Ok((id, state));
            }
            if start.elapsed() > Duration::from_secs(60) {
                return Err(format!("job still {state:?}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn compare(&mut self) -> Result<(u64, std::sync::Arc<Comparison>), String> {
        let p = json!({"source": {"conn": 1, "db": self.from}, "target": {"conn": 1, "db": self.to}});
        let (id, state) = self.job("data.compare", p)?;
        if state != JobState::Done {
            return Err(format!("compare: {state:?}"));
        }
        Ok((id, self.s.data_comparison(id).ok_or("no comparison")?))
    }

    /// Apply the chosen kinds to every comparable table; returns what went wrong, if anything.
    fn sync(&mut self, id: u64, c: &Comparison, take: [bool; 3]) -> Result<Option<String>, String> {
        let tables: Vec<Json> = c
            .tables
            .iter()
            .filter(|t| t.result.is_ok())
            .map(|t| json!({"table": t.title(), "insert": take[0], "update": take[1], "delete": take[2]}))
            .collect();
        let (job, state) = self.job("data.sync", json!({"job": id, "tables": tables, "confirmed": true}))?;
        let report = self.s.data_report(job).ok_or("no report")?;
        match (state, report.failed) {
            (JobState::Done, None) => Ok(None),
            (JobState::Failed(public), Some((table, why))) => {
                assert!(
                    public.contains(&table) && !public.contains(&why),
                    "the job's error names the table only: {public}"
                );
                Ok(Some(why))
            }
            (state, failed) => Err(format!("sync: {state:?} {failed:?}")),
        }
    }

    fn drop_databases(mut self) -> T {
        for db in [self.from.clone(), self.to.clone()] {
            let admin = self.admin;
            self.sql(admin, &format!("DROP DATABASE {db}"))?;
        }
        Ok(())
    }
}

/// (inserts, updates, deletes) per comparable table.
fn counts(c: &Comparison) -> Vec<(String, [u64; 3])> {
    c.tables
        .iter()
        .filter_map(|t| t.result.as_ref().ok().map(|d| (t.title(), d.counts)))
        .collect()
}

fn assert_equal(c: &Comparison) {
    for t in &c.tables {
        match &t.result {
            Ok(d) => assert_eq!(d.counts, [0; 3], "{}: {:#?}", t.title(), d.samples),
            Err(r) => assert!(matches!(r, Reason::Plan(_)), "{}: {r:?}", t.title()),
        }
    }
}

const MYSQL_TYPES: &str = "CREATE TABLE types (id BIGINT UNSIGNED NOT NULL PRIMARY KEY, f FLOAT, d DOUBLE, \
    n DECIMAL(30,10), b BIT(64), bin VARBINARY(10), bl BLOB, dt DATETIME(6), ts TIMESTAMP(6) NULL, t TIME(6), \
    y YEAR, day DATE, e ENUM('a','B'), s SET('x','y'), j JSON, txt TEXT, flag TINYINT(1))";

const MSSQL_TYPES: &str = "CREATE TABLE types (id INT IDENTITY(1,1) NOT NULL PRIMARY KEY, m MONEY, \
    dt DATETIME, sdt SMALLDATETIME, dt2 DATETIME2(7), dto DATETIMEOFFSET(7), day DATE, t TIME(7), r REAL, \
    f FLOAT, n DECIMAL(38,10), b BIT, vb VARBINARY(MAX), nv NVARCHAR(MAX), vc VARCHAR(20), g UNIQUEIDENTIFIER)";

/// Values that are easy to damage on the way arrive as they are.
fn every_type(cfg: &ConnConfig, pass: &str) -> T {
    let mssql = cfg.kind == DbKind::MsSql;
    let mut b = Bench::new(cfg, pass, "types")?;
    b.both(&[if mssql { MSSQL_TYPES } else { MYSQL_TYPES }])?;
    if mssql {
        b.source(
            "SET IDENTITY_INSERT types ON; INSERT INTO types (id, m, dt, sdt, dt2, dto, day, t, r, f, n, b, vb, nv, \
             vc, g) VALUES (7, 922337203685477.5807, '2024-03-04T05:06:07.997', '2024-03-04T05:06:00', \
             '2024-03-04T05:06:07.1234567', '2024-03-04T05:06:07.1234567+05:30', '0001-01-01', '23:59:59.9999999', \
             0.1234567, 0.1, 1234567890123456789.0123456789, 1, 0x00FF00, N'ä 🚀 '' \\', 'quote''s', NEWID()), \
             (8, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL); \
             SET IDENTITY_INSERT types OFF",
        )?;
    } else {
        b.source("SET SESSION sql_mode = ''")?;
        b.source(
            "INSERT INTO types VALUES (0, 16777217, 0.1, 12345678901234567890.0123456789, \
             b'1111111111111111111111111111111111111111111111111111111111111111', x'00FF00', x'0001', \
             '2024-03-04 05:06:07.123456', '2024-03-04 05:06:07.123456', '-838:59:59', 2024, '0000-00-00', 'B', \
             'x,y', '{\"a\": [1, null]}', 'ä 🚀 '' \\\\', 1), \
             (18446744073709551615, 0.1234567, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, \
             NULL, NULL, '', NULL)",
        )?;
    }
    let (id, c) = b.compare()?;
    assert_eq!(counts(&c).first().map(|c| c.1), Some([2, 0, 0]), "{:#?}", c.tables);
    assert_eq!(b.sync(id, &c, [true; 3])?, None);
    assert_equal(&b.compare()?.1);
    // And by the server's own judgement, not only by what the driver reads.
    let (from, to, schema) = (b.from.clone(), b.to.clone(), if mssql { ".dbo" } else { "" });
    let columns: &[&str] = if mssql {
        &[
            "m", "dt", "sdt", "dt2", "dto", "day", "t", "r", "f", "n", "b", "vb", "nv", "vc", "g",
        ]
    } else {
        &[
            "f", "d", "n", "b", "bin", "bl", "dt", "ts", "t", "y", "day", "e", "s", "j", "txt", "flag",
        ]
    };
    let same: Vec<String> = columns
        .iter()
        .map(|c| {
            if mssql {
                format!("(x.{c} = y.{c} OR (x.{c} IS NULL AND y.{c} IS NULL))")
            } else {
                format!("x.{c} <=> y.{c}")
            }
        })
        .collect();
    let sql = format!(
        "SELECT COUNT(*) FROM {from}{schema}.types x JOIN {to}{schema}.types y ON x.id = y.id AND {}",
        same.join(" AND ")
    );
    assert_eq!(b.one(&sql)?, "2", "{sql}");
    // Changed values are written back, too.
    b.target("UPDATE types SET n = 1, f = 2")?;
    let (id, c) = b.compare()?;
    assert_eq!(counts(&c).first().map(|c| c.1), Some([0, 2, 0]));
    assert_eq!(b.sync(id, &c, [true; 3])?, None);
    assert_equal(&b.compare()?.1);
    b.drop_databases()
}

const PARENT: &str = "CREATE TABLE parent (id INT NOT NULL PRIMARY KEY, name VARCHAR(20) NOT NULL UNIQUE)";
const CHILD: &str = "CREATE TABLE child (id INT NOT NULL PRIMARY KEY, parent_id INT NOT NULL, \
    CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES parent (id) ON DELETE CASCADE)";

/// Order of tables, cascading keys, changes since the comparison and errors in the middle.
fn safety(cfg: &ConnConfig, pass: &str) -> T {
    let mut b = Bench::new(cfg, pass, "safety")?;
    b.both(&[PARENT, CHILD])?;
    b.source("INSERT INTO parent VALUES (1, 'one'), (3, 'three')")?;
    b.source("INSERT INTO child VALUES (10, 1), (11, 3)")?;
    b.target("INSERT INTO parent VALUES (1, 'one'), (2, 'two')")?;
    b.target("INSERT INTO child VALUES (10, 2)")?;
    let to = b.to.clone();
    let schema = if cfg.kind == DbKind::MsSql { ".dbo" } else { "" };
    let children = format!("SELECT COUNT(*) FROM {to}{schema}.child");
    let parents = format!("SELECT COUNT(*) FROM {to}{schema}.parent");

    // Deleting parent 2 would take child 10 with it while the child still belongs to it.
    let (id, c) = b.compare()?;
    let failed = b.sync(id, &c, [false, false, true])?;
    assert!(
        failed.is_some_and(|f| f.contains("child")),
        "the guard stops the delete"
    );
    assert_eq!((b.one(&children)?, b.one(&parents)?), ("1".into(), "2".into()));

    // Something changed after the comparison: nothing of that table is written.
    let (id, c) = b.compare()?;
    b.target("UPDATE parent SET name = 'changed' WHERE id = 1")?;
    b.source("UPDATE parent SET name = 'late' WHERE id = 3")?;
    assert!(b.sync(id, &c, [true; 3])?.is_some());
    assert_eq!((b.one(&children)?, b.one(&parents)?), ("1".into(), "2".into()));

    // A unique value in the way: the table stays as it was.
    b.target("UPDATE parent SET name = 'late' WHERE id = 2")?;
    let (id, c) = b.compare()?;
    assert!(b.sync(id, &c, [true; 3])?.is_some());
    assert_eq!(b.one(&parents)?, "2");

    // Everything together: new rows first, the child moves, then the old parent goes.
    b.target("UPDATE parent SET name = 'two' WHERE id = 2")?;
    let (id, c) = b.compare()?;
    assert_eq!(b.sync(id, &c, [true; 3])?, None);
    assert_equal(&b.compare()?.1);
    assert_eq!((b.one(&children)?, b.one(&parents)?), ("2".into(), "2".into()));
    b.drop_databases()
}

fn run(var: &str, kind: DbKind, test: fn(&ConnConfig, &str) -> T) -> T {
    match target(var, kind) {
        Some((cfg, pass)) => test(&cfg, &pass),
        None => {
            eprintln!("skipped: {var} is not set");
            Ok(())
        }
    }
}

#[test]
fn data_sync_keeps_every_type_on_mysql() -> T {
    run("DBCRAFT_TEST_MYSQL", DbKind::MariaDb, every_type)
}

#[test]
fn data_sync_keeps_every_type_on_sql_server() -> T {
    run("DBCRAFT_TEST_MSSQL", DbKind::MsSql, every_type)
}

#[test]
fn data_sync_never_cascades_or_half_writes_on_mysql() -> T {
    run("DBCRAFT_TEST_MYSQL", DbKind::MariaDb, safety)
}

#[test]
fn data_sync_never_cascades_or_half_writes_on_sql_server() -> T {
    run("DBCRAFT_TEST_MSSQL", DbKind::MsSql, safety)
}

#[test]
fn data_sync_leaves_tables_that_cannot_roll_back_on_mysql() -> T {
    run("DBCRAFT_TEST_MYSQL", DbKind::MariaDb, |cfg, pass| {
        let mut b = Bench::new(cfg, pass, "engine")?;
        b.both(&["CREATE TABLE old (id INT NOT NULL PRIMARY KEY) ENGINE=MyISAM"])?;
        let (_, c) = b.compare()?;
        assert!(matches!(
            c.tables.first().map(|t| &t.result),
            Some(Err(Reason::Engine(_)))
        ));
        b.drop_databases()
    })
}

/// A cascading key from another database, a key the server would change by itself, and NULL
/// where MySQL would put something else.
#[test]
fn data_sync_guards_foreign_databases_keys_and_nulls_on_mysql() -> T {
    run("DBCRAFT_TEST_MYSQL", DbKind::MariaDb, |cfg, pass| {
        let mut b = Bench::new(cfg, pass, "guard")?;
        let other = "dbcraft_dump_data_guard_c";
        b.sql("", &format!("DROP DATABASE IF EXISTS {other}"))?;
        b.sql("", &format!("CREATE DATABASE {other}"))?;
        b.both(&[
            "CREATE TABLE parent (id INT NOT NULL PRIMARY KEY)",
            // Same name as the child elsewhere: the guard must not look at this one.
            "CREATE TABLE child (id INT NOT NULL PRIMARY KEY)",
            "CREATE TABLE stamps (n INT NOT NULL, at TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) \
             ON UPDATE CURRENT_TIMESTAMP(6), v INT, PRIMARY KEY (n, at))",
        ])?;
        let to = b.to.clone();
        b.sql(
            other,
            &format!(
                "CREATE TABLE child (id INT NOT NULL PRIMARY KEY, parent_id INT NOT NULL, \
                 FOREIGN KEY (parent_id) REFERENCES {to}.parent (id) ON DELETE CASCADE)"
            ),
        )?;
        b.target("INSERT INTO parent VALUES (1)")?;
        b.sql(other, "INSERT INTO child VALUES (10, 1)")?;
        b.source("INSERT INTO stamps VALUES (1, '2024-01-01 00:00:00', 2)")?;
        b.target("INSERT INTO stamps VALUES (1, '2024-01-01 00:00:00', 1)")?;

        let (id, c) = b.compare()?;
        let failed = b.sync(id, &c, [false, false, true])?;
        assert!(failed.is_some(), "the other database's row still belongs to the parent");
        assert_eq!(b.one(&format!("SELECT COUNT(*) FROM {other}.child"))?, "1");
        b.sql(other, "DELETE FROM child")?;

        let (id, c) = b.compare()?;
        assert_eq!(b.sync(id, &c, [true; 3])?, None);
        assert_equal(&b.compare()?.1);

        b.source("CREATE TABLE maybe (id INT NOT NULL PRIMARY KEY, at TIMESTAMP NULL)")?;
        b.target("CREATE TABLE maybe (id INT NOT NULL PRIMARY KEY, at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP)")?;
        b.source("INSERT INTO maybe VALUES (1, NULL)")?;
        let (id, c) = b.compare()?;
        assert!(b.sync(id, &c, [true; 3])?.is_some_and(|why| why.contains("at")));
        assert_eq!(b.one(&format!("SELECT COUNT(*) FROM {to}.maybe"))?, "0");

        b.sql("", &format!("DROP DATABASE {other}"))?;
        b.drop_databases()
    })
}

#[test]
fn the_kinds_are_in_the_order_of_the_counts() {
    assert_eq!([INSERT, UPDATE, DELETE], [0, 1, 2]);
}
