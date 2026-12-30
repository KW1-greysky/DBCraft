//! Compare the table structures of two databases of one type, and write the statements that
//! bring the target up to the source. Pure functions: nothing here reads or changes a database.
//!
//! What is not compared: the order of columns, table engine and default character set, views,
//! routines and triggers. A renamed column shows as one added and one removed column.

use std::collections::BTreeMap;

use dbcraft_core::{ColumnInfo, DesignColumn, ForeignKeyInfo, IndexInfo, ObjectPath, TableDesign, TableInfo};

use crate::Dialect;
use crate::ddl::{self, Problem};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Column,
    PrimaryKey,
    Index,
    ForeignKey,
    Check,
    Comment,
}

/// What can go wrong when a difference is taken over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Values are removed or cut.
    DataLoss,
    /// The server refuses it if the rows in the target do not fit.
    MayFail,
}

/// A column, key, index or check with its definition on both sides (`None`: not there).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub part: Part,
    pub name: String,
    pub source: Option<String>,
    pub target: Option<String>,
    pub differs: bool,
    pub risk: Option<Risk>,
    /// Take it over.
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Only in the source: would be created.
    New,
    Changed,
    /// Only in the target: would be dropped.
    Extra,
    Same,
}

#[derive(Clone, Debug)]
pub struct TableDiff {
    /// Empty on MySQL.
    pub schema: String,
    pub name: String,
    pub source: Option<TableInfo>,
    pub target: Option<TableInfo>,
    pub elements: Vec<Element>,
}

impl TableDiff {
    pub fn status(&self) -> Status {
        match (&self.source, &self.target) {
            (Some(_), None) => Status::New,
            (None, _) => Status::Extra,
            _ if self.elements.iter().any(|e| e.differs) => Status::Changed,
            _ => Status::Same,
        }
    }

    pub fn title(&self) -> String {
        if self.schema.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    pub fn differences(&self) -> usize {
        self.elements.iter().filter(|e| e.differs).count()
    }

    pub fn selected(&self) -> usize {
        self.elements.iter().filter(|e| e.differs && e.on).count()
    }

    /// A table that exists on one side only is created or dropped as a whole.
    pub fn whole(&self) -> bool {
        matches!(self.status(), Status::New | Status::Extra)
    }

    pub fn set_all(&mut self, on: bool) {
        for e in &mut self.elements {
            e.on = on && e.differs;
        }
    }

    /// Selected changes that remove or cut data.
    pub fn data_losses(&self) -> usize {
        let n = self
            .elements
            .iter()
            .filter(|e| e.differs && e.on && e.risk == Some(Risk::DataLoss))
            .count();
        // Dropping a table is one loss, however many columns it has.
        if self.status() == Status::Extra { n.min(1) } else { n }
    }

    /// Ticks or unticks the whole table. In a table that differs, only what removes or cuts
    /// nothing is ticked: those changes are ticked one by one.
    pub fn toggle(&mut self) {
        if self.whole() {
            let on = self.selected() == 0;
            return self.set_all(on);
        }
        let safe = |e: &Element| e.differs && e.source.is_some() && e.risk != Some(Risk::DataLoss);
        let on = self.selected() == 0 || self.elements.iter().any(|e| safe(e) && !e.on);
        for e in &mut self.elements {
            e.on = on && safe(e);
        }
    }

    /// Why the selected changes cannot be made; empty = they can.
    pub fn problems(&self, d: Dialect) -> Vec<Problem> {
        if self.selected() == 0 {
            return Vec::new();
        }
        let expression = |indexes: &[IndexInfo]| -> Vec<Problem> {
            indexes
                .iter()
                .filter(|i| i.columns.iter().any(String::is_empty))
                .map(|i| Problem::ExpressionIndex(i.name.clone()))
                .collect()
        };
        match (&self.source, &self.target) {
            (Some(source), None) => expression(&source.indexes),
            (Some(source), Some(target)) => {
                let (old, design) = merged(self, source, target, d);
                let mut out = ddl::problems(&design, d);
                // SQL Server numbers identity columns without a key.
                if d == Dialect::MsSql {
                    out.retain(|p| !matches!(p, Problem::AutoNeedsKey(_)));
                }
                out.extend(ddl::alter_problems(&old, &design, d));
                out.extend(expression(&design.indexes));
                if !self.key_as_ticked(source, target, &design) {
                    out.push(Problem::KeyChange);
                }
                out
            }
            _ => Vec::new(),
        }
    }

    /// The primary key stays the target's, or becomes exactly the source's when ticked.
    fn key_as_ticked(&self, source: &TableInfo, target: &TableInfo, design: &TableDesign) -> bool {
        let lower = |v: Vec<String>| -> Vec<String> { v.iter().map(|c| c.to_lowercase()).collect() };
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v
        };
        let result = lower(
            design
                .columns
                .iter()
                .filter(|c| c.column.pk)
                .map(|c| c.column.name.clone())
                .collect(),
        );
        let old = lower(ddl::primary_key(target));
        if picked(self, Part::PrimaryKey).next().is_none() {
            return sorted(result) == sorted(old);
        }
        let new = lower(ddl::primary_key(source));
        // Only a change of the order cannot be written.
        result == new && sorted(new) != sorted(old)
    }
}

/// `int(11)` (MariaDB, older MySQL) and `int` are the same type.
pub(crate) fn normal_type(ty: &str) -> String {
    let ty = ty.trim();
    // The values of an ENUM or SET keep their case.
    if let Some((base, rest)) = ty.split_once('(')
        && (base.eq_ignore_ascii_case("enum") || base.eq_ignore_ascii_case("set"))
    {
        return format!("{}({rest}", base.to_ascii_lowercase());
    }
    let t = ty.to_ascii_lowercase();
    for int in ["tinyint", "smallint", "mediumint", "int", "bigint"] {
        if let Some(rest) = t.strip_prefix(int).and_then(|r| r.strip_prefix('('))
            && let Some((width, tail)) = rest.split_once(')')
            && !(int == "tinyint" && width == "1")
        {
            return format!("{int}{tail}");
        }
    }
    t
}

fn normal_column(c: &ColumnInfo) -> ColumnInfo {
    ColumnInfo {
        ty: normal_type(&c.ty),
        // MariaDB writes `NULL` where MySQL says nothing.
        default: match c.default.trim() {
            d if c.nullable && d.eq_ignore_ascii_case("NULL") => String::new(),
            d => d.to_string(),
        },
        // SQL Server names default constraints by itself, differently in every database.
        default_name: String::new(),
        pk: false,
        ..c.clone()
    }
}

fn column_text(c: &ColumnInfo) -> String {
    let mut s = c.ty.trim().to_string();
    if !c.collation.is_empty() {
        s.push_str(&format!(" COLLATE {}", c.collation));
    }
    if !c.generated.trim().is_empty() {
        let kept = if c.stored { "STORED" } else { "VIRTUAL" };
        s.push_str(&format!(" AS ({}) {kept}", c.generated.trim()));
    }
    s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
    if !c.default.trim().is_empty() {
        s.push_str(&format!(" DEFAULT {}", c.default.trim()));
    }
    if !c.on_update.is_empty() {
        s.push_str(&format!(" ON UPDATE {}", c.on_update));
    }
    if c.auto {
        s.push_str(" AUTO");
    }
    if !c.comment.is_empty() {
        s.push_str(&format!(" -- {}", c.comment));
    }
    s
}

/// `(base, numbers in brackets, rest)` of a type such as `decimal(10,2) unsigned`.
fn type_parts(ty: &str) -> (String, Vec<u64>, String) {
    let t = normal_type(ty);
    match t.split_once('(') {
        Some((base, rest)) => match rest.split_once(')') {
            Some((inside, tail)) => (
                base.trim().to_string(),
                inside.split(',').filter_map(|n| n.trim().parse().ok()).collect(),
                tail.trim().to_string(),
            ),
            None => (t, Vec::new(), String::new()),
        },
        None => match t.split_once(' ') {
            Some((base, tail)) => (base.to_string(), Vec::new(), tail.to_string()),
            None => (t, Vec::new(), String::new()),
        },
    }
}

/// The quoted values of `enum('a','b')` / `set(…)`.
fn listed(ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = ty.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut value = String::new();
        while let Some(c) = chars.next() {
            if c == '\'' && chars.next_if_eq(&'\'').is_none() {
                break;
            }
            value.push(c);
        }
        out.push(value);
    }
    out
}

/// Every value of `from` fits into `to`. Only the obvious cases; all others count as a risk.
fn widens(from: &str, to: &str) -> bool {
    let (a, an, at) = type_parts(from);
    let (b, bn, bt) = type_parts(to);
    if at != bt {
        return false;
    }
    const INTS: [&str; 5] = ["tinyint", "smallint", "mediumint", "int", "bigint"];
    if let (Some(x), Some(y)) = (INTS.iter().position(|i| *i == a), INTS.iter().position(|i| *i == b)) {
        return y >= x;
    }
    if a != b {
        return false;
    }
    if a == "enum" || a == "set" {
        let kept = listed(to);
        return listed(from).iter().all(|v| kept.contains(v));
    }
    match (an.as_slice(), bn.as_slice()) {
        ([], []) => true,
        ([x], [y]) => y >= x,
        ([p, s], [q, r]) => r >= s && q.saturating_sub(*r) >= p.saturating_sub(*s),
        _ => false,
    }
}

fn column_risk(source: Option<&ColumnInfo>, target: Option<&ColumnInfo>) -> Option<Risk> {
    match (source, target) {
        (None, Some(t)) => t.generated.trim().is_empty().then_some(Risk::DataLoss),
        (Some(s), None) => (!s.nullable && s.default.trim().is_empty() && !s.auto && s.generated.trim().is_empty())
            .then_some(Risk::MayFail),
        (Some(s), Some(t)) => {
            // Turning a column into a computed one, or back, replaces its values.
            if s.generated.trim().is_empty() != t.generated.trim().is_empty() {
                return Some(Risk::DataLoss);
            }
            if normal_type(&s.ty) != normal_type(&t.ty) && !widens(&t.ty, &s.ty) || s.collation != t.collation {
                Some(Risk::DataLoss)
            } else if t.nullable && !s.nullable {
                Some(Risk::MayFail)
            } else {
                None
            }
        }
        (None, None) => None,
    }
}

fn element(part: Part, name: &str, source: Option<String>, target: Option<String>, risk: Option<Risk>) -> Element {
    let differs = source != target;
    Element {
        part,
        name: name.to_string(),
        differs,
        risk: risk.filter(|_| differs),
        // Additions and changes are preselected; what removes or cuts is not.
        on: differs && source.is_some() && risk != Some(Risk::DataLoss),
        source,
        target,
    }
}

fn index_text(i: &IndexInfo) -> String {
    let mut s = String::new();
    if i.unique {
        s.push_str("UNIQUE ");
    }
    if !i.kind.is_empty() {
        s.push_str(&format!("{} ", i.kind.to_ascii_uppercase()));
    }
    let columns: Vec<String> = i
        .columns
        .iter()
        .map(|c| format!("{c}{}", i.options.iter().find(|o| o.0 == *c).map_or("", |o| &o.1)))
        .collect();
    s.push_str(&format!("({}){}", columns.join(", "), i.tail));
    s
}

fn action(a: &str, d: Dialect) -> String {
    let a = a.trim().to_ascii_uppercase();
    // The same behaviour under two names.
    match a.as_str() {
        "" => "NO ACTION".into(),
        "RESTRICT" if d == Dialect::MsSql => "NO ACTION".into(),
        _ => a,
    }
}

fn fk_text(f: &ForeignKeyInfo, d: Dialect) -> String {
    let schema = if f.ref_schema.is_empty() {
        String::new()
    } else {
        format!("{}.", f.ref_schema)
    };
    let mut s = format!(
        "({}) REFERENCES {schema}{} ({})",
        f.columns.join(", "),
        f.ref_table,
        f.ref_columns.join(", ")
    );
    for (on, a) in [("ON DELETE", &f.on_delete), ("ON UPDATE", &f.on_update)] {
        let a = action(a, d);
        if a != "NO ACTION" && a != "RESTRICT" {
            s.push_str(&format!(" {on} {a}"));
        }
    }
    s
}

/// Match named definitions: by name first; what is left over and has the same definition on
/// both sides counts as the same (servers name many keys by themselves).
fn named(part: Part, source: &[(String, String)], target: &[(String, String)], risk: Option<Risk>) -> Vec<Element> {
    let mut out = Vec::new();
    let mut rest: Vec<&(String, String)> = target
        .iter()
        .filter(|(n, _)| !source.iter().any(|(s, _)| s == n))
        .collect();
    for (name, def) in source {
        match target.iter().find(|(n, _)| n == name) {
            Some((_, t)) => out.push(element(part, name, Some(def.clone()), Some(t.clone()), risk)),
            None => match rest.iter().position(|(_, t)| t == def) {
                Some(i) => {
                    rest.remove(i);
                    out.push(element(part, name, Some(def.clone()), Some(def.clone()), None));
                }
                None => out.push(element(part, name, Some(def.clone()), None, risk)),
            },
        }
    }
    for (name, def) in rest {
        out.push(element(part, name, None, Some(def.clone()), None));
    }
    out
}

fn elements(source: Option<&TableInfo>, target: Option<&TableInfo>, d: Dialect) -> Vec<Element> {
    let columns = |t: Option<&TableInfo>| t.map(|t| t.columns.clone()).unwrap_or_default();
    let (sc, tc) = (columns(source), columns(target));
    // By name, else by name ignoring case (the servers treat `ID` and `id` as one column).
    let partner = |c: &ColumnInfo| {
        tc.iter().find(|t| t.name == c.name).or_else(|| {
            tc.iter()
                .find(|t| t.name.eq_ignore_ascii_case(&c.name) && !sc.iter().any(|s| s.name == t.name))
        })
    };
    let mut pairs: Vec<(Option<&ColumnInfo>, Option<&ColumnInfo>)> = sc.iter().map(|c| (Some(c), partner(c))).collect();
    let unmatched: Vec<_> = tc
        .iter()
        .filter(|t| !pairs.iter().any(|p| p.1.is_some_and(|m| m.name == t.name)))
        .map(|t| (None, Some(t)))
        .collect();
    pairs.extend(unmatched);
    let mut out: Vec<Element> = pairs
        .into_iter()
        .filter_map(|(s, t)| {
            let name = s.or(t)?.name.as_str();
            let renamed = matches!((s, t), (Some(a), Some(b)) if a.name != b.name);
            let same = matches!((s, t), (Some(a), Some(b)) if normal_column(a) == normal_column(b));
            // A change of case only shows the names.
            let text = |c: &ColumnInfo| match renamed {
                true => format!("`{}` {}", c.name, column_text(c)),
                false => column_text(c),
            };
            let text_t = t.map(text);
            // Equal definitions show the same text, whatever the servers wrote.
            let text_s = if same { text_t.clone() } else { s.map(text) };
            Some(element(Part::Column, name, text_s, text_t, column_risk(s, t)))
        })
        .collect();

    let pk = |t: Option<&TableInfo>| {
        let cols = t.map(ddl::primary_key).unwrap_or_default();
        (!cols.is_empty()).then(|| format!("({})", cols.join(", ")))
    };
    let (sp, tp) = (pk(source), pk(target));
    if sp.is_some() || tp.is_some() {
        out.push(element(Part::PrimaryKey, "PRIMARY KEY", sp, tp, Some(Risk::MayFail)));
    }

    let indexes = |t: Option<&TableInfo>, unique: bool| -> Vec<(String, String)> {
        t.map(|t| {
            t.indexes
                .iter()
                .filter(|i| !i.primary && i.unique == unique)
                .map(|i| (i.name.clone(), index_text(i)))
                .collect()
        })
        .unwrap_or_default()
    };
    // Plain and unique ones together, so that a change of uniqueness stays one entry.
    let all = |t| {
        let mut v = indexes(t, false);
        v.extend(indexes(t, true));
        v
    };
    let mut ix = named(Part::Index, &all(source), &all(target), None);
    for e in &mut ix {
        if e.differs && e.source.as_deref().is_some_and(|s| s.starts_with("UNIQUE")) {
            e.risk = Some(Risk::MayFail);
        }
    }
    out.extend(ix);

    let fks = |t: Option<&TableInfo>| -> Vec<(String, String)> {
        t.map(|t| t.foreign_keys.iter().map(|f| (f.name.clone(), fk_text(f, d))).collect())
            .unwrap_or_default()
    };
    out.extend(named(Part::ForeignKey, &fks(source), &fks(target), Some(Risk::MayFail)));

    let checks = |t: Option<&TableInfo>| -> Vec<(String, String)> {
        t.map(|t| {
            t.checks
                .iter()
                .map(|c| (c.name.clone(), c.expr.trim().to_string()))
                .collect()
        })
        .unwrap_or_default()
    };
    out.extend(named(
        Part::Check,
        &checks(source),
        &checks(target),
        Some(Risk::MayFail),
    ));

    if let (Some(s), Some(t)) = (source, target)
        && s.comment != t.comment
    {
        out.push(element(
            Part::Comment,
            "COMMENT",
            Some(s.comment.clone()),
            Some(t.comment.clone()),
            None,
        ));
    }
    out
}

/// Tables of both sides, matched by schema and name, in that order.
pub fn compare(source: &[TableInfo], target: &[TableInfo], d: Dialect) -> Vec<TableDiff> {
    type Pair<'a> = (Option<&'a TableInfo>, Option<&'a TableInfo>);
    let mut map: BTreeMap<(&str, &str), Pair> = BTreeMap::new();
    for t in source {
        map.entry((&t.path.schema, &t.path.table)).or_default().0 = Some(t);
    }
    for t in target {
        map.entry((&t.path.schema, &t.path.table)).or_default().1 = Some(t);
    }
    map.into_iter()
        .map(|((schema, name), (s, t))| {
            let mut elements = elements(s, t, d);
            // A table only the target has is never preselected.
            if s.is_none() {
                for e in &mut elements {
                    e.on = false;
                    e.risk = Some(Risk::DataLoss);
                }
            }
            if t.is_none() {
                for e in &mut elements {
                    e.on = true;
                    e.risk = None;
                }
            }
            TableDiff {
                schema: schema.to_string(),
                name: name.to_string(),
                source: s.cloned(),
                target: t.cloned(),
                elements,
            }
        })
        .collect()
}

fn picked(t: &TableDiff, part: Part) -> impl Iterator<Item = &Element> {
    t.elements.iter().filter(move |e| e.part == part && e.differs && e.on)
}

/// Foreign keys of the target that must go (removed or changed, and those of dropped tables).
fn fk_drops(t: &TableDiff) -> Vec<String> {
    let Some(target) = &t.target else {
        return Vec::new();
    };
    let dropped = t.source.is_none() && t.selected() > 0;
    target
        .foreign_keys
        .iter()
        .filter(|f| dropped || picked(t, Part::ForeignKey).any(|e| e.name == f.name && e.target.is_some()))
        .map(|f| f.name.clone())
        .collect()
}

/// The target table as it should become, and as it is once the foreign keys to drop are gone.
/// Foreign keys are handled on their own, so both list the same ones.
fn merged(t: &TableDiff, source: &TableInfo, target: &TableInfo, d: Dialect) -> (TableInfo, TableDesign) {
    let gone = fk_drops(t);
    let mut old = target.clone();
    old.foreign_keys.retain(|f| !gone.contains(&f.name));
    let mut new = TableDesign::from_table(&old);

    let mut previous: Option<&str> = None;
    for c in &source.columns {
        let change = picked(t, Part::Column).find(|e| e.name == c.name);
        let at = new.columns.iter().position(|n| n.column.name == c.name).or_else(|| {
            new.columns.iter().position(|n| {
                n.column.name.eq_ignore_ascii_case(&c.name) && !source.columns.iter().any(|s| s.name == n.column.name)
            })
        });
        match at.and_then(|i| new.columns.get_mut(i)) {
            Some(n) => {
                if change.is_some() {
                    let (pk, default_name) = (n.column.pk, n.column.default_name.clone());
                    n.column = ColumnInfo {
                        pk,
                        default_name,
                        ..c.clone()
                    };
                }
            }
            None if change.is_some() => {
                let column = DesignColumn {
                    was: None,
                    column: ColumnInfo { pk: false, ..c.clone() },
                };
                // SQL Server can only add at the end.
                let at = match previous {
                    _ if d == Dialect::MsSql => new.columns.len(),
                    Some(p) => new
                        .columns
                        .iter()
                        .position(|n| n.column.name == p)
                        .map_or(new.columns.len(), |i| i + 1),
                    None => 0,
                };
                new.columns.insert(at, column);
            }
            None => {}
        }
        previous = Some(&c.name);
    }
    for e in picked(t, Part::Column).filter(|e| e.source.is_none()) {
        new.columns.retain(|c| c.column.name != e.name);
    }

    if picked(t, Part::PrimaryKey).next().is_some() {
        for c in &mut new.columns {
            c.column.pk = source
                .columns
                .iter()
                .any(|s| s.pk && s.name.eq_ignore_ascii_case(&c.column.name));
        }
    }
    for e in picked(t, Part::Index) {
        new.indexes.retain(|i| i.primary || i.name != e.name);
        if let Some(i) = source.indexes.iter().find(|i| !i.primary && i.name == e.name) {
            new.indexes.push(i.clone());
        }
    }
    for e in picked(t, Part::Check) {
        new.checks.retain(|c| c.name != e.name);
        if let Some(c) = source.checks.iter().find(|c| c.name == e.name) {
            new.checks.push(c.clone());
        }
    }
    if picked(t, Part::Comment).next().is_some() {
        new.comment = source.comment.clone();
    }
    (old, new)
}

/// The statements for the selected differences of all tables, in an order in which keys do not
/// get in the way: drop foreign keys, create tables, change tables, add foreign keys, drop
/// tables. `db` is the database of the target.
pub fn script(tables: &[TableDiff], db: &str, d: Dialect) -> Vec<String> {
    let q = |s: &str| crate::quote_ident(s, d);
    let path = |t: &TableDiff| ObjectPath::new(db, &t.schema, &t.name);
    let qualified = |t: &TableDiff| {
        if d == Dialect::MsSql && !t.schema.is_empty() {
            format!("{}.{}", q(&t.schema), q(&t.name))
        } else {
            q(&t.name)
        }
    };
    let mut out = Vec::new();
    let chosen = || tables.iter().filter(|t| t.selected() > 0);

    for t in chosen() {
        for name in fk_drops(t) {
            let kind = if d == Dialect::MySql {
                "FOREIGN KEY"
            } else {
                "CONSTRAINT"
            };
            out.push(format!("ALTER TABLE {} DROP {kind} {}", qualified(t), q(&name)));
        }
    }
    let mut schemas: Vec<&str> = Vec::new();
    for t in chosen().filter(|t| t.status() == Status::New) {
        let known = tables.iter().any(|o| o.target.is_some() && o.schema == t.schema);
        if d == Dialect::MsSql && !t.schema.is_empty() && !known && !schemas.contains(&t.schema.as_str()) {
            schemas.push(&t.schema);
            let create = ddl::string_literal(&format!("CREATE SCHEMA {}", q(&t.schema)), d);
            out.push(format!(
                "IF SCHEMA_ID({}) IS NULL EXEC({create})",
                ddl::string_literal(&t.schema, d)
            ));
        }
        if let Some(source) = &t.source {
            let mut table = source.clone();
            table.path = path(t);
            table.foreign_keys.clear();
            out.extend(ddl::create_statements(&table, d));
        }
    }
    for t in chosen() {
        if let (Some(source), Some(target)) = (&t.source, &t.target) {
            let (mut old, new) = merged(t, source, target, d);
            old.path = path(t);
            let mut new = new;
            new.path = path(t);
            out.extend(ddl::alter(&old, &new, d));
        }
    }
    for t in chosen() {
        let Some(source) = &t.source else { continue };
        let mut table = source.clone();
        table.path = path(t);
        for fk in &source.foreign_keys {
            let wanted = t.target.is_none() || picked(t, Part::ForeignKey).any(|e| e.name == fk.name);
            if wanted {
                out.push(ddl::add_foreign_key(&table, fk, d));
            }
        }
    }
    for t in chosen().filter(|t| t.status() == Status::Extra) {
        out.push(ddl::drop_table(&path(t), d));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcraft_core::CheckInfo;

    fn col(name: &str, ty: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable: true,
            ..ColumnInfo::default()
        }
    }

    fn table(name: &str, columns: Vec<ColumnInfo>) -> TableInfo {
        TableInfo {
            path: ObjectPath::new("a", "", name),
            rows_estimate: 0,
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            comment: String::new(),
            rebuild_blocked: String::new(),
        }
    }

    fn fk(name: &str, column: &str, table: &str) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: name.into(),
            columns: vec![column.into()],
            ref_table: table.into(),
            ref_columns: vec!["id".into()],
            on_delete: "RESTRICT".into(),
            ..ForeignKeyInfo::default()
        }
    }

    fn element_of<'a>(t: &'a TableDiff, name: &str) -> Option<&'a Element> {
        t.elements.iter().find(|e| e.name == name)
    }

    #[test]
    fn equal_tables_give_nothing() {
        let a = table("t", vec![col("id", "int(11)")]);
        let b = table("t", vec![col("id", "int")]);
        let diff = compare(&[a], &[b], Dialect::MySql);
        assert!(diff.iter().all(|t| t.status() == Status::Same));
        assert!(script(&diff, "b", Dialect::MySql).is_empty());
    }

    #[test]
    fn removals_and_narrower_types_are_not_preselected() {
        let a = table(
            "t",
            vec![col("id", "int"), col("note", "varchar(10)"), col("wide", "bigint")],
        );
        let b = table(
            "t",
            vec![
                col("id", "int"),
                col("note", "text"),
                col("wide", "int"),
                col("old", "int"),
            ],
        );
        let diff = compare(&[a], &[b], Dialect::MySql);
        let Some(t) = diff.first() else {
            assert!(!diff.is_empty());
            return;
        };
        for (name, on, risk) in [
            ("note", false, Some(Risk::DataLoss)),
            ("old", false, Some(Risk::DataLoss)),
            ("wide", true, None),
        ] {
            let found = element_of(t, name).map(|e| (e.on, e.risk));
            assert_eq!(found, Some((on, risk)), "{name}");
        }
        let sql = script(&diff, "b", Dialect::MySql).join(";\n");
        assert!(
            sql.contains("`wide`") && !sql.contains("`note`") && !sql.contains("DROP"),
            "{sql}"
        );
    }

    #[test]
    fn a_table_only_in_the_target_is_dropped_only_when_ticked() {
        let diff = compare(&[], &[table("tmp", vec![col("a", "int")])], Dialect::MySql);
        assert!(script(&diff, "b", Dialect::MySql).is_empty());
        let mut diff = diff;
        for t in &mut diff {
            t.set_all(true);
        }
        assert_eq!(script(&diff, "b", Dialect::MySql), ["DROP TABLE `tmp`"]);
    }

    #[test]
    fn keys_are_added_after_the_tables_and_dropped_before_them() {
        let mut orders = table("orders", vec![col("id", "int"), col("coupon", "int")]);
        orders.foreign_keys.push(fk("fk_coupon", "coupon", "coupons"));
        let coupons = table("coupons", vec![col("id", "int")]);
        let mut old = table("orders", vec![col("id", "int")]);
        old.foreign_keys.push(fk("fk_gone", "id", "legacy"));
        let mut diff = compare(
            &[orders, coupons],
            &[old, table("legacy", vec![col("id", "int")])],
            Dialect::MySql,
        );
        for t in &mut diff {
            t.set_all(true);
        }
        let sql = script(&diff, "b", Dialect::MySql);
        let at = |needle: &str| sql.iter().position(|s| s.contains(needle));
        let order = [
            at("DROP FOREIGN KEY `fk_gone`"),
            at("CREATE TABLE `coupons`"),
            at("ADD COLUMN `coupon`"),
            at("ADD CONSTRAINT `fk_coupon`"),
            at("DROP TABLE `legacy`"),
        ];
        assert!(order.iter().all(Option::is_some), "{sql:#?}");
        assert!(order.is_sorted(), "{sql:#?}");
    }

    #[test]
    fn keys_with_generated_names_match_by_definition() {
        let index = |name: &str| IndexInfo {
            name: name.into(),
            columns: vec!["a".into()],
            unique: true,
            ..IndexInfo::default()
        };
        let mut a = table("t", vec![col("a", "int")]);
        a.indexes.push(index("UQ__t__1111"));
        let mut b = table("t", vec![col("a", "int")]);
        b.indexes.push(index("UQ__t__2222"));
        let diff = compare(&[a], &[b], Dialect::MsSql);
        assert!(diff.iter().all(|t| t.status() == Status::Same), "{diff:#?}");
    }

    fn only(diff: &[TableDiff], name: &str) -> Option<(bool, Option<Risk>)> {
        diff.first().and_then(|t| element_of(t, name)).map(|e| (e.on, e.risk))
    }

    #[test]
    fn removed_values_and_computed_columns_lose_data() {
        let computed = ColumnInfo {
            generated: "1".into(),
            stored: true,
            ..col("c", "int")
        };
        let diff = compare(
            &[table(
                "t",
                vec![col("e", "enum('a','B')"), col("s", "enum('a','b','c')"), computed],
            )],
            &[table(
                "t",
                vec![
                    col("e", "enum('a','B','x')"),
                    col("s", "enum('a','b')"),
                    col("c", "int"),
                ],
            )],
            Dialect::MySql,
        );
        assert_eq!(only(&diff, "e"), Some((false, Some(Risk::DataLoss))));
        assert_eq!(only(&diff, "s"), Some((true, None)));
        assert_eq!(only(&diff, "c"), Some((false, Some(Risk::DataLoss))));
    }

    #[test]
    fn the_primary_key_only_changes_as_ticked() {
        let key = |name: &str| ColumnInfo {
            pk: true,
            nullable: false,
            ..col(name, "int")
        };
        let source = table("t", vec![key("a"), col("b", "int")]);
        let target = table("t", vec![key("a"), key("b")]);
        let mut diff = compare(
            std::slice::from_ref(&source),
            std::slice::from_ref(&target),
            Dialect::MySql,
        );
        for t in &mut diff {
            assert!(t.problems(Dialect::MySql).is_empty());
            t.set_all(true);
            assert!(t.problems(Dialect::MySql).is_empty());
        }
        // Dropping a key column without ticking the key would change the key on the side.
        let mut diff = compare(&[table("t", vec![key("a")])], &[target], Dialect::MySql);
        for t in &mut diff {
            for e in &mut t.elements {
                e.on = e.name == "b";
            }
            assert_eq!(t.problems(Dialect::MySql), [Problem::KeyChange]);
        }
    }

    #[test]
    fn names_differing_in_case_are_renamed_not_dropped() {
        let diff = compare(
            &[table("t", vec![col("ID", "int")])],
            &[table("t", vec![col("id", "int")])],
            Dialect::MySql,
        );
        let sql = script(&diff, "b", Dialect::MySql).join(";\n");
        assert!(
            sql.contains("CHANGE COLUMN `id` `ID`") && !sql.contains("DROP"),
            "{sql}"
        );
    }

    #[test]
    fn a_column_check_survives_a_change_of_its_column() {
        let check = CheckInfo {
            name: "price".into(),
            expr: "`price` > 0".into(),
            column: true,
        };
        let mut a = table("t", vec![col("price", "bigint")]);
        a.checks.push(check.clone());
        let mut b = table("t", vec![col("price", "int")]);
        b.checks.push(check);
        let sql = script(&compare(&[a], &[b], Dialect::MySql), "b", Dialect::MySql).join(";\n");
        assert!(sql.contains("CHECK (`price` > 0)"), "{sql}");
    }

    #[test]
    fn index_prefixes_are_compared_and_written() {
        let index = |length: &str| IndexInfo {
            name: "i".into(),
            columns: vec!["a".into()],
            options: vec![("a".into(), length.into())],
            ..IndexInfo::default()
        };
        let mut a = table("t", vec![col("a", "text")]);
        a.indexes.push(index("(100)"));
        let mut b = table("t", vec![col("a", "text")]);
        b.indexes.push(index("(10)"));
        let sql = script(&compare(&[a], &[b], Dialect::MySql), "b", Dialect::MySql).join(";\n");
        assert!(sql.contains("(`a`(100))"), "{sql}");
    }

    #[test]
    fn the_table_tick_leaves_removals_alone() {
        let mut diff = compare(
            &[table("t", vec![col("new", "int")])],
            &[table("t", vec![col("old", "int")])],
            Dialect::MySql,
        );
        for t in &mut diff {
            t.toggle();
            assert_eq!(t.selected(), 0);
            t.toggle();
            assert_eq!((t.selected(), t.data_losses()), (1, 0));
        }
    }
}
