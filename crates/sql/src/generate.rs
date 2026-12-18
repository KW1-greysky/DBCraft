//! Statement generators per dialect: table pages, row changes (parameterised), DDL.
//!
//! Row changes come in two forms: `sql` with placeholders plus `params` (what is sent), and
//! `display` with the values inlined (only for the preview a human confirms).

use dbcraft_core::{ColumnInfo, ObjectPath, TableInfo, Value};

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
    if path.schema.is_empty() {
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
        Dialect::MySql => "?".into(),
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
            Dialect::MsSql => "DEFAULT VALUES",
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

pub fn delete(path: &ObjectPath, d: Dialect, keys: &[(&str, &Value)]) -> Stmt {
    let mut b = Builder::new(d);
    b.text(&format!("DELETE FROM {}", table_name(path, d)));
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
            Dialect::MySql => String::new(),
            Dialect::MsSql => "(SELECT NULL)".into(),
        },
    };
    if !order.is_empty() {
        s.push_str(&format!(" ORDER BY {order}"));
    }
    match d {
        Dialect::MySql => s.push_str(&format!(" LIMIT {limit} OFFSET {offset}")),
        Dialect::MsSql => s.push_str(&format!(" OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")),
    }
    s
}

fn column_def(c: &ColumnInfo, d: Dialect) -> String {
    let mut s = format!("{} {}", quote_ident(&c.name, d), c.ty);
    s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
    if c.auto {
        s.push_str(match d {
            Dialect::MySql => " AUTO_INCREMENT",
            Dialect::MsSql => " IDENTITY(1,1)",
        });
    }
    if !c.default.is_empty() && !(c.nullable && c.default.eq_ignore_ascii_case("NULL")) {
        s.push_str(&format!(" DEFAULT {}", c.default));
    }
    if d == Dialect::MySql && !c.comment.is_empty() {
        s.push_str(&format!(" COMMENT '{}'", c.comment.replace('\'', "''")));
    }
    s
}

/// CREATE TABLE for a described table.
pub fn create_table(t: &TableInfo, d: Dialect) -> String {
    let q = |s: &str| quote_ident(s, d);
    let name = table_name(&t.path, d);
    let mut lines: Vec<String> = t.columns.iter().map(|c| format!("  {}", column_def(c, d))).collect();
    let pk: Vec<String> = t.columns.iter().filter(|c| c.pk).map(|c| q(&c.name)).collect();
    if !pk.is_empty() {
        lines.push(match d {
            Dialect::MySql => format!("  PRIMARY KEY ({})", pk.join(", ")),
            Dialect::MsSql => format!(
                "  CONSTRAINT {} PRIMARY KEY ({})",
                q(&format!("PK_{}", t.path.table)),
                pk.join(", ")
            ),
        });
    }
    if d == Dialect::MySql {
        for ix in t.indexes.iter().filter(|i| !i.primary) {
            let cols: Vec<String> = ix.columns.iter().map(|c| q(c)).collect();
            lines.push(format!(
                "  {}KEY {} ({})",
                if ix.unique { "UNIQUE " } else { "" },
                q(&ix.name),
                cols.join(", ")
            ));
        }
    }
    for fk in &t.foreign_keys {
        lines.push(format!(
            "  CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {}",
            q(&fk.name),
            q(&fk.column),
            q(&fk.ref_table),
            q(&fk.ref_column),
            fk.on_delete
        ));
    }
    let mut s = format!("CREATE TABLE {name} (\n{}\n)", lines.join(",\n"));
    match d {
        Dialect::MySql => {
            s.push_str(" ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci");
            if !t.comment.is_empty() {
                s.push_str(&format!(" COMMENT='{}'", t.comment.replace('\'', "''")));
            }
            s.push(';');
        }
        Dialect::MsSql => {
            s.push_str(";\nGO");
            for ix in t.indexes.iter().filter(|i| !i.primary) {
                let cols: Vec<String> = ix.columns.iter().map(|c| q(c)).collect();
                s.push_str(&format!(
                    "\nCREATE {}NONCLUSTERED INDEX {} ON {name} ({});",
                    if ix.unique { "UNIQUE " } else { "" },
                    q(&ix.name),
                    cols.join(", ")
                ));
            }
        }
    }
    s
}

/// ALTER statements that turn `old` columns into `new` ones. Columns are matched by position
/// (renames show as RENAME); extra new columns are added, missing ones dropped.
pub fn alter_columns(path: &ObjectPath, d: Dialect, old: &[ColumnInfo], new: &[ColumnInfo]) -> Vec<String> {
    let table = table_name(path, d);
    let q = |s: &str| quote_ident(s, d);
    let mut out = Vec::new();
    for (i, c) in new.iter().enumerate() {
        match old.get(i) {
            Some(o) if o == c => {}
            Some(o) => {
                if o.name != c.name {
                    out.push(match d {
                        Dialect::MySql => format!("ALTER TABLE {table} RENAME COLUMN {} TO {}", q(&o.name), q(&c.name)),
                        Dialect::MsSql => {
                            let obj = if path.schema.is_empty() {
                                format!("{}.{}", path.table, o.name)
                            } else {
                                format!("{}.{}.{}", path.schema, path.table, o.name)
                            };
                            format!(
                                "EXEC sp_rename '{}', '{}', 'COLUMN'",
                                obj.replace('\'', "''"),
                                c.name.replace('\'', "''")
                            )
                        }
                    });
                }
                if (o.ty.as_str(), o.nullable, o.default.as_str(), o.comment.as_str())
                    != (c.ty.as_str(), c.nullable, c.default.as_str(), c.comment.as_str())
                {
                    out.push(match d {
                        Dialect::MySql => format!("ALTER TABLE {table} MODIFY COLUMN {}", column_def(c, d)),
                        Dialect::MsSql => format!(
                            "ALTER TABLE {table} ALTER COLUMN {} {}{}",
                            q(&c.name),
                            c.ty,
                            if c.nullable { " NULL" } else { " NOT NULL" }
                        ),
                    });
                }
            }
            None => out.push(match d {
                Dialect::MySql => format!("ALTER TABLE {table} ADD COLUMN {}", column_def(c, d)),
                Dialect::MsSql => format!("ALTER TABLE {table} ADD {}", column_def(c, d)),
            }),
        }
    }
    for o in old.iter().skip(new.len()) {
        out.push(format!("ALTER TABLE {table} DROP COLUMN {}", q(&o.name)));
    }
    out
}
