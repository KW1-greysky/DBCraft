use super::*;
use dbcraft_core::{ColumnInfo, ObjectPath, Value};

mod generators {
    use super::*;
    use crate::generate::*;

    #[test]
    fn multi_row_insert_numbers_placeholders_and_inlines_tsql_null() {
        let p = ObjectPath::new("db", "dbo", "t");
        let cols = vec!["a".to_string(), "b c".to_string()];
        let rows = vec![
            vec![Value::Int(1), Value::Null],
            vec![Value::Text("x".into()), Value::Int(2)],
        ];
        let (sql, params) = insert_rows(&p, Dialect::MsSql, &cols, rows.clone());
        assert_eq!(sql, "INSERT INTO [dbo].[t] ([a], [b c]) VALUES (@P1, NULL), (@P2, @P3)");
        assert_eq!(params.len(), 3);
        let (sql, params) = insert_rows(&ObjectPath::new("db", "", "t"), Dialect::MySql, &cols, rows);
        assert_eq!(sql, "INSERT INTO `t` (`a`, `b c`) VALUES (?, ?), (?, ?)");
        assert_eq!(params.len(), 4);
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
        // T-SQL: NULL as the keyword (a typed NULL parameter would not fit varbinary columns).
        assert_eq!(s.sql, "INSERT INTO [dbo].[orders] ([a], [b]) VALUES (NULL, @P1)");
        assert_eq!(s.params, vec![v.clone()]);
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
}

mod ddl {
    use super::*;
    use crate::ddl::*;
    use dbcraft_core::{CheckInfo, DesignColumn, ForeignKeyInfo, IndexInfo, TableDesign, TableInfo};

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable,
            ..ColumnInfo::default()
        }
    }

    /// customers(id PK auto, email UNIQUE, name, note) with a check and a foreign key.
    fn customers(schema: &str) -> TableInfo {
        TableInfo {
            path: ObjectPath::new("shop", schema, "customers"),
            rows_estimate: 3,
            columns: vec![
                ColumnInfo {
                    pk: true,
                    auto: true,
                    ..col("id", "int unsigned", false)
                },
                col("email", "varchar(255)", false),
                col("name", "varchar(100)", false),
                col("note", "text", true),
            ],
            indexes: vec![
                IndexInfo {
                    name: "PRIMARY".into(),
                    columns: vec!["id".into()],
                    unique: true,
                    primary: true,
                    ..IndexInfo::default()
                },
                IndexInfo {
                    name: "uq_email".into(),
                    columns: vec!["email".into()],
                    unique: true,
                    ..IndexInfo::default()
                },
            ],
            foreign_keys: vec![],
            checks: vec![CheckInfo {
                column: false,
                name: "chk_name".into(),
                expr: "`name` <> ''".into(),
            }],
            comment: String::new(),
            rebuild_blocked: String::new(),
        }
    }

    fn position(d: &TableDesign, name: &str) -> usize {
        d.columns
            .iter()
            .position(|c| c.column.name == name)
            .unwrap_or(usize::MAX)
    }

    #[test]
    fn an_unchanged_design_changes_nothing() {
        let t = customers("");
        assert!(alter(&t, &TableDesign::from_table(&t), Dialect::MySql).is_empty());
        assert!(alter(&t, &TableDesign::from_table(&t), Dialect::MsSql).is_empty());
        assert!(problems(&TableDesign::from_table(&t), Dialect::MySql).is_empty());
    }

    /// The old generator matched columns by position: removing a column in the middle
    /// renamed every column after it. Now only that column goes.
    #[test]
    fn dropping_a_middle_column_drops_only_that_column() {
        let t = customers("");
        let mut d = TableDesign::from_table(&t);
        d.columns.remove(position(&d, "email"));
        d.indexes.clear(); // the unique index on email goes with it
        assert_eq!(
            alter(&t, &d, Dialect::MySql),
            vec!["ALTER TABLE `customers`\n  DROP INDEX `uq_email`,\n  DROP COLUMN `email`".to_string()]
        );
    }

    #[test]
    fn rename_change_add_and_move_in_one_alter() {
        let t = customers("");
        let mut d = TableDesign::from_table(&t);
        let name = position(&d, "name");
        d.columns[name].column.name = "full_name".into();
        d.columns[name].column.ty = "varchar(200)".into();
        // A new column between email and full_name, one at the end.
        d.columns.insert(
            name,
            DesignColumn {
                was: None,
                column: col("phone", "varchar(30)", true),
            },
        );
        d.columns.push(DesignColumn {
            was: None,
            column: ColumnInfo {
                default: "CURRENT_TIMESTAMP".into(),
                ..col("created_at", "datetime", false)
            },
        });
        assert_eq!(
            alter(&t, &d, Dialect::MySql),
            vec![
                "ALTER TABLE `customers`\n  \
                 ADD COLUMN `phone` varchar(30) NULL AFTER `email`,\n  \
                 CHANGE COLUMN `name` `full_name` varchar(200) NOT NULL,\n  \
                 ADD COLUMN `created_at` datetime NOT NULL DEFAULT CURRENT_TIMESTAMP"
                    .to_string()
            ]
        );
        // Moving note to the front: only the columns from the first change on get a position.
        let mut d = TableDesign::from_table(&t);
        let note = d.columns.remove(position(&d, "note"));
        d.columns.insert(0, note);
        assert_eq!(
            alter(&t, &d, Dialect::MySql),
            vec![
                "ALTER TABLE `customers`\n  \
                 CHANGE COLUMN `note` `note` text NULL FIRST,\n  \
                 CHANGE COLUMN `id` `id` int unsigned NOT NULL AUTO_INCREMENT AFTER `note`,\n  \
                 CHANGE COLUMN `email` `email` varchar(255) NOT NULL AFTER `id`,\n  \
                 CHANGE COLUMN `name` `name` varchar(100) NOT NULL AFTER `email`"
                    .to_string()
            ]
        );
    }

    #[test]
    fn keys_indexes_foreign_keys_checks_comment_and_table_name() {
        let t = customers("");
        let mut d = TableDesign::from_table(&t);
        // Rename email: the unique index follows the rename and stays untouched.
        let email = position(&d, "email");
        d.columns[email].column.name = "mail".into();
        d.indexes[0].columns = vec!["mail".into()];
        // Composite primary key, a new index, a foreign key, a changed check, a comment.
        let name = position(&d, "name");
        d.columns[name].column.pk = true;
        d.indexes.push(IndexInfo {
            name: "ix_note".into(),
            columns: vec!["note".into()],
            kind: "FULLTEXT".into(),
            ..IndexInfo::default()
        });
        d.foreign_keys.push(ForeignKeyInfo {
            name: "fk_name".into(),
            columns: vec!["name".into()],
            ref_table: "people".into(),
            ref_columns: vec!["name".into()],
            on_delete: "CASCADE".into(),
            on_update: "RESTRICT".into(),
            ref_schema: String::new(),
        });
        d.checks[0].expr = "char_length(`name`) > 1".into();
        d.comment = "Kunden – it's \\ ok".into();
        d.path.table = "clients".into();
        assert_eq!(
            alter(&t, &d, Dialect::MySql),
            vec![
                "ALTER TABLE `customers`\n  \
                 DROP CONSTRAINT `chk_name`,\n  \
                 DROP PRIMARY KEY,\n  \
                 CHANGE COLUMN `email` `mail` varchar(255) NOT NULL,\n  \
                 ADD PRIMARY KEY (`id`, `name`),\n  \
                 ADD FULLTEXT INDEX `ix_note` (`note`),\n  \
                 ADD CONSTRAINT `chk_name` CHECK (char_length(`name`) > 1),\n  \
                 COMMENT = 'Kunden – it''s \\\\ ok'"
                    .to_string(),
                "ALTER TABLE `customers`\n  ADD CONSTRAINT `fk_name` FOREIGN KEY (`name`) REFERENCES `people` (`name`) \
                 ON DELETE CASCADE ON UPDATE RESTRICT"
                    .to_string(),
                "RENAME TABLE `customers` TO `clients`".to_string(),
            ]
        );
        // Removing the foreign key again: dropped before the main ALTER.
        let mut with_fk = t.clone();
        with_fk.foreign_keys = d.foreign_keys.clone();
        let back = TableDesign::from_table(&t);
        assert_eq!(
            alter(&with_fk, &back, Dialect::MySql),
            vec!["ALTER TABLE `customers`\n  DROP FOREIGN KEY `fk_name`".to_string()]
        );
    }

    #[test]
    fn tsql_uses_one_statement_per_change() {
        let t = customers("dbo");
        let mut d = TableDesign::from_table(&t);
        let name = position(&d, "name");
        d.columns[name].column.name = "full_name".into();
        d.columns[name].column.nullable = true;
        d.columns.remove(position(&d, "note"));
        d.columns.push(DesignColumn {
            was: None,
            column: col("phone", "nvarchar(30)", true),
        });
        d.foreign_keys.push(ForeignKeyInfo {
            name: "fk_x".into(),
            columns: vec!["phone".into()],
            ref_table: "phones".into(),
            ref_columns: vec!["no".into()],
            on_delete: "RESTRICT".into(),
            on_update: String::new(),
            ref_schema: String::new(),
        });
        assert_eq!(
            alter(&t, &d, Dialect::MsSql),
            vec![
                "ALTER TABLE [dbo].[customers] DROP COLUMN [note]".to_string(),
                "EXEC sp_rename N'dbo.customers.name', N'full_name', N'COLUMN'".to_string(),
                "ALTER TABLE [dbo].[customers] ALTER COLUMN [full_name] varchar(100) NULL".to_string(),
                "ALTER TABLE [dbo].[customers] ADD [phone] nvarchar(30) NULL".to_string(),
                "ALTER TABLE [dbo].[customers] ADD CONSTRAINT [fk_x] FOREIGN KEY ([phone]) \
                 REFERENCES [dbo].[phones] ([no]) ON DELETE NO ACTION"
                    .to_string(),
            ]
        );
    }

    /// SQL Server: a default is a named constraint; it goes before the column changes and comes
    /// back afterwards. Comments are extended properties.
    #[test]
    fn tsql_defaults_and_comments() {
        let mut t = customers("dbo");
        let name = t.columns.iter().position(|c| c.name == "name").unwrap_or(0);
        t.columns[name].default = "N'?'".into();
        t.columns[name].default_name = "DF_name".into();
        let mut d = TableDesign::from_table(&t);
        let n = position(&d, "name");
        // Wider type: the default must go first and come back.
        d.columns[n].column.ty = "varchar(200)".into();
        let e = position(&d, "email");
        d.columns[e].column.default = "N'x@y'".into();
        d.columns[e].column.comment = "Mail 'address'".into();
        d.comment = "Kunden".into();
        assert_eq!(
            alter(&t, &d, Dialect::MsSql),
            vec![
                "ALTER TABLE [dbo].[customers] ADD DEFAULT N'x@y' FOR [email]".to_string(),
                "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Mail ''address''', \
                 @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'customers', \
                 @level2type = N'COLUMN', @level2name = N'email'"
                    .to_string(),
                "ALTER TABLE [dbo].[customers] DROP CONSTRAINT [DF_name]".to_string(),
                "ALTER TABLE [dbo].[customers] ALTER COLUMN [name] varchar(200) NOT NULL".to_string(),
                "ALTER TABLE [dbo].[customers] ADD CONSTRAINT [DF_name] DEFAULT N'?' FOR [name]".to_string(),
                "EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Kunden', \
                 @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'customers'"
                    .to_string(),
            ]
        );
        // Removing the column drops its default first.
        let mut d = TableDesign::from_table(&t);
        d.columns.remove(position(&d, "name"));
        assert_eq!(
            alter(&t, &d, Dialect::MsSql),
            vec![
                "ALTER TABLE [dbo].[customers] DROP CONSTRAINT [DF_name]".to_string(),
                "ALTER TABLE [dbo].[customers] DROP COLUMN [name]".to_string(),
            ]
        );
        // What SQL Server cannot do is a problem, not a silent no-op.
        let mut d = TableDesign::from_table(&t);
        let id = position(&d, "id");
        d.columns[id].column.auto = false;
        d.columns.swap(1, 2);
        let p = alter_problems(&t, &d, Dialect::MsSql);
        assert!(p.contains(&Problem::IdentityChange("id".into())), "{p:?}");
        assert!(p.contains(&Problem::ColumnOrder), "{p:?}");
        assert!(alter_problems(&t, &d, Dialect::MySql).is_empty());
    }

    #[test]
    fn columns_keep_on_update_generated_and_collation() {
        let c = ColumnInfo {
            default: "current_timestamp()".into(),
            on_update: "current_timestamp()".into(),
            ..col("changed", "timestamp", false)
        };
        assert_eq!(
            column_def(&c, Dialect::MySql),
            "`changed` timestamp NOT NULL DEFAULT current_timestamp() ON UPDATE current_timestamp()"
        );
        let g = ColumnInfo {
            generated: "`a` + `b`".into(),
            stored: true,
            ..col("sum", "int", true)
        };
        assert_eq!(
            column_def(&g, Dialect::MySql),
            "`sum` int GENERATED ALWAYS AS (`a` + `b`) STORED"
        );
        let t = ColumnInfo {
            collation: "utf8mb4_bin".into(),
            comment: "a 'b'".into(),
            ..col("code", "varchar(10)", false)
        };
        assert_eq!(
            column_def(&t, Dialect::MySql),
            "`code` varchar(10) COLLATE utf8mb4_bin NOT NULL COMMENT 'a ''b'''"
        );
        // Only plain names go in bare.
        let bad = ColumnInfo {
            collation: "x; DROP TABLE t".into(),
            ..col("c", "int", true)
        };
        assert_eq!(column_def(&bad, Dialect::MySql), "`c` int NULL");
    }

    #[test]
    fn new_tables_and_other_ddl() {
        let mut d = TableDesign::new_table(ObjectPath::new("shop", "", "tags"));
        assert!(problems(&d, Dialect::MySql).contains(&Problem::NoColumns));
        d.columns.push(DesignColumn {
            was: None,
            column: ColumnInfo {
                pk: true,
                auto: true,
                ..col("id", "int", false)
            },
        });
        d.columns.push(DesignColumn {
            was: None,
            column: col("label", "varchar(50)", false),
        });
        d.indexes.push(IndexInfo {
            name: "uq_label".into(),
            columns: vec!["label".into()],
            unique: true,
            ..IndexInfo::default()
        });
        assert!(
            problems(&d, Dialect::MySql).is_empty(),
            "{:?}",
            problems(&d, Dialect::MySql)
        );
        assert_eq!(
            create_design(&d, Dialect::MySql),
            vec![
                "CREATE TABLE `tags` (\n  \
                 `id` int NOT NULL AUTO_INCREMENT,\n  \
                 `label` varchar(50) NOT NULL,\n  \
                 PRIMARY KEY (`id`),\n  \
                 UNIQUE INDEX `uq_label` (`label`)\n) \
                 ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci"
                    .to_string()
            ]
        );
        assert_eq!(
            create_design(&d, Dialect::MsSql).last().map(String::as_str),
            Some("CREATE UNIQUE INDEX [uq_label] ON [tags] ([label])")
        );
        let p = ObjectPath::new("shop", "", "tags");
        assert_eq!(truncate_table(&p, Dialect::MySql), "TRUNCATE TABLE `tags`");
        assert_eq!(drop_table(&p, Dialect::MySql), "DROP TABLE `tags`");
        assert_eq!(
            rename_table(&p, "labels", Dialect::MySql),
            "RENAME TABLE `tags` TO `labels`"
        );
        assert_eq!(
            create_database("shop`x", "utf8mb4", "utf8mb4_unicode_ci", Dialect::MySql),
            "CREATE DATABASE `shop``x` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        );
        assert_eq!(drop_database("old", Dialect::MsSql), "DROP DATABASE [old]");
    }

    #[test]
    fn problems_name_what_the_server_would_refuse() {
        let mut d = TableDesign::from_table(&customers(""));
        d.columns[1].column.name = "ID".into(); // duplicate (case-insensitive)
        d.columns[2].column.ty = String::new();
        d.columns[0].column.pk = false; // auto column without a key
        d.indexes.push(IndexInfo {
            name: "uq_email".into(),
            columns: vec!["nope".into()],
            ..IndexInfo::default()
        });
        let p = problems(&d, Dialect::MySql);
        assert!(p.contains(&Problem::DuplicateColumn("ID".into())), "{p:?}");
        assert!(p.contains(&Problem::ColumnWithoutType("name".into())));
        assert!(p.contains(&Problem::AutoNeedsKey("id".into())));
        assert!(p.contains(&Problem::DuplicateIndex("uq_email".into())));
        assert!(p.contains(&Problem::UnknownColumn {
            owner: "uq_email".into(),
            column: "nope".into()
        }));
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
fn split_tsql_keeps_blocks_variables_and_modules_together() {
    // BEGIN…END and CASE…END hold their `;`; BEGIN TRAN is no block.
    let src = "BEGIN TRAN; IF 1 = 1 BEGIN UPDATE t SET a = 1; DELETE FROM u; END; \
               SELECT CASE WHEN a = 1 THEN 'x' END FROM t; COMMIT";
    assert_eq!(
        texts(src, Dialect::MsSql),
        vec![
            "BEGIN TRAN",
            "IF 1 = 1 BEGIN UPDATE t SET a = 1; DELETE FROM u; END",
            "SELECT CASE WHEN a = 1 THEN 'x' END FROM t",
            "COMMIT"
        ]
    );
    // Variables live for the batch: a batch with DECLARE runs as one.
    let src = "DECLARE @x int = 1;\nSELECT @x;\nGO\nSELECT 1; SELECT 2";
    assert_eq!(
        texts(src, Dialect::MsSql),
        vec!["DECLARE @x int = 1;\nSELECT @x;", "SELECT 1", "SELECT 2"]
    );
    // A procedure body runs to the end of its batch.
    let src = "CREATE OR ALTER PROCEDURE p AS\nSET NOCOUNT ON;\nSELECT 1;\nGO\nEXEC p;";
    assert_eq!(
        texts(src, Dialect::MsSql),
        vec!["CREATE OR ALTER PROCEDURE p AS\nSET NOCOUNT ON;\nSELECT 1;", "EXEC p"]
    );
    // MySQL is unchanged by this.
    assert_eq!(
        texts("SELECT 1; DECLARE x", Dialect::MySql),
        vec!["SELECT 1", "DECLARE x"]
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
fn split_tsql_declare_holds_only_what_follows_and_go_counts() {
    // Statements before a DECLARE do not need its variables: they may run on their own.
    assert_eq!(
        texts("SELECT 1; DECLARE @x int; SELECT @x\nGO 3\nSELECT 2", Dialect::MsSql),
        vec!["SELECT 1", "DECLARE @x int; SELECT @x", "SELECT 2"]
    );
    // GO n repeats the whole batch, also when `;` split it into statements.
    let all = script::split_script(
        "SELECT 1; SELECT 2\nGO 3\nSELECT 3\ngo\n",
        Dialect::MsSql,
        &Default::default(),
        true,
    );
    let shape: Vec<String> = all
        .items
        .iter()
        .map(|i| match i {
            script::ScriptItem::Statement(_) => "st".to_string(),
            script::ScriptItem::BatchEnd { repeat } => format!("go{repeat}"),
        })
        .collect();
    assert_eq!(shape, vec!["st", "st", "go3", "st", "go1"]);
    // GOTO is no batch end.
    assert_eq!(
        texts("GOTO done; SELECT 1", Dialect::MsSql),
        vec!["GOTO done", "SELECT 1"]
    );
}

#[test]
fn split_keeps_mysql_executable_comments() {
    let src = "/*!40101 SET NAMES utf8mb4 */;\n-- note\n/* plain */;\nSELECT 1;\n/*M!100616 SET NOTE_VERBOSITY=0 */;";
    assert_eq!(
        texts(src, Dialect::MySql),
        vec![
            "/*!40101 SET NAMES utf8mb4 */",
            "SELECT 1",
            "/*M!100616 SET NOTE_VERBOSITY=0 */"
        ]
    );
    // What runs inside them is not checked: never read only.
    assert!(!is_read_only(
        "SELECT * FROM t /*!50000 INTO OUTFILE '/tmp/x' */",
        Dialect::MySql
    ));
    assert!(is_read_only("SELECT 1 /* INTO */", Dialect::MySql));
}

/// Split `src` in pieces of `chunk` bytes, as a file reader does.
fn split_in_pieces(src: &str, d: Dialect, chunk: usize) -> Vec<script::ScriptItem> {
    let mut out = Vec::new();
    let mut state = script::SplitState::default();
    let (mut base, mut fed) = (0usize, 0usize);
    while base < src.len() || fed < src.len() {
        let mut next = (fed + chunk).min(src.len());
        while !src.is_char_boundary(next) {
            next += 1;
        }
        fed = next;
        let eof = fed == src.len();
        let part = &src[base..fed];
        let r = script::split_script(part, d, &state, eof);
        for item in r.items {
            out.push(match item {
                script::ScriptItem::Statement(s) => script::ScriptItem::Statement(Statement {
                    range: s.range.start + base..s.range.end + base,
                    span: s.span.start + base..s.span.end + base,
                }),
                end => end,
            });
        }
        base += r.consumed;
        state = r.state;
        if eof {
            break;
        }
    }
    out
}

#[test]
fn split_in_pieces_equals_split_whole() {
    let mysql = "SET NAMES utf8mb4;\r\n/*!40101 SET @x = 1 */;\nINSERT INTO t VALUES ('a;b', \"c;\\\"d\"), (1, 'é;ü');\n\
                 -- comment ; here\nDELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT ';'; END$$\n\
                 DELIMITER ;\nDELIMITER ;;\nCREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN SET @a = 1; END;;\n\
                 DELIMITER ;\nCALL p();\n# hash comment ;\nSELECT 2";
    let tsql = "CREATE TABLE t (a int)\r\nGO\nINSERT INTO t VALUES (1); INSERT INTO t VALUES (N'x;y')\ngo 2\n\
                SELECT 1; DECLARE @x int = 1; SELECT @x;\nGO\nGOTO done;\nIF 1 = 1 BEGIN UPDATE t SET a = 1; END;\n\
                BEGIN TRAN; SELECT CASE WHEN a = 1 THEN 'x' END FROM t; COMMIT;\n\
                CREATE PROCEDURE p AS\nSET NOCOUNT ON;\nSELECT [a;b] FROM t; /* GO\n; */\nGO\nEXEC p;\nSELECT 'GO\n'";
    for (src, d) in [(mysql, Dialect::MySql), (tsql, Dialect::MsSql)] {
        let whole = script::split_script(src, d, &script::SplitState::default(), true).items;
        assert!(whole.len() >= 7, "{whole:?}");
        for chunk in [1, 2, 3, 7, 13, 4096] {
            assert_eq!(split_in_pieces(src, d, chunk), whole, "{d:?} in pieces of {chunk}");
        }
    }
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
