use super::*;
use dbcraft_core::{ColumnInfo, ObjectPath, Value};

mod generators {
    use super::*;
    use crate::generate::*;

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable,
            default: String::new(),
            pk: false,
            auto: false,
            comment: String::new(),
        }
    }

    #[test]
    fn row_changes_send_parameters_and_preview_literals() {
        let p = ObjectPath::new("shop", "", "orders");
        let v = Value::Text("it's".into());
        let id = Value::Int(7);
        let s = update(&p, Dialect::MySql, &[("note", &v)], &[("id", &id)]);
        assert_eq!(s.sql, "UPDATE `orders` SET `note` = ? WHERE `id` = ?");
        assert_eq!(s.params, vec![v.clone(), id.clone()]);
        assert_eq!(s.display, "UPDATE `orders` SET `note` = 'it''s' WHERE `id` = 7");

        let p = ObjectPath::new("Erp", "dbo", "orders");
        let s = delete(&p, Dialect::MsSql, &[("id", &id)]);
        assert_eq!(s.sql, "DELETE FROM [dbo].[orders] WHERE [id] = @P1");
        let s = insert(&p, Dialect::MsSql, &[("a", &Value::Null), ("b", &v)]);
        assert_eq!(s.sql, "INSERT INTO [dbo].[orders] ([a], [b]) VALUES (@P1, @P2)");
        assert_eq!(
            s.display,
            "INSERT INTO [dbo].[orders] ([a], [b]) VALUES (NULL, 'it''s')"
        );
        // Nothing set: every column gets its default.
        assert_eq!(
            insert(&p, Dialect::MsSql, &[]).sql,
            "INSERT INTO [dbo].[orders] DEFAULT VALUES"
        );
        let m = ObjectPath::new("shop", "", "orders");
        assert_eq!(insert(&m, Dialect::MySql, &[]).sql, "INSERT INTO `orders` () VALUES ()");
    }

    #[test]
    fn a_null_key_matches_with_is_null() {
        let p = ObjectPath::new("d", "", "t");
        let s = delete(&p, Dialect::MySql, &[("k", &Value::Null)]);
        assert_eq!(s.sql, "DELETE FROM `t` WHERE `k` IS NULL");
        assert!(s.params.is_empty());
    }

    #[test]
    fn pages_per_dialect() {
        let p = ObjectPath::new("shop", "", "orders");
        assert_eq!(
            select_page(&p, Dialect::MySql, "status = 'paid';", None, &["id"], 1000, 2000),
            "SELECT * FROM `orders` WHERE status = 'paid' ORDER BY `id` LIMIT 1000 OFFSET 2000"
        );
        let p = ObjectPath::new("Erp", "dbo", "log");
        assert_eq!(
            select_page(&p, Dialect::MsSql, "", None, &[], 100, 0),
            "SELECT * FROM [dbo].[log] ORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 100 ROWS ONLY"
        );
        assert!(select_page(&p, Dialect::MsSql, "", Some(("t", true)), &[], 5, 0).contains("ORDER BY [t] DESC"));
    }

    #[test]
    fn alter_statements_per_dialect() {
        let p = ObjectPath::new("shop", "", "orders");
        let old = vec![col("id", "int", false), col("note", "text", true)];
        assert!(alter_columns(&p, Dialect::MySql, &old, &old).is_empty());
        let mut new = old.clone();
        new[1].ty = "varchar(500)".into();
        new.push(col("tracking", "varchar(64)", true));
        assert_eq!(
            alter_columns(&p, Dialect::MySql, &old, &new),
            vec![
                "ALTER TABLE `orders` MODIFY COLUMN `note` varchar(500) NULL".to_string(),
                "ALTER TABLE `orders` ADD COLUMN `tracking` varchar(64) NULL".to_string(),
            ]
        );
        let p = ObjectPath::new("Erp", "dbo", "orders");
        let mut renamed = old.clone();
        renamed.truncate(1);
        renamed[0].name = "order_id".into();
        assert_eq!(
            alter_columns(&p, Dialect::MsSql, &old, &renamed),
            vec![
                "EXEC sp_rename 'dbo.orders.id', 'order_id', 'COLUMN'".to_string(),
                "ALTER TABLE [dbo].[orders] DROP COLUMN [note]".to_string(),
            ]
        );
    }
}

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
