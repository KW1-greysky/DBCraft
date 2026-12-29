//! Splitting scripts into statements. One forward pass, so a file can be split piece by piece:
//! [`split_script`] returns the statements that are complete and the state to go on with, and
//! splitting a text whole or in any number of pieces gives the same statements.
//!
//! T-SQL: `;` ends a statement except inside BEGIN…END / CASE…END, after a DECLARE (variables
//! live to the end of the batch) and in a batch that creates a procedure, function, trigger or
//! view (the body runs to the end of the batch). A line with only `GO` (and a count) ends the
//! batch. MySQL: `;` or the delimiter set by a `DELIMITER x` line. SQLite: `;`, except inside
//! the BEGIN…END of a `CREATE TRIGGER`.

use std::ops::Range;

use crate::{Dialect, Statement, TokenKind, tokenize};

/// Where the splitter stands between two statements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitState {
    /// MySQL: the statement delimiter (`DELIMITER x`).
    delim: String,
    /// T-SQL, SQLite: the first words of the batch (SQLite: statement) (upper case, at most 4), to spot CREATE PROCEDURE ….
    batch_words: Vec<String>,
    /// T-SQL: the batch declared variables; `;` no longer splits until its end.
    declared: bool,
}

impl Default for SplitState {
    fn default() -> Self {
        Self {
            delim: ";".into(),
            batch_words: Vec::new(),
            declared: false,
        }
    }
}

/// What [`split_script`] finds, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptItem {
    Statement(Statement),
    /// T-SQL `GO n`: the batch (the statements since the last batch end) ends; with `GO n`
    /// it is to run `repeat` times in all.
    BatchEnd {
        repeat: u32,
    },
}

#[derive(Clone, Debug)]
pub struct ScriptSplit {
    pub items: Vec<ScriptItem>,
    /// The text up to here is done. Without `eof` the rest is an unfinished statement: read
    /// more, then split the rest plus the new text with `state`.
    pub consumed: usize,
    pub state: SplitState,
}

/// MySQL runs `/*! … */` and MariaDB `/*M! … */` comments as code (dump files use them).
pub fn is_executable_comment(text: &str, d: Dialect) -> bool {
    d == Dialect::MySql && (text.starts_with("/*!") || text.starts_with("/*M!"))
}

/// Line of byte offset `at`: (start, end without the newline).
fn line_bounds(src: &str, at: usize) -> (usize, usize) {
    let start = src.get(..at).map_or(0, |s| s.rfind('\n').map_or(0, |p| p + 1));
    let end = src.get(at..).and_then(|s| s.find('\n')).map_or(src.len(), |p| at + p);
    (start, end)
}

/// `GO` line rest: empty or a count.
fn go_count(rest: &str) -> Option<u32> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Some(1);
    }
    rest.chars()
        .all(|c| c.is_ascii_digit())
        .then(|| rest.parse::<u32>().unwrap_or(u32::MAX).max(1))
}

fn is_module(words: &[String]) -> bool {
    matches!(words.first().map(String::as_str), Some("CREATE" | "ALTER"))
        && words
            .iter()
            .skip(1)
            .any(|w| matches!(w.as_str(), "PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER" | "VIEW"))
}

/// SQLite: `CREATE [TEMP] TRIGGER`, whose body has statements of its own.
fn is_sqlite_trigger(words: &[String]) -> bool {
    let word = |i: usize| words.get(i).map(String::as_str);
    word(0) == Some("CREATE")
        && (word(1) == Some("TRIGGER") || (matches!(word(1), Some("TEMP" | "TEMPORARY")) && word(2) == Some("TRIGGER")))
}

/// Split `src`, starting in `start`. With `eof` everything is returned (the last statement
/// needs no delimiter); without, only the statements whose end is certain.
pub fn split_script(src: &str, d: Dialect, start: &SplitState, eof: bool) -> ScriptSplit {
    let tokens = tokenize(src, d);
    let mut state = start.clone();
    let mut settled = start.clone();
    let mut consumed = 0usize;
    let mut out: Vec<ScriptItem> = Vec::new();
    let mut span_start = 0usize;
    let mut first: Option<usize> = None; // first meaningful token of the current statement
    let mut last_end = 0usize; // end of the last meaningful token
    let mut skip_until = 0usize;
    let mut depth = 0usize; // T-SQL BEGIN/CASE … END
    let push = |out: &mut Vec<ScriptItem>, first: Option<usize>, last_end: usize, span: Range<usize>| {
        if let Some(f) = first
            && last_end > f
        {
            out.push(ScriptItem::Statement(Statement {
                range: f..last_end,
                span,
            }));
        }
    };
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.range.start < skip_until {
            continue;
        }
        let text = src.get(tok.range.clone()).unwrap_or("");
        match tok.kind {
            TokenKind::Whitespace => continue,
            TokenKind::Comment if !is_executable_comment(text, d) => continue,
            _ => {}
        }
        let word = matches!(tok.kind, TokenKind::Keyword | TokenKind::Ident);
        let line_word = word
            && match d {
                Dialect::MySql => text.eq_ignore_ascii_case("DELIMITER"),
                Dialect::MsSql => text.eq_ignore_ascii_case("GO"),
                Dialect::Sqlite => false,
            };
        if line_word {
            let (line_start, line_end) = line_bounds(src, tok.range.start);
            let alone = src
                .get(line_start..tok.range.start)
                .is_some_and(|s| s.trim().is_empty());
            if alone {
                // The whole line decides (`GO 2`, `GOTO`, `DELIMITER $$`): wait for its end.
                if !eof && line_end >= src.len() {
                    break;
                }
                let rest = src.get(tok.range.end..line_end).unwrap_or("");
                let end_here = match d {
                    Dialect::MySql => {
                        push(&mut out, first, last_end, span_start..line_start);
                        let new = rest.trim();
                        if !new.is_empty() {
                            state.delim = new.to_string();
                        }
                        true
                    }
                    Dialect::MsSql => match go_count(rest) {
                        Some(repeat) => {
                            push(&mut out, first, last_end, span_start..line_start);
                            out.push(ScriptItem::BatchEnd { repeat });
                            state.batch_words.clear();
                            state.declared = false;
                            depth = 0;
                            true
                        }
                        None => false,
                    },
                    Dialect::Sqlite => false,
                };
                if end_here {
                    first = None;
                    span_start = line_end;
                    skip_until = line_end;
                    consumed = line_end;
                    settled = state.clone();
                    continue;
                }
            }
        }
        match tok.kind {
            TokenKind::String
            | TokenKind::QuotedIdent
            | TokenKind::Unterminated
            | TokenKind::Variable
            | TokenKind::Comment => {}
            _ => {
                if d == Dialect::MsSql && word {
                    let up = text.to_ascii_uppercase();
                    match up.as_str() {
                        "BEGIN" => {
                            let next = tokens
                                .get(idx + 1..)
                                .and_then(|rest| {
                                    rest.iter()
                                        .find(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
                                })
                                .filter(|t| matches!(t.kind, TokenKind::Keyword | TokenKind::Ident))
                                .and_then(|t| src.get(t.range.clone()))
                                .map(str::to_ascii_uppercase);
                            let not_block = next.as_deref().is_some_and(|n| {
                                matches!(n, "TRAN" | "TRANSACTION" | "DISTRIBUTED" | "DIALOG" | "CONVERSATION")
                            });
                            if !not_block {
                                depth += 1;
                            }
                        }
                        "CASE" => depth += 1,
                        "END" => depth = depth.saturating_sub(1),
                        "DECLARE" => state.declared = true,
                        _ => {}
                    }
                    if state.batch_words.len() < 4 {
                        state.batch_words.push(up);
                    }
                }
                if d == Dialect::Sqlite && word {
                    let up = text.to_ascii_uppercase();
                    if state.batch_words.len() < 4 {
                        state.batch_words.push(up.clone());
                    }
                    if is_sqlite_trigger(&state.batch_words) {
                        match up.as_str() {
                            "BEGIN" | "CASE" => depth += 1,
                            "END" => depth = depth.saturating_sub(1),
                            _ => {}
                        }
                    }
                }
                let may_split = match d {
                    Dialect::Sqlite => depth == 0,
                    Dialect::MySql => true,
                    Dialect::MsSql => depth == 0 && !state.declared && !is_module(&state.batch_words),
                };
                if may_split
                    && src
                        .get(tok.range.start..)
                        .is_some_and(|s| s.starts_with(state.delim.as_str()))
                {
                    let end = tok.range.start + state.delim.len();
                    push(&mut out, first, last_end, span_start..end);
                    first = None;
                    span_start = end;
                    if d == Dialect::Sqlite {
                        state.batch_words.clear();
                    }
                    skip_until = end;
                    consumed = end;
                    settled = state.clone();
                    continue;
                }
            }
        }
        if first.is_none() {
            first = Some(tok.range.start);
        }
        last_end = tok.range.end;
    }
    if eof {
        push(&mut out, first, last_end, span_start..src.len());
        consumed = src.len();
        settled = state;
    }
    ScriptSplit {
        items: out,
        consumed,
        state: settled,
    }
}
