//! SQL text tools for the dialects DBCraft speaks (MySQL/MariaDB and T-SQL).
//!
//! Everything here works on plain text and never panics on odd input: SQL comes from users,
//! files and agents. Byte ranges always lie on `char` boundaries of the source.

use std::ops::Range;

mod classify;
pub mod ddl;
pub mod export;
pub mod generate;
mod keywords;

pub use classify::{explain_runs, is_read_only, writing_statements};

pub use keywords::{is_keyword, keywords};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// MySQL and MariaDB.
    MySql,
    /// Microsoft SQL Server (T-SQL).
    MsSql,
}

impl Dialect {
    pub fn name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MsSql => "T-SQL",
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
    /// `` `name` `` (MySQL), `[name]` or `"name"` (T-SQL).
    QuotedIdent,
    String,
    Number,
    /// `@var`, `@@version`.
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
        } else if (c == '-' && at(i + 1) == Some('-')) || (c == '#' && d == Dialect::MySql) {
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
        } else if c == '\'' || (c == '"' && d == Dialect::MySql) || is_national_string(d, c, at(i + 1)) {
            if c != '\'' && c != '"' {
                i += 1; // N prefix
            }
            let quote = at(i).unwrap_or('\'');
            if scan_quoted(&mut i, &at, quote, d == Dialect::MySql) {
                TokenKind::String
            } else {
                TokenKind::Unterminated
            }
        } else if (c == '`' && d == Dialect::MySql) || (c == '"' && d == Dialect::MsSql) {
            if scan_quoted(&mut i, &at, c, false) {
                TokenKind::QuotedIdent
            } else {
                TokenKind::Unterminated
            }
        } else if c == '[' && d == Dialect::MsSql {
            i += 1;
            let mut closed = false;
            while let Some(c) = at(i) {
                i += 1;
                if c == ']' {
                    if at(i) == Some(']') {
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

fn is_national_string(d: Dialect, c: char, next: Option<char>) -> bool {
    d == Dialect::MsSql && matches!(c, 'N' | 'n') && next == Some('\'')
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

/// Split a script into statements. Delimiters inside strings, quoted names and comments are
/// ignored. T-SQL: `;` and a line with only `GO`. MySQL: `;` and `DELIMITER x` lines.
pub fn split_statements(src: &str, d: Dialect) -> Vec<Statement> {
    let tokens = tokenize(src, d);
    let semicolon_splits = match d {
        Dialect::MsSql => tsql_semicolon_splits(src, &tokens),
        Dialect::MySql => vec![true; tokens.len()],
    };
    let mut out = Vec::new();
    let mut delim = String::from(";");
    let mut span_start = 0usize;
    let mut first: Option<usize> = None; // first meaningful token of the current statement
    let mut last_end = 0usize; // end of the last meaningful token
    let mut skip_until = 0usize;
    let push = |out: &mut Vec<Statement>, first: Option<usize>, last_end: usize, span: Range<usize>| {
        if let Some(f) = first
            && last_end > f
        {
            out.push(Statement {
                range: f..last_end,
                span,
            });
        }
    };
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.range.start < skip_until {
            continue;
        }
        let text = src.get(tok.range.clone()).unwrap_or("");
        let line_start = src
            .get(..tok.range.start)
            .map_or(0, |s| s.rfind('\n').map_or(0, |p| p + 1));
        let line_end = src
            .get(tok.range.start..)
            .and_then(|s| s.find('\n'))
            .map_or(src.len(), |p| tok.range.start + p);
        let only_on_line = |src: &str| {
            src.get(line_start..tok.range.start)
                .is_some_and(|s| s.trim().is_empty())
        };
        match tok.kind {
            TokenKind::Whitespace | TokenKind::Comment => continue,
            TokenKind::Keyword | TokenKind::Ident
                if d == Dialect::MySql && text.eq_ignore_ascii_case("DELIMITER") && only_on_line(src) =>
            {
                push(&mut out, first, last_end, span_start..line_start);
                let new = src.get(tok.range.end..line_end).unwrap_or("").trim();
                if !new.is_empty() {
                    delim = new.to_string();
                }
                first = None;
                span_start = line_end;
                skip_until = line_end;
                continue;
            }
            TokenKind::Keyword | TokenKind::Ident if d == Dialect::MsSql && is_go(src, tok) => {
                push(&mut out, first, last_end, span_start..line_start);
                first = None;
                span_start = line_end;
                skip_until = line_end;
                continue;
            }
            TokenKind::String | TokenKind::QuotedIdent | TokenKind::Unterminated | TokenKind::Variable => {}
            _ => {
                if semicolon_splits.get(idx).copied().unwrap_or(true)
                    && src
                        .get(tok.range.start..)
                        .is_some_and(|s| s.starts_with(delim.as_str()))
                {
                    let end = tok.range.start + delim.len();
                    push(&mut out, first, last_end, span_start..end);
                    first = None;
                    span_start = end;
                    skip_until = end;
                    continue;
                }
            }
        }
        if first.is_none() {
            first = Some(tok.range.start);
        }
        last_end = tok.range.end;
    }
    push(&mut out, first, last_end, span_start..src.len());
    out
}

/// A T-SQL batch separator: `GO` alone on its line, optionally with a count.
fn is_go(src: &str, tok: &Token) -> bool {
    let text = src.get(tok.range.clone()).unwrap_or("");
    if !text.eq_ignore_ascii_case("GO") {
        return false;
    }
    let line_start = src
        .get(..tok.range.start)
        .map_or(0, |s| s.rfind('\n').map_or(0, |p| p + 1));
    let line_end = src
        .get(tok.range.start..)
        .and_then(|s| s.find('\n'))
        .map_or(src.len(), |p| tok.range.start + p);
    src.get(line_start..tok.range.start)
        .is_some_and(|s| s.trim().is_empty())
        && src
            .get(tok.range.end..line_end)
            .is_some_and(|rest| rest.trim().chars().all(|c| c.is_ascii_digit()))
}

/// T-SQL: may the `;` at each token index end a statement? Not inside BEGIN…END or CASE…END,
/// and not at all in a batch (up to `GO`) that declares variables (they live for the batch) or
/// that creates a procedure, function, trigger or view (the body runs to the end of the batch).
fn tsql_semicolon_splits(src: &str, tokens: &[Token]) -> Vec<bool> {
    let word = |t: &Token| -> Option<String> {
        matches!(t.kind, TokenKind::Keyword | TokenKind::Ident)
            .then(|| src.get(t.range.clone()).map(str::to_uppercase))
            .flatten()
    };
    let meaningful = |t: &Token| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment);
    let mut out = vec![true; tokens.len()];
    // Batches as token index ranges.
    let mut batches: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for (i, t) in tokens.iter().enumerate() {
        if matches!(t.kind, TokenKind::Keyword | TokenKind::Ident) && is_go(src, t) {
            batches.push((start, i));
            start = i + 1;
        }
    }
    batches.push((start, tokens.len()));
    for (from, to) in batches {
        let slice = tokens.get(from..to).unwrap_or(&[]);
        let words: Vec<String> = slice.iter().filter(|t| meaningful(t)).filter_map(word).collect();
        let first_two: Vec<&str> = words.iter().take(4).map(String::as_str).collect();
        let module = matches!(first_two.first(), Some(&"CREATE") | Some(&"ALTER"))
            && first_two
                .iter()
                .skip(1)
                .any(|w| matches!(*w, "PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER" | "VIEW"));
        let whole = module || words.iter().any(|w| w == "DECLARE");
        let mut depth = 0usize;
        for (k, t) in slice.iter().enumerate() {
            let idx = from + k;
            if whole {
                if let Some(o) = out.get_mut(idx) {
                    *o = false;
                }
                continue;
            }
            match word(t).as_deref() {
                Some("BEGIN") => {
                    let next = slice
                        .get(k + 1..)
                        .and_then(|rest| rest.iter().find(|t| meaningful(t)))
                        .and_then(word);
                    let not_block = next.as_deref().is_some_and(|n| {
                        matches!(n, "TRAN" | "TRANSACTION" | "DISTRIBUTED" | "DIALOG" | "CONVERSATION")
                    });
                    if !not_block {
                        depth += 1;
                    }
                }
                Some("CASE") => depth += 1,
                Some("END") => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth > 0
                && let Some(o) = out.get_mut(idx)
            {
                *o = false;
            }
        }
    }
    out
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

/// Quote a name for the dialect: `` `a``b` `` or `[a]]b]`.
pub fn quote_ident(name: &str, d: Dialect) -> String {
    match d {
        Dialect::MySql => format!("`{}`", name.replace('`', "``")),
        Dialect::MsSql => format!("[{}]", name.replace(']', "]]")),
    }
}

#[cfg(test)]
mod tests;
