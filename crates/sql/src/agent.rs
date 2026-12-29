//! What AI agents may send (MCP, KONZEPT section 6). Much stricter than the production guard
//! ([`crate::is_read_only`]): no question can be asked, so anything unclear is refused.
//!
//! This is the second line of defence. Only a database login without write rights (and
//! without rights on secret columns) really enforces it.

use crate::{Dialect, Token, TokenKind, is_read_only, tokenize};

/// Longest statement an agent may send.
pub const MAX_SQL: usize = 100_000;

/// Words that start or hide a write, lock or wait, or run SQL given as text.
const BANNED: &[&str] = &[
    "BENCHMARK",
    "DECLARE",
    "DISABLE",
    "ENABLE",
    "GET_LOCK",
    "HOLDLOCK",
    "LOAD_FILE",
    "LOCK",
    "MASTER_POS_WAIT",
    "NEXT",
    "NEXTVAL",
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
    "OPENXML",
    "PROCEDURE",
    "RECEIVE",
    "RELEASE_ALL_LOCKS",
    "RELEASE_LOCK",
    "REVERT",
    "SAVE",
    "SEND",
    "SETUSER",
    "SETVAL",
    "SHARE",
    "SLEEP",
    "TABLOCKX",
    "UPDLOCK",
    "UPDATETEXT",
    "WAITFOR",
    "WRITETEXT",
    "XLOCK",
];

/// System databases and schemas: other users' SQL texts, password hashes, statistics with
/// sample values. Agents read the schema through their own tools.
const SYSTEM: &[&str] = &[
    "INFORMATION_SCHEMA",
    "MASTER",
    "MODEL",
    "MSDB",
    "MYSQL",
    "PERFORMANCE_SCHEMA",
    "SYS",
    "TEMPDB",
    // SQL Server compatibility views that need no schema.
    "SYSCOLUMNS",
    "SYSCOMMENTS",
    "SYSDATABASES",
    "SYSLOGINS",
    "SYSOBJECTS",
    "SYSPROCESSES",
    "SYSUSERS",
];

/// Is `name` a system database or schema?
pub fn is_system_name(name: &str) -> bool {
    SYSTEM.iter().any(|s| s.eq_ignore_ascii_case(name.trim()))
}

/// The name inside quotes (`` `a``b` ``, `[a]]b]`, `"a""b"`), or the word itself.
fn unquoted(text: &str) -> String {
    let mut chars = text.chars();
    let close = match chars.next() {
        Some('`') => '`',
        Some('"') => '"',
        Some('[') => ']',
        _ => return text.to_string(),
    };
    chars.next_back();
    chars.as_str().replace(&format!("{close}{close}"), &close.to_string())
}

fn is_name(k: TokenKind) -> bool {
    matches!(k, TokenKind::Keyword | TokenKind::Ident | TokenKind::QuotedIdent)
}

/// A number directly followed by a word, or a word by `#` / `$`: the server may split the text
/// elsewhere than [`tokenize`] does.
pub(crate) fn glued(sql: &str, tokens: &[Token]) -> bool {
    tokens.windows(2).any(|w| {
        let [a, b] = w else {
            return false;
        };
        let next = sql.get(b.range.clone()).unwrap_or("");
        match a.kind {
            TokenKind::Number => is_name(b.kind) || next.starts_with(['$', '#', '@']),
            TokenKind::Keyword | TokenKind::Ident => next.starts_with(['#', '$']),
            _ => false,
        }
    })
}

/// Is the `(` at `open` a column list, as in `(…) AS x(a, b)`? Type arguments (`decimal(10,2)`,
/// `nvarchar(max)`) are no names.
fn renames_columns(sql: &str, t: &[&Token], open: usize) -> bool {
    let at = |back: usize| open.checked_sub(back).and_then(|i| t.get(i));
    let text = |tok: &Token| sql.get(tok.range.clone()).unwrap_or("");
    let alias = at(1).is_some_and(|a| matches!(a.kind, TokenKind::Ident | TokenKind::QuotedIdent));
    let after_parens = at(2).is_some_and(|p| {
        text(p) == ")" || (text(p).eq_ignore_ascii_case("AS") && at(3).is_some_and(|p| text(p) == ")"))
    });
    let named = t
        .get(open + 1)
        .is_some_and(|n| is_name(n.kind) && !text(n).eq_ignore_ascii_case("MAX"));
    alias && after_parens && named
}

/// Check one query of an agent and return it without a trailing `;`. `is_secret` says whether
/// a name is a redacted column; `redacting` = the connection has any such pattern.
pub fn check_agent_query(
    sql: &str,
    d: Dialect,
    redacting: bool,
    is_secret: &dyn Fn(&str) -> bool,
) -> Result<String, String> {
    let no = |why: &str| Err(why.to_string());
    if sql.len() > MAX_SQL {
        return no("the statement is too long");
    }
    let all = tokenize(sql, d);
    if all.iter().any(|t| t.kind == TokenKind::Comment) {
        return no("comments are not allowed");
    }
    if all.iter().any(|t| t.kind == TokenKind::Unterminated) {
        return no("a string or name is not closed");
    }
    let mut t: Vec<&Token> = all.iter().filter(|t| t.kind != TokenKind::Whitespace).collect();
    let text = |t: &Token| sql.get(t.range.clone()).unwrap_or("");
    // `1eDELETE`: T-SQL reads the number `1e` and then `DELETE`, so words that touch cannot be trusted.
    if glued(sql, &all) {
        return no("a number or name runs into the next word: put a space between them");
    }
    if t.last().is_some_and(|t| text(t) == ";") {
        t.pop();
    }
    let (Some(first), Some(last)) = (t.first(), t.last()) else {
        return no("the statement is empty");
    };
    let statement = sql.get(first.range.start..last.range.end).unwrap_or("").to_string();
    if t.iter().any(|t| text(t) == ";") {
        return no("only one statement per call");
    }
    if !["SELECT", "WITH"].iter().any(|w| text(first).eq_ignore_ascii_case(w)) || !is_read_only(&statement, d) {
        return no("only statements that start with SELECT or WITH and only read are allowed");
    }
    let mut dots = 0;
    for (i, tok) in t.iter().enumerate() {
        let raw = text(tok);
        if tok.kind == TokenKind::Variable {
            return no("variables are not allowed");
        }
        // `a.b.c.d` names a table on a linked server.
        if raw == "." {
            dots += 1;
            if dots >= 3 {
                return no("names with four parts (linked servers) are not allowed");
            }
        } else if !is_name(tok.kind) {
            dots = 0;
        }
        if is_name(tok.kind) {
            let name = unquoted(raw);
            let upper = name.trim().to_ascii_uppercase();
            if d != Dialect::Sqlite && BANNED.contains(&upper.as_str()) {
                return Err(format!("\"{name}\" is not allowed"));
            }
            // Built-in `fn_…` functions read files and the log without a schema; own ones need one.
            let qualified =
                i >= 2 && t.get(i - 1).is_some_and(|p| text(p) == ".") && t.get(i - 2).is_some_and(|p| is_name(p.kind));
            if d == Dialect::MsSql && upper.starts_with("FN_") && !qualified {
                return Err(format!(
                    "\"{name}\" is not allowed: name the schema of your own functions"
                ));
            }
            if d == Dialect::Sqlite {
                let sqlite_own = upper.starts_with("SQLITE_") || upper.starts_with("PRAGMA_") || upper == "DBSTAT";
                if sqlite_own || upper == "LOAD_EXTENSION" {
                    return Err(format!("\"{name}\" is not allowed"));
                }
                // `USING (secret)` compares a column without reading it.
                if redacting && upper == "USING" {
                    return Err(format!(
                        "\"{name}\" is not allowed on connections with redacted columns"
                    ));
                }
            } else if is_system_name(&name) {
                return Err(format!("system schema \"{name}\" is not allowed"));
            }
            if redacting {
                // Servers may treat accented or full-width letters like plain ones.
                if !name.is_ascii() {
                    return no("names with non-ASCII characters are not allowed on connections with redacted columns");
                }
                if upper == "TABLE" || upper == "NATURAL" {
                    return Err(format!(
                        "\"{name}\" is not allowed on connections with redacted columns"
                    ));
                }
                if is_secret(&name) {
                    return Err(format!(
                        "\"{name}\" is a redacted column and must not appear in a query"
                    ));
                }
            }
        }
        // `(…) AS x(a, b)` renames columns without naming them.
        if redacting && raw == "(" && renames_columns(sql, &t, i) {
            return no("column lists after a table alias are not allowed on connections with redacted columns");
        }
        // `*` would fetch redacted columns, and they could then be renamed.
        if redacting && raw == "*" {
            let prev = i.checked_sub(1).and_then(|p| t.get(p));
            let next = t.get(i + 1);
            let count_all = prev.is_some_and(|p| text(p) == "(")
                && next.is_some_and(|n| text(n) == ")")
                && i.checked_sub(2)
                    .and_then(|p| t.get(p))
                    .is_some_and(|p| text(p).eq_ignore_ascii_case("COUNT"));
            let operand = |k: TokenKind| {
                matches!(
                    k,
                    TokenKind::Number | TokenKind::Ident | TokenKind::QuotedIdent | TokenKind::String
                )
            };
            let times = prev.is_some_and(|p| operand(p.kind) || text(p) == ")")
                && next.is_some_and(|n| operand(n.kind) || text(n) == "(");
            if !count_all && !times {
                return no(
                    "\"*\" is not allowed on connections with redacted columns: name the columns, or use preview_table",
                );
            }
        }
    }
    Ok(statement)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(name: &str) -> bool {
        name.to_ascii_lowercase().contains("password")
    }

    fn check(sql: &str, d: Dialect) -> Result<String, String> {
        check_agent_query(sql, d, true, &secret)
    }

    #[test]
    fn plain_reads_pass() {
        for (sql, d) in [
            ("SELECT id, name FROM users WHERE id = 1;", Dialect::MySql),
            ("SELECT COUNT(*) FROM users", Dialect::MySql),
            ("SELECT price * qty, (a + b) * 2 FROM items", Dialect::MySql),
            ("WITH c AS (SELECT id FROM t) SELECT id FROM c", Dialect::MsSql),
            ("SELECT TOP 5 [id] FROM [dbo].[orders]", Dialect::MsSql),
            ("SELECT 'DROP TABLE x; -- password' AS note", Dialect::MySql),
        ] {
            assert!(check(sql, d).is_ok(), "{sql}: {:?}", check(sql, d));
        }
        assert_eq!(check(" SELECT 1 ; ", Dialect::MySql).as_deref(), Ok("SELECT 1"));
    }

    #[test]
    fn writes_tricks_and_system_access_are_refused() {
        for (sql, d) in [
            ("", Dialect::MySql),
            ("DELETE FROM t", Dialect::MySql),
            ("SHOW PROCESSLIST", Dialect::MySql),
            ("USE mysql", Dialect::MySql),
            ("SELECT 1; SELECT 2", Dialect::MySql),
            ("SELECT 1--1; COMMIT; DROP TABLE t", Dialect::MySql),
            ("SELECT 1 /* x */", Dialect::MySql),
            ("SELECT 1 -- x", Dialect::MsSql),
            ("SELECT 1 /*!50000 , SLEEP(9) */", Dialect::MySql),
            ("SELECT SLEEP(100)", Dialect::MySql),
            ("SELECT `sleep`(100)", Dialect::MySql),
            ("SELECT LOAD_FILE('/etc/passwd')", Dialect::MySql),
            ("SELECT id FROM t LOCK IN SHARE MODE", Dialect::MySql),
            ("SELECT id FROM t FOR SHARE", Dialect::MySql),
            ("SELECT @a := 1", Dialect::MySql),
            ("SELECT user FROM mysql . user", Dialect::MySql),
            ("SELECT info FROM `information_schema`.processlist", Dialect::MySql),
            ("SELECT name FROM sys.sql_logins", Dialect::MsSql),
            ("SELECT a FROM OPENQUERY(x, 'DROP TABLE t')", Dialect::MsSql),
            ("SELECT a FROM srv.db.dbo.t", Dialect::MsSql),
            ("SELECT NEXT VALUE FOR seq", Dialect::MsSql),
            ("SELECT 1 WAITFOR DELAY '1:00'", Dialect::MsSql),
            ("SELECT 1 DROP TABLE t", Dialect::MsSql),
        ] {
            assert!(check(sql, d).is_err(), "{sql}");
        }
    }

    #[test]
    fn words_that_touch_and_builtin_functions_are_refused() {
        for (sql, d) in [
            ("SELECT 1eDELETE FROM t", Dialect::MsSql),
            ("SELECT 1.eEXEC p", Dialect::MsSql),
            ("SELECT 1 AS a, 1eCOMMIT", Dialect::MsSql),
            ("SELECT 1.1e*1.1e,3 FROM users", Dialect::MySql),
            ("SELECT 2fa_code FROM u", Dialect::MySql),
            ("SELECT u.2fa_code FROM u", Dialect::MySql),
            ("SELECT a FROM fn_trace_gettable('x', default)", Dialect::MsSql),
            ("SELECT a FROM [fn_dblog](NULL, NULL)", Dialect::MsSql),
            (
                "SELECT a FROM db..fn_get_audit_file('x', default, default)",
                Dialect::MsSql,
            ),
        ] {
            assert!(check(sql, d).is_err(), "{sql}");
        }
        for (sql, d) in [
            ("SELECT 1e5, 0x1F, price*2 FROM t", Dialect::MySql),
            ("SELECT dbo.fn_x(1)", Dialect::MsSql),
            ("SELECT[id]FROM t", Dialect::MsSql),
        ] {
            assert!(check(sql, d).is_ok(), "{sql}: {:?}", check(sql, d));
        }
        assert!(!is_read_only("SELECT 1eDELETE FROM t", Dialect::MsSql));
    }

    #[test]
    fn redacted_columns_cannot_be_reached() {
        for (sql, d) in [
            ("SELECT password AS x FROM users", Dialect::MySql),
            ("SELECT CONCAT(`Password`, '') FROM users", Dialect::MySql),
            ("SELECT id FROM users WHERE [password] LIKE 'a%'", Dialect::MsSql),
            ("SELECT id FROM users WHERE \"password\" LIKE 'a%'", Dialect::MsSql),
            ("SELECT pässword FROM users", Dialect::MySql),
            ("SELECT * FROM users", Dialect::MySql),
            ("SELECT u.* FROM users u", Dialect::MySql),
            ("SELECT id, * FROM users", Dialect::MsSql),
            ("SELECT TOP 5 * FROM users", Dialect::MsSql),
            ("SELECT DISTINCT * FROM users", Dialect::MySql),
            ("SELECT 1 AS a, 2 AS b UNION ALL SELECT * FROM users", Dialect::MySql),
            ("WITH c(a, b) AS (SELECT * FROM users) SELECT a FROM c", Dialect::MsSql),
            ("SELECT CHECKSUM(*) FROM users", Dialect::MsSql),
            ("SELECT id FROM users NATURAL JOIN guesses", Dialect::MySql),
            ("SELECT b FROM dbo.f() AS x(a, b)", Dialect::MsSql),
            ("SELECT b FROM dbo.f() x (a, b)", Dialect::MsSql),
        ] {
            assert!(check(sql, d).is_err(), "{sql}");
        }
        // Without redaction patterns `*` is fine.
        assert!(check_agent_query("SELECT * FROM users", Dialect::MySql, false, &|_| false).is_ok());
    }
}
