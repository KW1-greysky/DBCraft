//! DDL for the table designer and the object tree: CREATE / ALTER / RENAME / TRUNCATE / DROP
//! of tables, CREATE / DROP of databases. Statements come without a trailing `;`.
//!
//! The designer's columns know their name on the server ([`DesignColumn::was`]), so a renamed
//! or moved column is never mistaken for a dropped plus a new one (that would lose its data).
//!
//! MySQL/MariaDB: one `ALTER TABLE` with all column, key, index and check changes, foreign
//! keys dropped before and added after it, the table renamed last. DDL is not transactional
//! there: each statement takes effect on its own.
//! T-SQL: one statement per change. Column defaults, identity and column order cannot be
//! changed with `ALTER COLUMN`; M5 checks this part against a real SQL Server.

use std::collections::{BTreeSet, HashMap};

use dbcraft_core::{CheckInfo, ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectPath, TableDesign, TableInfo};

use crate::generate::table_name;
use crate::{Dialect, quote_ident};

/// Something in a design that the server would refuse (or that would lose data).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NoTableName,
    NoColumns,
    /// 1-based position of the column without a name.
    ColumnWithoutName(usize),
    DuplicateColumn(String),
    ColumnWithoutType(String),
    /// MySQL: an auto-increment column must be the first column of a key.
    AutoNeedsKey(String),
    TwoAutoColumns,
    IndexWithoutName,
    DuplicateIndex(String),
    IndexWithoutColumns(String),
    /// An index, key or check names a column the table does not have.
    UnknownColumn {
        owner: String,
        column: String,
    },
    ForeignKeyIncomplete(String),
    CheckWithoutExpr(String),
    /// SQL Server: identity cannot be switched on or off for an existing column.
    IdentityChange(String),
    /// SQL Server: existing columns cannot be moved, new ones only go to the end.
    ColumnOrder,
    /// SQL Server: a normal column cannot become computed or the other way round.
    ComputedChange(String),
    /// Comparison: the primary key would end up different from both sides.
    KeyChange,
    /// Comparison: an index over an expression cannot be written back.
    ExpressionIndex(String),
}

/// What the server cannot do when changing `old` into `new` (on top of [`problems`]).
pub fn alter_problems(old: &TableInfo, new: &TableDesign, d: Dialect) -> Vec<Problem> {
    let mut out = Vec::new();
    if d != Dialect::MsSql {
        return out;
    }
    for c in &new.columns {
        let Some(o) = c.was.as_deref().and_then(|w| old.columns.iter().find(|o| o.name == w)) else {
            continue;
        };
        if o.auto != c.column.auto {
            out.push(Problem::IdentityChange(c.column.name.clone()));
        }
        if o.generated.trim().is_empty() != c.column.generated.trim().is_empty() {
            out.push(Problem::ComputedChange(c.column.name.clone()));
        }
    }
    // Kept columns in their old order, new ones after the last kept one.
    let kept_old: Vec<&str> = old
        .columns
        .iter()
        .map(|o| o.name.as_str())
        .filter(|n| new.columns.iter().any(|c| c.was.as_deref() == Some(*n)))
        .collect();
    let kept_new: Vec<&str> = new
        .columns
        .iter()
        .filter_map(|c| c.was.as_deref())
        .filter(|w| old.columns.iter().any(|o| o.name == *w))
        .collect();
    let last_kept = new.columns.iter().rposition(|c| c.was.is_some());
    let new_before_kept = new
        .columns
        .iter()
        .enumerate()
        .any(|(i, c)| c.was.is_none() && last_kept.is_some_and(|l| i < l));
    if kept_old != kept_new || new_before_kept {
        out.push(Problem::ColumnOrder);
    }
    out
}

/// What is wrong with a design; empty = fine to generate.
pub fn problems(t: &TableDesign, d: Dialect) -> Vec<Problem> {
    let mut out = Vec::new();
    if t.path.table.trim().is_empty() {
        out.push(Problem::NoTableName);
    }
    if t.columns.is_empty() {
        out.push(Problem::NoColumns);
    }
    let mut seen = BTreeSet::new();
    for (i, c) in t.columns.iter().map(|c| &c.column).enumerate() {
        let name = c.name.trim();
        if name.is_empty() {
            out.push(Problem::ColumnWithoutName(i + 1));
            continue;
        }
        if !seen.insert(name.to_lowercase()) {
            out.push(Problem::DuplicateColumn(name.into()));
        }
        // SQLite takes columns without a type.
        if c.ty.trim().is_empty() && d != Dialect::Sqlite {
            out.push(Problem::ColumnWithoutType(name.into()));
        }
    }
    let has = |n: &str| t.columns.iter().any(|c| c.column.name.eq_ignore_ascii_case(n));
    let autos: Vec<&ColumnInfo> = t.columns.iter().map(|c| &c.column).filter(|c| c.auto).collect();
    if autos.len() > 1 {
        out.push(Problem::TwoAutoColumns);
    }
    for a in autos {
        let first_of_pk = t
            .columns
            .iter()
            .find(|c| c.column.pk)
            .is_some_and(|c| c.column.name == a.name);
        let first_of_index = t
            .indexes
            .iter()
            .any(|i| i.columns.first().is_some_and(|c| *c == a.name));
        let fine = match d {
            Dialect::MySql => first_of_pk || first_of_index,
            // AUTOINCREMENT: the one `INTEGER PRIMARY KEY`.
            Dialect::Sqlite => {
                first_of_pk
                    && a.ty.trim().eq_ignore_ascii_case("INTEGER")
                    && t.columns.iter().filter(|c| c.column.pk).count() == 1
            }
            Dialect::MsSql => first_of_pk || first_of_index,
        };
        if !fine {
            out.push(Problem::AutoNeedsKey(a.name.clone()));
        }
    }
    let mut ix_names = BTreeSet::new();
    for ix in &t.indexes {
        if ix.name.trim().is_empty() {
            out.push(Problem::IndexWithoutName);
        } else if !ix_names.insert(ix.name.to_lowercase()) {
            out.push(Problem::DuplicateIndex(ix.name.clone()));
        }
        if ix.columns.is_empty() {
            out.push(Problem::IndexWithoutColumns(ix.name.clone()));
        }
        for c in ix.columns.iter().filter(|c| !has(c)) {
            out.push(Problem::UnknownColumn {
                owner: ix.name.clone(),
                column: c.clone(),
            });
        }
    }
    for fk in &t.foreign_keys {
        if (fk.name.trim().is_empty() && d != Dialect::Sqlite)
            || fk.columns.is_empty()
            || fk.ref_table.trim().is_empty()
            || fk.columns.len() != fk.ref_columns.len()
            || fk.ref_columns.iter().any(|c| c.trim().is_empty())
        {
            out.push(Problem::ForeignKeyIncomplete(fk.name.clone()));
        }
        for c in fk.columns.iter().filter(|c| !has(c)) {
            out.push(Problem::UnknownColumn {
                owner: fk.name.clone(),
                column: c.clone(),
            });
        }
    }
    for ck in &t.checks {
        if ck.expr.trim().is_empty() {
            out.push(Problem::CheckWithoutExpr(ck.name.clone()));
        }
    }
    out
}

/// A string literal: `''` doubles quotes; MySQL also escapes backslashes (default SQL mode).
pub fn string_literal(s: &str, d: Dialect) -> String {
    match d {
        Dialect::MySql => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''")),
        Dialect::MsSql => format!("N'{}'", s.replace('\'', "''")),
        Dialect::Sqlite => format!("'{}'", s.replace('\'', "''")),
    }
}

/// Collation, charset and similar names go into SQL bare: only plain identifiers pass.
fn plain_name(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(s)
}

/// `name type …` as used in CREATE TABLE and ALTER TABLE.
pub fn column_def(c: &ColumnInfo, d: Dialect) -> String {
    if d == Dialect::Sqlite {
        return crate::sqlite::column_def(c, false);
    }
    let q = |s: &str| quote_ident(s, d);
    let mut s = format!("{} {}", q(c.name.trim()), c.ty.trim());
    if let Some(coll) = plain_name(&c.collation) {
        s.push_str(&format!(" COLLATE {coll}"));
    }
    match d {
        Dialect::Sqlite => {}
        Dialect::MySql => {
            if !c.generated.trim().is_empty() {
                s.push_str(&format!(
                    " GENERATED ALWAYS AS ({}) {}",
                    c.generated.trim(),
                    if c.stored { "STORED" } else { "VIRTUAL" }
                ));
            } else {
                s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
                if c.auto {
                    s.push_str(" AUTO_INCREMENT");
                }
                let default = c.default.trim();
                if !default.is_empty() && !(c.nullable && default.eq_ignore_ascii_case("NULL")) {
                    s.push_str(&format!(" DEFAULT {default}"));
                }
                if !c.on_update.trim().is_empty() {
                    s.push_str(&format!(" ON UPDATE {}", c.on_update.trim()));
                }
            }
            if !c.comment.is_empty() {
                s.push_str(&format!(" COMMENT {}", string_literal(&c.comment, d)));
            }
        }
        Dialect::MsSql => {
            if !c.generated.trim().is_empty() {
                return format!(
                    "{} AS ({}){}",
                    q(c.name.trim()),
                    c.generated.trim(),
                    if c.stored { " PERSISTED" } else { "" }
                );
            }
            if c.auto {
                s.push_str(" IDENTITY(1,1)");
            }
            s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            let default = c.default.trim();
            if !default.is_empty() && !(c.nullable && default.eq_ignore_ascii_case("NULL")) {
                // Without a name the server picks one (DF__table__col__…); describe reads it back.
                if !c.default_name.trim().is_empty() {
                    s.push_str(&format!(" CONSTRAINT {}", q(c.default_name.trim())));
                }
                s.push_str(&format!(" DEFAULT {default}"));
            }
        }
    }
    s
}

/// SQL Server: set, change or remove the description (`MS_Description`) of a table or column.
fn tsql_comment(path: &ObjectPath, column: Option<&str>, old: &str, new: &str) -> Option<String> {
    let (old, new) = (old.trim(), new.trim());
    if old == new {
        return None;
    }
    let lit = |s: &str| string_literal(s, Dialect::MsSql);
    let schema = if path.schema.is_empty() { "dbo" } else { &path.schema };
    let mut target = format!(
        "@level0type = N'SCHEMA', @level0name = {}, @level1type = N'TABLE', @level1name = {}",
        lit(schema),
        lit(&path.table)
    );
    if let Some(c) = column {
        target.push_str(&format!(", @level2type = N'COLUMN', @level2name = {}", lit(c)));
    }
    Some(if new.is_empty() {
        format!("EXEC sys.sp_dropextendedproperty @name = N'MS_Description', {target}")
    } else {
        let proc = if old.is_empty() {
            "sp_addextendedproperty"
        } else {
            "sp_updateextendedproperty"
        };
        format!(
            "EXEC sys.{proc} @name = N'MS_Description', @value = {}, {target}",
            lit(new)
        )
    })
}

fn cols(list: &[String], d: Dialect) -> String {
    list.iter().map(|c| quote_ident(c, d)).collect::<Vec<_>>().join(", ")
}

/// Only the referential actions SQL knows; T-SQL has no RESTRICT (NO ACTION behaves alike).
fn fk_action(s: &str, d: Dialect) -> Option<&'static str> {
    let a = match s.trim().to_uppercase().as_str() {
        "CASCADE" => "CASCADE",
        "SET NULL" => "SET NULL",
        "SET DEFAULT" => "SET DEFAULT",
        "NO ACTION" => "NO ACTION",
        "RESTRICT" => "RESTRICT",
        _ => return None,
    };
    Some(if d == Dialect::MsSql && a == "RESTRICT" {
        "NO ACTION"
    } else {
        a
    })
}

/// `own_schema`: the schema of the table that holds the key (T-SQL: the referenced table is
/// named with its schema, by default the same one).
fn fk_def(fk: &ForeignKeyInfo, d: Dialect, own_schema: &str) -> String {
    if d == Dialect::Sqlite {
        return crate::sqlite::fk_def(fk);
    }
    let target = match d {
        Dialect::MySql | Dialect::Sqlite => quote_ident(&fk.ref_table, d),
        Dialect::MsSql => {
            let schema = [fk.ref_schema.trim(), own_schema.trim()]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("dbo");
            format!("{}.{}", quote_ident(schema, d), quote_ident(&fk.ref_table, d))
        }
    };
    let mut s = format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {target} ({})",
        quote_ident(&fk.name, d),
        cols(&fk.columns, d),
        cols(&fk.ref_columns, d)
    );
    if let Some(a) = fk_action(&fk.on_delete, d) {
        s.push_str(&format!(" ON DELETE {a}"));
    }
    if let Some(a) = fk_action(&fk.on_update, d) {
        s.push_str(&format!(" ON UPDATE {a}"));
    }
    s
}

fn check_def(c: &CheckInfo, d: Dialect) -> String {
    format!("CONSTRAINT {} CHECK ({})", quote_ident(&c.name, d), c.expr.trim())
}

/// The key columns of an index with their prefix lengths and directions.
fn key_cols(ix: &IndexInfo, d: Dialect) -> String {
    ix.columns
        .iter()
        .map(|c| {
            let option = ix.options.iter().find(|o| o.0 == *c).map_or("", |o| &o.1);
            format!("{}{option}", quote_ident(c, d))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// MySQL index clause inside CREATE/ALTER TABLE: `[UNIQUE|FULLTEXT|SPATIAL] INDEX name (cols)`.
fn mysql_index(ix: &IndexInfo) -> String {
    let kind = match ix.kind.to_uppercase().as_str() {
        "FULLTEXT" => "FULLTEXT ",
        "SPATIAL" => "SPATIAL ",
        _ if ix.unique => "UNIQUE ",
        _ => "",
    };
    format!(
        "{kind}INDEX {} ({})",
        quote_ident(&ix.name, Dialect::MySql),
        key_cols(ix, Dialect::MySql)
    )
}

const UNIQUE_CONSTRAINT: &str = "UNIQUE CONSTRAINT";

fn is_unique_constraint(ix: &IndexInfo) -> bool {
    ix.kind.eq_ignore_ascii_case(UNIQUE_CONSTRAINT)
}

/// T-SQL: a unique key is a constraint (ALTER TABLE), every other index stands alone; its kind
/// (`CLUSTERED`, `XML`, …) goes before INDEX. Only plain words pass.
fn mssql_index(ix: &IndexInfo, table: &str) -> String {
    let q = |s: &str| quote_ident(s, Dialect::MsSql);
    if is_unique_constraint(ix) {
        return format!(
            "ALTER TABLE {table} ADD CONSTRAINT {} UNIQUE ({})",
            q(&ix.name),
            key_cols(ix, Dialect::MsSql)
        );
    }
    let kind = ix.kind.trim();
    let kind = if !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
        format!("{} ", kind.to_uppercase())
    } else {
        String::new()
    };
    format!(
        "CREATE {}{kind}INDEX {} ON {table} ({}){}",
        if ix.unique { "UNIQUE " } else { "" },
        q(&ix.name),
        key_cols(ix, Dialect::MsSql),
        ix.tail
    )
}

fn mssql_drop_index(ix: &IndexInfo, table: &str) -> String {
    if is_unique_constraint(ix) {
        format!(
            "ALTER TABLE {table} DROP CONSTRAINT {}",
            quote_ident(&ix.name, Dialect::MsSql)
        )
    } else {
        format!("DROP INDEX {} ON {table}", quote_ident(&ix.name, Dialect::MsSql))
    }
}

/// Primary key columns: the primary index (its order), else the columns marked `pk`.
pub(crate) fn primary_key(t: &TableInfo) -> Vec<String> {
    match t.indexes.iter().find(|i| i.primary) {
        Some(ix) => ix.columns.clone(),
        None => t.columns.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect(),
    }
}

fn pk_name(t: &TableInfo) -> String {
    t.indexes
        .iter()
        .find(|i| i.primary && i.name != "PRIMARY")
        .map_or_else(|| format!("PK_{}", t.path.table), |i| i.name.clone())
}

/// CREATE TABLE plus (T-SQL) the statements for its indexes.
pub fn create_statements(t: &TableInfo, d: Dialect) -> Vec<String> {
    if d == Dialect::Sqlite {
        return crate::sqlite::create_statements(t);
    }
    let name = table_name(&t.path, d);
    let mut lines: Vec<String> = t.columns.iter().map(|c| format!("  {}", column_def(c, d))).collect();
    let pk = primary_key(t);
    if !pk.is_empty() {
        lines.push(match d {
            Dialect::MySql | Dialect::Sqlite => format!("  PRIMARY KEY ({})", cols(&pk, d)),
            Dialect::MsSql => format!(
                "  CONSTRAINT {} PRIMARY KEY ({})",
                quote_ident(&pk_name(t), d),
                cols(&pk, d)
            ),
        });
    }
    if d == Dialect::MySql {
        for ix in t.indexes.iter().filter(|i| !i.primary) {
            lines.push(format!("  {}", mysql_index(ix)));
        }
    }
    for fk in &t.foreign_keys {
        lines.push(format!("  {}", fk_def(fk, d, &t.path.schema)));
    }
    for ck in &t.checks {
        lines.push(format!("  {}", check_def(ck, d)));
    }
    let mut create = format!("CREATE TABLE {name} (\n{}\n)", lines.join(",\n"));
    let mut out = Vec::new();
    match d {
        Dialect::Sqlite => out.push(create),
        Dialect::MySql => {
            create.push_str(" ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci");
            if !t.comment.is_empty() {
                create.push_str(&format!(" COMMENT={}", string_literal(&t.comment, d)));
            }
            out.push(create);
        }
        Dialect::MsSql => {
            out.push(create);
            for ix in t.indexes.iter().filter(|i| !i.primary) {
                out.push(mssql_index(ix, &name));
            }
            out.extend(tsql_comment(&t.path, None, "", &t.comment));
            for c in &t.columns {
                out.extend(tsql_comment(&t.path, Some(c.name.trim()), "", &c.comment));
            }
        }
    }
    out
}

/// `ALTER TABLE … ADD CONSTRAINT … FOREIGN KEY …` (dumps add keys after the data).
pub fn add_foreign_key(t: &TableInfo, fk: &ForeignKeyInfo, d: Dialect) -> String {
    format!(
        "ALTER TABLE {} ADD {}",
        table_name(&t.path, d),
        fk_def(fk, d, &t.path.schema)
    )
}

/// CREATE TABLE as one text (DDL view, demo database).
pub fn create_table(t: &TableInfo, d: Dialect) -> String {
    let mut s = create_statements(t, d).join(";\n\n");
    s.push(';');
    s
}

/// Statements that create a designed new table.
pub fn create_design(t: &TableDesign, d: Dialect) -> Vec<String> {
    create_statements(&t.to_table(), d)
}

/// Columns of `old` the design no longer has: saving deletes them with their data.
pub fn dropped_columns(old: &TableInfo, new: &TableDesign) -> Vec<String> {
    old.columns
        .iter()
        .filter(|o| !new.columns.iter().any(|c| c.was.as_deref() == Some(o.name.as_str())))
        .map(|o| o.name.clone())
        .collect()
}

/// Statement that limits how long DDL waits for a table another connection holds (a query tab
/// with an open transaction keeps a lock). Without it ALTER can wait for hours.
pub fn lock_limit(d: Dialect) -> Option<&'static str> {
    match d {
        Dialect::MySql => Some(LOCK_LIMIT_MYSQL),
        Dialect::MsSql => Some(LOCK_LIMIT_MSSQL),
        // The connection has a busy timeout.
        Dialect::Sqlite => None,
    }
}

pub const LOCK_LIMIT_MYSQL: &str = "SET SESSION lock_wait_timeout = 8";
pub const LOCK_LIMIT_MSSQL: &str = "SET LOCK_TIMEOUT 8000";

/// Statement that lifts the lock limit again after DDL. MySQL's limit covers only metadata
/// locks and stays; SQL Server's covers every lock of the session (data pages, edits), so it
/// is reset to "wait forever" (the server default).
pub fn lock_reset(d: Dialect) -> Option<&'static str> {
    match d {
        Dialect::MySql | Dialect::Sqlite => None,
        Dialect::MsSql => Some(LOCK_RESET_MSSQL),
    }
}

pub const LOCK_RESET_MSSQL: &str = "SET LOCK_TIMEOUT -1";

/// What the engine runs around the script of a structure comparison.
pub struct Guard {
    pub before: &'static [&'static str],
    pub after: &'static [&'static str],
    /// Run after the first error.
    pub undo: &'static str,
}

const SQL_MODE_RESTORE: &str = "SET SESSION sql_mode = @dbcraft_sql_mode";

/// MySQL: strict mode, so that values which do not fit stop the script instead of being
/// changed silently. SQL Server: one transaction, so that an error leaves nothing half done.
pub fn script_guard(d: Dialect) -> Option<Guard> {
    match d {
        Dialect::MySql => Some(Guard {
            before: &[
                "SET @dbcraft_sql_mode = @@SESSION.sql_mode",
                LOCK_LIMIT_MYSQL,
                "SET SESSION sql_mode = CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), 'STRICT_ALL_TABLES')",
            ],
            after: &[SQL_MODE_RESTORE],
            undo: SQL_MODE_RESTORE,
        }),
        Dialect::MsSql => Some(Guard {
            before: &[LOCK_LIMIT_MSSQL, "BEGIN TRANSACTION"],
            after: &["COMMIT TRANSACTION", LOCK_RESET_MSSQL],
            undo: "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; SET LOCK_TIMEOUT -1",
        }),
        Dialect::Sqlite => None,
    }
}

/// Whether a statement is one of the guard's own.
pub fn is_guard(sql: &str) -> bool {
    [Dialect::MySql, Dialect::MsSql]
        .into_iter()
        .filter_map(script_guard)
        .any(|g| g.before.contains(&sql) || g.after.contains(&sql) || g.undo == sql)
}

/// Same definition, ignoring the name and the key flag (keys are compared on their own).
fn same_def(a: &ColumnInfo, b: &ColumnInfo) -> bool {
    let norm = |c: &ColumnInfo| ColumnInfo {
        name: String::new(),
        pk: false,
        ..c.clone()
    };
    norm(a) == norm(b)
}

/// Statements that turn the table `old` (as described by the server) into `new`.
/// Empty when nothing changed.
pub fn alter(old: &TableInfo, new: &TableDesign, d: Dialect) -> Vec<String> {
    if d == Dialect::Sqlite {
        return crate::sqlite::plan(old, new).statements;
    }
    // Old name -> new name for every column that stays.
    let renames: HashMap<&str, &str> = new
        .columns
        .iter()
        .filter_map(|c| c.was.as_deref().map(|w| (w, c.column.name.as_str())))
        .filter(|(w, _)| old.columns.iter().any(|o| o.name == *w))
        .collect();
    let mapped = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|c| renames.get(c.as_str()).map_or_else(|| c.clone(), |n| (*n).to_string()))
            .collect()
    };
    let dropped: Vec<&ColumnInfo> = old
        .columns
        .iter()
        .filter(|o| !renames.contains_key(o.name.as_str()))
        .collect();

    // Keys, indexes, foreign keys and checks: matched by name, compared after renames.
    let old_pk = primary_key(old);
    let new_pk: Vec<String> = new
        .columns
        .iter()
        .filter(|c| c.column.pk)
        .map(|c| c.column.name.clone())
        .collect();
    let as_set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<String>>();
    let pk_changed = as_set(&mapped(&old_pk)) != as_set(&new_pk);

    let old_ix: Vec<IndexInfo> = old.indexes.iter().filter(|i| !i.primary).cloned().collect();
    let new_ix: Vec<&IndexInfo> = new.indexes.iter().filter(|i| !i.primary).collect();
    let ix_same = |o: &IndexInfo, n: &IndexInfo| {
        mapped(&o.columns) == n.columns
            && o.unique == n.unique
            && o.kind.eq_ignore_ascii_case(&n.kind)
            && o.options == n.options
            && o.tail == n.tail
    };
    let ix_drop: Vec<&IndexInfo> = old_ix
        .iter()
        .filter(|o| !new_ix.iter().any(|n| n.name == o.name && ix_same(o, n)))
        .collect();
    let ix_add: Vec<&IndexInfo> = new_ix
        .iter()
        .copied()
        .filter(|n| !old_ix.iter().any(|o| o.name == n.name && ix_same(o, n)))
        .collect();

    let fk_same = |o: &ForeignKeyInfo, n: &ForeignKeyInfo| {
        mapped(&o.columns) == n.columns
            && o.ref_table == n.ref_table
            && o.ref_schema == n.ref_schema
            && o.ref_columns == n.ref_columns
            && fk_action(&o.on_delete, d) == fk_action(&n.on_delete, d)
            && fk_action(&o.on_update, d) == fk_action(&n.on_update, d)
    };
    let fk_drop: Vec<&ForeignKeyInfo> = old
        .foreign_keys
        .iter()
        .filter(|o| !new.foreign_keys.iter().any(|n| n.name == o.name && fk_same(o, n)))
        .collect();
    let fk_add: Vec<&ForeignKeyInfo> = new
        .foreign_keys
        .iter()
        .filter(|n| !old.foreign_keys.iter().any(|o| o.name == n.name && fk_same(o, n)))
        .collect();

    let ck_same = |o: &CheckInfo, n: &CheckInfo| o.expr.trim() == n.expr.trim();
    let ck_drop: Vec<&CheckInfo> = old
        .checks
        .iter()
        .filter(|o| !new.checks.iter().any(|n| n.name == o.name && ck_same(o, n)))
        .collect();
    let ck_add: Vec<&CheckInfo> = new
        .checks
        .iter()
        .filter(|n| !old.checks.iter().any(|o| o.name == n.name && ck_same(o, n)))
        .collect();

    let table = table_name(&old.path, d);
    let q = |s: &str| quote_ident(s, d);
    let renamed_table = new.path.table.trim() != old.path.table;
    let mut out = Vec::new();

    match d {
        // Handled above.
        Dialect::Sqlite => {}
        Dialect::MySql => {
            if !fk_drop.is_empty() {
                let clauses: Vec<String> = fk_drop
                    .iter()
                    .map(|f| format!("DROP FOREIGN KEY {}", q(&f.name)))
                    .collect();
                out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
            }
            let mut clauses: Vec<String> = Vec::new();
            // A column's own check (MariaDB) is changed with the column, not as a constraint.
            clauses.extend(
                ck_drop
                    .iter()
                    .filter(|c| !c.column)
                    .map(|c| format!("DROP CONSTRAINT {}", q(&c.name))),
            );
            let inline = |name: &str| {
                new.checks
                    .iter()
                    .find(|c| c.column && c.name == name)
                    .map(|c| format!(" CHECK ({})", c.expr.trim()))
                    .unwrap_or_default()
            };
            let check_changed = |name: &str| ck_drop.iter().chain(&ck_add).any(|c| c.column && c.name == name);
            clauses.extend(ix_drop.iter().map(|i| format!("DROP INDEX {}", q(&i.name))));
            if pk_changed && !old_pk.is_empty() {
                clauses.push("DROP PRIMARY KEY".into());
            }
            clauses.extend(dropped.iter().map(|c| format!("DROP COLUMN {}", q(&c.name))));

            // Order: kept columns whose order changed get a position from the first change on;
            // new columns get one unless they only follow at the end.
            let kept_old: Vec<&str> = old
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .filter(|n| renames.contains_key(n))
                .collect();
            let kept_new: Vec<&str> = new
                .columns
                .iter()
                .filter_map(|c| c.was.as_deref())
                .filter(|w| renames.contains_key(w))
                .collect();
            let first_move = kept_old.iter().zip(&kept_new).position(|(a, b)| a != b);
            let last_kept = new
                .columns
                .iter()
                .rposition(|c| c.was.as_deref().is_some_and(|w| renames.contains_key(w)));
            let mut kept_seen = 0;
            for (i, c) in new.columns.iter().enumerate() {
                let pos = match i.checked_sub(1).and_then(|p| new.columns.get(p)) {
                    Some(prev) => format!(" AFTER {}", q(prev.column.name.trim())),
                    None => " FIRST".to_string(),
                };
                match c.was.as_deref().and_then(|w| old.columns.iter().find(|o| o.name == w)) {
                    Some(o) => {
                        let moved = first_move.is_some_and(|f| kept_seen >= f);
                        kept_seen += 1;
                        let renamed = o.name != c.column.name.trim();
                        if renamed || moved || !same_def(o, &c.column) || check_changed(&o.name) {
                            clauses.push(format!(
                                "CHANGE COLUMN {} {}{}{}",
                                q(&o.name),
                                column_def(&c.column, d),
                                inline(c.column.name.trim()),
                                if moved { pos.as_str() } else { "" }
                            ));
                        }
                    }
                    None => {
                        let at_end = last_kept.is_none_or(|l| i > l);
                        clauses.push(format!(
                            "ADD COLUMN {}{}{}",
                            column_def(&c.column, d),
                            inline(c.column.name.trim()),
                            if at_end { "" } else { pos.as_str() }
                        ));
                    }
                }
            }
            if pk_changed && !new_pk.is_empty() {
                clauses.push(format!("ADD PRIMARY KEY ({})", cols(&new_pk, d)));
            }
            clauses.extend(ix_add.iter().map(|i| format!("ADD {}", mysql_index(i))));
            let has_column = |name: &str| new.columns.iter().any(|c| c.column.name == name);
            clauses.extend(
                ck_add
                    .iter()
                    .filter(|c| !(c.column && has_column(&c.name)))
                    .map(|c| format!("ADD {}", check_def(c, d))),
            );
            if new.comment != old.comment {
                clauses.push(format!("COMMENT = {}", string_literal(&new.comment, d)));
            }
            if !clauses.is_empty() {
                out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
            }
            if !fk_add.is_empty() {
                let clauses: Vec<String> = fk_add
                    .iter()
                    .map(|f| format!("ADD {}", fk_def(f, d, &old.path.schema)))
                    .collect();
                out.push(format!("ALTER TABLE {table}\n  {}", clauses.join(",\n  ")));
            }
            if renamed_table {
                out.push(rename_table(&old.path, &new.path.table, d));
            }
        }
        Dialect::MsSql => {
            for f in &fk_drop {
                out.push(format!("ALTER TABLE {table} DROP CONSTRAINT {}", q(&f.name)));
            }
            for c in &ck_drop {
                out.push(format!("ALTER TABLE {table} DROP CONSTRAINT {}", q(&c.name)));
            }
            for i in &ix_drop {
                out.push(mssql_drop_index(i, &table));
            }
            if pk_changed && !old_pk.is_empty() {
                out.push(format!("ALTER TABLE {table} DROP CONSTRAINT {}", q(&pk_name(old))));
            }
            // A column's default is a constraint of its own: it must go before the column.
            let drop_default = |o: &ColumnInfo| {
                (!o.default_name.trim().is_empty())
                    .then(|| format!("ALTER TABLE {table} DROP CONSTRAINT {}", q(o.default_name.trim())))
            };
            // Computed columns first: they may use the other columns being dropped.
            let mut dropped_order = dropped.clone();
            dropped_order.sort_by_key(|c| c.generated.trim().is_empty());
            for c in &dropped_order {
                out.extend(drop_default(c));
                out.push(format!("ALTER TABLE {table} DROP COLUMN {}", q(&c.name)));
            }
            for c in &new.columns {
                match c.was.as_deref().and_then(|w| old.columns.iter().find(|o| o.name == w)) {
                    Some(o) => {
                        let name = c.column.name.trim();
                        if o.name != name {
                            let obj = if old.path.schema.is_empty() {
                                format!("{}.{}", old.path.table, o.name)
                            } else {
                                format!("{}.{}.{}", old.path.schema, old.path.table, o.name)
                            };
                            out.push(format!(
                                "EXEC sp_rename {}, {}, N'COLUMN'",
                                string_literal(&obj, d),
                                string_literal(name, d)
                            ));
                        }
                        let (a, b) = (o, &c.column);
                        // A computed column is changed by dropping and adding it again (it
                        // holds no data of its own).
                        if !a.generated.trim().is_empty()
                            && !b.generated.trim().is_empty()
                            && (a.generated.trim(), a.stored) != (b.generated.trim(), b.stored)
                        {
                            out.push(format!("ALTER TABLE {table} DROP COLUMN {}", q(name)));
                            out.push(format!("ALTER TABLE {table} ADD {}", column_def(b, d)));
                            out.extend(tsql_comment(&old.path, Some(name), "", &b.comment));
                            continue;
                        }
                        let type_changed = (a.ty.trim(), a.nullable, a.collation.as_str())
                            != (b.ty.trim(), b.nullable, b.collation.as_str());
                        let default_changed = a.default.trim() != b.default.trim();
                        let had_default = !a.default.trim().is_empty();
                        if had_default && (default_changed || type_changed) {
                            out.extend(drop_default(a));
                        }
                        if type_changed {
                            let mut s = format!("ALTER TABLE {table} ALTER COLUMN {} {}", q(name), b.ty.trim());
                            if let Some(coll) = plain_name(&b.collation) {
                                s.push_str(&format!(" COLLATE {coll}"));
                            }
                            s.push_str(if b.nullable { " NULL" } else { " NOT NULL" });
                            out.push(s);
                        }
                        let default = b.default.trim();
                        if !default.is_empty() && (default_changed || type_changed) {
                            let named = [b.default_name.trim(), a.default_name.trim()]
                                .into_iter()
                                .find(|n| !n.is_empty())
                                .map(|n| format!("CONSTRAINT {} ", q(n)))
                                .unwrap_or_default();
                            out.push(format!(
                                "ALTER TABLE {table} ADD {named}DEFAULT {default} FOR {}",
                                q(name)
                            ));
                        }
                        out.extend(tsql_comment(&old.path, Some(name), &a.comment, &b.comment));
                    }
                    None => {
                        out.push(format!("ALTER TABLE {table} ADD {}", column_def(&c.column, d)));
                        out.extend(tsql_comment(
                            &old.path,
                            Some(c.column.name.trim()),
                            "",
                            &c.column.comment,
                        ));
                    }
                }
            }
            out.extend(tsql_comment(&old.path, None, &old.comment, &new.comment));
            if pk_changed && !new_pk.is_empty() {
                out.push(format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {} PRIMARY KEY ({})",
                    q(&format!("PK_{}", new.path.table.trim())),
                    cols(&new_pk, d)
                ));
            }
            for i in &ix_add {
                out.push(mssql_index(i, &table));
            }
            for f in &fk_add {
                out.push(format!("ALTER TABLE {table} ADD {}", fk_def(f, d, &old.path.schema)));
            }
            for c in &ck_add {
                out.push(format!("ALTER TABLE {table} ADD {}", check_def(c, d)));
            }
            if renamed_table {
                out.push(rename_table(&old.path, &new.path.table, d));
            }
        }
    }
    out
}

pub fn rename_table(old: &ObjectPath, new_name: &str, d: Dialect) -> String {
    let new_name = new_name.trim();
    match d {
        Dialect::MySql => format!("RENAME TABLE {} TO {}", table_name(old, d), quote_ident(new_name, d)),
        Dialect::Sqlite => format!(
            "ALTER TABLE {} RENAME TO {}",
            table_name(old, d),
            quote_ident(new_name, d)
        ),
        Dialect::MsSql => {
            let obj = if old.schema.is_empty() {
                old.table.clone()
            } else {
                format!("{}.{}", old.schema, old.table)
            };
            format!(
                "EXEC sp_rename {}, {}",
                string_literal(&obj, d),
                string_literal(new_name, d)
            )
        }
    }
}

pub fn truncate_table(p: &ObjectPath, d: Dialect) -> String {
    match d {
        Dialect::MySql | Dialect::MsSql => format!("TRUNCATE TABLE {}", table_name(p, d)),
        Dialect::Sqlite => format!("DELETE FROM {}", table_name(p, d)),
    }
}

pub fn drop_table(p: &ObjectPath, d: Dialect) -> String {
    format!("DROP TABLE {}", table_name(p, d))
}

/// CREATE DATABASE; `charset` and `collation` are optional (MySQL) and must be plain names.
pub fn create_database(name: &str, charset: &str, collation: &str, d: Dialect) -> String {
    let mut s = format!("CREATE DATABASE {}", quote_ident(name.trim(), d));
    if d == Dialect::MySql
        && let Some(cs) = plain_name(charset)
    {
        s.push_str(&format!(" CHARACTER SET {cs}"));
    }
    if let Some(coll) = plain_name(collation) {
        s.push_str(&format!(" COLLATE {coll}"));
    }
    s
}

pub fn drop_database(name: &str, d: Dialect) -> String {
    format!("DROP DATABASE {}", quote_ident(name.trim(), d))
}
