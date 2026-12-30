//! SQL text tools for the dialects DBCraft speaks (MySQL/MariaDB, T-SQL and SQLite).
//!
//! Everything here works on plain text and never panics on odd input: SQL comes from users,
//! files and agents. Byte ranges always lie on `char` boundaries of the source.

use std::ops::Range;

pub mod agent;
mod classify;
pub mod compare;
pub mod csv;
pub mod datasync;
pub mod ddl;
pub mod dump;
pub mod export;
pub mod generate;
mod keywords;
pub mod script;
pub mod sqlite;

pub use classify::{explain_runs, is_read_only, writing_statements};

pub use keywords::{is_keyword, keywords};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// MySQL and MariaDB.
    MySql,
    /// Microsoft SQL Server (T-SQL).
    MsSql,
    Sqlite,
}

impl From<dbcraft_core::DbKind> for Dialect {
    fn from(kind: dbcraft_core::DbKind) -> Self {
        use dbcraft_core::DbKind;
        match kind {
            DbKind::MySql | DbKind::MariaDb => Self::MySql,
            DbKind::MsSql => Self::MsSql,
            DbKind::Sqlite => Self::Sqlite,
        }
    }
}

impl Dialect {
    pub fn name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MsSql => "T-SQL",
            Self::Sqlite => "SQLite",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Whitespace,
    Comment,
    Keyword,
    /// Unquoted name that is not a keyword.
    Ident,
    /// `` `name` `` (MySQL), `[name]` or `"name"` (T-SQL), any of the three (SQLite).
    QuotedIdent,
    String,
    Number,
    /// `@var`, `@@version`; SQLite parameters `?1`, `:a`, `@a`, `$a`.
    Variable,
    Operator,
    /// `(`, `)`, `,`, `;`, `.`
    Punct,
    /// A string or comment that is not closed before the end of the text.
    Unterminated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub range: Range<usize>,
}

/// Split `src` into tokens that cover the whole text without gaps.
pub fn tokenize(src: &str, d: Dialect) -> Vec<Token> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let n = chars.len();
    let pos = |i: usize| chars.get(i).map_or(src.len(), |c| c.0);
    let at = |i: usize| chars.get(i).map(|c| c.1);
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let Some(c) = at(i) else { break };
        let start = i;
        let kind = if c.is_whitespace() {
            while at(i).is_some_and(char::is_whitespace) {
                i += 1;
            }
            TokenKind::Whitespace
        } else if is_line_comment(d, c, at(i + 1), at(i + 2)) {
            while at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
            TokenKind::Comment
        } else if c == '/' && at(i + 1) == Some('*') {
            // T-SQL block comments nest, MySQL ones do not.
            i += 2;
            let mut depth = 1usize;
            let mut closed = false;
            while i < n {
                if d == Dialect::MsSql && at(i) == Some('/') && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if at(i) == Some('*') && at(i + 1) == Some('/') {
                    i += 2;
                    depth -= 1;
                    if depth == 0 {
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if closed {
                TokenKind::Comment
            } else {
                TokenKind::Unterminated
            }
        } else if c == '\'' || (c == '"' && d == Dialect::MySql) || is_prefixed_string(d, c, at(i + 1)) {
            if c != '\'' && c != '"' {
                i += 1; // N or X prefix
            }
            let quote = at(i).unwrap_or('\'');
            if scan_quoted(&mut i, &at, quote, d == Dialect::MySql) {
                TokenKind::String
            } else {
                TokenKind::Unterminated
            }
        } else if (c == '`' && d != Dialect::MsSql) || (c == '"' && d != Dialect::MySql) {
            if scan_quoted(&mut i, &at, c, false) {
                TokenKind::QuotedIdent
            } else {
                TokenKind::Unterminated
            }
        } else if c == '[' && d != Dialect::MySql {
            i += 1;
            let mut closed = false;
            while let Some(c) = at(i) {
                i += 1;
                if c == ']' {
                    // `]]` stands for `]` in T-SQL only.
                    if d == Dialect::MsSql && at(i) == Some(']') {
                        i += 1;
                    } else {
                        closed = true;
                        break;
                    }
                }
            }
            if closed {
                TokenKind::QuotedIdent
            } else {
                TokenKind::Unterminated
            }
        } else if c.is_ascii_digit() || (c == '.' && at(i + 1).is_some_and(|c| c.is_ascii_digit())) {
            if c == '0' && matches!(at(i + 1), Some('x' | 'X')) {
                i += 2;
                while at(i).is_some_and(|c| c.is_ascii_hexdigit()) {
                    i += 1;
                }
            } else {
                while at(i).is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    i += 1;
                }
                if matches!(at(i), Some('e' | 'E'))
                    && (at(i + 1).is_some_and(|c| c.is_ascii_digit())
                        || (matches!(at(i + 1), Some('+' | '-')) && at(i + 2).is_some_and(|c| c.is_ascii_digit())))
                {
                    i += 2;
                    while at(i).is_some_and(|c| c.is_ascii_digit()) {
                        i += 1;
                    }
                }
            }
            TokenKind::Number
        } else if d == Dialect::Sqlite && (c == '?' || (matches!(c, ':' | '$') && at(i + 1).is_some_and(is_word_char)))
        {
            i += 1;
            while at(i).is_some_and(is_word_char) {
                i += 1;
            }
            TokenKind::Variable
        } else if c == '@' {
            i += 1;
            if at(i) == Some('@') {
                i += 1;
            }
            while at(i).is_some_and(is_word_char) {
                i += 1;
            }
            TokenKind::Variable
        } else if is_word_start(c) || (c == '#' && d == Dialect::MsSql) {
            i += 1;
            while at(i).is_some_and(is_word_char) {
                i += 1;
            }
            let word = src.get(pos(start)..pos(i)).unwrap_or("");
            if is_keyword(word, d) {
                TokenKind::Keyword
            } else {
                TokenKind::Ident
            }
        } else if matches!(c, '(' | ')' | ',' | ';' | '.') {
            i += 1;
            TokenKind::Punct
        } else {
            i += 1;
            TokenKind::Operator
        };
        // Every branch advances; guard anyway so odd input can never loop forever.
        if i == start {
            i += 1;
        }
        out.push(Token {
            kind,
            range: pos(start)..pos(i),
        });
    }
    out
}

/// `--` (or `#` in MySQL) up to the end of the line. MySQL takes `--` as a comment only before
/// a space or control character: `1--1` is `1 - (-1)`, and what follows it is run.
fn is_line_comment(d: Dialect, c: char, next: Option<char>, after: Option<char>) -> bool {
    match d {
        Dialect::MySql => {
            c == '#'
                || (c == '-'
                    && next == Some('-')
                    && after.is_none_or(|c| c.is_ascii_whitespace() || c.is_ascii_control()))
        }
        Dialect::MsSql | Dialect::Sqlite => c == '-' && next == Some('-'),
    }
}

/// `N'text'` (T-SQL), `X'0A'` (SQLite blob).
fn is_prefixed_string(d: Dialect, c: char, next: Option<char>) -> bool {
    next == Some('\'')
        && match d {
            Dialect::MsSql => matches!(c, 'N' | 'n'),
            Dialect::Sqlite => matches!(c, 'X' | 'x'),
            Dialect::MySql => false,
        }
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Scan a quoted run starting at the opening quote. A doubled quote escapes itself;
/// with `backslash`, `\x` escapes too (MySQL strings). Returns whether it was closed.
fn scan_quoted(i: &mut usize, at: &impl Fn(usize) -> Option<char>, quote: char, backslash: bool) -> bool {
    *i += 1;
    while let Some(c) = at(*i) {
        *i += 1;
        if backslash && c == '\\' {
            if at(*i).is_some() {
                *i += 1;
            }
        } else if c == quote {
            if at(*i) == Some(quote) {
                *i += 1;
            } else {
                return true;
            }
        }
    }
    false
}

/// One statement of a script: its text range without the delimiter and outer whitespace,
/// and the range including everything up to the next statement (for "statement at cursor").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub range: Range<usize>,
    pub span: Range<usize>,
}

/// Split a script into statements (see [`script`]). Delimiters inside strings, quoted names
/// and comments are ignored. T-SQL: `;` and a line with only `GO`. MySQL: `;` and
/// `DELIMITER x` lines.
pub fn split_statements(src: &str, d: Dialect) -> Vec<Statement> {
    script::split_script(src, d, &script::SplitState::default(), true)
        .items
        .into_iter()
        .filter_map(|i| match i {
            script::ScriptItem::Statement(s) => Some(s),
            script::ScriptItem::BatchEnd { .. } => None,
        })
        .collect()
}

/// The statement the cursor (byte offset) is in, or the closest one before it.
pub fn statement_at(src: &str, d: Dialect, cursor: usize) -> Option<Statement> {
    let all = split_statements(src, d);
    all.iter()
        .find(|s| s.span.start <= cursor && cursor <= s.span.end)
        .or_else(|| all.iter().rev().find(|s| s.range.end <= cursor))
        .or(all.first())
        .cloned()
}

/// Quote a name for the dialect: `` `a``b` ``, `[a]]b]` or `"a""b"`.
pub fn quote_ident(name: &str, d: Dialect) -> String {
    match d {
        Dialect::MySql => format!("`{}`", name.replace('`', "``")),
        Dialect::MsSql => format!("[{}]", name.replace(']', "]]")),
        Dialect::Sqlite => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

#[cfg(test)]
mod tests;
