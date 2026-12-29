//! SQL dump of a database (or some of its tables) into one file, written in Rust on the job's
//! own connection (no mysqldump). KONZEPT 9.12: SQL only, no users or rights; MySQL takes the
//! server's `SHOW CREATE` text inside a consistent snapshot; SQL Server gets generated table
//! DDL plus `sys.sql_modules` text, foreign keys after the data, a snapshot when the database
//! allows one (else a note in the file head).
//!
//! Order in the file: tables, routines and views, data, (T-SQL) foreign keys, triggers. Triggers
//! come last so the restored data does not fire them. An object whose definition cannot be read
//! is named in the file and in an error log next to it; the job then ends "done with errors".

use std::path::PathBuf;

use dbcraft_core::{Limits, ObjectPath, Outcome, TableInfo, Value};
use dbcraft_driver::{Connection, DriverError, ErrorKind, RowSink};
use dbcraft_i18n::trf;
use dbcraft_sql::ddl::string_literal;
use dbcraft_sql::dump::{comment, delimited, order_views, strip_definer};
use dbcraft_sql::export::{Encoder, Format};
use dbcraft_sql::{Dialect, ddl, generate, quote_ident};

use crate::export::{Target, human_bytes, table_select};
use crate::jobs::{Finished, JobCtx, Work};

/// T-SQL: a `GO` after this many INSERT statements keeps the restore's batches small.
const INSERTS_PER_BATCH: u64 = 10;

#[derive(Clone, Debug)]
pub struct DumpSpec {
    pub db: String,
    /// SQL Server: only this schema; empty = every schema. MySQL: unused.
    pub schema: String,
    /// Only these tables (no views, routines, triggers); empty = the whole database.
    pub tables: Vec<String>,
    pub structure: bool,
    pub data: bool,
    /// Drop each object before creating it.
    pub drop: bool,
    pub rows_per_statement: usize,
    pub path: PathBuf,
    pub overwrite: bool,
    pub dialect: Dialect,
    /// Rows expected (sum of table estimates) for the progress bar.
    pub total_rows: Option<u64>,
}

pub fn work(spec: DumpSpec) -> Work {
    Box::new(move |conn: &mut dyn Connection, ctx: &JobCtx| run(conn, ctx, &spec))
}

/// Definitions can be long; they are read whole or not at all.
const DEF_LIMITS: Limits = Limits {
    max_rows: 100_000,
    max_cell_bytes: 16 * 1024 * 1024,
    timeout_ms: 0,
};

/// A routine, view or trigger: schema, name, kind word for DROP, text.
struct Module {
    schema: String,
    name: String,
    kind: &'static str,
    text: String,
}

struct Dumper<'a> {
    conn: &'a mut dyn Connection,
    ctx: &'a JobCtx,
    spec: &'a DumpSpec,
    out: Target,
    /// Objects not dumped: "kind name: reason".
    missing: Vec<String>,
    rows: u64,
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Text(s) | Value::DateTime(s) | Value::Dec(s) => Some(s.clone()),
        Value::Bytes { len, head } if head.len() as u64 == *len => String::from_utf8(head.clone()).ok(),
        _ => None,
    }
}

impl Dumper<'_> {
    fn d(&self) -> Dialect {
        self.spec.dialect
    }

    fn w(&mut self, s: &str) -> Result<(), String> {
        self.out.write(s)?;
        let bytes = self.out.bytes;
        self.ctx.update(|p| p.bytes = bytes);
        Ok(())
    }

    /// One statement; T-SQL ends each with `GO` (modules must start a batch).
    fn stmt(&mut self, s: &str) -> Result<(), String> {
        let s = s.trim_end();
        match self.d() {
            Dialect::MySql if s.ends_with(';') => self.w(&format!("{s}\n")),
            Dialect::MySql => self.w(&format!("{s};\n")),
            Dialect::Sqlite if s.ends_with(';') => self.w(&format!("{s}\n")),
            Dialect::Sqlite => self.w(&format!("{s};\n")),
            Dialect::MsSql => self.w(&format!("{s}\nGO\n")),
        }
    }

    fn exec(&mut self, sql: &str) -> Result<(), String> {
        self.ctx.cancel.check().map_err(|e| e.message)?;
        self.conn
            .execute(&self.spec.db, sql, &[], &DEF_LIMITS, &self.ctx.cancel)
            .map(|_| ())
            .map_err(|e| e.message)
    }

    /// All rows of a catalog query; cut values count as an error.
    fn rows(&mut self, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>, String> {
        self.ctx.cancel.check().map_err(|e| e.message)?;
        match self
            .conn
            .execute(&self.spec.db, sql, params, &DEF_LIMITS, &self.ctx.cancel)
        {
            Ok(Outcome::Rows(rs)) if rs.cells_cut || rs.truncated => {
                Err("the definition is larger than 16 MB".to_string())
            }
            Ok(Outcome::Rows(rs)) => Ok(rs.rows),
            Ok(_) => Ok(Vec::new()),
            Err(e) => Err(e.message),
        }
    }

    fn miss(&mut self, what: String) -> Result<(), String> {
        self.w(&comment(&format!("NOT DUMPED: {what}")))?;
        self.missing.push(what);
        self.ctx.update(|p| p.errors += 1);
        Ok(())
    }

    /// Start a snapshot. `None` = consistent; else why not (written into the file head).
    fn snapshot(&mut self) -> Option<String> {
        match self.d() {
            // The snapshot begins with the first read.
            Dialect::Sqlite => self
                .exec("BEGIN")
                .and_then(|()| self.exec("SELECT count(*) FROM main.sqlite_schema"))
                .err()
                .map(|e| format!("no consistent snapshot: {e}")),
            Dialect::MySql => {
                // TIMESTAMP values in UTC; the file sets the same zone for the restore.
                if let Err(e) = self.exec("SET time_zone = '+00:00'") {
                    return Some(format!("could not set the time zone to UTC: {e}"));
                }
                let r = self
                    .exec("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                    .and_then(|()| self.exec("START TRANSACTION WITH CONSISTENT SNAPSHOT"));
                r.err().map(|e| format!("no consistent snapshot: {e}"))
            }
            Dialect::MsSql => {
                let on = self
                    .rows(
                        "SELECT snapshot_isolation_state FROM sys.databases WHERE name = DB_NAME()",
                        &[],
                    )
                    .ok()
                    .and_then(|r| r.first().and_then(|row| row.first().cloned()));
                if !matches!(on, Some(Value::Int(1) | Value::UInt(1))) {
                    return Some(
                        "not a consistent snapshot: SNAPSHOT isolation is off for this database \
                         (ALLOW_SNAPSHOT_ISOLATION); changes made while the dump ran may be partly included"
                            .into(),
                    );
                }
                let r = self
                    .exec("SET TRANSACTION ISOLATION LEVEL SNAPSHOT")
                    .and_then(|()| self.exec("BEGIN TRANSACTION"));
                r.err().map(|e| format!("no consistent snapshot: {e}"))
            }
        }
    }

    fn end_snapshot(&mut self) {
        let sql = match self.d() {
            Dialect::MySql | Dialect::Sqlite => "COMMIT",
            Dialect::MsSql => "IF @@TRANCOUNT > 0 COMMIT",
        };
        let _ = self.exec(sql);
    }

    fn header(&mut self, note: Option<&str>) -> Result<(), String> {
        let d = self.d();
        let spec = self.spec;
        let mut h = format!(
            "DBCraft SQL dump\nServer: {}\nDatabase: {}{}\nDate: {}\nContent: {}{}\n",
            self.conn.info().version,
            spec.db,
            if spec.schema.is_empty() {
                String::new()
            } else {
                format!(", schema {}", spec.schema)
            },
            jiff::Timestamp::now(),
            match (spec.structure, spec.data) {
                (true, true) => "structure and data",
                (true, false) => "structure",
                _ => "data",
            },
            if spec.tables.is_empty() {
                String::new()
            } else {
                format!(" of the tables {}", spec.tables.join(", "))
            },
        );
        h.push_str(&match note {
            None => "Snapshot: consistent (one transaction)\n".to_string(),
            Some(n) => format!("Snapshot: {n}\n"),
        });
        h.push_str(match d {
            Dialect::Sqlite => "",
            Dialect::MySql => {
                "Not included: users, rights, definers (objects belong to whoever restores), events, CREATE DATABASE.\n\
                 TIMESTAMP values are in UTC (time_zone '+00:00').\n"
            }
            Dialect::MsSql => {
                "Not included: users, rights, CREATE DATABASE, user-defined types, sequences, synonyms, CLR objects.\n"
            }
        });
        h.push_str("Restore into an existing database (DBCraft: Run SQL file).\n");
        let mut s = comment(&h);
        s.push('\n');
        s.push_str(match d {
            Dialect::MySql => {
                "SET NAMES utf8mb4;\n\
                 SET @OLD_TIME_ZONE = @@TIME_ZONE, TIME_ZONE = '+00:00';\n\
                 SET @OLD_FOREIGN_KEY_CHECKS = @@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS = 0;\n\
                 SET @OLD_UNIQUE_CHECKS = @@UNIQUE_CHECKS, UNIQUE_CHECKS = 0;\n\
                 SET @OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO';\n\n"
            }
            Dialect::MsSql => "SET NOCOUNT ON;\nGO\n\n",
            // Off, or restoring a table would delete the rows that reference it.
            Dialect::Sqlite => "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\n\n",
        });
        self.w(&s)
    }

    fn footer(&mut self) -> Result<(), String> {
        let mut s = String::from("\n");
        if self.d() == Dialect::Sqlite {
            s.push_str("COMMIT;\nPRAGMA foreign_keys=ON;\n");
        }
        if self.d() == Dialect::MySql {
            s.push_str(
                "SET SQL_MODE = @OLD_SQL_MODE;\n\
                 SET UNIQUE_CHECKS = @OLD_UNIQUE_CHECKS;\n\
                 SET FOREIGN_KEY_CHECKS = @OLD_FOREIGN_KEY_CHECKS;\n\
                 SET TIME_ZONE = @OLD_TIME_ZONE;\n",
            );
        }
        if self.missing.is_empty() {
            s.push_str(&comment("Dump complete"));
        } else {
            s.push_str(&comment(&format!(
                "Dump INCOMPLETE, {} objects not dumped:\n{}",
                self.missing.len(),
                self.missing.join("\n")
            )));
        }
        self.w(&s)
    }

    fn path(&self, schema: &str, name: &str) -> ObjectPath {
        ObjectPath::new(&self.spec.db, schema, name)
    }

    /// Table name in the file: without the database (restore into any database).
    fn local(&self, schema: &str, name: &str) -> String {
        generate::table_name(&ObjectPath::new("", schema, name), self.d())
    }

    // ---- MySQL ------------------------------------------------------------------------------

    fn show_create(&mut self, what: &str, name: &str, col: usize) -> Result<String, String> {
        let sql = format!("SHOW CREATE {what} {}", quote_ident(name, Dialect::MySql));
        let rows = self.rows(&sql, &[])?;
        rows.first()
            .and_then(|r| r.get(col))
            .and_then(text_of)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "the server does not show the definition (missing privilege?)".to_string())
    }

    fn mysql(&mut self) -> Result<(), String> {
        let spec = self.spec;
        let objects = self.conn.objects(&spec.db, "").map_err(|e| e.message)?;
        let tables = pick_tables(&objects.tables, &spec.tables)?;
        let whole = spec.tables.is_empty();
        if spec.structure {
            for t in &tables {
                self.ctx.update(|p| p.step = t.clone());
                if spec.drop {
                    self.stmt(&format!("DROP TABLE IF EXISTS {}", self.local("", t)))?;
                }
                let path = self.path("", t);
                match self.conn.ddl(&path) {
                    Ok(ddl) => {
                        self.stmt(&ddl)?;
                        self.w("\n")?;
                    }
                    Err(e) => self.miss(format!("table {t}: {}", e.message))?,
                }
            }
        }
        if spec.structure && whole {
            for (kind, list) in [("PROCEDURE", &objects.procedures), ("FUNCTION", &objects.functions)] {
                for name in list {
                    self.ctx.update(|p| p.step = name.clone());
                    match self.show_create(kind, name, 2) {
                        Ok(text) => {
                            if spec.drop {
                                self.stmt(&format!("DROP {kind} IF EXISTS {}", self.local("", name)))?;
                            }
                            self.w(&delimited(&strip_definer(&text)))?;
                            self.w("\n")?;
                        }
                        Err(e) => self.miss(format!("{} {name}: {e}", kind.to_lowercase()))?,
                    }
                }
            }
            let mut views = Vec::new();
            for name in &objects.views {
                self.ctx.update(|p| p.step = name.clone());
                match self.show_create("VIEW", name, 1) {
                    Ok(text) => views.push((name.clone(), strip_definer(&text))),
                    Err(e) => self.miss(format!("view {name}: {e}"))?,
                }
            }
            for (name, text) in order_views(views, Dialect::MySql) {
                if spec.drop {
                    self.stmt(&format!("DROP VIEW IF EXISTS {}", self.local("", &name)))?;
                }
                self.stmt(&text)?;
                self.w("\n")?;
            }
        }
        if spec.data {
            for t in &tables {
                self.data("", t)?;
            }
        }
        if spec.structure && whole {
            for name in &objects.triggers {
                self.ctx.update(|p| p.step = name.clone());
                match self.show_create("TRIGGER", name, 2) {
                    Ok(text) => {
                        self.w(&delimited(&strip_definer(&text)))?;
                        self.w("\n")?;
                    }
                    Err(e) => self.miss(format!("trigger {name}: {e}"))?,
                }
            }
        }
        Ok(())
    }

    // ---- SQLite -----------------------------------------------------------------------------

    /// Definitions word for word as the file keeps them; tables and rows first, then indexes,
    /// views and triggers (which would otherwise fire while the rows go in).
    fn sqlite(&mut self) -> Result<(), String> {
        let spec = self.spec;
        let objects = self.conn.objects(&spec.db, "").map_err(|e| e.message)?;
        let tables = pick_tables(&objects.tables, &spec.tables)?;
        let whole = spec.tables.is_empty();
        let schema: Vec<[String; 4]> = self
            .rows(
                "SELECT type, name, tbl_name, sql FROM main.sqlite_schema WHERE sql IS NOT NULL ORDER BY rowid",
                &[],
            )?
            .iter()
            .map(|r| [0, 1, 2, 3].map(|i| r.get(i).and_then(text_of).unwrap_or_default()))
            .collect();
        let definition = |name: &str| {
            schema
                .iter()
                .find(|o| o[0] == "table" && o[1] == name)
                .map(|o| o[3].clone())
        };
        if spec.structure {
            for t in &tables {
                self.ctx.update(|p| p.step = t.clone());
                if spec.drop {
                    self.stmt(&format!("DROP TABLE IF EXISTS {}", self.local("", t)))?;
                }
                match definition(t) {
                    Some(sql) => self.stmt(&sql)?,
                    None => self.miss(format!("table {t}: no definition"))?,
                }
                self.w("\n")?;
            }
        }
        if spec.data {
            for t in &tables {
                let sql = definition(t).unwrap_or_default().to_ascii_lowercase().replace(' ', "");
                // A full-text index over other data has no rows of its own to copy.
                if sql.starts_with("createvirtualtable") && sql.contains("content=") {
                    self.miss(format!("data of {t}: the index keeps no copy of its own, rebuild it"))?;
                    continue;
                }
                self.data("", t)?;
            }
        }
        // Ids that were deleted must not be handed out again after a restore.
        if spec.structure
            && spec.data
            && schema
                .iter()
                .any(|o| o[3].to_ascii_uppercase().contains("AUTOINCREMENT"))
        {
            let rows = self.rows("SELECT name, seq FROM main.sqlite_sequence", &[])?;
            for r in rows {
                let name = r.first().and_then(text_of).unwrap_or_default();
                if let (true, Some(Value::Int(seq))) = (tables.contains(&name), r.get(1)) {
                    let name = string_literal(&name, Dialect::Sqlite);
                    self.stmt(&format!("DELETE FROM sqlite_sequence WHERE name = {name}"))?;
                    self.stmt(&format!(
                        "INSERT INTO sqlite_sequence (name, seq) VALUES ({name}, {seq})"
                    ))?;
                }
            }
        }
        if spec.structure {
            for kind in ["index", "view", "trigger"] {
                for [ty, name, table, sql] in &schema {
                    let wanted = whole || (kind != "view" && tables.contains(table));
                    if ty != kind || !wanted {
                        continue;
                    }
                    if spec.drop && kind != "index" {
                        let object = self.local("", name);
                        self.stmt(&format!("DROP {} IF EXISTS {object}", kind.to_ascii_uppercase()))?;
                    }
                    self.stmt(sql)?;
                    self.w("\n")?;
                }
            }
        }
        // Many programs keep their schema version here.
        if spec.structure && whole {
            for pragma in ["user_version", "application_id"] {
                let value = self.rows(&format!("PRAGMA {pragma}"), &[])?;
                if let Some(Value::Int(v)) = value.first().and_then(|r| r.first())
                    && *v != 0
                {
                    self.stmt(&format!("PRAGMA {pragma} = {v}"))?;
                }
            }
        }
        Ok(())
    }

    // ---- SQL Server -------------------------------------------------------------------------

    fn modules(&mut self, schema: &str) -> Result<Vec<Module>, String> {
        let rows = self.rows(
            "SELECT s.name, o.name, RTRIM(o.type), m.definition \
             FROM sys.sql_modules m JOIN sys.objects o ON o.object_id = m.object_id \
             JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE o.is_ms_shipped = 0 AND o.type IN ('V', 'P', 'FN', 'IF', 'TF', 'TR') AND s.name = @P1 \
             ORDER BY o.create_date, o.object_id",
            &[Value::Text(schema.to_string())],
        )?;
        Ok(rows
            .iter()
            .map(|r| {
                let get = |i: usize| r.get(i).and_then(text_of).unwrap_or_default();
                Module {
                    schema: get(0),
                    name: get(1),
                    kind: match get(2).as_str() {
                        "V" => "VIEW",
                        "P" => "PROCEDURE",
                        "TR" => "TRIGGER",
                        _ => "FUNCTION",
                    },
                    // NULL without the VIEW DEFINITION permission.
                    text: get(3),
                }
            })
            .collect())
    }

    fn module(&mut self, m: &Module) -> Result<(), String> {
        if m.text.trim().is_empty() {
            return self.miss(format!(
                "{} {}.{}: the server does not show the definition (VIEW DEFINITION permission missing?)",
                m.kind.to_lowercase(),
                m.schema,
                m.name
            ));
        }
        self.stmt(&m.text)?;
        self.w("\n")
    }

    fn mssql(&mut self) -> Result<(), String> {
        let spec = self.spec;
        let d = Dialect::MsSql;
        let whole = spec.tables.is_empty();
        let schemas = if spec.schema.is_empty() {
            self.conn.schemas(&spec.db).map_err(|e| e.message)?
        } else {
            vec![spec.schema.clone()]
        };
        // Everything is read first: dropping needs the keys of all tables.
        let mut tables: Vec<TableInfo> = Vec::new();
        let mut modules: Vec<Module> = Vec::new();
        for schema in &schemas {
            let objects = self.conn.objects(&spec.db, schema).map_err(|e| e.message)?;
            for t in pick_tables(&objects.tables, &spec.tables)? {
                self.ctx.update(|p| p.step = t.clone());
                let path = self.path(schema, &t);
                match self.conn.describe(&path) {
                    Ok(info) => tables.push(info),
                    Err(e) => self.miss(format!("table {schema}.{t}: {}", e.message))?,
                }
            }
            if spec.structure && whole {
                match self.modules(schema) {
                    Ok(list) => modules.extend(list),
                    Err(e) => self.miss(format!("views, routines and triggers of schema {schema}: {e}"))?,
                }
            }
        }
        if spec.structure {
            if whole {
                for s in schemas.iter().filter(|s| !s.eq_ignore_ascii_case("dbo")) {
                    let create = format!("CREATE SCHEMA {}", quote_ident(s, d));
                    self.stmt(&format!(
                        "IF SCHEMA_ID({}) IS NULL EXEC({})",
                        ddl::string_literal(s, d),
                        ddl::string_literal(&create, d)
                    ))?;
                }
            }
            if spec.drop {
                for m in modules.iter().rev().filter(|m| m.kind != "TRIGGER") {
                    self.stmt(&format!("DROP {} IF EXISTS {}", m.kind, self.local(&m.schema, &m.name)))?;
                }
                for t in &tables {
                    let name = generate::table_name(&t.path, d);
                    for fk in &t.foreign_keys {
                        let id = format!("{}.{}", quote_ident(&t.path.schema, d), quote_ident(&fk.name, d));
                        self.stmt(&format!(
                            "IF OBJECT_ID({}, N'F') IS NOT NULL ALTER TABLE {name} DROP CONSTRAINT {}",
                            ddl::string_literal(&id, d),
                            quote_ident(&fk.name, d)
                        ))?;
                    }
                }
                for t in &tables {
                    self.stmt(&format!("DROP TABLE IF EXISTS {}", generate::table_name(&t.path, d)))?;
                }
            }
            for t in &tables {
                self.ctx.update(|p| p.step = t.path.table.clone());
                let mut bare = t.clone();
                bare.foreign_keys.clear();
                bare.path.db.clear();
                for s in ddl::create_statements(&bare, d) {
                    self.stmt(&s)?;
                }
                self.w("\n")?;
            }
            for m in modules.iter().filter(|m| m.kind != "TRIGGER") {
                self.module(m)?;
            }
        }
        if spec.data {
            // Data alone goes into tables that may have keys and triggers already.
            let guard = !spec.structure;
            for t in &tables {
                let name = generate::table_name(&t.path, d);
                if guard {
                    self.stmt(&format!("ALTER TABLE {name} NOCHECK CONSTRAINT ALL"))?;
                    self.stmt(&format!("DISABLE TRIGGER ALL ON {name}"))?;
                }
                self.data(&t.path.schema, &t.path.table)?;
            }
            if guard {
                for t in &tables {
                    let name = generate::table_name(&t.path, d);
                    self.stmt(&format!("ENABLE TRIGGER ALL ON {name}"))?;
                    self.stmt(&format!("ALTER TABLE {name} WITH CHECK CHECK CONSTRAINT ALL"))?;
                }
            }
        }
        if spec.structure {
            for t in &tables {
                let mut bare = t.clone();
                bare.path.db.clear();
                for fk in &t.foreign_keys {
                    self.stmt(&ddl::add_foreign_key(&bare, fk, d))?;
                }
            }
            for m in modules.iter().filter(|m| m.kind == "TRIGGER") {
                self.module(m)?;
            }
        }
        Ok(())
    }

    // ---- data -------------------------------------------------------------------------------

    fn data(&mut self, schema: &str, table: &str) -> Result<(), String> {
        let d = self.d();
        self.ctx.update(|p| p.step = table.to_string());
        let path = self.path(schema, table);
        let (sql, identity) = match table_select(&mut *self.conn, &path, "", None, d, true) {
            Ok(v) => v,
            Err(e) => return self.miss(format!("data of {table}: {e}")),
        };
        self.w(&comment(&format!("Data of {}", self.local(schema, table))))?;
        let format = Format::Insert {
            table: ObjectPath::new("", schema, table),
            dialect: d,
            rows_per_statement: self.spec.rows_per_statement,
            identity_insert: identity,
        };
        let db = self.spec.db.clone();
        let cancel = self.ctx.cancel.clone();
        let mut sink = DataSink {
            enc: Encoder::new(format),
            out: &mut self.out,
            ctx: self.ctx,
            rows: self.rows,
            statements: 0,
            tsql: d == Dialect::MsSql,
        };
        self.conn
            .stream(&db, &sql, &[], &cancel, &mut sink)
            .map_err(|e| trf("Data of {table}: {error}", &[("table", table), ("error", &e.message)]))?;
        let tail = sink.enc.finish();
        let rows = sink.rows;
        self.rows = rows;
        self.w(&tail)?;
        if d == Dialect::MsSql {
            self.w("GO\n")?;
        }
        self.w("\n")?;
        self.ctx.update(|p| p.rows = rows);
        Ok(())
    }
}

/// Rows into INSERT statements; T-SQL: `GO` every [`INSERTS_PER_BATCH`] statements.
struct DataSink<'a> {
    enc: Encoder,
    out: &'a mut Target,
    ctx: &'a JobCtx,
    rows: u64,
    statements: u64,
    tsql: bool,
}

fn write_err(e: String) -> DriverError {
    DriverError::new(ErrorKind::Unsupported, e)
}

impl RowSink for DataSink<'_> {
    fn columns(&mut self, columns: &[String], _types: &[String]) -> dbcraft_driver::Result<()> {
        let s = self.enc.begin(columns);
        self.out.write(&s).map_err(write_err)
    }

    fn row(&mut self, row: Vec<Value>) -> dbcraft_driver::Result<()> {
        self.ctx.cancel.check()?;
        let s = self.enc.row(row);
        if !s.is_empty() {
            self.out.write(&s).map_err(write_err)?;
            self.statements += 1;
            if self.tsql && self.statements.is_multiple_of(INSERTS_PER_BATCH) {
                self.out.write("GO\n").map_err(write_err)?;
            }
        }
        self.rows += 1;
        if self.rows.is_multiple_of(500) {
            let (rows, bytes) = (self.rows, self.out.bytes);
            self.ctx.update(|p| {
                p.rows = rows;
                p.bytes = bytes;
            });
        }
        Ok(())
    }
}

/// The tables to dump in server order; asked-for names must exist.
fn pick_tables(all: &[(String, u64)], wanted: &[String]) -> Result<Vec<String>, String> {
    if wanted.is_empty() {
        return Ok(all.iter().map(|(n, _)| n.clone()).collect());
    }
    if let Some(w) = wanted.iter().find(|w| !all.iter().any(|(n, _)| n == *w)) {
        return Err(trf("Unknown table: {table}", &[("table", w)]));
    }
    Ok(all
        .iter()
        .filter(|(n, _)| wanted.contains(n))
        .map(|(n, _)| n.clone())
        .collect())
}

fn run(conn: &mut dyn Connection, ctx: &JobCtx, spec: &DumpSpec) -> Result<Finished, String> {
    if !spec.structure && !spec.data {
        return Err(dbcraft_i18n::tr("Choose structure, data or both").into());
    }
    ctx.update(|p| p.total_rows = spec.total_rows);
    let out = Target::create(&spec.path, spec.overwrite)?;
    let mut dm = Dumper {
        conn,
        ctx,
        spec,
        out,
        missing: Vec::new(),
        rows: 0,
    };
    let note = dm.snapshot();
    dm.header(note.as_deref())?;
    match spec.dialect {
        Dialect::MySql => dm.mysql()?,
        Dialect::MsSql => dm.mssql()?,
        Dialect::Sqlite => dm.sqlite()?,
    }
    dm.end_snapshot();
    dm.footer()?;
    let Dumper { out, missing, rows, .. } = dm;
    let bytes = out.bytes;
    out.commit()?;
    let mut error_log = String::new();
    if !missing.is_empty() {
        let path = crate::sqlfile::log_path(&spec.path);
        let text = format!(
            "DBCraft: objects not in the dump {} ({})\n\n{}\n",
            spec.path.display(),
            jiff::Timestamp::now(),
            missing.join("\n")
        );
        error_log = match Target::create(&path, true).and_then(|mut t| {
            t.write(&text)?;
            t.commit()
        }) {
            Ok(()) => path.display().to_string(),
            Err(e) => trf("could not be written: {error}", &[("error", &e)]),
        };
    }
    ctx.update(|p| {
        p.rows = rows;
        p.bytes = bytes;
        p.step.clear();
    });
    let mut summary = trf(
        "{rows} rows, {size}",
        &[("rows", &rows.to_string()), ("size", &human_bytes(bytes))],
    );
    if !missing.is_empty() {
        summary = format!(
            "{summary} · {}",
            trf("{n} objects not dumped", &[("n", &missing.len().to_string())])
        );
    }
    if note.is_some() {
        summary = format!(
            "{summary} · {}",
            dbcraft_i18n::tr("no consistent snapshot (see the file head)")
        );
    }
    Ok(Finished { summary, error_log })
}
