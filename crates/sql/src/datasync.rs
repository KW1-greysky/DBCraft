//! Data comparison of two databases of one type: which tables and columns can be compared and
//! written without changing values unnoticed, and the statements to read and write the rows.
//! Pure functions: nothing here reads or changes a database.

use dbcraft_core::{ColumnInfo, ObjectPath, TableInfo, Value};

use crate::compare::normal_type;
use crate::generate::{self, Stmt, table_name};
use crate::{Dialect, ddl, quote_ident};

/// A foreign key of the target database, seen from the table it points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub child: ObjectPath,
    pub child_columns: Vec<String>,
    pub parent_schema: String,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

/// Why the rows of a table are not compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Only in the source.
    Missing,
    /// Names, types or collations of the columns differ.
    Columns,
    /// No primary key or unique NOT NULL index on both sides.
    NoKey,
}

/// Why a column is not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// Left out by the user; new rows still get the source value.
    Ignored,
    /// The type cannot be read and written back without loss; new rows get the default.
    Unsupported,
    /// SQL Server cannot update an identity column.
    Identity,
    /// Changing it would change rows of other tables (`ON UPDATE CASCADE` or similar).
    Cascades,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// Name in the target.
    pub name: String,
    pub source_name: String,
    /// What to select instead of the plain column, with `{}` for the quoted name.
    read_as: &'static str,
    pub compare: bool,
    pub insert: bool,
    pub update: bool,
    pub key: bool,
    /// Whether the target column takes NULL.
    pub nullable: bool,
    pub note: Option<Note>,
}

impl Column {
    /// Whether the column is read at all.
    pub fn read(&self) -> bool {
        self.compare || self.insert || self.key
    }
}

/// How the rows of one table are compared and written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub schema: String,
    pub name: String,
    /// The columns that are read, in the order of a row.
    pub columns: Vec<Column>,
    /// Columns that are not read but may differ (shown to the user).
    pub left_out: Vec<(String, Note)>,
    /// Inserted rows name their identity value (SQL Server `IDENTITY_INSERT`).
    pub identity: bool,
    /// A required column cannot be written: no new rows.
    pub no_insert: bool,
    /// Deleting rows would delete or change other rows of the same table.
    pub no_delete: bool,
    /// Rows still referenced through these are not deleted (the server would cascade).
    pub guards: Vec<Reference>,
    /// MySQL `ON UPDATE CURRENT_TIMESTAMP` columns that are not written: keep their value.
    pub keep: Vec<String>,
    /// Foreign keys into the same table: rows are read in key order.
    pub self_referencing: bool,
}

const MYSQL_TYPES: &[&str] = &[
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "bigint",
    "decimal",
    "numeric",
    "float",
    "double",
    "real",
    "bit",
    "year",
    "date",
    "datetime",
    "timestamp",
    "time",
    "char",
    "varchar",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "binary",
    "varbinary",
    "tinyblob",
    "blob",
    "mediumblob",
    "longblob",
    "enum",
    "set",
    "json",
];

const MSSQL_TYPES: &[&str] = &[
    "tinyint",
    "smallint",
    "int",
    "bigint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "float",
    "real",
    "date",
    "datetime",
    "datetime2",
    "smalldatetime",
    "time",
    "datetimeoffset",
    "char",
    "varchar",
    "nchar",
    "nvarchar",
    "text",
    "ntext",
    "binary",
    "varbinary",
    "image",
    "uniqueidentifier",
];

fn base(ty: &str) -> String {
    ty.trim()
        .split(['(', ' '])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn supported(ty: &str, d: Dialect) -> bool {
    let list = if d == Dialect::MsSql { MSSQL_TYPES } else { MYSQL_TYPES };
    list.contains(&base(ty).as_str())
}

/// Never written by anyone: SQL Server `rowversion`.
fn row_version(c: &ColumnInfo, d: Dialect) -> bool {
    d == Dialect::MsSql && matches!(base(&c.ty).as_str(), "timestamp" | "rowversion")
}

fn computed(c: &ColumnInfo) -> bool {
    !c.generated.trim().is_empty()
}

fn find<'a>(list: &'a [ColumnInfo], name: &str) -> Option<&'a ColumnInfo> {
    list.iter()
        .find(|c| c.name == name)
        .or_else(|| list.iter().find(|c| c.name.eq_ignore_ascii_case(name)))
}

fn lower(v: &[String]) -> Vec<String> {
    v.iter().map(|c| c.to_lowercase()).collect()
}

/// The sets of columns that identify a row: the primary key, then unique keys without NULLs,
/// prefixes or filters.
fn keys(t: &TableInfo, d: Dialect) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let primary = ddl::primary_key(t);
    if !primary.is_empty() {
        out.push(primary);
    }
    out.extend(
        t.indexes
            .iter()
            .filter(|i| i.unique && !i.primary && i.tail.is_empty())
            .filter(|i| i.options.iter().all(|o| !o.1.starts_with('(')))
            .map(|i| i.columns.clone()),
    );
    out.retain(|k| {
        k.iter().all(|c| {
            find(&t.columns, c).is_some_and(|c| {
                let approximate = matches!(base(&c.ty).as_str(), "float" | "double" | "real");
                !c.nullable && !approximate && supported(&c.ty, d) && !computed(c)
            })
        })
    });
    out
}

/// `CASCADE`, `SET NULL`, `SET DEFAULT`: the server changes the referencing rows itself.
fn changes_children(action: &str) -> bool {
    let a = action.trim().to_ascii_uppercase().replace('_', " ");
    matches!(a.as_str(), "CASCADE" | "SET NULL" | "SET DEFAULT")
}

fn points_at(r: &Reference, t: &TableInfo) -> bool {
    r.parent_table.eq_ignore_ascii_case(&t.path.table) && r.parent_schema.eq_ignore_ascii_case(&t.path.schema)
}

/// A key from `t` into itself (MySQL: a child of the same name may live in another database).
fn own(r: &Reference, t: &TableInfo) -> bool {
    r.child.table.eq_ignore_ascii_case(&r.parent_table)
        && r.child.schema.eq_ignore_ascii_case(&r.parent_schema)
        && r.child.db.eq_ignore_ascii_case(&t.path.db)
}

/// `references` are the foreign keys of the target database, `ignored` the columns the user
/// leaves out.
pub fn plan(
    source: Option<&TableInfo>,
    target: &TableInfo,
    references: &[Reference],
    ignored: &[String],
    d: Dialect,
) -> Result<Plan, Skip> {
    let Some(source) = source else {
        return Err(Skip::Missing);
    };
    if source.columns.len() != target.columns.len() {
        return Err(Skip::Columns);
    }
    for t in &target.columns {
        let s = find(&source.columns, &t.name).ok_or(Skip::Columns)?;
        let text = matches!(base(&t.ty).as_str(), "char" | "varchar" | "text");
        if normal_type(&s.ty) != normal_type(&t.ty)
            || computed(s) != computed(t)
            // A narrower code page would turn characters into `?` without an error.
            || (d == Dialect::MsSql && text && s.collation != t.collation)
        {
            return Err(Skip::Columns);
        }
    }
    let source_keys: Vec<Vec<String>> = keys(source, d)
        .iter()
        .map(|k| {
            let mut k = lower(k);
            k.sort();
            k
        })
        .collect();
    let key = keys(target, d)
        .into_iter()
        .find(|k| {
            let mut k = lower(k);
            k.sort();
            source_keys.contains(&k)
        })
        .ok_or(Skip::NoKey)?;
    let key = lower(&key);
    let incoming: Vec<&Reference> = references.iter().filter(|r| points_at(r, target)).collect();

    let mut plan = Plan {
        schema: target.path.schema.clone(),
        name: target.path.table.clone(),
        columns: Vec::new(),
        left_out: Vec::new(),
        identity: false,
        no_insert: false,
        no_delete: incoming
            .iter()
            .any(|r| own(r, target) && changes_children(&r.on_delete)),
        guards: incoming
            .iter()
            .filter(|r| !own(r, target) && changes_children(&r.on_delete))
            .map(|r| (*r).clone())
            .collect(),
        keep: Vec::new(),
        self_referencing: incoming.iter().any(|r| own(r, target)),
    };
    for t in &target.columns {
        if computed(t) || row_version(t, d) {
            continue;
        }
        let Some(s) = find(&source.columns, &t.name) else {
            continue;
        };
        let is_key = key.contains(&t.name.to_lowercase());
        let cascades = incoming.iter().any(|r| {
            changes_children(&r.on_update) && r.parent_columns.iter().any(|c| c.eq_ignore_ascii_case(&t.name))
        });
        let note = if is_key {
            None
        } else if !supported(&t.ty, d) {
            Some(Note::Unsupported)
        } else if d == Dialect::MsSql && t.auto {
            Some(Note::Identity)
        } else if cascades {
            Some(Note::Cascades)
        } else if ignored.iter().any(|i| i.eq_ignore_ascii_case(&t.name)) {
            Some(Note::Ignored)
        } else {
            None
        };
        let insert = note != Some(Note::Unsupported);
        if !insert && !t.nullable && t.default.trim().is_empty() && !t.auto {
            plan.no_insert = true;
        }
        plan.identity |= d == Dialect::MsSql && t.auto && insert;
        if let Some(n) = note {
            plan.left_out.push((t.name.clone(), n));
        }
        let update = note.is_none() && !is_key;
        // A key column, too: the server would set the time and so change the row's key.
        if !update && !t.on_update.is_empty() {
            plan.keep.push(t.name.clone());
        }
        let read_as = match (d, base(&t.ty).as_str()) {
            // The text protocol shows about six digits of a FLOAT.
            (Dialect::MySql, "float") => "({} + 0e0)",
            // The driver receives money as a floating point number.
            (Dialect::MsSql, "money" | "smallmoney") => "CONVERT(decimal(19,4), {})",
            _ => "{}",
        };
        plan.columns.push(Column {
            name: t.name.clone(),
            source_name: s.name.clone(),
            read_as,
            compare: note.is_none() && !is_key,
            insert,
            update,
            key: is_key,
            nullable: t.nullable,
            note,
        });
    }
    plan.columns.retain(Column::read);
    Ok(plan)
}

/// Indexes of `plans`, referenced tables first. Tables in a cycle keep their order.
pub fn parents_first(plans: &[&Plan], references: &[Reference]) -> Vec<usize> {
    let is = |p: &Plan, schema: &str, table: &str| {
        p.schema.eq_ignore_ascii_case(schema) && p.name.eq_ignore_ascii_case(table)
    };
    let mut done = vec![false; plans.len()];
    let mut out = Vec::with_capacity(plans.len());
    while out.len() < plans.len() {
        let free = |i: usize, p: &Plan| {
            !references.iter().any(|r| {
                is(p, &r.child.schema, &r.child.table)
                    && plans.iter().enumerate().any(|(j, other)| {
                        j != i && done.get(j) == Some(&false) && is(other, &r.parent_schema, &r.parent_table)
                    })
            })
        };
        let next = plans
            .iter()
            .enumerate()
            .find(|(i, p)| done.get(*i) == Some(&false) && free(*i, p))
            .map(|(i, _)| i)
            .or_else(|| done.iter().position(|d| !d));
        let Some(next) = next else { break };
        if let Some(d) = done.get_mut(next) {
            *d = true;
        }
        out.push(next);
    }
    out
}

/// SELECT of the read columns. `lock` holds the rows until the end of the transaction.
pub fn select(plan: &Plan, path: &ObjectPath, d: Dialect, source: bool, lock: bool) -> String {
    let name = |c: &Column| quote_ident(if source { &c.source_name } else { &c.name }, d);
    let list: Vec<String> = plan
        .columns
        .iter()
        .map(|c| {
            if c.read_as == "{}" {
                name(c)
            } else {
                format!("{} AS {}", c.read_as.replace("{}", &name(c)), name(c))
            }
        })
        .collect();
    let mut sql = format!("SELECT {} FROM {}", list.join(", "), table_name(path, d));
    if lock && d == Dialect::MsSql {
        sql.push_str(" WITH (UPDLOCK, HOLDLOCK)");
    }
    if plan.self_referencing {
        let order: Vec<String> = plan.columns.iter().filter(|c| c.key).map(name).collect();
        sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    }
    if lock && d == Dialect::MySql {
        sql.push_str(" FOR UPDATE");
    }
    sql
}

/// (column name, value) of the columns `pick` chooses, from a row in the plan's order.
fn values<'a>(plan: &'a Plan, row: &'a [Value], pick: impl Fn(&Column) -> bool) -> Vec<(&'a str, &'a Value)> {
    plan.columns
        .iter()
        .zip(row)
        .filter(|(c, _)| pick(c))
        .map(|(c, v)| (c.name.as_str(), v))
        .collect()
}

pub fn insert(plan: &Plan, path: &ObjectPath, d: Dialect, row: &[Value]) -> Stmt {
    generate::insert(path, d, &values(plan, row, |c| c.insert || c.key))
}

/// `None` when the table has no column that could be updated.
pub fn update(plan: &Plan, path: &ObjectPath, d: Dialect, row: &[Value]) -> Option<Stmt> {
    let set = values(plan, row, |c| c.update);
    if set.is_empty() {
        return None;
    }
    let mut st = generate::update(path, d, &set, &values(plan, row, |c| c.key));
    if d == Dialect::MySql && !plan.keep.is_empty() {
        let keep: String = plan
            .keep
            .iter()
            .map(|c| format!("{0} = {0}, ", quote_ident(c, d)))
            .collect();
        st.sql = st.sql.replacen(" SET ", &format!(" SET {keep}"), 1);
        st.display = st.display.replacen(" SET ", &format!(" SET {keep}"), 1);
    }
    Some(st)
}

/// The first column that would receive NULL although it takes none. MySQL would silently put
/// the time or a new number there.
pub fn null_violation<'a>(plan: &'a Plan, row: &[Value], written: impl Fn(&Column) -> bool) -> Option<&'a str> {
    plan.columns
        .iter()
        .zip(row)
        .find(|(c, v)| written(c) && !c.nullable && v.is_null())
        .map(|(c, _)| c.name.as_str())
}

/// `key` are the values of the key columns, in the plan's order. The statement deletes nothing
/// while rows the server would cascade to still point at this one.
pub fn delete(plan: &Plan, path: &ObjectPath, d: Dialect, key: &[Value]) -> Stmt {
    let names = plan.columns.iter().filter(|c| c.key).map(|c| c.name.as_str());
    let keys: Vec<(&str, &Value)> = names.zip(key).collect();
    let mut st = generate::delete(path, d, &keys);
    let table = table_name(path, d);
    for r in &plan.guards {
        let on: Vec<String> = r
            .child_columns
            .iter()
            .zip(&r.parent_columns)
            .map(|(c, p)| format!("dbc_child.{} = {table}.{}", quote_ident(c, d), quote_ident(p, d)))
            .collect();
        // MySQL: the child may be in another database. SQL Server: without the hint a child
        // being inserted right now would be invisible under row versioning, and cascaded away.
        let (child, hint) = match d {
            Dialect::MySql => (
                format!("{}.{}", quote_ident(&r.child.db, d), quote_ident(&r.child.table, d)),
                "",
            ),
            _ => (table_name(&r.child, d), " WITH (HOLDLOCK)"),
        };
        let guard = format!(
            " AND NOT EXISTS (SELECT 1 FROM {child} AS dbc_child{hint} WHERE {})",
            on.join(" AND ")
        );
        st.sql.push_str(&guard);
        st.display.push_str(&guard);
    }
    st
}

/// One row by its key, for the preview.
pub fn select_row(plan: &Plan, path: &ObjectPath, d: Dialect, key: &[Value]) -> (String, Vec<Value>) {
    let list = select(
        &Plan {
            self_referencing: false,
            ..plan.clone()
        },
        path,
        d,
        false,
        false,
    );
    let filter: Vec<String> = plan
        .columns
        .iter()
        .filter(|c| c.key)
        .enumerate()
        .map(|(i, c)| {
            let mark = if d == Dialect::MsSql {
                format!("@P{}", i + 1)
            } else {
                "?".into()
            };
            format!("{} = {mark}", quote_ident(&c.name, d))
        })
        .collect();
    (format!("{list} WHERE {}", filter.join(" AND ")), key.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable,
            ..ColumnInfo::default()
        }
    }

    fn table(columns: Vec<ColumnInfo>) -> TableInfo {
        TableInfo {
            path: ObjectPath::new("a", "", "t"),
            rows_estimate: 0,
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            comment: String::new(),
            rebuild_blocked: String::new(),
        }
    }

    fn keyed(mut columns: Vec<ColumnInfo>) -> TableInfo {
        if let Some(c) = columns.first_mut() {
            c.pk = true;
        }
        table(columns)
    }

    fn reference(child: &str, on_delete: &str) -> Reference {
        Reference {
            child: ObjectPath::new("a", "", child),
            child_columns: vec!["t_id".into()],
            parent_schema: String::new(),
            parent_table: "t".into(),
            parent_columns: vec!["id".into()],
            on_delete: on_delete.into(),
            on_update: "RESTRICT".into(),
        }
    }

    #[test]
    fn only_matching_tables_with_a_key_are_compared() {
        let good = keyed(vec![col("id", "int", false), col("n", "text", true)]);
        let other = keyed(vec![col("id", "int", false), col("n", "varchar(9)", true)]);
        let bare = table(vec![col("id", "int", false)]);
        let d = Dialect::MySql;
        assert!(plan(Some(&good), &good, &[], &[], d).is_ok());
        assert_eq!(plan(None, &good, &[], &[], d), Err(Skip::Missing));
        assert_eq!(plan(Some(&other), &good, &[], &[], d), Err(Skip::Columns));
        assert_eq!(plan(Some(&bare), &bare, &[], &[], d), Err(Skip::NoKey));
    }

    #[test]
    fn ignored_and_unsupported_columns_are_not_compared() {
        let t = keyed(vec![
            col("id", "int", false),
            col("changed", "datetime", true),
            col("shape", "geometry", false),
        ]);
        let p = plan(Some(&t), &t, &[], &["changed".into(), "id".into()], Dialect::MySql);
        let Ok(p) = p else {
            assert!(p.is_ok(), "{p:?}");
            return;
        };
        assert!(p.no_insert, "geometry is required and cannot be written");
        assert_eq!(
            p.left_out,
            [
                ("changed".to_string(), Note::Ignored),
                ("shape".to_string(), Note::Unsupported)
            ]
        );
        let row = [Value::Int(1), Value::DateTime("2026-01-01".into())];
        assert!(p.columns.iter().all(|c| !c.compare));
        assert!(insert(&p, &t.path, Dialect::MySql, &row).sql.contains("`changed`"));
        assert!(update(&p, &t.path, Dialect::MySql, &row).is_none());
    }

    #[test]
    fn cascading_references_guard_the_delete() {
        let t = keyed(vec![col("id", "int", false)]);
        let refs = [reference("kid", "CASCADE"), reference("other", "RESTRICT")];
        let Ok(p) = plan(Some(&t), &t, &refs, &[], Dialect::MySql) else {
            assert!(refs.is_empty(), "no plan");
            return;
        };
        let sql = delete(&p, &t.path, Dialect::MySql, &[Value::Int(1)]).sql;
        assert!(sql.contains("NOT EXISTS") && sql.contains("`a`.`kid`"), "{sql}");
        assert!(!sql.contains("`other`"), "{sql}");
        let own = [reference("t", "SET NULL")];
        assert!(plan(Some(&t), &t, &own, &[], Dialect::MySql).is_ok_and(|p| p.no_delete));
    }

    #[test]
    fn referenced_tables_come_first() {
        let t = keyed(vec![col("id", "int", false)]);
        let Ok(parent) = plan(Some(&t), &t, &[], &[], Dialect::MySql) else {
            return;
        };
        let child = Plan {
            name: "kid".into(),
            ..parent.clone()
        };
        let order = parents_first(&[&child, &parent], &[reference("kid", "RESTRICT")]);
        assert_eq!(order, [1, 0]);
    }
}
