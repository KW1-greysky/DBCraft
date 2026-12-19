//! Does a statement only read? Used for the production guard (KONZEPT 4.7): on production
//! connections everything that is not clearly read only needs a confirmation. When in doubt a
//! statement counts as writing (a needless question is cheap, a missing one is not).

use crate::{Dialect, TokenKind, split_statements, tokenize};

/// Statements that start like this only read …
const READING: &[&str] = &[
    "SELECT", "WITH", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "HELP", "VALUES", "TABLE", "USE",
];
/// … unless one of these words appears anywhere in them (outside strings, comments and
/// quoted names): `WITH … DELETE`, `SELECT … INTO` (new table / file / variable),
/// `EXPLAIN ANALYZE` (runs the statement), `SELECT … FOR UPDATE` (locks rows).
const WRITING_INSIDE: &[&str] = &[
    "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "INTO", "ANALYZE", "CREATE", "ALTER", "DROP", "TRUNCATE", "EXEC",
    "EXECUTE", "CALL",
];

/// `true` if the statement only reads (empty and comment-only text also count as reading).
pub fn is_read_only(sql: &str, d: Dialect) -> bool {
    let words: Vec<String> = tokenize(sql, d)
        .into_iter()
        .filter(|t| matches!(t.kind, TokenKind::Keyword | TokenKind::Ident))
        .filter_map(|t| sql.get(t.range).map(str::to_ascii_uppercase))
        .collect();
    let Some(first) = words.first() else {
        return true;
    };
    READING.contains(&first.as_str()) && !words.iter().any(|w| WRITING_INSIDE.contains(&w.as_str()))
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
        ] {
            assert!(!is_read_only(sql, d), "{sql}");
        }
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
