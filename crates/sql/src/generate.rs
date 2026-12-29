//! Statement generators per dialect: table pages, row changes (parameterised), DDL.
//!
//! Row changes come in two forms: `sql` with placeholders plus `params` (what is sent), and
//! `display` with the values inlined (only for the preview a human confirms).

use dbcraft_core::{ObjectPath, Value};

use crate::{Dialect, quote_ident};

/// A statement with its parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub sql: String,
    pub params: Vec<Value>,
    /// Values inlined, for previews only. Never sent to a server.
    pub display: String,
}

/// `schema.table` (T-SQL) or `table` (MySQL; the database is selected on the connection).
pub fn table_name(path: &ObjectPath, d: Dialect) -> String {
    // SQLite: a temporary table of the same name would otherwise take the statement.
    if d == Dialect::Sqlite && path.schema.is_empty() {
        format!("{}.{}", quote_ident("main", d), quote_ident(&path.table, d))
    } else if path.schema.is_empty() {
        quote_ident(&path.table, d)
    } else {
        format!("{}.{}", quote_ident(&path.schema, d), quote_ident(&path.table, d))
    }
}

/// SQL literal for previews: numbers bare, NULL, everything else quoted with `''` escaping.
pub fn literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Dec(_) => v.display(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Bytes { head, .. } => {
            let hex: String = head.iter().map(|b| format!("{b:02X}")).collect();
            format!("0x{hex}")
        }
        Value::Text(s) | Value::DateTime(s) => format!("'{}'", s.replace('\'', "''")),
    }
}

fn placeholder(d: Dialect, n: usize) -> String {
    match d {
        Dialect::MySql | Dialect::Sqlite => "?".into(),
        Dialect::MsSql => format!("@P{n}"),
    }
}

/// Builds `sql` (placeholders) and `display` (literals) side by side.
struct Builder {
    d: Dialect,
    sql: String,
    display: String,
    params: Vec<Value>,
}

impl Builder {
    fn new(d: Dialect) -> Self {
        Self {
            d,
            sql: String::new(),
            display: String::new(),
            params: Vec::new(),
        }
    }

    fn text(&mut self, s: &str) {
        self.sql.push_str(s);
        self.display.push_str(s);
    }

    fn value(&mut self, v: &Value) {
        // T-SQL: a NULL parameter has a type (nvarchar), and SQL Server refuses to convert that
        // to varbinary. The keyword NULL fits every column.
        if self.d == Dialect::MsSql && v.is_null() {
            self.text("NULL");
            return;
        }
        self.params.push(v.clone());
        self.sql.push_str(&placeholder(self.d, self.params.len()));
        self.display.push_str(&literal(v));
    }

    fn done(self) -> Stmt {
        Stmt {
            sql: self.sql,
            params: self.params,
            display: self.display,
        }
    }

    /// `WHERE k1 = ? AND k2 = ?`
    fn key_filter(&mut self, keys: &[(&str, &Value)]) {
        self.text(" WHERE ");
        for (i, (name, v)) in keys.iter().enumerate() {
            if i > 0 {
                self.text(" AND ");
            }
            self.text(&quote_ident(name, self.d));
            if v.is_null() {
                self.text(" IS NULL");
            } else {
                self.text(" = ");
                self.value(v);
            }
        }
    }
}

pub fn update(path: &ObjectPath, d: Dialect, set: &[(&str, &Value)], keys: &[(&str, &Value)]) -> Stmt {
    let mut b = Builder::new(d);
    b.text(&format!("UPDATE {} SET ", table_name(path, d)));
    for (i, (name, v)) in set.iter().enumerate() {
        if i > 0 {
            b.text(", ");
        }
        b.text(&quote_ident(name, d));
        b.text(" = ");
        b.value(v);
    }
    b.key_filter(keys);
    b.done()
}

/// INSERT of the given columns; columns not listed get their server default (or auto value).
pub fn insert(path: &ObjectPath, d: Dialect, values: &[(&str, &Value)]) -> Stmt {
    let mut b = Builder::new(d);
    if values.is_empty() {
        let rest = match d {
            Dialect::MySql => "() VALUES ()",
            Dialect::MsSql | Dialect::Sqlite => "DEFAULT VALUES",
        };
        b.text(&format!("INSERT INTO {} {rest}", table_name(path, d)));
        return b.done();
    }
    let cols: Vec<String> = values.iter().map(|(n, _)| quote_ident(n, d)).collect();
    b.text(&format!(
        "INSERT INTO {} ({}) VALUES (",
        table_name(path, d),
        cols.join(", ")
    ));
    for (i, (_, v)) in values.iter().enumerate() {
        if i > 0 {
            b.text(", ");
        }
        b.value(v);
    }
    b.text(")");
    b.done()
}

/// Multi-row INSERT with placeholders (CSV import): `INSERT INTO t (a, b) VALUES (?, ?), (?, ?)`.
/// Returns the SQL and its parameters (no preview text: batches can be large). T-SQL NULLs are
/// the keyword, as in [`insert`]. The caller keeps within the server's limits (T-SQL: 1000 rows,
/// 2100 parameters).
pub fn insert_rows(path: &ObjectPath, d: Dialect, columns: &[String], rows: Vec<Vec<Value>>) -> (String, Vec<Value>) {
    let cols: Vec<String> = columns.iter().map(|c| quote_ident(c, d)).collect();
    let mut sql = format!("INSERT INTO {} ({}) VALUES ", table_name(path, d), cols.join(", "));
    let mut params = Vec::new();
    for (r, row) in rows.into_iter().enumerate() {
        sql.push_str(if r == 0 { "(" } else { ", (" });
        for (i, v) in row.into_iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            if d == Dialect::MsSql && v.is_null() {
                sql.push_str("NULL");
            } else {
                params.push(v);
                sql.push_str(&placeholder(d, params.len()));
            }
        }
        sql.push(')');
    }
    (sql, params)
}

pub fn delete(path: &ObjectPath, d: Dialect, keys: &[(&str, &Value)]) -> Stmt {
    let mut b = Builder::new(d);
    b.text(&format!("DELETE FROM {}", table_name(path, d)));
    b.key_filter(keys);
    b.done()
}

/// One cell, found by the row's key (the grid loads long values in full this way).
pub fn select_cell(path: &ObjectPath, d: Dialect, column: &str, keys: &[(&str, &Value)]) -> Stmt {
    let mut b = Builder::new(d);
    b.text(&format!(
        "SELECT {} FROM {}",
        quote_ident(column, d),
        table_name(path, d)
    ));
    b.key_filter(keys);
    b.done()
}

/// One page of a table for the data grid. `filter` is the user's WHERE text (sent as written;
/// it is the user's own query on their own connection). Without an order, the key orders.
pub fn select_page(
    path: &ObjectPath,
    d: Dialect,
    filter: &str,
    order: Option<(&str, bool)>,
    key: &[&str],
    limit: u64,
    offset: u64,
) -> String {
    let mut s = format!("SELECT * FROM {}", table_name(path, d));
    let filter = filter.trim().trim_end_matches(';').trim();
    if !filter.is_empty() {
        s.push_str(&format!(" WHERE {filter}"));
    }
    let order = match order {
        Some((c, desc)) => format!("{}{}", quote_ident(c, d), if desc { " DESC" } else { "" }),
        None if !key.is_empty() => key.iter().map(|k| quote_ident(k, d)).collect::<Vec<_>>().join(", "),
        // T-SQL needs an ORDER BY for OFFSET/FETCH; `(SELECT NULL)` keeps the server's order.
        None => match d {
            Dialect::MySql | Dialect::Sqlite => String::new(),
            Dialect::MsSql => "(SELECT NULL)".into(),
        },
    };
    if !order.is_empty() {
        s.push_str(&format!(" ORDER BY {order}"));
    }
    match d {
        Dialect::MySql | Dialect::Sqlite => s.push_str(&format!(" LIMIT {limit} OFFSET {offset}")),
        Dialect::MsSql => s.push_str(&format!(" OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")),
    }
    s
}
