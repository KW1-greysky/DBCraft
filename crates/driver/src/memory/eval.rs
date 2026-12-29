//! A very small SQL evaluator over the generated demo rows.
//!
//! It understands what the demo needs and says clearly what it does not understand:
//! SELECT with a column list (also `*`, COUNT(*), SUM(col)), one or more JOINs followed via
//! `<table>_id` columns of the first table, WHERE conditions joined with AND, GROUP BY one
//! column, ORDER BY one column, LIMIT/OFFSET, TOP, OFFSET … FETCH; EXPLAIN; SHOW/DESCRIBE.
//! INSERT/UPDATE/DELETE report how many rows they would touch; nothing is stored.

use dbcraft_core::{DbKind, Limits, Outcome, ResultSet, TableInfo, Value};
use dbcraft_sql::{Dialect, TokenKind, tokenize};

use super::data::{Dataset, cell};
use crate::{CancelToken, DriverError, ErrorKind, Result};

/// Conditions and sorting other than by key look at this many rows at most.
pub const SCAN_CAP: u64 = 200_000;

const WHERE_HELP: &str = "The demo database understands only conditions joined with AND: \
column = value, <>, !=, <, >, <=, >=, LIKE 'x%', IN (…), IS [NOT] NULL.";

#[derive(Clone, Debug, PartialEq)]
struct Word {
    kind: TokenKind,
    /// Text without quotes around names.
    text: String,
    up: String,
    /// Parameter number (0-based) for `?` / `@P1`.
    param: Option<usize>,
}

impl Word {
    fn is(&self, kw: &str) -> bool {
        self.up == kw && matches!(self.kind, TokenKind::Keyword | TokenKind::Ident)
    }
}

fn words(sql: &str, d: Dialect) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::new();
    let mut next_param = 0usize;
    let mut last_end = usize::MAX;
    for t in tokenize(sql, d) {
        if matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment) {
            continue;
        }
        let Some(raw) = sql.get(t.range.clone()) else { continue };
        // Glue operators written together: <> != <= >=
        if t.kind == TokenKind::Operator
            && last_end == t.range.start
            && let Some(prev) = out.last_mut()
            && prev.kind == TokenKind::Operator
            && raw != "?"
        {
            prev.text.push_str(raw);
            prev.up.push_str(raw);
            last_end = t.range.end;
            continue;
        }
        last_end = t.range.end;
        let text = match t.kind {
            TokenKind::QuotedIdent => raw
                .trim_matches(|c| c == '`' || c == '[' || c == ']' || c == '"')
                .to_string(),
            _ => raw.to_string(),
        };
        let param = if t.kind == TokenKind::Operator && raw == "?" {
            next_param += 1;
            Some(next_param - 1)
        } else if t.kind == TokenKind::Variable
            && raw.len() > 2
            && raw.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("@P"))
        {
            raw.get(2..)
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
        } else {
            None
        };
        out.push(Word {
            up: text.to_ascii_uppercase(),
            kind: t.kind,
            text,
            param,
        });
    }
    out
}

fn err(kind: ErrorKind, msg: impl Into<String>) -> DriverError {
    DriverError::new(kind, msg)
}

fn unquote(s: &str) -> String {
    let s = s.strip_prefix(['N', 'n']).filter(|r| r.starts_with('\'')).unwrap_or(s);
    s.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map_or_else(|| s.to_string(), |inner| inner.replace("''", "'"))
}

/// A literal or parameter on the right side of a condition; `None` = NULL.
fn literal(w: &Word, params: &[Value]) -> Result<Option<String>> {
    if let Some(i) = w.param {
        return match params.get(i) {
            Some(Value::Null) => Ok(None),
            Some(v) => Ok(Some(v.display())),
            None => Err(err(ErrorKind::Query, format!("Parameter {} is missing", i + 1))),
        };
    }
    match w.kind {
        TokenKind::String => Ok(Some(unquote(&w.text))),
        TokenKind::Number => Ok(Some(w.text.clone())),
        TokenKind::Keyword if w.up == "NULL" => Ok(None),
        TokenKind::Keyword if w.up == "TRUE" => Ok(Some("1".into())),
        TokenKind::Keyword if w.up == "FALSE" => Ok(Some("0".into())),
        _ => Err(err(ErrorKind::Unsupported, WHERE_HELP)),
    }
}

/// A table named in the statement, with its alias.
struct Source<'a> {
    table: &'a TableInfo,
    alias: String,
}

struct Ctx<'a> {
    sources: Vec<Source<'a>>,
}

impl<'a> Ctx<'a> {
    fn main(&self) -> Option<&'a TableInfo> {
        self.sources.first().map(|s| s.table)
    }

    fn table_for(&self, prefix: Option<&str>, col: &str) -> Option<&'a TableInfo> {
        match prefix {
            Some(p) => self
                .sources
                .iter()
                .find(|s| s.alias.eq_ignore_ascii_case(p) || s.table.path.table.eq_ignore_ascii_case(p))
                .map(|s| s.table),
            None => self
                .sources
                .iter()
                .find(|s| s.table.columns.iter().any(|c| c.name.eq_ignore_ascii_case(col)))
                .map(|s| s.table),
        }
    }

    /// Value of `prefix.col` in row `row` of the main table (joins follow `<table>_id`).
    fn value(&self, prefix: Option<&str>, col: &str, row: u64) -> Value {
        let (Some(main), Some(t)) = (self.main(), self.table_for(prefix, col)) else {
            return Value::Null;
        };
        if std::ptr::eq(main, t) {
            return cell(&main.path.table, col, row);
        }
        let fk = format!("{}_id", t.path.table.trim_end_matches('s'));
        match cell(&main.path.table, &fk, row) {
            Value::Int(id) if id > 0 => cell(&t.path.table, col, (id - 1) as u64),
            _ => Value::Null,
        }
    }

    fn column_type(&self, prefix: Option<&str>, col: &str) -> String {
        self.table_for(prefix, col)
            .and_then(|t| t.columns.iter().find(|c| c.name.eq_ignore_ascii_case(col)))
            .map(|c| c.ty.clone())
            .unwrap_or_default()
    }
}

/// Read `[schema .] table [AS] [alias]` starting at `i`; returns the source and the next index.
fn table_ref<'a>(w: &[Word], i: usize, tables: &[&'a TableInfo]) -> Result<Option<(Source<'a>, usize)>> {
    let Some(first) = w
        .get(i)
        .filter(|x| matches!(x.kind, TokenKind::Ident | TokenKind::QuotedIdent))
    else {
        return Ok(None);
    };
    let (schema, name, mut j) = if w.get(i + 1).is_some_and(|x| x.text == ".") {
        match w.get(i + 2) {
            Some(n) => (Some(first.text.as_str()), n.text.as_str(), i + 3),
            None => return Ok(None),
        }
    } else {
        (None, first.text.as_str(), i + 1)
    };
    let table = tables
        .iter()
        .find(|t| {
            t.path.table.eq_ignore_ascii_case(name) && schema.is_none_or(|s| t.path.schema.eq_ignore_ascii_case(s))
        })
        .copied();
    let Some(table) = table else {
        let names: Vec<&str> = tables.iter().map(|t| t.path.table.as_str()).collect();
        return Err(err(
            ErrorKind::NotFound,
            format!("Table '{name}' does not exist (demo tables: {})", names.join(", ")),
        ));
    };
    if w.get(j).is_some_and(|x| x.is("AS")) {
        j += 1;
    }
    let alias = match w.get(j) {
        Some(x) if x.kind == TokenKind::Ident => {
            j += 1;
            x.text.clone()
        }
        _ => table.path.table.clone(),
    };
    Ok(Some((Source { table, alias }, j)))
}

fn sources<'a>(w: &[Word], tables: &[&'a TableInfo]) -> Result<Vec<Source<'a>>> {
    let mut out = Vec::new();
    for (i, x) in w.iter().enumerate() {
        if ["FROM", "JOIN", "INTO", "UPDATE"].iter().any(|k| x.is(k))
            && let Some((s, _)) = table_ref(w, i + 1, tables)?
        {
            out.push(s);
        }
    }
    Ok(out)
}

#[derive(Debug)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Like,
    In,
    IsNull,
    NotNull,
}

struct Cond {
    prefix: Option<String>,
    col: String,
    op: Op,
    vals: Vec<Option<String>>,
}

const CLAUSE_END: [&str; 9] = [
    "GROUP", "ORDER", "LIMIT", "HAVING", "OFFSET", "FETCH", "UNION", "FOR", "OPTION",
];

fn conditions(w: &[Word], params: &[Value]) -> Result<Vec<Cond>> {
    let Some(start) = w.iter().position(|x| x.is("WHERE")) else {
        return Ok(Vec::new());
    };
    let rest = w.get(start + 1..).unwrap_or(&[]);
    let end = rest
        .iter()
        .position(|x| CLAUSE_END.iter().any(|k| x.is(k)) || x.text == ";")
        .unwrap_or(rest.len());
    let part = rest.get(..end).unwrap_or(&[]);
    if part
        .iter()
        .any(|x| x.is("OR") || x.is("BETWEEN") || x.is("EXISTS") || x.is("SELECT"))
    {
        return Err(err(ErrorKind::Unsupported, WHERE_HELP));
    }
    let mut out = Vec::new();
    for c in part.split(|x| x.is("AND")) {
        if c.is_empty() {
            return Err(err(ErrorKind::Unsupported, WHERE_HELP));
        }
        let (prefix, col, k) = match c {
            [p, dot, n, ..] if dot.text == "." => (Some(p.text.clone()), n.text.clone(), 3),
            [n, ..] => (None, n.text.clone(), 1),
            [] => return Err(err(ErrorKind::Unsupported, WHERE_HELP)),
        };
        let rhs = c.get(k..).unwrap_or(&[]);
        let ups: Vec<&str> = rhs.iter().map(|x| x.up.as_str()).collect();
        let (op, vals) = match ups.as_slice() {
            ["IS", "NULL"] => (Op::IsNull, vec![]),
            ["IS", "NOT", "NULL"] => (Op::NotNull, vec![]),
            ["IN", "(", ..] => {
                let vals = rhs
                    .get(2..)
                    .unwrap_or(&[])
                    .iter()
                    .take_while(|x| x.text != ")")
                    .filter(|x| x.text != ",")
                    .map(|x| literal(x, params))
                    .collect::<Result<Vec<_>>>()?;
                (Op::In, vals)
            }
            [op, _] => {
                let op = match *op {
                    "=" => Op::Eq,
                    "<>" | "!=" => Op::Ne,
                    "<" => Op::Lt,
                    "<=" => Op::Le,
                    ">" => Op::Gt,
                    ">=" => Op::Ge,
                    "LIKE" => Op::Like,
                    _ => return Err(err(ErrorKind::Unsupported, WHERE_HELP)),
                };
                let v = rhs.get(1).map(|x| literal(x, params)).transpose()?.flatten();
                (op, vec![v])
            }
            _ => return Err(err(ErrorKind::Unsupported, WHERE_HELP)),
        };
        out.push(Cond { prefix, col, op, vals });
    }
    Ok(out)
}

fn like(hay: &str, pat: &str) -> bool {
    dbcraft_core::glob_match(&pat.replace('%', "*").replace('_', "?"), hay)
}

fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x.total_cmp(&y),
        _ => a.cmp(b),
    }
}

fn holds(c: &Cond, v: &Value) -> bool {
    use std::cmp::Ordering::*;
    let text = v.display();
    match (&c.op, c.vals.first()) {
        (Op::IsNull, _) => v.is_null(),
        (Op::NotNull, _) => !v.is_null(),
        _ if v.is_null() => false,
        (Op::In, _) => c.vals.iter().flatten().any(|x| x.eq_ignore_ascii_case(&text)),
        // Comparing with NULL is never true in SQL.
        (_, None | Some(None)) => false,
        (Op::Eq, Some(Some(x))) => compare(&text, x) == Equal || text.eq_ignore_ascii_case(x),
        (Op::Ne, Some(Some(x))) => compare(&text, x) != Equal && !text.eq_ignore_ascii_case(x),
        (Op::Lt, Some(Some(x))) => compare(&text, x) == Less,
        (Op::Le, Some(Some(x))) => compare(&text, x) != Greater,
        (Op::Gt, Some(Some(x))) => compare(&text, x) == Greater,
        (Op::Ge, Some(Some(x))) => compare(&text, x) != Less,
        (Op::Like, Some(Some(x))) => like(&text, x),
    }
}

fn matches_row(ctx: &Ctx<'_>, conds: &[Cond], row: u64) -> bool {
    conds
        .iter()
        .all(|c| holds(c, &ctx.value(c.prefix.as_deref(), &c.col, row)))
}

/// Rows matching the conditions: all of them for a plain table, else a bounded scan.
fn matching_rows(ctx: &Ctx<'_>, conds: &[Cond], cancel: &CancelToken) -> Result<Vec<u64>> {
    let total = ctx.main().map_or(0, |t| t.rows_estimate);
    let mut out = Vec::new();
    for r in 0..total.min(SCAN_CAP) {
        if r % 4096 == 0 {
            cancel.check()?;
        }
        if matches_row(ctx, conds, r) {
            out.push(r);
        }
    }
    Ok(out)
}

fn number_after(w: &[Word], kw: &str) -> Option<u64> {
    let i = w.iter().position(|x| x.is(kw))?;
    w.get(i + 1)?.text.parse().ok()
}

enum Expr {
    Col(Option<String>, String),
    Count,
    Sum(Option<String>, String),
}

fn select(
    w: &[Word],
    sql: &str,
    tables: &[&TableInfo],
    params: &[Value],
    limits: &Limits,
    cancel: &CancelToken,
    version: &str,
) -> Result<Outcome> {
    let from = w.iter().position(|x| x.is("FROM"));
    let ctx = Ctx {
        sources: sources(w, tables)?,
    };
    let Some(main) = ctx.main() else {
        if from.is_some() {
            return Err(err(
                ErrorKind::Unsupported,
                "The demo database cannot read this FROM clause.",
            ));
        }
        // SELECT without FROM: one row of literals.
        let expr = sql
            .trim()
            .get(6..)
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_string();
        let v = if expr.to_ascii_uppercase().contains("VERSION") {
            Value::Text(version.to_string())
        } else if let Ok(n) = expr.parse::<i64>() {
            Value::Int(n)
        } else {
            Value::Text(unquote(&expr))
        };
        return Ok(Outcome::Rows(ResultSet {
            columns: vec![expr],
            types: vec![String::new()],
            rows: vec![vec![v]],
            ..Default::default()
        }));
    };
    let mut start = 1;
    if w.get(1).is_some_and(|x| x.is("DISTINCT")) {
        return Err(err(
            ErrorKind::Unsupported,
            "The demo database does not support DISTINCT.",
        ));
    }
    let top = if w.get(1).is_some_and(|x| x.is("TOP")) {
        start = 3;
        w.get(2).and_then(|x| x.text.parse::<u64>().ok())
    } else {
        None
    };
    // Select list: split at top-level commas.
    let mut items: Vec<Vec<&Word>> = vec![Vec::new()];
    let mut depth = 0i32;
    for x in w.get(start..from.unwrap_or(w.len())).unwrap_or(&[]) {
        match x.text.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                items.push(Vec::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = items.last_mut() {
            last.push(x);
        }
    }
    let mut exprs: Vec<(String, Expr)> = Vec::new();
    for it in items.iter().filter(|it| !it.is_empty()) {
        let alias_at = it.iter().position(|x| x.is("AS"));
        let body = it.get(..alias_at.unwrap_or(it.len())).unwrap_or(&[]);
        let alias = alias_at.and_then(|a| it.get(a + 1)).map(|x| x.text.clone());
        let head = body.first().map(|x| x.up.as_str()).unwrap_or("");
        // Column names are often keywords too (status, name, key): accept them as names,
        // but not the aggregate in front.
        let inner = if matches!(head, "COUNT" | "SUM") {
            body.get(1..).unwrap_or(&[])
        } else {
            body
        };
        let names: Vec<&String> = inner
            .iter()
            .filter(|x| matches!(x.kind, TokenKind::Ident | TokenKind::QuotedIdent | TokenKind::Keyword))
            .map(|x| &x.text)
            .collect();
        let (prefix, col) = match names.as_slice() {
            [p, c] => (Some((*p).clone()), (*c).clone()),
            [c] => (None, (*c).clone()),
            _ => (None, String::new()),
        };
        let text: String = body.iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join("");
        if text == "*" || text.ends_with(".*") {
            let t = if text == "*" {
                Some(main)
            } else {
                ctx.table_for(prefix.as_deref().or(names.first().map(|s| s.as_str())), "")
            };
            for c in &t.unwrap_or(main).columns {
                exprs.push((c.name.clone(), Expr::Col(None, c.name.clone())));
            }
        } else if head == "COUNT" {
            exprs.push((alias.unwrap_or(text), Expr::Count));
        } else if head == "SUM" && !col.is_empty() {
            exprs.push((alias.unwrap_or(text), Expr::Sum(prefix, col)));
        } else if !col.is_empty() && body.len() <= 3 {
            if ctx
                .table_for(prefix.as_deref(), &col)
                .is_none_or(|t| !t.columns.iter().any(|c| c.name.eq_ignore_ascii_case(&col)))
            {
                return Err(err(ErrorKind::Query, format!("Unknown column '{col}'")));
            }
            exprs.push((alias.unwrap_or_else(|| col.clone()), Expr::Col(prefix, col)));
        } else {
            return Err(err(
                ErrorKind::Unsupported,
                format!("The demo database cannot compute '{text}'. It understands columns, COUNT(*) and SUM(column)."),
            ));
        }
    }
    let conds = conditions(w, params)?;
    let group = w
        .iter()
        .position(|x| x.is("GROUP"))
        .and_then(|i| w.get(i + 2..))
        .map(|r| match r {
            [p, dot, c, ..] if dot.text == "." => (Some(p.text.clone()), c.text.clone()),
            [c, ..] => (None, c.text.clone()),
            [] => (None, String::new()),
        });
    let order = w.iter().position(|x| x.is("ORDER")).and_then(|i| {
        let r = w.get(i + 2..)?;
        let (prefix, col, k) = match r {
            [p, dot, c, ..] if dot.text == "." => (Some(p.text.clone()), c.text.clone(), 3),
            [c, ..] => (None, c.text.clone(), 1),
            [] => return None,
        };
        Some((prefix, col, r.get(k).is_some_and(|x| x.is("DESC"))))
    });
    // Limit and offset: LIMIT n [OFFSET m] | LIMIT m, n | TOP n | OFFSET m ROWS FETCH NEXT n ROWS ONLY.
    let mut limit = top
        .or(number_after(w, "LIMIT"))
        .or(number_after(w, "NEXT"))
        .or(number_after(w, "FIRST"));
    let mut offset = number_after(w, "OFFSET").unwrap_or(0);
    if let Some(i) = w.iter().position(|x| x.is("LIMIT"))
        && w.get(i + 2).is_some_and(|x| x.text == ",")
    {
        offset = w.get(i + 1).and_then(|x| x.text.parse().ok()).unwrap_or(0);
        limit = w.get(i + 3).and_then(|x| x.text.parse().ok());
    }

    let mut types: Vec<String> = exprs
        .iter()
        .map(|(_, e)| match e {
            Expr::Col(p, c) => ctx.column_type(p.as_deref(), c),
            Expr::Count => "bigint".into(),
            Expr::Sum(..) => "decimal".into(),
        })
        .collect();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    if let Some((gp, gc)) = group {
        let ids = matching_rows(&ctx, &conds, cancel)?;
        let mut groups: Vec<(String, Value, u64, f64)> = Vec::new();
        for r in ids {
            let key = ctx.value(gp.as_deref(), &gc, r);
            let label = key.display();
            let sums: f64 = exprs
                .iter()
                .find_map(|(_, e)| match e {
                    Expr::Sum(p, c) => ctx.value(p.as_deref(), c, r).display().parse().ok(),
                    _ => None,
                })
                .unwrap_or(0.0);
            match groups.iter_mut().find(|g| g.0 == label) {
                Some(g) => {
                    g.2 += 1;
                    g.3 += sums;
                }
                None => groups.push((label, key, 1, sums)),
            }
        }
        groups.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, key, n, sum) in groups {
            rows.push(
                exprs
                    .iter()
                    .map(|(_, e)| match e {
                        Expr::Count => Value::Int(n as i64),
                        Expr::Sum(..) => Value::Dec(format!("{sum:.2}")),
                        Expr::Col(..) => key.clone(),
                    })
                    .collect(),
            );
        }
    } else if exprs.iter().any(|(_, e)| !matches!(e, Expr::Col(..))) {
        // Aggregates without GROUP BY: one row.
        let ids = matching_rows(&ctx, &conds, cancel)?;
        let row = exprs
            .iter()
            .map(|(_, e)| match e {
                Expr::Count => Value::Int(ids.len() as i64),
                Expr::Sum(p, c) => Value::Dec(format!(
                    "{:.2}",
                    ids.iter()
                        .filter_map(|r| ctx.value(p.as_deref(), c, *r).display().parse::<f64>().ok())
                        .sum::<f64>()
                )),
                Expr::Col(p, c) => ids.first().map_or(Value::Null, |r| ctx.value(p.as_deref(), c, *r)),
            })
            .collect();
        rows.push(row);
    } else {
        let total = main.rows_estimate;
        let key_col = main.columns.iter().find(|c| c.pk).map(|c| c.name.as_str());
        let by_key = match &order {
            None => Some(false),
            Some((_, c, desc)) if key_col.is_some_and(|k| k.eq_ignore_ascii_case(c)) => Some(*desc),
            _ => None,
        };
        let want = limit.unwrap_or(u64::MAX).min(limits.max_rows as u64 + 1);
        let ids: Vec<u64> = match by_key {
            // Plain table in key order: compute the page directly, no scan.
            Some(desc) if conds.is_empty() => {
                let n = want.min(total.saturating_sub(offset));
                if desc {
                    (0..n).map(|i| total - 1 - offset - i).collect()
                } else {
                    (offset..offset + n).collect()
                }
            }
            _ => {
                let mut ids = matching_rows(&ctx, &conds, cancel)?;
                if let Some((p, c, desc)) = &order {
                    let keyed: Vec<(String, u64)> = ids
                        .iter()
                        .map(|r| (ctx.value(p.as_deref(), c, *r).display(), *r))
                        .collect();
                    let mut keyed = keyed;
                    keyed.sort_by(|a, b| {
                        let o = compare(&a.0, &b.0);
                        if *desc { o.reverse() } else { o }
                    });
                    ids = keyed.into_iter().map(|(_, r)| r).collect();
                }
                ids.into_iter().skip(offset as usize).take(want as usize).collect()
            }
        };
        for (k, r) in ids.into_iter().enumerate() {
            if k % 1024 == 0 {
                cancel.check()?;
            }
            rows.push(
                exprs
                    .iter()
                    .map(|(_, e)| match e {
                        Expr::Col(p, c) => ctx.value(p.as_deref(), c, r),
                        _ => Value::Null,
                    })
                    .collect(),
            );
        }
    }
    let truncated = rows.len() > limits.max_rows;
    rows.truncate(limits.max_rows);
    let mut cells_cut = false;
    for row in &mut rows {
        for v in row.iter_mut() {
            cells_cut |= v.truncate(limits.max_cell_bytes);
        }
    }
    types.truncate(exprs.len());
    Ok(Outcome::Rows(ResultSet {
        columns: exprs.into_iter().map(|(l, _)| l).collect(),
        types,
        rows,
        truncated,
        cells_cut,
    }))
}

fn explain(w: &[Word], tables: &[&TableInfo], d: Dialect) -> Result<Outcome> {
    let srcs = sources(w, tables)?;
    let name = srcs.first().map_or("dual".to_string(), |s| s.table.path.table.clone());
    let indexed = srcs.first().and_then(|s| {
        let conds_cols: Vec<String> = w.iter().map(|x| x.text.to_ascii_lowercase()).collect();
        s.table
            .indexes
            .iter()
            .find(|i| {
                i.columns
                    .first()
                    .is_some_and(|c| conds_cols.contains(&c.to_ascii_lowercase()))
            })
            .map(|i| i.name.clone())
    });
    let rows_est = srcs.first().map_or(1, |s| s.table.rows_estimate);
    let text = |s: &str| Value::Text(s.into());
    Ok(Outcome::Rows(match d {
        Dialect::MySql | Dialect::Sqlite => ResultSet {
            columns: [
                "id",
                "select_type",
                "table",
                "type",
                "possible_keys",
                "key",
                "rows",
                "Extra",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            rows: vec![vec![
                Value::Int(1),
                text("SIMPLE"),
                Value::Text(name),
                text(if indexed.is_some() { "ref" } else { "ALL" }),
                indexed.clone().map_or(Value::Null, Value::Text),
                indexed.clone().map_or(Value::Null, Value::Text),
                Value::Int(if indexed.is_some() { 3 } else { rows_est as i64 }),
                text(if indexed.is_some() { "" } else { "Using where" }),
            ]],
            ..Default::default()
        },
        Dialect::MsSql => ResultSet {
            columns: ["Operation", "Object", "EstimateRows"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            rows: vec![
                vec![text("SELECT"), Value::Null, Value::Dec("3".into())],
                vec![
                    text(if indexed.is_some() {
                        "Index Seek"
                    } else {
                        "Clustered Index Scan"
                    }),
                    Value::Text(format!(
                        "[{name}].[{}]",
                        indexed.unwrap_or_else(|| format!("PK_{name}"))
                    )),
                    Value::Dec(if rows_est > 3 { "3".into() } else { rows_est.to_string() }),
                ],
            ],
            ..Default::default()
        },
    }))
}

fn write(w: &[Word], verb: &str, tables: &[&TableInfo], params: &[Value], cancel: &CancelToken) -> Result<Outcome> {
    let ctx = Ctx {
        sources: sources(w, tables)?,
    };
    let Some(main) = ctx.main() else {
        return Err(err(
            ErrorKind::Unsupported,
            "The demo database cannot find the table of this statement.",
        ));
    };
    let rows = match verb {
        "INSERT" => {
            let values = w.iter().position(|x| x.is("VALUES")).unwrap_or(w.len());
            let mut depth = 0i32;
            let mut groups = 0u64;
            for x in w.get(values..).unwrap_or(&[]) {
                match x.text.as_str() {
                    "(" => {
                        if depth == 0 {
                            groups += 1;
                        }
                        depth += 1;
                    }
                    ")" => depth -= 1,
                    _ => {}
                }
            }
            groups.max(1)
        }
        _ if !w.iter().any(|x| x.is("WHERE")) => main.rows_estimate,
        _ => matching_rows(&ctx, &conditions(w, params)?, cancel)?.len() as u64,
    };
    Ok(Outcome::Affected { rows })
}

/// Run one statement on the demo data.
pub fn execute(
    ds: &Dataset,
    kind: DbKind,
    db: &str,
    sql: &str,
    params: &[Value],
    limits: &Limits,
    cancel: &CancelToken,
) -> Result<Outcome> {
    let d = match kind {
        DbKind::MySql | DbKind::MariaDb | DbKind::Sqlite => Dialect::MySql,
        DbKind::MsSql => Dialect::MsSql,
    };
    let w = words(sql, d);
    let tables = ds.tables_in(db);
    let Some(first) = w.first() else { return Ok(Outcome::Ok) };
    match first.up.as_str() {
        "SELECT" => select(&w, sql, &tables, params, limits, cancel, &ds.version),
        "WITH" => Err(err(ErrorKind::Unsupported, "The demo database does not support WITH.")),
        "EXPLAIN" | "DESCRIBE" | "DESC" if w.get(1).is_some_and(|x| x.is("SELECT")) => {
            explain(w.get(1..).unwrap_or(&[]), &tables, d)
        }
        "SHOW" if w.get(1).is_some_and(|x| x.is("DATABASES")) => Ok(Outcome::Rows(ResultSet {
            columns: vec!["Database".into()],
            rows: ds.databases.iter().map(|d| vec![Value::Text(d.name.clone())]).collect(),
            ..Default::default()
        })),
        "SHOW" if w.get(1).is_some_and(|x| x.is("TABLES")) => Ok(Outcome::Rows(ResultSet {
            columns: vec![format!("Tables_in_{db}")],
            rows: tables.iter().map(|t| vec![Value::Text(t.path.table.clone())]).collect(),
            ..Default::default()
        })),
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "MERGE" => write(&w, &first.up, &tables, params, cancel),
        "SET" | "USE" | "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "CREATE" | "ALTER" | "DROP" | "TRUNCATE"
        | "GRANT" | "REVOKE" | "EXEC" | "EXECUTE" | "CALL" | "DECLARE" | "PRINT" | "RENAME" => Ok(Outcome::Ok),
        _ => Err(err(
            ErrorKind::Unsupported,
            format!("The demo database does not understand '{}' statements.", first.text),
        )),
    }
}
