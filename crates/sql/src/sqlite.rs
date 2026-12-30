//! SQLite schema changes and table definitions.
//!
//! SQLite's `ALTER TABLE` renames tables and columns, adds and drops columns, and nothing else.
//! Every other change builds the table anew and copies the rows (the procedure in the SQLite
//! documentation). That is only safe when nothing of the old definition gets lost, so
//! [`parse_table`] reads the `CREATE TABLE` text with a list of what it understands and says
//! why a table cannot be rebuilt as soon as it meets anything else.

use std::collections::BTreeSet;

use dbcraft_core::{CheckInfo, ColumnInfo, ForeignKeyInfo, IndexInfo, TableDesign, TableInfo};

use crate::generate::table_name;
use crate::{Dialect, Token, TokenKind, quote_ident, tokenize};

const D: Dialect = Dialect::Sqlite;

/// Index kinds [`IndexInfo::kind`] carries for SQLite.
pub const UNIQUE_CONSTRAINT: &str = "UNIQUE CONSTRAINT";
/// An index with a `WHERE` clause or an expression: kept word for word, not editable.
pub const SPECIAL_INDEX: &str = "SPECIAL";

/// What a `CREATE TABLE` text says beyond the column list the database reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedTable {
    pub autoincrement: bool,
    pub checks: Vec<CheckInfo>,
    /// (column, collation)
    pub collations: Vec<(String, String)>,
    /// (column, expression, stored)
    pub generated: Vec<(String, String, bool)>,
    /// Why the table cannot be rebuilt; empty = it can.
    pub blocked: String,
}

struct Reader<'a> {
    sql: &'a str,
    tokens: Vec<Token>,
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(sql: &'a str) -> Self {
        let tokens = tokenize(sql, D)
            .into_iter()
            .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
            .collect();
        Self { sql, tokens, at: 0 }
    }

    fn peek(&self) -> &'a str {
        self.tokens
            .get(self.at)
            .and_then(|t| self.sql.get(t.range.clone()))
            .unwrap_or("")
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    fn take(&mut self) -> &'a str {
        let t = self.peek();
        self.at += 1;
        t
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = !self.done() && self.peek().eq_ignore_ascii_case(word);
        if found {
            self.at += 1;
        }
        found
    }

    fn is_name(&self) -> bool {
        self.tokens.get(self.at).is_some_and(|t| {
            matches!(
                t.kind,
                TokenKind::Ident | TokenKind::Keyword | TokenKind::QuotedIdent | TokenKind::String
            )
        })
    }

    fn name(&mut self) -> Option<String> {
        self.is_name().then(|| unquote(self.take()))
    }

    /// The text between `(` and its `)`.
    fn parens(&mut self) -> Option<&'a str> {
        if self.peek() != "(" {
            return None;
        }
        let start = self.tokens.get(self.at)?.range.end;
        let mut depth = 0usize;
        while !self.done() {
            let end = self.tokens.get(self.at)?.range.start;
            match self.take() {
                "(" => depth += 1,
                ")" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return self.sql.get(start..end).map(str::trim);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// The name inside `"…"`, `` `…` ``, `[…]` or `'…'`, or the word itself.
pub fn unquote(text: &str) -> String {
    let mut chars = text.chars();
    let close = match chars.next() {
        Some('[') => ']',
        Some(q @ ('"' | '`' | '\'')) => q,
        _ => return text.to_string(),
    };
    chars.next_back();
    let inner = chars.as_str();
    if close == ']' {
        inner.to_string()
    } else {
        inner.replace(&format!("{close}{close}"), &close.to_string())
    }
}

/// `(a, b ASC)`: plain column names, nothing else.
fn name_list(inner: &str) -> Option<Vec<String>> {
    let mut r = Reader::new(inner);
    let mut out = Vec::new();
    loop {
        out.push(r.name()?);
        r.eat("ASC");
        if r.done() {
            return Some(out);
        }
        if !r.eat(",") {
            return None;
        }
    }
}

/// `[(cols)] [ON DELETE|UPDATE action]…` after `REFERENCES name`.
fn references(r: &mut Reader) -> Option<()> {
    r.name()?;
    if r.peek() == "(" {
        name_list(r.parens()?)?;
    }
    while r.eat("ON") {
        if !(r.eat("DELETE") || r.eat("UPDATE")) {
            return None;
        }
        let known = r.eat("CASCADE")
            || r.eat("RESTRICT")
            || (r.eat("SET") && (r.eat("NULL") || r.eat("DEFAULT")))
            || (r.eat("NO") && r.eat("ACTION"));
        if !known {
            return None;
        }
    }
    Some(())
}

/// One column or table constraint item; `None` = something not understood.
fn item(r: &mut Reader, out: &mut ParsedTable) -> Option<()> {
    let constraint = if r.eat("CONSTRAINT") { Some(r.name()?) } else { None };
    let named = constraint.clone().unwrap_or_default();
    if r.eat("CHECK") {
        let expr = r.parens()?.to_string();
        out.checks.push(CheckInfo {
            column: false,
            name: named,
            expr,
        });
        return Some(());
    }
    if r.eat("FOREIGN") {
        if !r.eat("KEY") {
            return None;
        }
        name_list(r.parens()?)?;
        return if r.eat("REFERENCES") { references(r) } else { None };
    }
    let primary = r.eat("PRIMARY");
    if primary || r.eat("UNIQUE") {
        // A constraint name would be lost.
        if constraint.is_some() || (primary && !r.eat("KEY")) {
            return None;
        }
        name_list(r.parens()?)?;
        return Some(());
    }
    if constraint.is_some() {
        return None;
    }
    column(r, out)
}

/// Words that end a column's type.
fn starts_constraint(word: &str) -> bool {
    [
        "CONSTRAINT",
        "PRIMARY",
        "NOT",
        "NULL",
        "UNIQUE",
        "CHECK",
        "DEFAULT",
        "COLLATE",
        "REFERENCES",
        "GENERATED",
        "AS",
    ]
    .iter()
    .any(|w| word.eq_ignore_ascii_case(w))
}

fn column(r: &mut Reader, out: &mut ParsedTable) -> Option<()> {
    let name = r.name()?;
    while r.is_name() && !starts_constraint(r.peek()) {
        r.take();
    }
    if r.peek() == "(" {
        r.parens()?;
    }
    while !matches!(r.peek(), "" | "," | ")") {
        let constraint = if r.eat("CONSTRAINT") { Some(r.name()?) } else { None };
        if r.eat("CHECK") {
            let expr = r.parens()?.to_string();
            out.checks.push(CheckInfo {
                column: false,
                name: constraint.unwrap_or_default(),
                expr,
            });
            continue;
        }
        if r.eat("REFERENCES") {
            references(r)?;
            continue;
        }
        if constraint.is_some() {
            return None;
        }
        if r.eat("PRIMARY") {
            if !r.eat("KEY") {
                return None;
            }
            r.eat("ASC");
            out.autoincrement |= r.eat("AUTOINCREMENT");
        } else if r.eat("NOT") {
            if !r.eat("NULL") {
                return None;
            }
        } else if r.eat("NULL") || r.eat("UNIQUE") {
        } else if r.eat("COLLATE") {
            out.collations.push((name.clone(), r.name()?));
        } else if r.eat("DEFAULT") {
            if r.peek() == "(" {
                r.parens()?;
            } else {
                let _ = r.eat("+") || r.eat("-");
                if matches!(r.peek(), "" | "," | ")") {
                    return None;
                }
                r.take();
            }
        } else if r.eat("GENERATED") || r.peek().eq_ignore_ascii_case("AS") {
            r.eat("ALWAYS");
            if !r.eat("AS") {
                return None;
            }
            let expr = r.parens()?.to_string();
            let stored = r.eat("STORED");
            if !stored {
                r.eat("VIRTUAL");
            }
            out.generated.push((name.clone(), expr, stored));
        } else {
            return None;
        }
    }
    Some(())
}

/// Read the `CREATE TABLE` text SQLite keeps.
pub fn parse_table(sql: &str) -> ParsedTable {
    let mut out = ParsedTable::default();
    let comments = tokenize(sql, D).iter().any(|t| t.kind == TokenKind::Comment);
    let mut r = Reader::new(sql);
    let mut read = || -> Option<()> {
        if !(r.eat("CREATE") && r.eat("TABLE")) {
            return None;
        }
        if r.eat("IF") && !(r.eat("NOT") && r.eat("EXISTS")) {
            return None;
        }
        r.name()?;
        if r.eat(".") {
            r.name()?;
        }
        if !r.eat("(") {
            return None;
        }
        loop {
            item(&mut r, &mut out)?;
            if r.eat(")") {
                break;
            }
            if !r.eat(",") {
                return None;
            }
        }
        // `WITHOUT ROWID`, `STRICT`.
        r.eat(";");
        r.done().then_some(())
    };
    if read().is_none() {
        let near: String = r.peek().chars().take(30).collect();
        out.blocked = if near.is_empty() {
            "its definition is not understood".into()
        } else {
            format!("its definition uses something DBCraft cannot keep (near \"{near}\")")
        };
    } else if comments {
        out.blocked = "its definition has comments, which would be lost".into();
    }
    out
}

/// Single `INTEGER PRIMARY KEY`: the column is the rowid.
fn rowid_column(columns: &[&ColumnInfo]) -> Option<String> {
    let pk: Vec<&&ColumnInfo> = columns.iter().filter(|c| c.pk).collect();
    match pk.as_slice() {
        [c] if c.ty.trim().eq_ignore_ascii_case("INTEGER") => Some(c.name.clone()),
        _ => None,
    }
}

/// A default as `DEFAULT …` takes it: literals and plain words bare, expressions in `()`.
fn default_clause(default: &str) -> String {
    let t = tokenize(default, D);
    let words: Vec<&Token> = t.iter().filter(|t| t.kind != TokenKind::Whitespace).collect();
    let simple = match words.as_slice() {
        [_] => true,
        [sign, _] => matches!(default.get(sign.range.clone()), Some("-" | "+")),
        _ => false,
    };
    if simple || (default.starts_with('(') && default.ends_with(')')) {
        default.to_string()
    } else {
        format!("({default})")
    }
}

/// Collation and type names go into SQL as they are; refuse what could end the column.
fn plain_word(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(s)
}

/// `name type …`; `inline_key`: this column is `INTEGER PRIMARY KEY AUTOINCREMENT`.
pub(crate) fn column_def(c: &ColumnInfo, inline_key: bool) -> String {
    let mut s = quote_ident(c.name.trim(), D);
    if !c.ty.trim().is_empty() {
        s.push(' ');
        s.push_str(c.ty.trim());
    }
    if inline_key {
        s.push_str(" PRIMARY KEY AUTOINCREMENT");
    }
    if let Some(coll) = plain_word(&c.collation) {
        s.push_str(&format!(" COLLATE {coll}"));
    }
    if !c.generated.trim().is_empty() {
        s.push_str(&format!(
            " GENERATED ALWAYS AS ({}) {}",
            c.generated.trim(),
            if c.stored { "STORED" } else { "VIRTUAL" }
        ));
    }
    if !c.nullable {
        s.push_str(" NOT NULL");
    }
    let default = c.default.trim();
    if c.generated.trim().is_empty() && !default.is_empty() {
        s.push_str(&format!(" DEFAULT {}", default_clause(default)));
    }
    s
}

fn cols(list: &[String]) -> String {
    list.iter().map(|c| quote_ident(c, D)).collect::<Vec<_>>().join(", ")
}

fn action(s: &str) -> Option<&'static str> {
    ["CASCADE", "SET NULL", "SET DEFAULT", "RESTRICT", "NO ACTION"]
        .into_iter()
        .find(|a| a.eq_ignore_ascii_case(s.trim()))
}

fn constraint_name(name: &str) -> String {
    if name.trim().is_empty() {
        String::new()
    } else {
        format!("CONSTRAINT {} ", quote_ident(name.trim(), D))
    }
}

/// Foreign keys carry names DBCraft made up (SQLite reports none): they are never written.
pub(crate) fn fk_def(fk: &ForeignKeyInfo) -> String {
    let mut s = format!(
        "FOREIGN KEY ({}) REFERENCES {}",
        cols(&fk.columns),
        quote_ident(&fk.ref_table, D)
    );
    if !fk.ref_columns.is_empty() {
        s.push_str(&format!(" ({})", cols(&fk.ref_columns)));
    }
    if let Some(a) = action(&fk.on_delete).filter(|a| *a != "NO ACTION") {
        s.push_str(&format!(" ON DELETE {a}"));
    }
    if let Some(a) = action(&fk.on_update).filter(|a| *a != "NO ACTION") {
        s.push_str(&format!(" ON UPDATE {a}"));
    }
    s
}

fn primary_key(t: &TableInfo) -> Vec<String> {
    match t.indexes.iter().find(|i| i.primary) {
        Some(ix) => ix.columns.clone(),
        None => t.columns.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect(),
    }
}

fn create_table_statement(t: &TableInfo, name: &str) -> String {
    let pk = primary_key(t);
    let inline = t
        .columns
        .iter()
        .find(|c| c.auto && pk.len() == 1 && pk.first() == Some(&c.name))
        .map(|c| c.name.clone());
    let mut lines: Vec<String> = t
        .columns
        .iter()
        .map(|c| format!("  {}", column_def(c, inline.as_ref() == Some(&c.name))))
        .collect();
    if !pk.is_empty() && inline.is_none() {
        lines.push(format!("  PRIMARY KEY ({})", cols(&pk)));
    }
    for ix in t.indexes.iter().filter(|i| !i.primary && i.kind == UNIQUE_CONSTRAINT) {
        lines.push(format!("  UNIQUE ({})", cols(&ix.columns)));
    }
    for fk in &t.foreign_keys {
        lines.push(format!("  {}", fk_def(fk)));
    }
    for ck in &t.checks {
        lines.push(format!("  {}CHECK ({})", constraint_name(&ck.name), ck.expr.trim()));
    }
    format!("CREATE TABLE {name} (\n{}\n)", lines.join(",\n"))
}

/// The schema goes before the index name; `ON` takes the bare table name.
fn create_index(ix: &IndexInfo, table: &str) -> String {
    format!(
        "CREATE {}INDEX {}.{} ON {} ({})",
        if ix.unique { "UNIQUE " } else { "" },
        quote_ident("main", D),
        quote_ident(&ix.name, D),
        quote_ident(table, D),
        cols(&ix.columns)
    )
}

fn drop_index(name: &str) -> String {
    format!("DROP INDEX {}.{}", quote_ident("main", D), quote_ident(name, D))
}

fn is_plain_index(ix: &IndexInfo) -> bool {
    !ix.primary && ix.kind.is_empty()
}

pub(crate) fn create_statements(t: &TableInfo) -> Vec<String> {
    let mut out = vec![create_table_statement(t, &table_name(&t.path, D))];
    for ix in t.indexes.iter().filter(|i| is_plain_index(i)) {
        out.push(create_index(ix, &t.path.table));
    }
    out
}

/// How a table gets its new design.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub statements: Vec<String>,
    /// Set when the table is built anew.
    pub rebuild: Option<Rebuild>,
}

/// What the driver needs around the statements of a rebuild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rebuild {
    /// Name of the table before the change.
    pub table: String,
    /// Name after it.
    pub new_table: String,
    /// The first this many statements rename the table and its columns, so that SQLite
    /// rewrites triggers and indexes before they are read and replayed.
    pub renames: usize,
    /// Indexes with a `WHERE` or an expression that stay: created again word for word.
    pub keep_indexes: Vec<String>,
}

/// `old` with the column and table names of `new` (what the renames leave).
fn renamed(old: &TableInfo, new: &TableDesign) -> TableInfo {
    let map = |n: &str| {
        new.columns
            .iter()
            .find(|c| c.was.as_deref() == Some(n))
            .map_or_else(|| n.to_string(), |c| c.column.name.trim().to_string())
    };
    let mut t = old.clone();
    t.path.table = new.path.table.trim().to_string();
    for c in &mut t.columns {
        c.name = map(&c.name);
    }
    for list in t
        .indexes
        .iter_mut()
        .map(|i| &mut i.columns)
        .chain(t.foreign_keys.iter_mut().map(|f| &mut f.columns))
    {
        for c in list.iter_mut() {
            *c = map(c);
        }
    }
    t
}

/// An expression with the renamed columns under their new names (function names stay).
fn rename_in(expr: &str, renamed: &[(&str, &str)]) -> String {
    let tokens = tokenize(expr, D);
    let mut out = String::with_capacity(expr.len());
    for (i, t) in tokens.iter().enumerate() {
        let text = expr.get(t.range.clone()).unwrap_or("");
        let call = tokens
            .iter()
            .skip(i + 1)
            .find(|n| n.kind != TokenKind::Whitespace)
            .is_some_and(|n| expr.get(n.range.clone()) == Some("("));
        let name = matches!(t.kind, TokenKind::Ident | TokenKind::Keyword | TokenKind::QuotedIdent) && !call;
        match renamed
            .iter()
            .find(|(old, _)| name && unquote(text).eq_ignore_ascii_case(old))
        {
            Some((_, new)) => out.push_str(&quote_ident(new, D)),
            None => out.push_str(text),
        }
    }
    out
}

fn renames(old: &TableInfo, new: &TableDesign) -> Vec<String> {
    let mut out = Vec::new();
    let target = new.path.table.trim();
    if target != old.path.table {
        out.push(crate::ddl::rename_table(&old.path, target, D));
    }
    let mut path = old.path.clone();
    path.table = target.to_string();
    let table = table_name(&path, D);
    let list: Vec<(&str, &str)> = new
        .columns
        .iter()
        .filter_map(|c| c.was.as_deref().map(|w| (w, c.column.name.trim())))
        .filter(|(w, n)| w != n && old.columns.iter().any(|o| o.name == *w))
        .collect();
    let rename = |a: &str, b: &str| {
        format!(
            "ALTER TABLE {table} RENAME COLUMN {} TO {}",
            quote_ident(a, D),
            quote_ident(b, D)
        )
    };
    // A name still in use (a and b swap): go through names of our own.
    let clash = list
        .iter()
        .any(|(_, n)| old.columns.iter().any(|o| o.name.eq_ignore_ascii_case(n)));
    if clash {
        for (i, (w, _)) in list.iter().enumerate() {
            out.push(rename(w, &format!("_dbcraft_rename_{i}")));
        }
        for (i, (_, n)) in list.iter().enumerate() {
            out.push(rename(&format!("_dbcraft_rename_{i}"), n));
        }
    } else {
        out.extend(list.iter().map(|(w, n)| rename(w, n)));
    }
    out
}

/// Can `ADD COLUMN` add it? It takes no key, no stored column, no default that is computed,
/// and `NOT NULL` only with a default.
fn can_add(c: &ColumnInfo) -> bool {
    let default = c.default.trim();
    let computed = default.starts_with('(') || default.to_ascii_uppercase().starts_with("CURRENT_");
    !c.pk
        && !c.auto
        && !(c.stored && !c.generated.trim().is_empty())
        && (c.nullable || (!default.is_empty() && !default.eq_ignore_ascii_case("NULL")))
        && !computed
        && default_clause(default) == default
}

/// The same definition apart from name and key flag.
fn same_column(a: &ColumnInfo, b: &ColumnInfo) -> bool {
    let norm = |c: &ColumnInfo| ColumnInfo {
        name: String::new(),
        pk: false,
        comment: String::new(),
        ..c.clone()
    };
    norm(a) == norm(b)
}

/// Statements that turn `old` into `new`; empty when nothing changed.
pub fn plan(old: &TableInfo, new: &TableDesign) -> Plan {
    let now = renamed(old, new);
    let target = now.path.table.clone();
    let kept = |name: &str| {
        new.columns
            .iter()
            .find(|c| c.was.as_deref() == Some(name))
            .map(|c| c.column.name.trim())
    };
    let dropped: Vec<&ColumnInfo> = old.columns.iter().filter(|o| kept(&o.name).is_none()).collect();
    let added: Vec<&ColumnInfo> = new
        .columns
        .iter()
        .filter(|c| c.was.is_none())
        .map(|c| &c.column)
        .collect();

    // Order: kept columns stay in order and new ones follow them, or the table is rebuilt.
    let kept_old: Vec<&str> = old.columns.iter().filter_map(|o| kept(&o.name)).collect();
    let kept_new: Vec<&str> = new
        .columns
        .iter()
        .filter(|c| c.was.is_some())
        .map(|c| c.column.name.trim())
        .collect();
    let last_kept = new.columns.iter().rposition(|c| c.was.is_some());
    let added_between = new
        .columns
        .iter()
        .enumerate()
        .any(|(i, c)| c.was.is_none() && last_kept.is_some_and(|l| i < l));

    let columns_changed = new.columns.iter().any(|c| {
        c.was
            .as_deref()
            .and_then(|w| old.columns.iter().find(|o| o.name == w))
            .is_some_and(|o| !same_column(o, &c.column))
    });
    let new_pk: BTreeSet<&str> = new
        .columns
        .iter()
        .filter(|c| c.column.pk)
        .map(|c| c.column.name.trim())
        .collect();
    let old_pk = primary_key(&now);
    let pk_changed = old_pk.iter().map(String::as_str).collect::<BTreeSet<_>>() != new_pk;
    let fk_key = |f: &ForeignKeyInfo| fk_def(f);
    let fks_changed = now.foreign_keys.iter().map(fk_key).collect::<Vec<_>>()
        != new.foreign_keys.iter().map(fk_key).collect::<Vec<_>>();
    let checks_changed = old.checks != new.checks;
    let constraints = |list: &[IndexInfo]| -> BTreeSet<Vec<String>> {
        list.iter()
            .filter(|i| i.kind == UNIQUE_CONSTRAINT)
            .map(|i| i.columns.clone())
            .collect()
    };
    let unique_changed = constraints(&now.indexes) != constraints(&new.indexes);

    let same_index = |a: &IndexInfo, b: &IndexInfo| a.name == b.name && a.columns == b.columns && a.unique == b.unique;
    let index_drop: Vec<&IndexInfo> = now
        .indexes
        .iter()
        .filter(|o| !o.primary && o.kind != UNIQUE_CONSTRAINT)
        .filter(|o| !new.indexes.iter().any(|n| same_index(o, n)))
        .collect();
    let index_add: Vec<&IndexInfo> = new
        .indexes
        .iter()
        .filter(|n| is_plain_index(n))
        .filter(|n| !now.indexes.iter().any(|o| same_index(o, n)))
        .collect();

    // A column that a key, index or check still uses cannot be dropped by `ALTER TABLE`.
    let used = |c: &str| {
        old.indexes.iter().any(|i| i.columns.iter().any(|x| x == c))
            || old.foreign_keys.iter().any(|f| f.columns.iter().any(|x| x == c))
            || old.columns.iter().any(|x| x.pk && x.name == c)
            || !old.checks.is_empty()
            || old.columns.iter().any(|x| !x.generated.trim().is_empty())
    };
    let hard_drop = dropped.iter().any(|c| used(&c.name));

    let rebuild = columns_changed
        || kept_old != kept_new
        || added_between
        || added.iter().any(|c| !can_add(c))
        || pk_changed
        || fks_changed
        || checks_changed
        || unique_changed
        || hard_drop;

    let mut statements = renames(old, new);
    let renamed_count = statements.len();
    let table = table_name(&now.path, D);
    if !rebuild {
        statements.extend(index_drop.iter().map(|i| drop_index(&i.name)));
        statements.extend(
            dropped
                .iter()
                .map(|c| format!("ALTER TABLE {table} DROP COLUMN {}", quote_ident(&c.name, D))),
        );
        statements.extend(
            added
                .iter()
                .map(|c| format!("ALTER TABLE {table} ADD COLUMN {}", column_def(c, false))),
        );
        statements.extend(index_add.iter().map(|i| create_index(i, &target)));
        return Plan {
            statements,
            rebuild: None,
        };
    }

    let mut wanted = new.to_table();
    wanted.path = now.path.clone();
    // SQLite renames inside expressions; ours must say the same.
    let renamed_columns: Vec<(&str, &str)> = new
        .columns
        .iter()
        .filter_map(|c| c.was.as_deref().map(|w| (w, c.column.name.trim())))
        .filter(|(w, n)| w != n)
        .collect();
    if !renamed_columns.is_empty() {
        for check in &mut wanted.checks {
            check.expr = rename_in(&check.expr, &renamed_columns);
        }
        for c in &mut wanted.columns {
            c.generated = rename_in(&c.generated, &renamed_columns);
        }
    }
    // Keys keep the order they had; new key columns follow.
    let mut key: Vec<String> = old_pk.iter().filter(|c| new_pk.contains(c.as_str())).cloned().collect();
    for c in &wanted.columns {
        if c.pk && !key.contains(&c.name) {
            key.push(c.name.clone());
        }
    }
    wanted.indexes.retain(|i| !i.primary);
    if !key.is_empty() {
        wanted.indexes.insert(
            0,
            IndexInfo {
                options: Vec::new(),
                tail: String::new(),
                name: "PRIMARY".into(),
                columns: key,
                unique: true,
                primary: true,
                kind: String::new(),
            },
        );
    }
    let temp_name = format!("_dbcraft_new_{target}");
    let temp = format!("{}.{}", quote_ident("main", D), quote_ident(&temp_name, D));
    statements.push(create_table_statement(&wanted, &temp));

    let mut copy: Vec<String> = new
        .columns
        .iter()
        .filter(|c| c.was.is_some() && c.column.generated.trim().is_empty())
        .map(|c| c.column.name.trim().to_string())
        .collect();
    // Without a column that is the rowid, the rowids are copied as they are.
    let old_columns: Vec<&ColumnInfo> = now.columns.iter().collect();
    let new_columns: Vec<&ColumnInfo> = wanted.columns.iter().collect();
    let mut target_list = cols(&copy);
    let mut source_list = target_list.clone();
    if rowid_column(&old_columns).is_none() && rowid_column(&new_columns).is_none() && !copy.is_empty() {
        target_list = format!("rowid, {target_list}");
        source_list = format!("rowid, {source_list}");
    }
    if !copy.is_empty() {
        statements.push(format!(
            "INSERT INTO {temp} ({target_list}) SELECT {source_list} FROM {table}"
        ));
    }
    copy.clear();
    statements.push(format!("DROP TABLE {table}"));
    statements.push(format!("ALTER TABLE {temp} RENAME TO {}", quote_ident(&target, D)));
    statements.extend(
        new.indexes
            .iter()
            .filter(|i| is_plain_index(i))
            .map(|i| create_index(i, &target)),
    );
    Plan {
        statements,
        rebuild: Some(Rebuild {
            table: old.path.table.clone(),
            new_table: target,
            renames: renamed_count,
            keep_indexes: new
                .indexes
                .iter()
                .filter(|i| i.kind == SPECIAL_INDEX)
                .map(|i| i.name.clone())
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_are_read_or_refused() {
        let p = parse_table(
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY AUTOINCREMENT, name VARCHAR(20) NOT NULL COLLATE NOCASE \
             DEFAULT 'a,)' CHECK (length(name) > 0), total AS (id * 2) STORED, p REFERENCES o(id) ON DELETE SET NULL, \
             CONSTRAINT positive CHECK (id > 0), UNIQUE (name), FOREIGN KEY (p) REFERENCES o (id))",
        );
        assert_eq!(p.blocked, "");
        assert!(p.autoincrement);
        assert_eq!(p.collations, [("name".to_string(), "NOCASE".to_string())]);
        assert_eq!(p.generated, [("total".to_string(), "id * 2".to_string(), true)]);
        assert_eq!(p.checks.len(), 2);
        assert_eq!(p.checks[1].name, "positive");

        // The last item may be a plain column.
        for sql in [
            "CREATE TABLE t (a)",
            "CREATE TABLE t (a int, b TEXT)",
            "CREATE TABLE t (a, b text NOT NULL DEFAULT 'x');",
            "CREATE TABLE \"t\" (\"a\" INTEGER PRIMARY KEY)",
        ] {
            assert_eq!(parse_table(sql).blocked, "", "{sql}");
        }

        for sql in [
            "CREATE TABLE t (a) WITHOUT ROWID",
            "CREATE TABLE t (a) STRICT",
            "CREATE TABLE t (a UNIQUE ON CONFLICT REPLACE)",
            "CREATE TABLE t (a REFERENCES o DEFERRABLE INITIALLY DEFERRED)",
            "CREATE TABLE t (a, PRIMARY KEY (a DESC))",
            "CREATE TABLE t (a, -- the key\n b)",
            "CREATE VIRTUAL TABLE t USING fts5(a)",
        ] {
            assert_ne!(parse_table(sql).blocked, "", "{sql}");
        }
    }
}

#[cfg(test)]
mod dialect_tests {
    use crate::export::sql_literal;
    use crate::{Dialect, explain_runs, is_read_only, quote_ident, split_statements};
    use dbcraft_core::Value;

    const D: Dialect = Dialect::Sqlite;

    fn split(sql: &str) -> Vec<&str> {
        split_statements(sql, D).into_iter().map(|s| &sql[s.range]).collect()
    }

    #[test]
    fn triggers_stay_whole() {
        let sql = "BEGIN; CREATE TEMP TRIGGER t AFTER INSERT ON a WHEN CASE WHEN 1 THEN 1 END BEGIN \
                   UPDATE a SET x = 1; DELETE FROM b; END; COMMIT";
        let parts = split(sql);
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert!(parts[1].ends_with("END"));
        assert_eq!(split("SELECT \"a;b\", [c;d], `e;f`, 'g\\'; SELECT 2").len(), 2);
    }

    #[test]
    fn what_writes_is_asked_about() {
        for sql in [
            "PRAGMA foreign_keys = OFF",
            "EXPLAIN PRAGMA foreign_keys = OFF",
            "ATTACH 'x' AS y",
            "VACUUM",
            "WITH c AS (SELECT 1) DELETE FROM t",
        ] {
            assert!(!is_read_only(sql, D), "{sql}");
        }
        assert!(is_read_only("SELECT \"delete\" FROM t", D));
        assert!(explain_runs("PRAGMA user_version = 2", D));
        assert!(!explain_runs("DELETE FROM t", D));
    }

    #[test]
    fn literals_come_back_as_they_were() {
        let lit = |v: Value| sql_literal(&v, D);
        assert_eq!(
            lit(Value::Bytes {
                len: 2,
                head: vec![1, 171]
            })
            .as_deref(),
            Some("X'01AB'")
        );
        assert_eq!(lit(Value::Bytes { len: 0, head: vec![] }).as_deref(), Some("X''"));
        assert_eq!(lit(Value::Float(1.0)).as_deref(), Some("1.0"));
        assert_eq!(lit(Value::Float(f64::NEG_INFINITY)).as_deref(), Some("-9e999"));
        assert_eq!(lit(Value::Text("a'\\b".into())).as_deref(), Some("'a''\\b'"));
        assert_eq!(lit(Value::Text("a\0".into())).as_deref(), Some("CAST(X'6100' AS TEXT)"));
        assert_eq!(quote_ident("a\"b", D), "\"a\"\"b\"");
    }
}
