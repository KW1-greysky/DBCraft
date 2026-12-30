//! Engine tests against the demo session (in-memory driver, real worker threads).

use std::time::Duration;

use dbcraft_core::{ObjectPath, Outcome, Value};
use serde_json::{Value as Json, json};

use crate::{ConnState, LogKind, Reply, ReqState, Session, demo};

type T = Result<(), String>;

const WAIT: Duration = Duration::from_secs(10);

fn exec(s: &mut Session, id: &str, p: Json) -> Result<Json, String> {
    s.execute(id, &p).map_err(|e| format!("{id}: {e}"))
}

/// Run a command and wait for its request.
fn run(s: &mut Session, id: &str, p: Json) -> Result<Reply, String> {
    let r = exec(s, id, p)?;
    let req = r
        .get("request")
        .and_then(Json::as_u64)
        .ok_or(format!("{id}: no request in {r}"))?;
    match s.wait(req, WAIT).map_err(|e| e.0)? {
        ReqState::Done(reply) => Ok(reply.clone()),
        other => Err(format!("{id}: {other:?}")),
    }
}

fn statements(reply: Reply) -> Result<Vec<crate::StmtResult>, String> {
    match reply {
        Reply::Statements(s) => Ok(s),
        other => Err(format!("expected statements, got {other:?}")),
    }
}

#[test]
fn connect_browse_and_cache() -> T {
    let mut s = demo::session();
    exec(&mut s, "conn.connect", json!({"conn": 3}))?;
    s.settle(WAIT);
    assert!(matches!(s.conn_state(3), ConnState::Open(info) if info.demo && info.version.starts_with("SQL Server")));
    run(&mut s, "schema.databases", json!({"conn": 3}))?;
    assert_eq!(s.cache.databases.get(&3), Some(&vec!["ErpShop".to_string()]));
    run(
        &mut s,
        "schema.objects",
        json!({"conn": 3, "db": "ErpShop", "schema": "sales"}),
    )?;
    let objects = s.cache.objects.get(&(3, "ErpShop".to_string(), "sales".to_string()));
    assert_eq!(objects.map(|o| o.tables.len()), Some(2));
    run(
        &mut s,
        "table.describe",
        json!({"conn": 3, "db": "ErpShop", "schema": "dbo", "table": "orders"}),
    )?;
    assert!(s.table(3, &ObjectPath::new("ErpShop", "dbo", "orders")).is_some());
    exec(&mut s, "conn.disconnect", json!({"conn": 3}))?;
    assert!(s.cache.databases.is_empty() && !s.is_open(3));
    Ok(())
}

#[test]
fn a_request_opens_the_connection_by_itself() -> T {
    let mut s = demo::session();
    let reply = run(&mut s, "query.run", json!({"conn": 2, "sql": "SELECT 1"}))?;
    let list = statements(reply)?;
    assert!(
        matches!(&list[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.rows == vec![vec![Value::Int(1)]]))
    );
    assert!(s.is_open(2));
    Ok(())
}

#[test]
fn query_runs_all_or_the_statement_at_the_cursor_and_records_history() -> T {
    let mut s = demo::session();
    let sql = "SELECT id FROM orders LIMIT 2;\nSELECT id FROM customers LIMIT 3;";
    let all = statements(run(&mut s, "query.run", json!({"conn": 2, "sql": sql}))?)?;
    assert_eq!(all.len(), 2);
    let one = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 2, "sql": sql, "all": false, "cursor": 40}),
    )?)?;
    assert!(matches!(&one[..], [st] if st.sql.contains("customers")));
    assert_eq!(s.history.len(), 3);
    assert!(
        s.log
            .iter()
            .any(|l| l.kind == LogKind::Sent && l.text.contains("FROM customers"))
    );
    Ok(())
}

#[test]
fn errors_stop_the_rest_of_the_script() -> T {
    let mut s = demo::session();
    let list = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 2, "sql": "SELECT * FROM nope; SELECT 1;"}),
    )?)?;
    assert_eq!(list.len(), 1);
    assert!(list.first().is_some_and(|st| st.outcome.is_err()));
    Ok(())
}

#[test]
fn data_pages_use_the_key_order_and_the_filter() -> T {
    let mut s = demo::session();
    run(
        &mut s,
        "table.describe",
        json!({"conn": 2, "db": "shop", "table": "orders"}),
    )?;
    let r = exec(
        &mut s,
        "data.page",
        json!({"conn": 2, "db": "shop", "table": "orders", "page": 1, "pageSize": 50, "where": "status = 'paid'"}),
    )?;
    assert_eq!(
        r.get("sql").and_then(Json::as_str),
        Some("SELECT * FROM `orders` WHERE status = 'paid' ORDER BY `id` LIMIT 50 OFFSET 50")
    );
    let req = r.get("request").and_then(Json::as_u64).unwrap_or(0);
    let state = s.wait(req, WAIT).map_err(|e| e.0)?.clone();
    let ReqState::Done(reply) = state else {
        return Err(format!("{state:?}"));
    };
    let list = statements(reply)?;
    assert!(matches!(&list[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.rows.len() == 50)));
    Ok(())
}

#[test]
fn changes_are_parameterised_previewed_and_applied_in_a_transaction() -> T {
    let mut s = demo::session();
    let p = json!({
        "conn": 2, "db": "shop", "table": "orders",
        "changes": {
            "updates": [{"key": {"id": 7}, "set": {"note": "O'Brien"}}],
            "deletes": [{"key": {"id": 9}}]
        }
    });
    // Without a description the engine does not know the key.
    assert!(exec(&mut s, "data.preview", p.clone()).is_err());
    run(
        &mut s,
        "table.describe",
        json!({"conn": 2, "db": "shop", "table": "orders"}),
    )?;
    let prev = exec(&mut s, "data.preview", p.clone())?;
    assert_eq!(
        prev.get("statements"),
        Some(&json!([
            "UPDATE `orders` SET `note` = 'O''Brien' WHERE `id` = 7",
            "DELETE FROM `orders` WHERE `id` = 9"
        ]))
    );
    let list = statements(run(&mut s, "data.apply", p)?)?;
    let sqls: Vec<&str> = list.iter().map(|st| st.sql.as_str()).collect();
    assert_eq!(
        sqls,
        vec![
            "START TRANSACTION",
            "UPDATE `orders` SET `note` = ? WHERE `id` = ?",
            "DELETE FROM `orders` WHERE `id` = ?",
            "COMMIT"
        ]
    );
    // The log shows placeholders and the number of parameters, never the values.
    assert!(!s.log.iter().any(|l| l.text.contains("O'Brien")));
    Ok(())
}

#[test]
fn numbers_typed_as_text_are_sent_as_numbers_for_numeric_columns() -> T {
    let mut s = demo::session();
    run(
        &mut s,
        "table.describe",
        json!({"conn": 2, "db": "shop", "table": "orders"}),
    )?;
    let p = json!({"conn": 2, "db": "shop", "table": "orders", "changes": {
        "inserts": [{"customer_id": "42", "total": "19.90", "currency": "007"}]
    }});
    let prev = exec(&mut s, "data.preview", p)?;
    assert_eq!(
        prev.get("statements"),
        Some(&json!([
            "INSERT INTO `orders` (`customer_id`, `total`, `currency`) VALUES (42, 19.90, '007')"
        ]))
    );
    Ok(())
}

#[test]
fn production_changes_need_confirmation_and_keyless_tables_refuse() -> T {
    let mut s = demo::session();
    run(
        &mut s,
        "table.describe",
        json!({"conn": 1, "db": "shop", "table": "orders"}),
    )?;
    let p = json!({"conn": 1, "db": "shop", "table": "orders", "changes": {"deletes": [{"key": {"id": 1}}]}});
    assert!(exec(&mut s, "data.apply", p.clone()).is_err_and(|e| e.contains("Production")));
    let mut ok = p;
    ok["confirmed"] = json!(true);
    run(&mut s, "data.apply", ok)?;

    run(
        &mut s,
        "table.describe",
        json!({"conn": 2, "db": "shop", "table": "audit_log"}),
    )?;
    let p = json!({"conn": 2, "db": "shop", "table": "audit_log", "changes": {"deletes": [{"key": {"actor": "x"}}]}});
    assert!(exec(&mut s, "data.preview", p).is_err_and(|e| e.contains("no primary or unique key")));
    Ok(())
}

#[test]
fn unknown_columns_are_refused_before_anything_is_sent() -> T {
    let mut s = demo::session();
    run(
        &mut s,
        "table.describe",
        json!({"conn": 2, "db": "shop", "table": "orders"}),
    )?;
    let before = s.log.len();
    let p = json!({"conn": 2, "db": "shop", "table": "orders", "changes": {"updates": [{"key": {"id": 1}, "set": {"nope": 1}}]}});
    assert!(exec(&mut s, "data.apply", p).is_err_and(|e| e.contains("Unknown column")));
    assert_eq!(s.log.len(), before);
    Ok(())
}

#[test]
fn manual_transactions_open_and_close() -> T {
    let mut s = demo::session();
    // Connection 3 is marked production: writing needs a confirmation, reading does not.
    let upd = json!({"conn": 3, "sql": "UPDATE dbo.orders SET note = 'x' WHERE id = 1", "autocommit": false});
    let refused = exec(&mut s, "query.run", upd.clone());
    assert!(refused.is_err_and(|e| e.contains("confirm")));
    assert_eq!(s.open_tx.get(&(3, 0)), None, "nothing started");
    run(&mut s, "query.run", json!({"conn": 3, "sql": "SELECT 1"}))?;
    run(
        &mut s,
        "query.run",
        json!({"conn": 3, "sql": "UPDATE dbo.orders SET note = 'x'", "explain": true}),
    )?;
    let mut confirmed = upd;
    confirmed["confirmed"] = json!(true);
    let list = statements(run(&mut s, "query.run", confirmed)?)?;
    assert_eq!(list.first().map(|st| st.sql.as_str()), Some("BEGIN TRANSACTION"));
    assert_eq!(s.open_tx.get(&(3, 0)), Some(&true));
    run(&mut s, "tx.rollback", json!({"conn": 3}))?;
    assert_eq!(s.open_tx.get(&(3, 0)), Some(&false));
    assert!(exec(&mut s, "tx.commit", json!({"conn": 3})).is_err());
    Ok(())
}

#[test]
fn query_sessions_have_their_own_transactions_and_close_cleanly() -> T {
    let mut s = demo::session();
    let a = exec(&mut s, "session.new", json!({"conn": 3}))?;
    let b = exec(&mut s, "session.new", json!({"conn": 3}))?;
    let (a, b) = (a["session"].as_u64().unwrap_or(0), b["session"].as_u64().unwrap_or(0));
    assert!(a != 0 && b != 0 && a != b);
    run(
        &mut s,
        "query.run",
        json!({"conn": 3, "session": a, "sql": "UPDATE dbo.orders SET note = 'x' WHERE id = 1", "autocommit": false, "confirmed": true}),
    )?;
    assert_eq!(s.open_transactions(3), vec![a as u32]);
    // Session b and the main connection are not in that transaction.
    assert!(exec(&mut s, "tx.commit", json!({"conn": 3, "session": b})).is_err());
    assert!(exec(&mut s, "tx.commit", json!({"conn": 3})).is_err());
    run(&mut s, "tx.commit", json!({"conn": 3, "session": a}))?;
    assert!(s.open_transactions(3).is_empty());
    // The main connection keeps working while a session is closed.
    exec(&mut s, "session.close", json!({"conn": 3, "session": a}))?;
    run(&mut s, "schema.databases", json!({"conn": 3}))?;
    assert!(exec(&mut s, "session.close", json!({"conn": 3, "session": 0})).is_err());
    Ok(())
}

#[test]
fn history_and_saved_queries_survive_a_restart() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let store = || crate::store::Store::new(dir.path().to_path_buf());
    let mut s = Session::load_from(store());
    let mut cfg = demo::connections().remove(1);
    cfg.demo = None;
    cfg.id = 0;
    exec(&mut s, "conn.save", json!({"config": cfg}))?;
    // A demo-backed connection with the same id answers queries in this test.
    if let Some(c) = s.conns.first_mut() {
        c.demo = Some("shop_staging".into());
    }
    run(&mut s, "query.run", json!({"conn": 1, "db": "shop", "sql": "SELECT 1"}))?;
    let r = exec(
        &mut s,
        "saved.save",
        json!({"conn": 1, "name": "Umsatz", "db": "shop", "sql": "SELECT SUM(total) FROM orders"}),
    )?;
    assert_eq!(r["id"], json!(1));
    exec(
        &mut s,
        "saved.save",
        json!({"id": 1, "conn": 1, "name": "Umsatz je Monat", "sql": "SELECT 2"}),
    )?;
    drop(s);
    let s = Session::load_from(store());
    assert_eq!(s.history.len(), 1);
    assert_eq!(s.history.first().map(|h| h.sql.as_str()), Some("SELECT 1"));
    assert_eq!(s.saved.len(), 1);
    assert_eq!(
        s.saved.first().map(|q| (q.name.as_str(), q.sql.as_str())),
        Some(("Umsatz je Monat", "SELECT 2"))
    );

    // Switching the history off deletes the file.
    let mut s = Session::load_from(store());
    exec(&mut s, "settings.set", json!({"keepHistory": false}))?;
    assert!(!dir.path().join("history.json").exists());
    exec(&mut s, "saved.delete", json!({"id": 1}))?;
    drop(s);
    let s = Session::load_from(store());
    assert!(s.history.is_empty() && s.saved.is_empty());
    Ok(())
}

#[test]
fn explain_per_dialect() -> T {
    let mut s = demo::session();
    let my = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 2, "sql": "SELECT * FROM orders WHERE customer_id = 42", "explain": true}),
    )?)?;
    assert_eq!(my.first().map(|st| st.sql.starts_with("EXPLAIN ")), Some(true));
    let ms = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 3, "sql": "SELECT * FROM dbo.orders WHERE customer_id = 42", "explain": true}),
    )?)?;
    assert_eq!(ms.len(), 3);
    assert!(matches!(&ms[1].outcome, Ok(Outcome::Rows(r)) if r.columns.first().is_some_and(|c| c == "Operation")));
    Ok(())
}

#[test]
fn connections_can_be_saved_and_deleted() -> T {
    let mut s = Session::new();
    let mut cfg = demo::connections().remove(1);
    cfg.id = 0;
    let r = exec(&mut s, "conn.save", json!({"config": cfg}))?;
    assert_eq!(r.get("id"), Some(&json!(1)));
    let list = exec(&mut s, "conn.list", json!({}))?;
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    assert!(!list.to_string().contains("password\""));
    exec(&mut s, "conn.delete", json!({"conn": 1}))?;
    assert!(s.conns.is_empty());
    let mut bad = demo::connections().remove(0);
    bad.name = " ".into();
    assert!(exec(&mut s, "conn.save", json!({"config": bad})).is_err());
    Ok(())
}

fn closed_port_config(kind: dbcraft_core::DbKind) -> dbcraft_core::ConnConfig {
    let mut cfg = dbcraft_core::ConnConfig::new(0, "Real", kind, "127.0.0.1", "u");
    // Port 1 is closed on any normal machine: connecting fails at once.
    cfg.port = 1;
    cfg
}

#[test]
fn without_a_saved_password_the_engine_asks_instead_of_guessing() -> T {
    let mut s = Session::new();
    exec(
        &mut s,
        "conn.save",
        json!({"config": closed_port_config(dbcraft_core::DbKind::MySql)}),
    )?;
    let r = exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    assert_eq!(r.get("state"), Some(&json!("waiting")));
    assert!(s.events.contains(&crate::Event::NeedPassword(1)));
    assert_eq!(s.conn_state(1), &ConnState::Closed);
    // With a password it really tries – and reports the refused connection.
    exec(&mut s, "conn.connect", json!({"conn": 1, "password": "pw"}))?;
    s.settle(WAIT);
    assert!(
        matches!(s.conn_state(1), ConnState::Failed(e) if !e.contains("pw")),
        "{:?}",
        s.conn_state(1)
    );
    Ok(())
}

#[test]
fn sql_server_really_connects_and_an_incomplete_ssh_tunnel_is_refused() -> T {
    let mut s = Session::new();
    exec(
        &mut s,
        "conn.save",
        json!({"config": closed_port_config(dbcraft_core::DbKind::MsSql)}),
    )?;
    exec(&mut s, "conn.connect", json!({"conn": 1, "password": "x"}))?;
    s.settle(WAIT);
    // The SQL Server driver tries for real: the closed port is refused, the password never shown.
    assert!(
        matches!(s.conn_state(1), ConnState::Failed(e) if !e.contains("M5") && !e.contains("\"x\"")),
        "{:?}",
        s.conn_state(1)
    );
    let mut ssh = closed_port_config(dbcraft_core::DbKind::MySql);
    ssh.ssh = Some(dbcraft_core::SshConfig::default());
    // Saving refuses it; a file edited by hand still must not get far.
    assert!(exec(&mut s, "conn.save", json!({"config": ssh})).is_err());
    ssh.id = 2;
    s.conns.push(ssh);
    exec(&mut s, "conn.connect", json!({"conn": 2, "password": "x"}))?;
    s.settle(WAIT);
    assert!(
        matches!(s.conn_state(2), ConnState::Failed(e) if e.contains("host and user")),
        "{:?}",
        s.conn_state(2)
    );
    Ok(())
}

#[test]
fn testing_unsaved_settings_answers_as_a_request() -> T {
    let mut s = Session::new();
    let mut cfg = demo::connections().remove(2);
    cfg.id = 0;
    let reply = run(&mut s, "conn.test", json!({"config": cfg}))?;
    assert!(matches!(reply, Reply::Tested(info) if info.version.starts_with("SQL Server")));
    assert!(s.conns.is_empty(), "testing saves nothing");
    let r = exec(
        &mut s,
        "conn.test",
        json!({"config": closed_port_config(dbcraft_core::DbKind::MySql), "password": "x"}),
    )?;
    let req = r.get("request").and_then(Json::as_u64).unwrap_or(0);
    assert!(matches!(s.wait(req, WAIT).map_err(|e| e.0)?, ReqState::Failed(_)));
    Ok(())
}

#[test]
fn connections_and_vault_passwords_survive_a_restart() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let store = || crate::store::Store::new(dir.path().to_path_buf());
    let mut s = Session::load_from(store());
    exec(&mut s, "vault.create", json!({"master": "correct horse"}))?;
    exec(&mut s, "settings.set", json!({"passwordStore": "vault"}))?;
    exec(
        &mut s,
        "conn.save",
        json!({"config": closed_port_config(dbcraft_core::DbKind::MariaDb), "password": "s3cret"}),
    )?;
    assert!(s.log.iter().any(|l| l.text.contains("vault")), "saved in the vault");
    for f in ["connections.json", "settings.json", "vault.json"] {
        let text = std::fs::read_to_string(dir.path().join(f)).map_err(|e| e.to_string())?;
        assert!(!text.contains("s3cret"), "{f} must not contain the password");
    }

    // Restart: the connection is there, the vault is locked.
    let mut again = Session::load_from(store());
    assert_eq!(again.conns.len(), 1);
    exec(&mut again, "conn.connect", json!({"conn": 1}))?;
    assert!(again.events.contains(&crate::Event::VaultLocked(1)));
    assert!(exec(&mut again, "vault.unlock", json!({"master": "wrong horse"})).is_err());
    exec(&mut again, "vault.unlock", json!({"master": "correct horse"}))?;
    let r = exec(&mut again, "conn.connect", json!({"conn": 1}))?;
    assert_eq!(r.get("state"), Some(&json!("connecting")), "the saved password is used");

    // Deleting the connection deletes its saved password too.
    exec(&mut again, "conn.delete", json!({"conn": 1}))?;
    let text = std::fs::read_to_string(dir.path().join("vault.json")).map_err(|e| e.to_string())?;
    assert!(!text.contains("mariadb://"), "{text}");
    Ok(())
}

#[test]
fn a_damaged_connection_file_is_never_overwritten() -> T {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    std::fs::write(dir.path().join("connections.json"), "{broken").map_err(|e| e.to_string())?;
    let mut s = Session::load_from(crate::store::Store::new(dir.path().to_path_buf()));
    assert!(s.load_error.is_some());
    let r = exec(
        &mut s,
        "conn.save",
        json!({"config": closed_port_config(dbcraft_core::DbKind::MySql)}),
    );
    assert!(r.is_err_and(|e| e.contains("could not be read")));
    assert!(s.conns.is_empty());
    let text = std::fs::read_to_string(dir.path().join("connections.json")).map_err(|e| e.to_string())?;
    assert_eq!(text, "{broken");
    Ok(())
}

#[test]
fn designer_previews_checks_and_needs_confirmation_for_destructive_ddl() -> T {
    let mut s = demo::session();
    exec(&mut s, "conn.connect", json!({"conn": 2}))?;
    s.settle(WAIT);
    let table = json!({"conn": 2, "db": "shop", "table": "customers"});
    run(&mut s, "table.describe", table.clone())?;
    let t = s
        .table(2, &ObjectPath::new("shop", "", "customers"))
        .cloned()
        .ok_or("described")?;
    let mut design = dbcraft_core::TableDesign::from_table(&t);
    if let Some(c) = design.columns.iter_mut().find(|c| c.column.name == "first_name") {
        c.column.name = "given_name".into();
    }
    let mut p = table.clone();
    p["design"] = serde_json::to_value(&design).map_err(|e| e.to_string())?;
    p["preview"] = json!(true);
    let r = exec(&mut s, "table.alter", p.clone())?;
    let sql = r["statements"][0].as_str().unwrap_or_default();
    assert!(sql.contains("CHANGE COLUMN `first_name` `given_name`"), "{r}");
    assert_eq!(r["problems"], json!([]));

    // A design the server would refuse: no run, problems in words.
    design.columns.clear();
    p["design"] = serde_json::to_value(&design).map_err(|e| e.to_string())?;
    p["preview"] = json!(false);
    let e = exec(&mut s, "table.alter", p).err().unwrap_or_default();
    assert!(e.contains("at least one column"), "{e}");

    // Dropping and emptying always need confirmed: true; then they run and the cache reloads.
    assert!(exec(&mut s, "table.drop", table.clone()).is_err_and(|e| e.contains("confirmed")));
    assert!(exec(&mut s, "db.drop", json!({"conn": 2, "name": "shop"})).is_err_and(|e| e.contains("confirmed")));
    let mut ok = table.clone();
    ok["confirmed"] = json!(true);
    let list = statements(run(&mut s, "table.truncate", ok)?)?;
    assert_eq!(
        list.first().map(|st| st.sql.as_str()),
        Some("TRUNCATE TABLE `customers`")
    );
    assert!(
        s.table(2, &ObjectPath::new("shop", "", "customers")).is_none(),
        "schema cache dropped after DDL"
    );
    Ok(())
}

/// Create, change, rename, empty and drop a table on a real server; the design survives a
/// round trip through describe.
#[test]
fn mysql_designer_round_trip() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    use dbcraft_core::{CheckInfo, ColumnInfo, DesignColumn, ForeignKeyInfo, IndexInfo, TableDesign};
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    let sql = |s: &mut Session, q: &str| run(s, "query.run", json!({"conn": 1, "db": db, "sql": q}));
    let _ = sql(&mut s, "DROP TABLE IF EXISTS dbc_tags, dbc_labels");
    let col = |name: &str, ty: &str| DesignColumn {
        was: None,
        column: ColumnInfo {
            name: name.into(),
            ty: ty.into(),
            nullable: true,
            ..ColumnInfo::default()
        },
    };
    let mut design = TableDesign::new_table(ObjectPath::new(&db, "", "dbc_tags"));
    design.columns = vec![
        DesignColumn {
            column: ColumnInfo {
                nullable: false,
                pk: true,
                auto: true,
                ..col("id", "int unsigned").column
            },
            ..col("id", "")
        },
        col("label", "varchar(50)"),
        col("note", "text"),
        col("customer_id", "int unsigned"),
    ];
    design.comment = "Tags – test".into();
    let create = json!({"conn": 1, "design": design});
    let r = statements(run(&mut s, "table.create", create)?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");

    let table = json!({"conn": 1, "db": db, "table": "dbc_tags"});
    run(&mut s, "table.describe", table.clone())?;
    let t = s
        .table(1, &ObjectPath::new(&db, "", "dbc_tags"))
        .cloned()
        .ok_or("described")?;
    assert_eq!(t.comment, "Tags – test");

    // Drop the middle column, rename one, add one in between, a unique index, a foreign key
    // and a check, all in one go.
    let mut d = TableDesign::from_table(&t);
    d.columns.retain(|c| c.column.name != "note");
    if let Some(c) = d.columns.iter_mut().find(|c| c.column.name == "label") {
        c.column.name = "title".into();
        c.column.nullable = false;
        c.column.default = "''".into();
    }
    d.columns.insert(1, col("rank", "smallint"));
    d.indexes.push(IndexInfo {
        name: "uq_title".into(),
        columns: vec!["title".into()],
        unique: true,
        ..IndexInfo::default()
    });
    d.foreign_keys.push(ForeignKeyInfo {
        name: "fk_tags_customer".into(),
        columns: vec!["customer_id".into()],
        ref_table: "customers".into(),
        ref_columns: vec!["id".into()],
        on_delete: "SET NULL".into(),
        on_update: "CASCADE".into(),
        ref_schema: String::new(),
    });
    d.checks.push(CheckInfo {
        column: false,
        name: "chk_rank".into(),
        expr: "`rank` >= 0".into(),
    });
    let mut p = table.clone();
    p["design"] = serde_json::to_value(&d).map_err(|e| e.to_string())?;
    // A column goes (note): that deletes data and needs confirmed: true.
    assert!(exec(&mut s, "table.alter", p.clone()).is_err_and(|e| e.contains("confirm")));
    p["confirmed"] = json!(true);
    let r = statements(run(&mut s, "table.alter", p)?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    run(&mut s, "table.describe", table.clone())?;
    let t2 = s
        .table(1, &ObjectPath::new(&db, "", "dbc_tags"))
        .cloned()
        .ok_or("described again")?;
    let names: Vec<&str> = t2.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "rank", "title", "customer_id"]);
    assert!(t2.indexes.iter().any(|i| i.name == "uq_title" && i.unique));
    assert!(
        t2.foreign_keys
            .iter()
            .any(|f| f.name == "fk_tags_customer" && f.on_delete == "SET NULL" && f.on_update == "CASCADE"),
        "{:?}",
        t2.foreign_keys
    );
    assert!(t2.checks.iter().any(|c| c.name == "chk_rank"), "{:?}", t2.checks);
    // What was just applied is what the server now has: no further changes.
    let again = dbcraft_sql::ddl::alter(&t2, &TableDesign::from_table(&t2), dbcraft_sql::Dialect::MySql);
    assert!(again.is_empty(), "{again:?}");

    // Rename, empty, drop; each needs the right confirmation.
    let mut p = table.clone();
    p["name"] = json!("dbc_labels");
    statements(run(&mut s, "table.rename", p)?)?;
    let labels = json!({"conn": 1, "db": db, "table": "dbc_labels", "confirmed": true});
    let r = statements(run(&mut s, "table.truncate", labels.clone())?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    let r = statements(run(&mut s, "table.drop", labels)?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    let left = rows_of(sql(
        &mut s,
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_NAME IN ('dbc_tags', 'dbc_labels')",
    )?)?;
    assert_eq!(left, vec![vec![Value::Int(0)]]);

    // Databases (the test user may create dbcraft_scratch).
    let _ = run(
        &mut s,
        "db.drop",
        json!({"conn": 1, "name": "dbcraft_scratch", "confirmed": true}),
    );
    let r = statements(run(
        &mut s,
        "db.create",
        json!({"conn": 1, "name": "dbcraft_scratch", "charset": "utf8mb4", "collation": "utf8mb4_unicode_ci"}),
    )?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    run(&mut s, "schema.databases", json!({"conn": 1}))?;
    assert!(
        s.cache
            .databases
            .get(&1)
            .is_some_and(|d| d.iter().any(|x| x == "dbcraft_scratch"))
    );
    let r = statements(run(
        &mut s,
        "db.drop",
        json!({"conn": 1, "name": "dbcraft_scratch", "confirmed": true}),
    )?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    Ok(())
}

/// A query tab's open transaction holds a lock on the table: DDL on the main connection gives
/// up after the lock limit instead of waiting for hours, and the connection stays usable.
#[test]
fn mysql_ddl_does_not_hang_behind_an_open_transaction() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    let q = |sql: &str| json!({"conn": 1, "db": db, "sql": sql});
    let _ = run(&mut s, "query.run", q("DROP TABLE IF EXISTS dbc_lock"));
    run(
        &mut s,
        "query.run",
        q("CREATE TABLE dbc_lock (id INT PRIMARY KEY, a INT)"),
    )?;
    let tab = exec(&mut s, "session.new", json!({"conn": 1}))?["session"].clone();
    let mut p = q("SELECT * FROM dbc_lock");
    p["session"] = tab.clone();
    p["autocommit"] = json!(false);
    run(&mut s, "query.run", p)?;

    let table = json!({"conn": 1, "db": db, "table": "dbc_lock"});
    run(&mut s, "table.describe", table.clone())?;
    let t = s
        .table(1, &ObjectPath::new(&db, "", "dbc_lock"))
        .cloned()
        .ok_or("described")?;
    let mut d = dbcraft_core::TableDesign::from_table(&t);
    if let Some(c) = d.columns.iter_mut().find(|c| c.column.name == "a") {
        c.column.comment = "x".into();
    }
    let mut p = table.clone();
    p["design"] = serde_json::to_value(&d).map_err(|e| e.to_string())?;
    let req = exec(&mut s, "table.alter", p)?["request"].as_u64().ok_or("request")?;
    let started = std::time::Instant::now();
    let state = s.wait(req, Duration::from_secs(40)).map_err(|e| e.0)?.clone();
    assert!(started.elapsed() < Duration::from_secs(30), "gave up in time");
    let list = match state {
        ReqState::Done(r) => statements(r)?,
        other => return Err(format!("{other:?}")),
    };
    assert!(
        list.iter().any(|st| st
            .outcome
            .as_ref()
            .is_err_and(|e| e.message.to_lowercase().contains("lock"))),
        "{list:?}"
    );
    assert!(
        !list
            .iter()
            .any(|st| st.sql.starts_with("SET SESSION lock_wait_timeout")),
        "the engine's own statement is not shown"
    );
    // End the transaction; then the change goes through (described again: after DDL, even a
    // failed one, the engine loads the table anew).
    exec(&mut s, "tx.rollback", json!({"conn": 1, "session": tab}))?;
    s.settle(WAIT);
    run(&mut s, "table.describe", table.clone())?;
    let mut p = table.clone();
    p["design"] = serde_json::to_value(&d).map_err(|e| e.to_string())?;
    let list = statements(run(&mut s, "table.alter", p)?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    run(&mut s, "query.run", q("DROP TABLE dbc_lock"))?;
    Ok(())
}

/// Pages cut long values (the grid must not write them back cut); data.cell loads them in
/// full. BIT, JSON, TIME and DECIMAL survive a round trip through data.apply.
#[test]
fn mysql_long_values_and_special_types_round_trip() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    let q = |sql: &str| json!({"conn": 1, "db": db, "sql": sql});
    // TEXT holds at most 64 KB (the page limit): a MEDIUMTEXT scratch table for the long value.
    let long = "x".repeat(100_000);
    let _ = run(&mut s, "query.run", q("DROP TABLE IF EXISTS dbc_long"));
    run(
        &mut s,
        "query.run",
        q("CREATE TABLE dbc_long (id INT PRIMARY KEY, body MEDIUMTEXT NULL)"),
    )?;
    run(&mut s, "query.run", q("INSERT INTO dbc_long VALUES (1, NULL)"))?;
    let scratch = json!({"conn": 1, "db": db, "table": "dbc_long"});
    run(&mut s, "table.describe", scratch.clone())?;
    let mut p = scratch.clone();
    p["changes"] = json!({"updates": [{"key": {"id": 1}, "set": {"body": long}}]});
    let r = statements(run(&mut s, "data.apply", p)?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");

    let page = statements(run(&mut s, "data.page", scratch.clone())?)?;
    let rs = match page.first().map(|st| &st.outcome) {
        Some(Ok(Outcome::Rows(rs))) => rs.clone(),
        other => return Err(format!("{other:?}")),
    };
    assert!(rs.cells_cut, "the page cuts the long value");
    let mut p = scratch.clone();
    p["key"] = json!({"id": 1});
    p["column"] = json!("body");
    let full = rows_of(run(&mut s, "data.cell", p)?)?;
    assert_eq!(full, vec![vec![Value::Text(long.clone())]], "data.cell has it in full");
    run(&mut s, "query.run", q("DROP TABLE dbc_long"))?;
    let customers = json!({"conn": 1, "db": db, "table": "customers"});
    run(&mut s, "table.describe", customers.clone())?;

    // Special types through data.apply (values as the grid sends them: text).
    let blobs = json!({"conn": 1, "db": db, "table": "blobs"});
    run(&mut s, "table.describe", blobs.clone())?;
    let mut p = blobs.clone();
    p["changes"] = json!({"updates": [{"key": {"id": 2}, "set": {"flag": "1", "j": "{\"a\": 3}", "t": "-02:00:00"}}]});
    let r = statements(run(&mut s, "data.apply", p)?)?;
    assert!(r.iter().all(|st| st.outcome.is_ok()), "{r:?}");
    let back = rows_of(run(
        &mut s,
        "query.run",
        q("SELECT flag + 0, JSON_EXTRACT(j, '$.a'), t FROM blobs WHERE id = 2"),
    )?)?;
    let row = back.first().cloned().unwrap_or_default();
    assert_eq!(row.first(), Some(&Value::Int(1)), "{row:?}");
    assert_eq!(row.get(1).map(Value::display).as_deref(), Some("3"), "{row:?}");
    assert_eq!(row.get(2).map(Value::display).as_deref(), Some("-02:00:00"), "{row:?}");
    let mut p = customers.clone();
    p["changes"] = json!({"updates": [{"key": {"id": 3}, "set": {"balance": "99999999.99", "note": ""}}]});
    statements(run(&mut s, "data.apply", p)?)?;
    let dec = rows_of(run(
        &mut s,
        "query.run",
        q("SELECT balance FROM customers WHERE id = 3"),
    )?)?;
    assert_eq!(dec, vec![vec![Value::Dec("99999999.99".into())]]);
    // Back to the test data.
    run(
        &mut s,
        "query.run",
        q("UPDATE blobs SET flag = NULL, j = NULL, t = NULL WHERE id = 2"),
    )?;
    Ok(())
}

/// Connection settings and password from `DBCRAFT_TEST_MYSQL` (see `script/test-mariadb.sh`).
fn mysql_target() -> Result<Option<(dbcraft_core::ConnConfig, String, String)>, String> {
    let Some(url) = std::env::var("DBCRAFT_TEST_MYSQL").ok() else {
        eprintln!("skipped: DBCRAFT_TEST_MYSQL is not set (script/test-mariadb.sh test)");
        return Ok(None);
    };
    let rest = url.strip_prefix("mysql://").ok_or("bad url")?;
    let (auth, hostpart) = rest.split_once('@').ok_or("bad url")?;
    let (user, pass) = auth.split_once(':').ok_or("bad url")?;
    let (hostport, db) = hostpart.split_once('/').ok_or("bad url")?;
    let (host, port) = hostport.split_once(':').ok_or("bad url")?;
    let mut cfg = dbcraft_core::ConnConfig::new(0, "Test", dbcraft_core::DbKind::MariaDb, host, user);
    cfg.port = port.parse().map_err(|_| "bad port")?;
    cfg.database = db.into();
    cfg.tls = dbcraft_core::TlsMode::Required;
    Ok(Some((cfg, pass.to_string(), db.to_string())))
}

fn rows_of(reply: Reply) -> Result<Vec<Vec<Value>>, String> {
    match statements(reply)?.into_iter().last().map(|s| s.outcome) {
        Some(Ok(Outcome::Rows(r))) => Ok(r.rows),
        other => Err(format!("rows expected, got {other:?}")),
    }
}

#[test]
fn mysql_sessions_are_isolated_cancellable_and_take_delimiter_scripts() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    let a = exec(&mut s, "session.new", json!({"conn": 1}))?["session"].clone();
    let b = exec(&mut s, "session.new", json!({"conn": 1}))?["session"].clone();
    let q = |session: &Json, sql: &str| json!({"conn": 1, "session": session, "db": db, "sql": sql});

    // A changes inside a transaction; B does not see it until it is committed.
    let mut upd = q(&a, "UPDATE customers SET balance = 5.55 WHERE id = 1");
    upd["autocommit"] = json!(false);
    run(&mut s, "query.run", upd)?;
    let seen = rows_of(run(
        &mut s,
        "query.run",
        q(&b, "SELECT balance FROM customers WHERE id = 1"),
    )?)?;
    assert_eq!(seen, vec![vec![Value::Dec("12.50".into())]]);
    // Closing A without commit: the server rolls back.
    exec(&mut s, "session.close", json!({"conn": 1, "session": a}))?;
    let after = rows_of(run(
        &mut s,
        "query.run",
        q(&b, "SELECT balance FROM customers WHERE id = 1"),
    )?)?;
    assert_eq!(after, vec![vec![Value::Dec("12.50".into())]]);

    // Cancel a slow statement in B; the main connection answers meanwhile.
    let r = exec(&mut s, "query.run", q(&b, "SELECT SLEEP(20)"))?;
    let slow = r["request"].as_u64().unwrap_or(0);
    let start = std::time::Instant::now();
    run(&mut s, "schema.databases", json!({"conn": 1}))?;
    exec(&mut s, "query.cancel", json!({"request": slow}))?;
    s.wait(slow, WAIT).map_err(|e| e.0)?;
    assert!(
        start.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );

    // A procedure script with DELIMITER.
    let script = "DROP PROCEDURE IF EXISTS dbc_tmp;\nDELIMITER //\nCREATE PROCEDURE dbc_tmp() BEGIN SELECT 41 + 1 AS x; END//\nDELIMITER ;\nCALL dbc_tmp();\nDROP PROCEDURE dbc_tmp;";
    let list = statements(run(&mut s, "query.run", q(&b, script))?)?;
    assert_eq!(list.len(), 4, "{list:?}");
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    assert!(matches!(&list[2].outcome, Ok(Outcome::Rows(r)) if r.rows == vec![vec![Value::Int(42)]]));
    Ok(())
}

/// End to end against a real MariaDB (runs only with `DBCRAFT_TEST_MYSQL`, see
/// `script/test-mariadb.sh test`).
#[test]
fn mysql_engine_end_to_end() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    let db = db.as_str();
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    assert!(matches!(s.conn_state(1), ConnState::Open(i) if i.tls.is_some() && !i.tls_verified && !i.demo));
    run(&mut s, "schema.databases", json!({"conn": 1}))?;
    assert!(s.cache.databases.get(&1).is_some_and(|d| d.iter().any(|x| x == db)));
    run(
        &mut s,
        "table.describe",
        json!({"conn": 1, "db": db, "table": "customers"}),
    )?;
    let page = run(
        &mut s,
        "data.page",
        json!({"conn": 1, "db": db, "table": "customers", "pageSize": 2}),
    )?;
    assert!(matches!(&statements(page)?[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.rows.len() == 2)));
    // Apply a change in one transaction, check it, put it back.
    let change = |balance: &str| {
        json!({"conn": 1, "db": db, "table": "customers",
               "changes": {"updates": [{"key": {"id": 2}, "set": {"balance": balance}}]}})
    };
    let list = statements(run(&mut s, "data.apply", change("7.77"))?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    let check = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 1, "db": db, "sql": "SELECT balance FROM customers WHERE id = 2"}),
    )?)?;
    assert!(
        matches!(&check[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.rows == vec![vec![Value::Dec("7.77".into())]]))
    );
    run(&mut s, "data.apply", change("0.00"))?;

    // A new row with only the required columns: id (AUTO_INCREMENT), balance and created_at
    // (defaults) come from the server.
    let email = "new-row@example.org";
    let insert = json!({"conn": 1, "db": db, "table": "customers",
        "changes": {"inserts": [{"email": email, "name": "Neu"}]}});
    let list = statements(run(&mut s, "data.apply", insert)?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    let check = statements(run(
        &mut s,
        "query.run",
        json!({"conn": 1, "db": db,
               "sql": format!("SELECT id > 0, balance, created_at IS NOT NULL FROM customers WHERE email = '{email}'")}),
    )?)?;
    let row = match check.first().map(|st| &st.outcome) {
        Some(Ok(Outcome::Rows(r))) => r.rows.first().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    assert_eq!(
        row,
        vec![Value::Int(1), Value::Dec("0.00".into()), Value::Int(1)],
        "{check:?}"
    );
    run(
        &mut s,
        "query.run",
        json!({"conn": 1, "db": db, "sql": format!("DELETE FROM customers WHERE email = '{email}'")}),
    )?;
    Ok(())
}

/// Connection settings and password from `DBCRAFT_TEST_MSSQL` (see `script/test-mssql.sh`).
fn mssql_target() -> Result<Option<(dbcraft_core::ConnConfig, String, String)>, String> {
    let Some(url) = std::env::var("DBCRAFT_TEST_MSSQL").ok() else {
        eprintln!("skipped: DBCRAFT_TEST_MSSQL is not set (script/test-mssql.sh test)");
        return Ok(None);
    };
    let rest = url.strip_prefix("mssql://").ok_or("bad url")?;
    let (auth, hostpart) = rest.rsplit_once('@').ok_or("bad url")?;
    let (user, pass) = auth.split_once(':').ok_or("bad url")?;
    let (hostport, db) = hostpart.split_once('/').ok_or("bad url")?;
    let (host, port) = hostport.split_once(':').ok_or("bad url")?;
    let mut cfg = dbcraft_core::ConnConfig::new(0, "Test", dbcraft_core::DbKind::MsSql, host, user);
    cfg.port = port.parse().map_err(|_| "bad port")?;
    cfg.database = db.into();
    cfg.tls = dbcraft_core::TlsMode::Required;
    Ok(Some((cfg, pass.to_string(), db.to_string())))
}

/// End to end against a real SQL Server (runs only with `DBCRAFT_TEST_MSSQL`): grid pages and
/// changes with schemas, identity and NULL, GO scripts with several results, the plan, DDL
/// behind an open transaction (lock limit, reset afterwards) and cancelling.
#[test]
fn mssql_engine_end_to_end() -> T {
    let Some((cfg, pass, db)) = mssql_target()? else {
        return Ok(());
    };
    let db = db.as_str();
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    assert!(matches!(s.conn_state(1), ConnState::Open(i) if i.tls.is_some() && !i.tls_verified && !i.demo));
    run(&mut s, "schema.databases", json!({"conn": 1}))?;
    assert!(s.cache.databases.get(&1).is_some_and(|d| d.iter().any(|x| x == db)));
    let q = |sql: &str| json!({"conn": 1, "db": db, "sql": sql});

    // Grid: pages, an update with NULL, an insert that leaves identity and defaults to the server.
    let customers = json!({"conn": 1, "db": db, "schema": "dbo", "table": "customers"});
    run(&mut s, "table.describe", customers.clone())?;
    let mut p = customers.clone();
    p["pageSize"] = json!(2);
    let page = statements(run(&mut s, "data.page", p)?)?;
    assert!(
        matches!(&page[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.rows.len() == 2)),
        "{page:?}"
    );
    let mut p = customers.clone();
    p["changes"] = json!({"updates": [{"key": {"id": 2}, "set": {"balance": "7.77", "note": null}}],
                          "inserts": [{"email": "neu@example.org", "name": "Neu"}]});
    let list = statements(run(&mut s, "data.apply", p)?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    let row = rows_of(run(
        &mut s,
        "query.run",
        q("SELECT balance, note FROM dbo.customers WHERE id = 2"),
    )?)?;
    assert_eq!(row, vec![vec![Value::Dec("7.77".into()), Value::Null]]);
    let row = rows_of(run(
        &mut s,
        "query.run",
        q(
            "SELECT CAST(CASE WHEN id > 3 THEN 1 ELSE 0 END AS int), balance FROM dbo.customers WHERE email = N'neu@example.org'",
        ),
    )?)?;
    assert_eq!(row, vec![vec![Value::Int(1), Value::Dec("0.00".into())]]);
    run(
        &mut s,
        "query.run",
        q("DELETE FROM dbo.customers WHERE email = N'neu@example.org'; \
           UPDATE dbo.customers SET balance = 0.00, note = N'Grüße, „Zitat“ & ''Apostroph''' WHERE id = 2"),
    )?;
    // Another schema.
    let orders = json!({"conn": 1, "db": db, "schema": "sales", "table": "orders"});
    run(&mut s, "table.describe", orders.clone())?;
    let mut p = orders.clone();
    p["changes"] = json!({"updates": [{"key": {"id": 2}, "set": {"total": "6.50"}}]});
    let list = statements(run(&mut s, "data.apply", p)?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    let row = rows_of(run(
        &mut s,
        "query.run",
        q("SELECT total FROM sales.orders WHERE id = 2"),
    )?)?;
    assert_eq!(row, vec![vec![Value::Dec("6.5000".into())]]);
    run(
        &mut s,
        "query.run",
        q("UPDATE sales.orders SET total = 5.00 WHERE id = 2"),
    )?;

    // A script with GO: variables live in their batch, every result comes back.
    let list = statements(run(
        &mut s,
        "query.run",
        q(
            "DECLARE @n int = 2;\nSELECT @n AS n;\nSELECT 3 AS m\nGO\nSELECT 4 AS k;\nUPDATE sales.orders SET total = total WHERE id < 3",
        ),
    )?)?;
    let kinds: Vec<String> = list
        .iter()
        .map(|st| match &st.outcome {
            Ok(Outcome::Rows(r)) => format!("rows {:?}", r.rows),
            Ok(Outcome::Affected { rows }) => format!("affected {rows}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["rows [[Int(2)]]", "rows [[Int(3)]]", "rows [[Int(4)]]", "affected 2"],
        "{list:?}"
    );
    // The estimated plan comes as rows.
    let mut p = q("SELECT * FROM dbo.customers WHERE id = 1");
    p["explain"] = json!(true);
    let list = statements(run(&mut s, "query.run", p)?)?;
    assert!(
        list.iter()
            .any(|st| matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.columns.iter().any(|c| c == "StmtText"))),
        "{list:?}"
    );

    // DDL behind another session's open transaction gives up after the lock limit; afterwards
    // the main connection waits for locks as before (limit reset).
    let _ = run(&mut s, "query.run", q("DROP TABLE IF EXISTS dbo.dbc_lock"));
    run(
        &mut s,
        "query.run",
        q("CREATE TABLE dbo.dbc_lock (id int PRIMARY KEY, a int NULL)"),
    )?;
    let tab = exec(&mut s, "session.new", json!({"conn": 1}))?["session"].clone();
    let mut p = q("INSERT INTO dbo.dbc_lock VALUES (1, 1)");
    p["session"] = tab.clone();
    p["autocommit"] = json!(false);
    run(&mut s, "query.run", p)?;
    let table = json!({"conn": 1, "db": db, "schema": "dbo", "table": "dbc_lock"});
    run(&mut s, "table.describe", table.clone())?;
    let t = s
        .table(1, &ObjectPath::new(db, "dbo", "dbc_lock"))
        .cloned()
        .ok_or("described")?;
    let mut d = dbcraft_core::TableDesign::from_table(&t);
    if let Some(c) = d.columns.iter_mut().find(|c| c.column.name == "a") {
        c.column.ty = "bigint".into();
    }
    let mut p = table.clone();
    p["design"] = serde_json::to_value(&d).map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    let list = statements(run(&mut s, "table.alter", p.clone())?)?;
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(
        list.iter().any(|st| st
            .outcome
            .as_ref()
            .is_err_and(|e| e.message.to_lowercase().contains("lock"))),
        "{list:?}"
    );
    assert!(
        !list.iter().any(|st| st.sql.starts_with("SET LOCK_TIMEOUT")),
        "the engine's own statements are not shown: {list:?}"
    );
    let limit = rows_of(run(&mut s, "query.run", q("SELECT @@LOCK_TIMEOUT"))?)?;
    assert_eq!(limit, vec![vec![Value::Int(-1)]], "reset after the failed DDL");
    exec(&mut s, "tx.rollback", json!({"conn": 1, "session": tab}))?;
    s.settle(WAIT);
    run(&mut s, "table.describe", table.clone())?;
    let list = statements(run(&mut s, "table.alter", p)?)?;
    assert!(list.iter().all(|st| st.outcome.is_ok()), "{list:?}");
    let limit = rows_of(run(&mut s, "query.run", q("SELECT @@LOCK_TIMEOUT"))?)?;
    assert_eq!(limit, vec![vec![Value::Int(-1)]], "reset after the DDL");
    run(&mut s, "query.run", q("DROP TABLE dbo.dbc_lock"))?;

    // Cancel a slow statement in a query tab; the tab goes on afterwards.
    let mut p = q("WAITFOR DELAY '00:00:20'");
    p["session"] = tab.clone();
    let slow = exec(&mut s, "query.run", p)?["request"].as_u64().unwrap_or(0);
    std::thread::sleep(Duration::from_millis(300));
    let start = std::time::Instant::now();
    exec(&mut s, "query.cancel", json!({"request": slow}))?;
    s.wait(slow, WAIT).map_err(|e| e.0)?;
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    let mut p = q("SELECT 5");
    p["session"] = tab.clone();
    assert_eq!(rows_of(run(&mut s, "query.run", p)?)?, vec![vec![Value::Int(5)]]);
    Ok(())
}

#[test]
fn cancelling_marks_the_request() -> T {
    let mut s = demo::session();
    // A scan of the large table gives the cancel a chance; either way the request ends.
    let r = exec(
        &mut s,
        "query.run",
        json!({"conn": 2, "sql": "SELECT * FROM audit_log WHERE actor = 'nobody'"}),
    )?;
    let req = r.get("request").and_then(Json::as_u64).unwrap_or(0);
    exec(&mut s, "query.cancel", json!({"request": req}))?;
    let state = s.wait(req, WAIT).map_err(|e| e.0)?.clone();
    assert!(matches!(state, ReqState::Done(_)));
    let get = exec(&mut s, "request.get", json!({"request": req}))?;
    assert_eq!(get.get("state"), Some(&json!("done")));
    assert_eq!(get.get("demo"), Some(&json!(true)));
    Ok(())
}

#[test]
fn every_command_is_listed_once() {
    let mut ids: Vec<&str> = crate::COMMANDS.iter().map(|c| c.id).collect();
    ids.sort_unstable();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n);
}

/// The whole SSH flow through the engine against the in-process SSH server: unknown host key
/// → trust → password asked → wrong password asked again → tunnel up (the database behind it
/// is closed, which the message says).
#[test]
fn ssh_tunnel_asks_for_host_key_and_password() -> T {
    use dbcraft_driver::testing;
    let Some(srv) = testing::start() else {
        return Err("test SSH server did not start".into());
    };
    let mut s = Session::new();
    let mut cfg = closed_port_config(dbcraft_core::DbKind::MariaDb);
    cfg.ssh = Some(dbcraft_core::SshConfig {
        host: "127.0.0.1".into(),
        port: srv.port,
        user: testing::USER.into(),
        auth: dbcraft_core::SshAuth::Password,
        key_file: String::new(),
    });
    exec(&mut s, "conn.save", json!({"config": cfg, "password": "pw"}))?;
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    let key = s.events.iter().find_map(|e| match e {
        crate::Event::SshHostKey {
            conn: 1,
            fingerprint,
            expected: None,
            ..
        } => Some(fingerprint.clone()),
        _ => None,
    });
    assert_eq!(key.as_deref(), Some(srv.fingerprint.as_str()), "{:?}", s.events);
    // Only the fingerprint the server showed can be trusted.
    let host = json!({"host": "127.0.0.1", "port": srv.port});
    let mut wrong = host.clone();
    wrong["fingerprint"] = json!("SHA256:nope");
    assert!(exec(&mut s, "ssh.trust", wrong).is_err());
    let mut right = host.clone();
    right["fingerprint"] = json!(srv.fingerprint);
    exec(&mut s, "ssh.trust", right)?;
    assert_eq!(
        s.known_hosts.fingerprint("127.0.0.1", srv.port),
        Some(srv.fingerprint.as_str())
    );

    s.events.clear();
    exec(&mut s, "conn.connect", json!({"conn": 1}))?;
    s.settle(WAIT);
    assert!(
        s.events.contains(&crate::Event::NeedSshSecret {
            conn: 1,
            passphrase: false,
            wrong: false
        }),
        "{:?}",
        s.events
    );
    s.events.clear();
    exec(&mut s, "conn.connect", json!({"conn": 1, "sshSecret": "nope"}))?;
    s.settle(WAIT);
    assert!(
        s.events.contains(&crate::Event::NeedSshSecret {
            conn: 1,
            passphrase: false,
            wrong: true
        }),
        "{:?}",
        s.events
    );
    exec(
        &mut s,
        "conn.connect",
        json!({"conn": 1, "sshSecret": testing::PASSWORD}),
    )?;
    s.settle(WAIT);
    match s.conn_state(1) {
        ConnState::Failed(m) => assert!(m.contains("SSH tunnel"), "{m}"),
        other => return Err(format!("expected a failed connection, got {other:?}")),
    }
    assert_eq!(srv.logins.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

/// The server drops a session (here: KILL from outside): the statement reports the lost
/// connection, the next one runs on a new connection; an open transaction is reported lost
/// and its COMMIT is not sent to the new connection.
#[test]
fn mysql_lost_connections_are_opened_again_without_repeating() -> T {
    let Some((cfg, pass, db)) = mysql_target()? else {
        return Ok(());
    };
    let mut killer = dbcraft_driver::connect(&cfg, Some(&pass)).map_err(|e| e.message)?;
    let mut s = Session::new();
    exec(&mut s, "conn.save", json!({"config": cfg, "password": pass}))?;
    let a = exec(&mut s, "session.new", json!({"conn": 1}))?["session"].clone();
    let q = |sql: &str| json!({"conn": 1, "session": a, "db": db, "sql": sql});
    let id_of = |s: &mut Session| -> Result<i64, String> {
        match rows_of(run(s, "query.run", q("SELECT CONNECTION_ID()"))?)?
            .first()
            .and_then(|r| r.first())
        {
            Some(Value::UInt(n)) => i64::try_from(*n).map_err(|e| e.to_string()),
            Some(Value::Int(n)) => Ok(*n),
            other => Err(format!("connection id: {other:?}")),
        }
    };
    let kill = |k: &mut Box<dyn dbcraft_driver::Connection>, id: i64| {
        k.execute(
            "",
            &format!("KILL {id}"),
            &[],
            &dbcraft_core::Limits::default(),
            &dbcraft_driver::CancelToken::new(),
        )
        .map(|_| ())
        .map_err(|e| e.message)
    };

    // Lost while idle: the next statement fails and says so; nothing is repeated.
    let first = id_of(&mut s)?;
    kill(&mut killer, first)?;
    let lost = statements(run(&mut s, "query.run", q("SELECT 1"))?)?;
    assert!(
        lost.iter().any(|st| st
            .outcome
            .as_ref()
            .is_err_and(|e| e.message.contains("repeats nothing"))),
        "{lost:?}"
    );
    // The next statement runs on a new connection.
    let second = id_of(&mut s)?;
    assert_ne!(first, second);
    assert!(
        s.events
            .iter()
            .any(|e| matches!(e, crate::Event::Notice(m) if m.contains("opened again")))
    );

    // With an open transaction: lost, reported, COMMIT not sent.
    let mut upd = q("UPDATE customers SET balance = balance WHERE id = 1");
    upd["autocommit"] = json!(false);
    run(&mut s, "query.run", upd)?;
    assert_eq!(s.open_tx.get(&(1, a.as_u64().unwrap_or(0) as u32)), Some(&true));
    kill(&mut killer, second)?;
    // The UPDATE itself is part of the transaction: a statement in it fails at once.
    let _ = run(&mut s, "query.run", q("SELECT 2"));
    let commit = exec(&mut s, "tx.commit", json!({"conn": 1, "session": a, "db": db}))?;
    let req = commit["request"].as_u64().unwrap_or(0);
    let state = s.wait(req, WAIT).map_err(|e| e.0)?.clone();
    assert!(
        matches!(&state, ReqState::Failed(m) if m.contains("transaction")),
        "{state:?}"
    );
    assert_eq!(s.open_tx.get(&(1, a.as_u64().unwrap_or(0) as u32)), Some(&false));
    // And the connection works again.
    let third = id_of(&mut s)?;
    assert_ne!(third, second);
    Ok(())
}

/// A failed plan must not leave the session in SHOWPLAN mode, where queries only give plans.
fn failed_explain_leaves_no_plan_mode(s: &mut Session, conn: u32, db: &str) -> T {
    let failed = statements(run(
        s,
        "query.run",
        json!({"conn": conn, "db": db, "sql": "SELECT * FROM dbo.no_such_table", "explain": true}),
    )?)?;
    assert!(failed.iter().any(|st| st.outcome.is_err()), "{failed:?}");
    let after = statements(run(
        s,
        "query.run",
        json!({"conn": conn, "db": db, "sql": "SELECT id FROM dbo.customers WHERE id = 1"}),
    )?)?;
    assert!(
        matches!(&after[..], [st] if matches!(&st.outcome, Ok(Outcome::Rows(r)) if r.columns == ["id"])),
        "{after:?}"
    );
    Ok(())
}

#[test]
fn a_failed_explain_on_the_demo_does_not_keep_plan_mode() -> T {
    let mut s = demo::session();
    failed_explain_leaves_no_plan_mode(&mut s, 3, "ErpShop")
}

#[test]
fn mssql_failed_explain_does_not_keep_plan_mode() -> T {
    let Ok(url) = std::env::var("DBCRAFT_TEST_MSSQL") else {
        eprintln!("skipped: DBCRAFT_TEST_MSSQL is not set");
        return Ok(());
    };
    // mssql://user:password@host:port/db
    let parts = url.strip_prefix("mssql://").and_then(|rest| {
        let (auth, rest) = rest.split_once('@')?;
        let (address, db) = rest.split_once('/')?;
        Some((auth.split_once(':')?, address.split_once(':')?, db))
    });
    let ((user, password), (host, port), db) = parts.ok_or("DBCRAFT_TEST_MSSQL")?;
    let mut c = dbcraft_core::ConnConfig::new(1, "test", dbcraft_core::DbKind::MsSql, host, user);
    c.port = port.parse().map_err(|_| "port")?;
    c.tls = dbcraft_core::TlsMode::Preferred;
    let mut s = Session::new();
    s.conns = vec![c];
    s.session_passwords
        .insert(1, zeroize::Zeroizing::new(password.to_string()));
    failed_explain_leaves_no_plan_mode(&mut s, 1, db)
}
