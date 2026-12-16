use super::*;

fn kinds(src: &str, d: Dialect) -> Vec<(TokenKind, &str)> {
    tokenize(src, d)
        .into_iter()
        .filter(|t| t.kind != TokenKind::Whitespace)
        .map(|t| (t.kind, &src[t.range]))
        .collect()
}

fn texts(src: &str, d: Dialect) -> Vec<&str> {
    split_statements(src, d).into_iter().map(|s| &src[s.range]).collect()
}

#[test]
fn tokens_cover_the_whole_text_without_gaps() {
    let inputs = [
        "SELECT * FROM `a``b` WHERE x = 'it''s' -- c\n/* d */ AND y > 1.5e3;",
        "SELECT N'Grüße', [a]]b], @@VERSION, #tmp FROM dbo.t /* /* nested */ */",
        "'unterminated",
        "äöü 日本語 'ß' `ü`",
        "\u{0}\u{1}--",
        "",
    ];
    for d in [Dialect::MySql, Dialect::MsSql] {
        for src in inputs {
            let mut at = 0;
            for t in tokenize(src, d) {
                assert_eq!(t.range.start, at, "{src:?}");
                assert!(t.range.end > t.range.start);
                at = t.range.end;
            }
            assert_eq!(at, src.len());
        }
    }
}

#[test]
fn mysql_strings_comments_and_names() {
    let k = kinds(r#"select `order`, "a\"b", 'x' # hi"#, Dialect::MySql);
    assert_eq!(
        k,
        vec![
            (TokenKind::Keyword, "select"),
            (TokenKind::QuotedIdent, "`order`"),
            (TokenKind::Punct, ","),
            (TokenKind::String, r#""a\"b""#),
            (TokenKind::Punct, ","),
            (TokenKind::String, "'x'"),
            (TokenKind::Comment, "# hi"),
        ]
    );
}

#[test]
fn tsql_brackets_national_strings_and_variables() {
    let k = kinds(
        "SELECT TOP 5 [Order Id], N'ä' FROM dbo.Orders WHERE Id = @id",
        Dialect::MsSql,
    );
    assert!(k.contains(&(TokenKind::QuotedIdent, "[Order Id]")));
    assert!(k.contains(&(TokenKind::String, "N'ä'")));
    assert!(k.contains(&(TokenKind::Variable, "@id")));
    assert!(k.contains(&(TokenKind::Keyword, "TOP")));
    // `#` starts a temp table name in T-SQL, a comment in MySQL.
    assert_eq!(kinds("#tmp", Dialect::MsSql), vec![(TokenKind::Ident, "#tmp")]);
    assert_eq!(kinds("#tmp", Dialect::MySql), vec![(TokenKind::Comment, "#tmp")]);
}

#[test]
fn unterminated_input_is_marked_not_dropped() {
    assert_eq!(kinds("'abc", Dialect::MySql), vec![(TokenKind::Unterminated, "'abc")]);
    assert_eq!(kinds("/* x", Dialect::MsSql), vec![(TokenKind::Unterminated, "/* x")]);
}

#[test]
fn split_ignores_delimiters_in_strings_and_comments() {
    // A comment at the end of a statement is not part of it; one inside (hints) is.
    let src = "SELECT ';' AS a; -- ; not here\nSELECT 2 /* ; */ ;\n\n  SELECT /*+ hint; */ 3";
    assert_eq!(
        texts(src, Dialect::MySql),
        vec!["SELECT ';' AS a", "SELECT 2", "SELECT /*+ hint; */ 3"]
    );
}

#[test]
fn split_tsql_on_go_lines() {
    let src =
        "CREATE TABLE t (a int)\nGO\nINSERT INTO t VALUES (1); INSERT INTO t VALUES (2)\ngo 2\nSELECT goal FROM t";
    assert_eq!(
        texts(src, Dialect::MsSql),
        vec![
            "CREATE TABLE t (a int)",
            "INSERT INTO t VALUES (1)",
            "INSERT INTO t VALUES (2)",
            "SELECT goal FROM t"
        ]
    );
}

#[test]
fn split_mysql_with_delimiter_lines() {
    let src = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p();";
    assert_eq!(
        texts(src, Dialect::MySql),
        vec!["CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END", "CALL p()"]
    );
}

#[test]
fn statement_at_cursor() {
    let src = "SELECT 1;\nSELECT 2;\n\nSELECT 3";
    let at = |c| statement_at(src, Dialect::MySql, c).map(|s| src[s.range].to_string());
    assert_eq!(at(0).as_deref(), Some("SELECT 1"));
    assert_eq!(at(12).as_deref(), Some("SELECT 2"));
    assert_eq!(at(src.len()).as_deref(), Some("SELECT 3"));
}

#[test]
fn quoting_escapes_the_quote_character() {
    assert_eq!(quote_ident("a`b", Dialect::MySql), "`a``b`");
    assert_eq!(quote_ident("a]b", Dialect::MsSql), "[a]]b]");
}

#[test]
fn keywords_are_case_insensitive_and_dialect_specific() {
    assert!(is_keyword("select", Dialect::MySql));
    assert!(is_keyword("LIMIT", Dialect::MySql));
    assert!(!is_keyword("LIMIT", Dialect::MsSql));
    assert!(is_keyword("top", Dialect::MsSql));
    assert!(!is_keyword("customers", Dialect::MsSql));
}
