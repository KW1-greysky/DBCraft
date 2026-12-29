//! In-memory demo database (`MemoryDb`): the demo mode, screenshots and tests use it instead
//! of a server. It never stores anything; writes only report what they would touch, and
//! [`ServerInfo::demo`] tells every layer above to say so.

mod data;
mod eval;

#[cfg(test)]
mod tests;

pub use data::cell;
pub use eval::SCAN_CAP;

use dbcraft_core::{DbKind, Limits, ObjectList, ObjectPath, Outcome, ServerInfo, TableInfo, Value};
use dbcraft_sql::Dialect;

use crate::{CancelToken, Connection, DriverError, ErrorKind, Result};

pub struct MemoryDb {
    kind: DbKind,
    data: data::Dataset,
    info: ServerInfo,
    /// T-SQL `SET SHOWPLAN_ALL ON`: queries return their plan instead of rows.
    showplan: bool,
    /// The database selected last (`execute` with a database, or `USE`).
    current: String,
}

impl MemoryDb {
    /// Open a demo data set: `shop_live`, `shop_staging`, `erp`, `wordpress`.
    pub fn open(set: &str, kind: DbKind) -> Result<Self> {
        let data = data::dataset(set, kind)
            .ok_or_else(|| DriverError::new(ErrorKind::Connect, format!("Unknown demo data set '{set}'")))?;
        let info = ServerInfo {
            version: data.version.clone(),
            tls_verified: data.tls.is_some(),
            tls: data.tls.clone(),
            demo: true,
        };
        Ok(Self {
            kind,
            data,
            info,
            showplan: false,
            current: String::new(),
        })
    }

    fn dialect(&self) -> Dialect {
        match self.kind {
            DbKind::MsSql => Dialect::MsSql,
            // There is no SQLite demo.
            DbKind::MySql | DbKind::MariaDb | DbKind::Sqlite => Dialect::MySql,
        }
    }

    fn database(&self, db: &str) -> Result<&data::Database> {
        self.data
            .databases
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(db))
            .ok_or_else(|| DriverError::new(ErrorKind::NotFound, format!("Unknown database '{db}'")))
    }
}

impl Connection for MemoryDb {
    fn info(&self) -> &ServerInfo {
        &self.info
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(self.data.databases.iter().map(|d| d.name.clone()).collect())
    }

    fn schemas(&mut self, db: &str) -> Result<Vec<String>> {
        Ok(self.database(db)?.schemas.iter().map(|s| s.name.clone()).collect())
    }

    fn objects(&mut self, db: &str, schema: &str) -> Result<ObjectList> {
        let s = self
            .database(db)?
            .schemas
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(schema))
            .ok_or_else(|| DriverError::new(ErrorKind::NotFound, format!("Unknown schema '{schema}'")))?;
        Ok(ObjectList {
            tables: s
                .tables
                .iter()
                .map(|t| (t.path.table.clone(), t.rows_estimate))
                .collect(),
            views: s.views.clone(),
            procedures: s.procedures.clone(),
            functions: s.functions.clone(),
            triggers: s.triggers.clone(),
        })
    }

    fn describe(&mut self, path: &ObjectPath) -> Result<TableInfo> {
        self.data
            .table(path)
            .cloned()
            .ok_or_else(|| DriverError::new(ErrorKind::NotFound, format!("Unknown table '{}'", path.qualified())))
    }

    fn ddl(&mut self, path: &ObjectPath) -> Result<String> {
        let t = self.describe(path)?;
        Ok(dbcraft_sql::ddl::create_table(&t, self.dialect()))
    }

    fn execute(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        limits: &Limits,
        cancel: &CancelToken,
    ) -> Result<Outcome> {
        cancel.check()?;
        let up: String = sql
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_uppercase();
        // Like a server: the database stays selected (also by `USE x`) until another is given.
        if up.starts_with("USE ") {
            let name = sql.trim().get(4..).unwrap_or("").trim().trim_end_matches(';');
            let name = name.trim_matches(|c| matches!(c, '`' | '[' | ']' | '"'));
            self.database(name)?;
            self.current = name.to_string();
            return Ok(Outcome::Ok);
        }
        if !db.is_empty() {
            self.current = db.to_string();
        }
        let db = self.current.clone();
        let db = db.as_str();
        // Without a database (like a server connection with none selected) only statements
        // about databases work; the demo accepts them and changes nothing.
        if db.is_empty() {
            return if up.starts_with("CREATE DATABASE") || up.starts_with("DROP DATABASE") || up.starts_with("SET ") {
                Ok(Outcome::Ok)
            } else {
                Err(DriverError::new(ErrorKind::NotFound, "No database selected"))
            };
        }
        self.database(db)?;
        if self.kind == DbKind::MsSql && up.starts_with("SET SHOWPLAN_ALL") {
            self.showplan = up.trim_end_matches(';').ends_with(" ON");
            return Ok(Outcome::Ok);
        }
        if self.showplan && up.starts_with("SELECT") {
            let explain = format!("EXPLAIN {sql}");
            return eval::execute(&self.data, self.kind, db, &explain, params, limits, cancel);
        }
        eval::execute(&self.data, self.kind, db, sql, params, limits, cancel)
    }

    /// The demo has at most [`SCAN_CAP`] rows per table: run the query whole, then hand the
    /// rows over one by one.
    fn stream(
        &mut self,
        db: &str,
        sql: &str,
        params: &[Value],
        cancel: &CancelToken,
        sink: &mut dyn crate::RowSink,
    ) -> Result<u64> {
        let limits = Limits {
            max_rows: usize::try_from(SCAN_CAP).unwrap_or(usize::MAX / 2),
            max_cell_bytes: crate::STREAM_CELL_MAX,
            timeout_ms: 0,
        };
        let Outcome::Rows(rs) = self.execute(db, sql, params, &limits, cancel)? else {
            return Ok(0);
        };
        sink.columns(&rs.columns, &rs.types)?;
        let mut n = 0;
        for row in rs.rows {
            cancel.check()?;
            sink.row(row)?;
            n += 1;
        }
        Ok(n)
    }
}
