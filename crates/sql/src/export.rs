//! Text formats for results: CSV, JSON and SQL INSERT. The same rules serve the clipboard and
//! export files (KONZEPT 9.12): exact numbers (DECIMAL, BIGINT UNSIGNED) are never written
//! through f64, NULL is empty in CSV (empty text in export files `""`) and `null` in JSON, binary values are hex (`0x…`). No IO:
//! [`Encoder`] turns rows into text pieces that the caller writes.

use std::borrow::Cow;

use dbcraft_core::{ObjectPath, Value};

use crate::{Dialect, generate, quote_ident};

/// Binary values read completely (export streams, small values in pages).
fn complete(len: u64, head: &[u8]) -> bool {
    len == head.len() as u64
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02X}"));
    }
    s
}

/// Cell text for CSV and the clipboard: NULL is empty, complete binary values are hex.
pub fn plain(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bytes { len, head } if complete(*len, head) => hex(head),
        other => other.display(),
    }
}

/// A spreadsheet runs text as a formula when it starts like one: such text gets a `'` in front.
/// Numbers and phone numbers (`-12`, `+49 170 1`) stay as they are.
pub fn formula_safe(s: &str) -> Cow<'_, str> {
    let formula = match s.chars().next() {
        Some('=' | '@' | '\t' | '\r') => true,
        Some('+' | '-') => s.chars().any(|c| c.is_alphabetic() || c == '|' || c == '!'),
        _ => false,
    };
    if formula {
        Cow::Owned(format!("'{s}"))
    } else {
        Cow::Borrowed(s)
    }
}

/// One CSV field (RFC 4180): quoted when it holds the delimiter, a quote or a line break.
pub fn csv_field(s: &str, delimiter: char) -> String {
    if s.contains([delimiter, '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// One CSV line without the line break.
pub fn csv_line<'a>(fields: impl IntoIterator<Item = &'a str>, delimiter: char) -> String {
    let mut out = String::new();
    for (i, f) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(delimiter);
        }
        out.push_str(&csv_field(f, delimiter));
    }
    out
}

/// JSON value of a cell. Integers are numbers, DECIMAL stays a string (never through f64),
/// complete binary values are hex strings.
pub fn json_value(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Int(i) => (*i).into(),
        Value::UInt(u) => (*u).into(),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Bool(b) => (*b).into(),
        Value::Bytes { len, head } if complete(*len, head) => hex(head).into(),
        other => other.display().into(),
    }
}

/// One JSON object for a row; keys in column order (duplicate names stay, as the server sent
/// them).
pub fn json_object(columns: &[String], row: &[Value]) -> String {
    let mut out = String::from("{");
    for (i, (c, v)) in columns.iter().zip(row).enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::Value::String(c.clone()).to_string());
        out.push(':');
        out.push_str(&json_value(v).to_string());
    }
    out.push('}');
    out
}

/// `-?digits[.digits]`.
fn is_decimal(s: &str) -> bool {
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let s = s.strip_prefix('-').unwrap_or(s);
    match s.split_once('.') {
        Some((whole, part)) => digits(whole) && digits(part),
        None => digits(s),
    }
}

/// SQL literal that the server reads back as the same value. MySQL: backslashes escaped (the
/// default `sql_mode` treats them as escapes); T-SQL: text as `N'…'` (Unicode). Binary values
/// that were not read completely cannot be written: `None`.
pub fn sql_literal(v: &Value, d: Dialect) -> Option<String> {
    Some(match v {
        Value::Null => "NULL".into(),
        // SQLite keeps infinities; a float without a point would come back as an integer.
        Value::Float(f) if d == Dialect::Sqlite && f.is_infinite() => {
            if *f > 0.0 {
                "9e999".into()
            } else {
                "-9e999".into()
            }
        }
        Value::Float(f) if d == Dialect::Sqlite && f.is_finite() => format!("{f:?}"),
        Value::Float(f) if !f.is_finite() => "NULL".into(),
        // A decimal is the server's text: written bare only when it really is a number.
        Value::Dec(s) if !is_decimal(s) => return sql_literal(&Value::Text(s.clone()), d),
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Dec(_) | Value::Bool(_) => generate::literal(v),
        Value::Bytes { len, head } if complete(*len, head) => match d {
            Dialect::MySql if head.is_empty() => "X''".into(),
            // `0x…` is an integer to SQLite.
            Dialect::Sqlite => format!("X'{}'", hex(head).trim_start_matches("0x")),
            Dialect::MySql | Dialect::MsSql => hex(head),
        },
        Value::Bytes { .. } => return None,
        Value::Text(s) | Value::DateTime(s) => match d {
            Dialect::MySql => {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('\'');
                for c in s.chars() {
                    match c {
                        '\'' => out.push_str("''"),
                        '\\' => out.push_str("\\\\"),
                        '\0' => out.push_str("\\0"),
                        '\u{1a}' => out.push_str("\\Z"),
                        c => out.push(c),
                    }
                }
                out.push('\'');
                out
            }
            Dialect::MsSql => format!("N'{}'", s.replace('\'', "''")),
            // A NUL byte would end the statement.
            Dialect::Sqlite if s.contains('\0') => {
                format!("CAST(X'{}' AS TEXT)", hex(s.as_bytes()).trim_start_matches("0x"))
            }
            Dialect::Sqlite => format!("'{}'", s.replace('\'', "''")),
        },
    })
}

/// `INSERT INTO t (cols) VALUES (…), (…);` for one or more rows. Binary values not loaded
/// completely become NULL with a comment (clipboard copies of preview pages).
pub fn insert_statement(path: &ObjectPath, d: Dialect, columns: &[String], rows: &[&[Value]]) -> String {
    let table = generate::table_name(path, d);
    let cols: Vec<String> = columns.iter().map(|c| quote_ident(c, d)).collect();
    let values: Vec<String> = rows
        .iter()
        .map(|row| {
            let vals: Vec<String> = row
                .iter()
                .map(|v| match (sql_literal(v, d), v) {
                    (Some(l), _) => l,
                    (None, Value::Bytes { len, .. }) => format!("NULL /* {len} B not loaded */"),
                    (None, _) => "NULL".into(),
                })
                .collect();
            format!("({})", vals.join(", "))
        })
        .collect();
    let sep = if rows.len() > 1 { "\n" } else { " " };
    format!(
        "INSERT INTO {table} ({}) VALUES{sep}{};",
        cols.join(", "),
        values.join(&format!(",{sep}"))
    )
}

/// What an export file looks like.
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    Csv {
        delimiter: char,
        header: bool,
        /// See [`formula_safe`].
        guard: bool,
    },
    /// An array of objects, one per line.
    Json,
    /// Multi-row INSERT statements into `table`.
    Insert {
        table: ObjectPath,
        dialect: Dialect,
        rows_per_statement: usize,
        /// T-SQL: wrap in `SET IDENTITY_INSERT … ON/OFF` (the table has an identity column).
        identity_insert: bool,
    },
}

/// Turns a streamed result into text pieces: `begin`, then `row` for every row, then `finish`.
pub struct Encoder {
    format: Format,
    columns: Vec<String>,
    rows: u64,
    /// INSERT: rows waiting for the next statement.
    pending: Vec<Vec<Value>>,
}

impl Encoder {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            columns: Vec::new(),
            rows: 0,
            pending: Vec::new(),
        }
    }

    pub fn begin(&mut self, columns: &[String]) -> String {
        self.columns = columns.to_vec();
        match &self.format {
            Format::Csv {
                delimiter,
                header: true,
                guard,
            } => {
                let names: Vec<Cow<'_, str>> = columns
                    .iter()
                    .map(|c| {
                        if *guard {
                            formula_safe(c)
                        } else {
                            Cow::Borrowed(c.as_str())
                        }
                    })
                    .collect();
                let mut s = csv_line(names.iter().map(AsRef::as_ref), *delimiter);
                s.push_str("\r\n");
                s
            }
            Format::Csv { .. } => String::new(),
            Format::Json => "[".into(),
            Format::Insert {
                table,
                dialect: Dialect::MsSql,
                identity_insert: true,
                ..
            } => format!(
                "SET IDENTITY_INSERT {} ON;\n",
                generate::table_name(table, Dialect::MsSql)
            ),
            Format::Insert { .. } => String::new(),
        }
    }

    pub fn row(&mut self, row: Vec<Value>) -> String {
        self.rows += 1;
        match &self.format {
            Format::Csv { delimiter, guard, .. } => {
                // NULL is an empty field, empty text `""`: the import tells them apart.
                let cells: Vec<String> = row
                    .iter()
                    .map(|v| match v {
                        Value::Text(t) if t.is_empty() => "\"\"".to_string(),
                        Value::Text(t) if *guard => csv_field(&formula_safe(t), *delimiter),
                        v => csv_field(&plain(v), *delimiter),
                    })
                    .collect();
                let mut s = cells.join(&delimiter.to_string());
                s.push_str("\r\n");
                s
            }
            Format::Json => {
                let sep = if self.rows == 1 { "\n" } else { ",\n" };
                format!("{sep}{}", json_object(&self.columns, &row))
            }
            Format::Insert { rows_per_statement, .. } => {
                let per = (*rows_per_statement).clamp(1, 1000);
                self.pending.push(row);
                if self.pending.len() >= per {
                    self.flush_inserts()
                } else {
                    String::new()
                }
            }
        }
    }

    fn flush_inserts(&mut self) -> String {
        let Format::Insert { table, dialect, .. } = &self.format else {
            return String::new();
        };
        if self.pending.is_empty() {
            return String::new();
        }
        let rows: Vec<&[Value]> = self.pending.iter().map(Vec::as_slice).collect();
        let mut s = insert_statement(table, *dialect, &self.columns, &rows);
        s.push('\n');
        self.pending.clear();
        s
    }

    pub fn finish(&mut self) -> String {
        let mut s = self.flush_inserts();
        match &self.format {
            Format::Json if self.rows == 0 => s.push_str("]\n"),
            Format::Json => s.push_str("\n]\n"),
            Format::Insert {
                table,
                dialect: Dialect::MsSql,
                identity_insert: true,
                ..
            } => s.push_str(&format!(
                "SET IDENTITY_INSERT {} OFF;\n",
                generate::table_name(table, Dialect::MsSql)
            )),
            _ => {}
        }
        s
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_a_spreadsheet_would_run_is_defused() {
        for text in ["=1+1", "@SUM(A1)", "+cmd|' /C calc'!A0", "-HYPERLINK(1)"] {
            assert!(formula_safe(text).starts_with('\''), "{text}");
        }
        for text in ["-12.50", "+49 170 123", "a=b", ""] {
            assert_eq!(formula_safe(text), text);
        }
    }

    #[test]
    fn a_decimal_that_is_no_number_is_quoted() {
        let lit = |s: &str| sql_literal(&Value::Dec(s.into()), Dialect::MySql);
        assert_eq!(lit("-12.50").as_deref(), Some("-12.50"));
        assert_eq!(lit("1); DROP TABLE x; -- ").as_deref(), Some("'1); DROP TABLE x; -- '"));
    }

    fn run(format: Format, cols: &[&str], rows: Vec<Vec<Value>>) -> String {
        let cols: Vec<String> = cols.iter().map(|c| c.to_string()).collect();
        let mut e = Encoder::new(format);
        let mut out = e.begin(&cols);
        for r in rows {
            out.push_str(&e.row(r));
        }
        out.push_str(&e.finish());
        out
    }

    #[test]
    fn csv_quotes_only_when_needed_and_keeps_exact_numbers() {
        let out = run(
            Format::Csv {
                delimiter: ';',
                header: true,
                guard: true,
            },
            &["id", "note;x"],
            vec![
                vec![
                    Value::Dec("12345678901234567890.12".into()),
                    Value::Text("a;b \"c\"".into()),
                ],
                vec![
                    Value::Null,
                    Value::Bytes {
                        len: 2,
                        head: vec![0xAB, 0x01],
                    },
                ],
                vec![Value::Text(String::new()), Value::Null],
            ],
        );
        assert_eq!(
            out,
            "id;\"note;x\"\r\n12345678901234567890.12;\"a;b \"\"c\"\"\"\r\n;0xAB01\r\n\"\";\r\n"
        );
    }

    #[test]
    fn json_is_an_array_of_objects_with_exact_decimals() {
        let out = run(
            Format::Json,
            &["n", "d"],
            vec![
                vec![Value::UInt(u64::MAX), Value::Dec("0.10".into())],
                vec![Value::Null, Value::Text("ä\"".into())],
            ],
        );
        assert_eq!(
            out,
            "[\n{\"n\":18446744073709551615,\"d\":\"0.10\"},\n{\"n\":null,\"d\":\"ä\\\"\"}\n]\n"
        );
        assert_eq!(run(Format::Json, &["n"], vec![]), "[]\n");
    }

    #[test]
    fn inserts_are_batched_and_escaped_per_dialect() {
        let my = Format::Insert {
            table: ObjectPath::new("d", "", "t"),
            dialect: Dialect::MySql,
            rows_per_statement: 2,
            identity_insert: false,
        };
        let out = run(
            my,
            &["a"],
            vec![
                vec![Value::Text("x\\'y".into())],
                vec![Value::Int(1)],
                vec![Value::Bytes { len: 0, head: vec![] }],
            ],
        );
        assert_eq!(
            out,
            "INSERT INTO `t` (`a`) VALUES\n('x\\\\''y'),\n(1);\nINSERT INTO `t` (`a`) VALUES (X'');\n"
        );
        let ms = Format::Insert {
            table: ObjectPath::new("d", "dbo", "t"),
            dialect: Dialect::MsSql,
            rows_per_statement: 100,
            identity_insert: true,
        };
        let out = run(ms, &["a"], vec![vec![Value::Text("ö'".into())]]);
        assert_eq!(
            out,
            "SET IDENTITY_INSERT [dbo].[t] ON;\nINSERT INTO [dbo].[t] ([a]) VALUES (N'ö''');\nSET IDENTITY_INSERT [dbo].[t] OFF;\n"
        );
    }

    #[test]
    fn cut_binary_values_are_never_written_as_data() {
        let v = Value::Bytes {
            len: 1000,
            head: vec![1, 2],
        };
        assert_eq!(sql_literal(&v, Dialect::MySql), None);
        assert_eq!(plain(&v), "[BLOB 1000 B]");
    }
}
