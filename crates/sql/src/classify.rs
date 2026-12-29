//! Does a statement only read? Used for the production guard (KONZEPT 4.7): on production
//! connections everything that is not clearly read only needs a confirmation. When in doubt a
//! statement counts as writing (a needless question is cheap, a missing one is not).

use crate::script::is_executable_comment;
use crate::{Dialect, TokenKind, split_statements, tokenize};

/// Statements that start like this only read …
const READING: &[&str] = &[
    "SELECT", "WITH", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "HELP", "VALUES", "TABLE", "USE",
];
/// … unless one of these words appears anywhere in them (outside strings, comments and
/// quoted names): `WITH … DELETE`, `SELECT … INTO` (new table / file / variable),
/// `EXPLAIN ANALYZE` (runs the statement), `SELECT … FOR UPDATE` (locks rows).
/// A T-SQL batch needs no `;` between statements (`SELECT 1 KILL 55` is two), so these also
/// count anywhere.
const WRITING_INSIDE: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "REPLACE",
    "INTO",
    "ANALYZE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "EXEC",
    "EXECUTE",
    "CALL",
    "GRANT",
    "REVOKE",
    "DENY",
    "KILL",
    "COMMIT",
    "ROLLBACK",
    "BEGIN",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "SHUTDOWN",
    "RECONFIGURE",
    "CHECKPOINT",
];
/// T-SQL only: `SELECT 1 SET …` (in MySQL `SET` also appears in `CHARACTER SET`).
const WRITING_INSIDE_TSQL: &[&str] = &["SET"];

/// SQLite only: statements that change the file or the session, also behind `EXPLAIN`
/// (`EXPLAIN PRAGMA foreign_keys=OFF` does switch them off).
const WRITING_INSIDE_SQLITE: &[&str] = &["ATTACH", "DETACH", "PRAGMA", "REINDEX", "VACUUM"];

fn words(sql: &str, d: Dialect) -> Vec<String> {
    tokenize(sql, d)
        .into_iter()
        .filter(|t| matches!(t.kind, TokenKind::Keyword | TokenKind::Ident))
        .filter_map(|t| sql.get(t.range).map(str::to_ascii_uppercase))
        .collect()
}

/// `true` if the statement only reads (empty and comment-only text also count as reading).
pub fn is_read_only(sql: &str, d: Dialect) -> bool {
    // MySQL runs `/*! … */` comments as code: what is inside is not checked, so it counts as writing.
    if d == Dialect::MySql
        && tokenize(sql, d).iter().any(|t| {
            t.kind == TokenKind::Comment && sql.get(t.range.clone()).is_some_and(|c| is_executable_comment(c, d))
        })
    {
        return false;
    }
    // T-SQL splits `1eDELETE` into the number `1e` and `DELETE`: ask rather than guess.
    if d != Dialect::MySql && crate::agent::glued(sql, &tokenize(sql, d)) {
        return false;
    }
    let words = words(sql, d);
    let Some(first) = words.first() else {
        return true;
    };
    let writing = |w: &String| {
        WRITING_INSIDE.contains(&w.as_str())
            || match d {
                Dialect::MySql => false,
                Dialect::MsSql => WRITING_INSIDE_TSQL.contains(&w.as_str()),
                Dialect::Sqlite => WRITING_INSIDE_SQLITE.contains(&w.as_str()),
            }
    };
    READING.contains(&first.as_str()) && !words.iter().any(writing)
}

/// Would "explain" this statement run it? MySQL/MariaDB `EXPLAIN ANALYZE` / `ANALYZE` do;
/// T-SQL plans are made with SHOWPLAN on, unless the batch switches it off (`SET SHOWPLAN_… OFF`).
pub fn explain_runs(sql: &str, d: Dialect) -> bool {
    let words = words(sql, d);
    match d {
        Dialect::MySql => words.iter().any(|w| w == "ANALYZE"),
        Dialect::MsSql => words.iter().any(|w| w.starts_with("SHOWPLAN")),
        Dialect::Sqlite => words.iter().any(|w| w == "PRAGMA"),
    }
}

/// The statements of `sql` (split by dialect) that are not read only.
pub fn writing_statements(sql: &str, d: Dialect) -> Vec<String> {
    split_statements(sql, d)
        .into_iter()
        .filter_map(|st| sql.get(st.range))
        .filter(|s| !is_read_only(s, d))
        .map(|s| s.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_statements() {
        for (sql, d) in [
            ("SELECT * FROM t WHERE a = 'DELETE'", Dialect::MySql),
            ("  -- DROP TABLE x\n select 1", Dialect::MySql),
            ("SHOW TABLES", Dialect::MySql),
            ("USE shop", Dialect::MySql),
            ("DESCRIBE orders", Dialect::MySql),
            ("EXPLAIN SELECT 1", Dialect::MySql),
            ("WITH c AS (SELECT 1 AS x) SELECT x FROM c", Dialect::MsSql),
            ("SELECT [delete] FROM [update]", Dialect::MsSql),
            ("", Dialect::MySql),
            ("/* only a comment */", Dialect::MsSql),
        ] {
            assert!(is_read_only(sql, d), "{sql}");
        }
    }

    #[test]
    fn writing_or_unclear_statements() {
        for (sql, d) in [
            ("UPDATE t SET a = 1", Dialect::MySql),
            ("delete from t", Dialect::MySql),
            ("INSERT INTO t VALUES (1)", Dialect::MySql),
            ("SELECT * INTO copy FROM t", Dialect::MsSql),
            ("SELECT a INTO OUTFILE '/tmp/x' FROM t", Dialect::MySql),
            ("WITH c AS (SELECT 1 AS x) DELETE FROM t", Dialect::MsSql),
            ("EXPLAIN ANALYZE SELECT 1", Dialect::MySql),
            ("SELECT * FROM t FOR UPDATE", Dialect::MySql),
            ("EXEC dbo.cleanup", Dialect::MsSql),
            ("CALL purge()", Dialect::MySql),
            ("SET GLOBAL max_connections = 10", Dialect::MySql),
            ("TRUNCATE TABLE t", Dialect::MySql),
            ("DROP DATABASE shop", Dialect::MySql),
            ("GRANT ALL ON *.* TO x", Dialect::MySql),
            ("BEGIN TRANSACTION", Dialect::MsSql),
            // T-SQL batches without semicolons.
            ("SELECT 1 KILL 55", Dialect::MsSql),
            ("SELECT 1 GRANT CONTROL TO x", Dialect::MsSql),
            ("SELECT 1 REVOKE SELECT ON t FROM x", Dialect::MsSql),
            ("SELECT 1 DENY SELECT ON t TO x", Dialect::MsSql),
            ("SELECT 1 SET IDENTITY_INSERT t ON", Dialect::MsSql),
            ("SELECT 1 COMMIT", Dialect::MsSql),
            ("SELECT 1 ROLLBACK", Dialect::MsSql),
            ("SELECT 1 BACKUP DATABASE d TO DISK = 'x'", Dialect::MsSql),
            ("SELECT 1 RESTORE DATABASE d FROM DISK = 'x'", Dialect::MsSql),
            ("SELECT 1 DBCC SHRINKDATABASE(d)", Dialect::MsSql),
            ("SELECT 1 SHUTDOWN", Dialect::MsSql),
        ] {
            assert!(!is_read_only(sql, d), "{sql}");
        }
        // MySQL: CHARACTER SET inside a SELECT is not a write.
        assert!(is_read_only(
            "SELECT CAST(a AS CHAR CHARACTER SET utf8mb4) FROM t",
            Dialect::MySql
        ));
    }

    #[test]
    fn mysql_double_dash_needs_a_space_to_be_a_comment() {
        // The server reads `1--1` as 1 - (-1), so what follows is real SQL.
        let sql = "SELECT 1--1; DROP TABLE t";
        assert_eq!(writing_statements(sql, Dialect::MySql), vec!["DROP TABLE t"]);
        assert!(!is_read_only("SELECT 1--1 INTO OUTFILE '/tmp/x'", Dialect::MySql));
        assert!(is_read_only("SELECT 1 -- DROP TABLE t", Dialect::MySql));
        assert!(is_read_only("SELECT 1 --\tDROP TABLE t", Dialect::MySql));
        assert!(is_read_only("SELECT 1 --", Dialect::MySql));
        // T-SQL: `--` always starts a comment.
        assert!(is_read_only("SELECT 1--DROP TABLE t", Dialect::MsSql));
    }

    #[test]
    fn explaining_runs_only_with_analyze_or_showplan_off() {
        assert!(!explain_runs("SELECT 1", Dialect::MySql));
        assert!(!explain_runs("UPDATE t SET a = 1", Dialect::MySql));
        assert!(explain_runs("ANALYZE SELECT 1", Dialect::MySql));
        assert!(!explain_runs("DELETE FROM t", Dialect::MsSql));
        assert!(!explain_runs("UPDATE t SET a = 1", Dialect::MsSql));
        assert!(explain_runs("SET SHOWPLAN_ALL OFF DELETE FROM t", Dialect::MsSql));
    }

    #[test]
    fn only_the_writing_statements_of_a_script_are_listed() {
        let list = writing_statements(
            "SELECT 1;\nUPDATE t SET a = 2;\nSHOW TABLES;\nDELETE FROM t",
            Dialect::MySql,
        );
        assert_eq!(list, vec!["UPDATE t SET a = 2", "DELETE FROM t"]);
    }
}
