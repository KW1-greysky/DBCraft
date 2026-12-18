//! The bridge between the UI and the engine: issue loads for what is visible (tree nodes,
//! tabs), file finished requests into the tabs, and run demo scenes.
//!
//! The GUI calls [`App::update`] once per frame and never waits. Scenes and tests call
//! [`App::pump`], which waits until everything visible is loaded.

use std::time::Duration;

use dbcraft_core::{ColumnInfo, ConnId, Mark, Outcome};
use dbcraft_engine::{ConnState, Event, Reply, ReqState, StmtResult};
use dbcraft_i18n::{tr, trf};
use serde_json::{Value as Json, json};

use crate::app::{
    App, BottomTab, ConnForm, ConnSection, DesignSection, Dialog, Follow, Job, JobState, MsgKind, ObjRef, Palette,
    QResult, Tab,
};

impl App {
    /// Once per frame: collect engine results and start loads for what is shown.
    pub fn update(&mut self) -> bool {
        let busy = self.s.tick();
        self.process_events();
        self.load_tree();
        self.load_tabs();
        self.load_completion();
        // Loads started just now count as busy too.
        busy || self.s.pending() > 0
    }

    /// Wait until the engine is idle and everything visible is loaded (scenes, tests).
    pub fn pump(&mut self) {
        for _ in 0..50 {
            let busy = self.update();
            if !busy {
                break;
            }
            self.s.settle(Duration::from_secs(5));
        }
        self.update();
    }

    /// Start a load once per key; failures are remembered (shown in the tree, retried on
    /// reconnect or refresh).
    fn ensure(&mut self, key: String, cmd: &str, params: Json) {
        if self.loading.values().any(|k| *k == key) || self.load_errors.contains_key(&key) {
            return;
        }
        match self.s.execute(cmd, &params) {
            Ok(r) => {
                if let Some(req) = r.get("request").and_then(Json::as_u64) {
                    self.loading.insert(req, key);
                }
            }
            Err(e) => {
                self.load_errors.insert(key, e.0);
            }
        }
    }

    fn load_tree(&mut self) {
        let keys: Vec<String> = self.expanded.iter().filter(|k| k.starts_with("c/")).cloned().collect();
        for key in keys {
            let parts: Vec<&str> = key.split('/').collect();
            let Some(conn) = parts.get(1).and_then(|c| c.parse::<ConnId>().ok()) else {
                continue;
            };
            if !self.s.is_open(conn) {
                continue;
            }
            let has_schemas = self.conn(conn).is_some_and(|c| c.kind.has_schemas());
            match parts.as_slice() {
                [_, _] if !self.s.cache.databases.contains_key(&conn) => {
                    self.ensure(key.clone(), "schema.databases", json!({"conn": conn}));
                }
                [_, _, db] if has_schemas => {
                    if !self.s.cache.schemas.contains_key(&(conn, db.to_string())) {
                        self.ensure(key.clone(), "schema.schemas", json!({"conn": conn, "db": db}));
                    }
                }
                [_, _, db] => {
                    if !self
                        .s
                        .cache
                        .objects
                        .contains_key(&(conn, db.to_string(), String::new()))
                    {
                        self.ensure(
                            key.clone(),
                            "schema.objects",
                            json!({"conn": conn, "db": db, "schema": ""}),
                        );
                    }
                }
                [_, _, db, schema]
                    if has_schemas
                        && !self
                            .s
                            .cache
                            .objects
                            .contains_key(&(conn, db.to_string(), schema.to_string())) =>
                {
                    self.ensure(
                        key.clone(),
                        "schema.objects",
                        json!({"conn": conn, "db": db, "schema": schema}),
                    );
                }
                _ => {}
            }
        }
    }

    /// Completion for the active query tab: the database's tables (shared with the tree) and
    /// the columns of the tables the text names. Rescanned only when the text changed.
    fn load_completion(&mut self) {
        use std::hash::{Hash, Hasher};
        let Some(Tab::Query(q)) = self.tabs.get(self.active) else {
            return;
        };
        let (conn, db) = (q.conn, q.db.clone());
        if !self.s.is_open(conn) || db.is_empty() || q.text.len() > 200_000 {
            return;
        }
        let has_schemas = self.conn(conn).is_some_and(|c| c.kind.has_schemas());
        let schemas: Vec<String> = if has_schemas {
            match self.s.cache.schemas.get(&(conn, db.clone())) {
                Some(s) => s.clone(),
                None => {
                    self.ensure(
                        format!("c/{conn}/{db}"),
                        "schema.schemas",
                        json!({"conn": conn, "db": db}),
                    );
                    return;
                }
            }
        } else {
            vec![String::new()]
        };
        for schema in &schemas {
            if !self.s.cache.objects.contains_key(&(conn, db.clone(), schema.clone())) {
                let key = if has_schemas {
                    format!("c/{conn}/{db}/{schema}")
                } else {
                    format!("c/{conn}/{db}")
                };
                self.ensure(key, "schema.objects", json!({"conn": conn, "db": db, "schema": schema}));
            }
        }
        // Scan only once all table lists are there (else nothing would be found, for good).
        if schemas
            .iter()
            .any(|sc| !self.s.cache.objects.contains_key(&(conn, db.clone(), sc.clone())))
        {
            return;
        }
        let Some(Tab::Query(q)) = self.tabs.get(self.active) else {
            return;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        q.text.hash(&mut h);
        let hash = h.finish();
        if q.scanned == hash {
            return;
        }
        // Names after FROM/JOIN/UPDATE/INTO that are known tables of this database.
        let d = self.dialect(conn);
        let words: Vec<String> = dbcraft_sql::tokenize(&q.text, d)
            .into_iter()
            .filter(|t| {
                !matches!(
                    t.kind,
                    dbcraft_sql::TokenKind::Whitespace | dbcraft_sql::TokenKind::Comment
                )
            })
            .filter_map(|t| {
                q.text
                    .get(t.range)
                    .map(|w| w.trim_matches(['`', '[', ']', '"']).to_string())
            })
            .collect();
        let mut wanted: Vec<ObjRef> = Vec::new();
        for (i, w) in words.iter().enumerate() {
            if !["FROM", "JOIN", "UPDATE", "INTO"]
                .iter()
                .any(|k| w.eq_ignore_ascii_case(k))
            {
                continue;
            }
            let (schema, name) = match (words.get(i + 1), words.get(i + 2), words.get(i + 3)) {
                (Some(s), Some(dot), Some(n)) if dot == "." => (Some(s.clone()), n.clone()),
                (Some(n), ..) => (None, n.clone()),
                _ => continue,
            };
            for sc in &schemas {
                if schema.as_ref().is_some_and(|s| !s.eq_ignore_ascii_case(sc)) {
                    continue;
                }
                let known = self
                    .s
                    .cache
                    .objects
                    .get(&(conn, db.clone(), sc.clone()))
                    .and_then(|o| o.tables.iter().find(|(t, _)| t.eq_ignore_ascii_case(&name)))
                    .map(|(t, _)| t.clone());
                if let Some(table) = known {
                    wanted.push(ObjRef::new(conn, &db, sc, &table));
                }
            }
        }
        for obj in wanted.into_iter().take(20) {
            if self.table(&obj).is_none() {
                self.describe(&obj);
            }
        }
        if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
            q.scanned = hash;
        }
    }

    /// Load the database list of an open connection (once; shared with the tree).
    pub(crate) fn ensure_databases(&mut self, conn: ConnId) {
        if self.s.is_open(conn) && !self.s.cache.databases.contains_key(&conn) {
            self.ensure(format!("c/{conn}"), "schema.databases", json!({"conn": conn}));
        }
    }

    fn describe(&mut self, obj: &ObjRef) {
        self.ensure(format!("d/{}", App::table_key(obj)), "table.describe", obj.params());
    }

    fn load_tabs(&mut self) {
        for i in 0..self.tabs.len() {
            let (obj, needs_table) = match self.tabs.get(i) {
                Some(Tab::Data(d)) if d.stale && d.req.is_none() => (d.obj.clone(), true),
                Some(Tab::Design(d)) if d.original.is_none() => (d.obj.clone(), true),
                _ => continue,
            };
            if needs_table && self.table(&obj).is_none() {
                if self.load_errors.contains_key(&format!("d/{}", App::table_key(&obj))) {
                    let e = self.load_errors.get(&format!("d/{}", App::table_key(&obj))).cloned();
                    if let Some(Tab::Data(d)) = self.tabs.get_mut(i) {
                        d.error = e;
                        d.stale = false;
                    }
                    continue;
                }
                self.describe(&obj);
                continue;
            }
            let table = self.table(&obj).cloned();
            match self.tabs.get_mut(i) {
                Some(Tab::Data(d)) => {
                    let mut p = d.obj.params();
                    p["page"] = json!(d.page);
                    p["pageSize"] = json!(d.page_size);
                    p["where"] = json!(d.applied_filter);
                    if let Some((c, asc)) = d.sort
                        && let Some(col) = table.as_ref().and_then(|t| t.columns.get(c))
                    {
                        p["orderBy"] = json!(col.name);
                        p["desc"] = json!(!asc);
                    }
                    d.stale = false;
                    match self.s.execute("data.page", &p) {
                        Ok(r) => {
                            d.req = r.get("request").and_then(Json::as_u64);
                            d.sql = r.get("sql").and_then(Json::as_str).unwrap_or_default().to_string();
                        }
                        Err(e) => d.error = Some(e.0),
                    }
                }
                Some(Tab::Design(d)) => {
                    if let Some(t) = table {
                        d.columns = t.columns.clone();
                        d.original = Some(t);
                    }
                }
                _ => {}
            }
        }
        // DDL on demand.
        for i in 0..self.tabs.len() {
            let Some(Tab::Design(d)) = self.tabs.get(i) else {
                continue;
            };
            if d.section != DesignSection::Ddl || d.ddl.is_some() || d.ddl_req.is_some() {
                continue;
            }
            let p = d.obj.params();
            if let Ok(r) = self.s.execute("table.ddl", &p)
                && let Some(Tab::Design(d)) = self.tabs.get_mut(i)
            {
                d.ddl_req = r.get("request").and_then(Json::as_u64);
            }
        }
    }

    fn process_events(&mut self) {
        for e in std::mem::take(&mut self.s.events) {
            match e {
                Event::ConnectFailed(id, msg) => {
                    let name = self.conn(id).map(|c| c.name.clone()).unwrap_or_default();
                    self.load_errors.insert(format!("c/{id}"), msg.clone());
                    self.notify(trf("{name}: {error}", &[("name", &name), ("error", &msg)]));
                }
                Event::Connected(_) | Event::Disconnected(_) => {}
                Event::Notice(msg) => self.notify(msg),
                // Ask for the password, unless another dialog is open (then the next try asks).
                Event::NeedPassword(id) if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::Password {
                        conn: id,
                        password: String::new(),
                        save: true,
                    });
                }
                Event::VaultLocked(id) if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::VaultUnlock {
                        conn: Some(id),
                        master: String::new(),
                        error: None,
                    });
                }
                Event::NeedPassword(_) | Event::VaultLocked(_) => {}
                Event::RequestDone(req) => self.request_done(req),
            }
        }
    }

    fn demo(&self, conn: ConnId) -> bool {
        self.s.server(conn).is_some_and(|i| i.demo)
    }

    fn request_done(&mut self, req: u64) {
        let Some(state) = self.s.request(req).map(|r| r.state.clone()) else {
            return;
        };
        if let Some(key) = self.loading.remove(&req) {
            if let ReqState::Failed(e) = &state {
                self.load_errors.insert(key, e.clone());
            }
            return;
        }
        if let Some(Follow::Drop(obj)) = self.follow.remove(&req) {
            let ok =
                matches!(&state, ReqState::Done(Reply::Statements(list)) if list.iter().all(|s| s.outcome.is_ok()));
            let error = match &state {
                ReqState::Failed(e) => e.clone(),
                ReqState::Done(Reply::Statements(list)) => list
                    .iter()
                    .find_map(|s| s.outcome.as_ref().err().map(|e| e.message.clone()))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let msg = match (ok, self.demo(obj.conn)) {
                (true, true) => trf(
                    "Table {table} dropped (demo database: nothing was changed)",
                    &[("table", &obj.table)],
                ),
                (true, false) => trf("Table {table} dropped", &[("table", &obj.table)]),
                (false, _) => trf("Not dropped: {error}", &[("error", &error)]),
            };
            self.notify(msg);
            return;
        }
        let statements = |s: &ReqState| -> Result<Vec<StmtResult>, String> {
            match s {
                ReqState::Done(Reply::Statements(list)) => Ok(list.clone()),
                ReqState::Failed(e) => Err(e.clone()),
                _ => Err(tr("Unexpected answer").into()),
            }
        };
        let Some(i) = self.tabs.iter().position(|t| match t {
            Tab::Data(d) => d.req == Some(req) || d.apply_req == Some(req),
            Tab::Query(q) => q.req == Some(req),
            Tab::Design(d) => d.ddl_req == Some(req) || d.apply_req == Some(req),
        }) else {
            return;
        };
        let conn = self.tabs.get(i).map(Tab::conn).unwrap_or_default();
        let demo = self.demo(conn);
        let mut notice = None;
        match self.tabs.get_mut(i) {
            Some(Tab::Data(d)) if d.req == Some(req) => {
                d.req = None;
                match statements(&state) {
                    Ok(list) => match list.into_iter().next().map(|s| s.outcome) {
                        Some(Ok(Outcome::Rows(rs))) => {
                            d.rows = Some(rs);
                            d.error = None;
                        }
                        Some(Err(e)) => d.error = Some(e.message),
                        _ => d.error = Some(tr("Unexpected answer").into()),
                    },
                    Err(e) => d.error = Some(e),
                }
            }
            Some(Tab::Data(d)) => {
                d.apply_req = None;
                match statements(&state) {
                    Ok(list) if list.iter().all(|s| s.outcome.is_ok()) => {
                        let n = list.len().saturating_sub(2);
                        d.clear_changes();
                        d.reload();
                        notice = Some(if demo {
                            trf(
                                "{n} changes applied (demo database: nothing was stored)",
                                &[("n", &n.to_string())],
                            )
                        } else {
                            trf("{n} changes applied", &[("n", &n.to_string())])
                        });
                    }
                    Ok(list) => {
                        let e = list
                            .iter()
                            .find_map(|s| s.outcome.as_ref().err().map(|e| e.message.clone()))
                            .unwrap_or_default();
                        notice = Some(trf("Not applied, rolled back: {error}", &[("error", &e)]));
                    }
                    Err(e) => notice = Some(trf("Not applied: {error}", &[("error", &e)])),
                }
            }
            Some(Tab::Query(q)) => {
                q.req = None;
                q.results.clear();
                q.messages.clear();
                q.result_tab = 0;
                q.result_cursor = None;
                match statements(&state) {
                    Ok(list) => {
                        let mut wrote = false;
                        for (k, st) in list.into_iter().enumerate() {
                            let n = (k + 1).to_string();
                            let ms = st.ms.to_string();
                            match st.outcome {
                                Ok(Outcome::Rows(rs)) => {
                                    q.messages.push((
                                        MsgKind::Ok,
                                        trf(
                                            "Statement {n}: {rows} rows in {ms} ms",
                                            &[("n", &n), ("rows", &rs.rows.len().to_string()), ("ms", &ms)],
                                        ),
                                    ));
                                    q.results.push(QResult {
                                        title: trf("Result {n}", &[("n", &(q.results.len() + 1).to_string())]),
                                        rows: rs,
                                        ms: st.ms,
                                    });
                                }
                                Ok(Outcome::Affected { rows }) => {
                                    wrote = true;
                                    q.messages.push((
                                        MsgKind::Ok,
                                        trf(
                                            "Statement {n}: {rows} rows affected in {ms} ms",
                                            &[("n", &n), ("rows", &rows.to_string()), ("ms", &ms)],
                                        ),
                                    ));
                                }
                                Ok(Outcome::Ok) => {
                                    q.messages.push((MsgKind::Ok, trf("Statement {n}: OK", &[("n", &n)])));
                                }
                                Err(e) => q.messages.push((
                                    MsgKind::Error,
                                    trf("Statement {n}: {error}", &[("n", &n), ("error", &e.message)]),
                                )),
                            }
                        }
                        if wrote && demo {
                            q.messages
                                .push((MsgKind::Info, tr("Demo database: nothing was stored.").into()));
                        }
                    }
                    Err(e) => q.messages.push((MsgKind::Error, e)),
                }
            }
            Some(Tab::Design(d)) if d.ddl_req == Some(req) => {
                d.ddl_req = None;
                d.ddl = Some(match state {
                    ReqState::Done(Reply::Ddl(s)) => s,
                    ReqState::Failed(e) => format!("-- {e}"),
                    _ => String::new(),
                });
            }
            Some(Tab::Design(d)) => {
                d.apply_req = None;
                match statements(&state) {
                    Ok(list) if list.iter().all(|s| s.outcome.is_ok()) => {
                        notice = Some(if demo {
                            tr("Design saved (demo database: nothing was changed)").to_string()
                        } else {
                            tr("Design saved").to_string()
                        });
                        if demo {
                            // The demo table did not change: keep the edits visible as saved.
                            if let Some(o) = d.original.as_mut() {
                                o.columns = d.columns.clone();
                            }
                        } else {
                            d.original = None;
                            d.ddl = None;
                        }
                    }
                    Ok(list) => {
                        let e = list
                            .iter()
                            .find_map(|s| s.outcome.as_ref().err().map(|e| e.message.clone()))
                            .unwrap_or_default();
                        notice = Some(trf("Not saved: {error}", &[("error", &e)]));
                    }
                    Err(e) => notice = Some(trf("Not saved: {error}", &[("error", &e)])),
                }
            }
            None => {}
        }
        if let Some(n) = notice {
            self.notify(n);
        }
    }

    /// Clear remembered load errors of a connection (retry on the next frame).
    /// Forget what is cached about one database; the tree loads it again while it is shown.
    pub fn refresh_db(&mut self, conn: ConnId, db: &str) {
        let cache = &mut self.s.cache;
        cache.schemas.remove(&(conn, db.to_string()));
        cache.objects.retain(|k, _| !(k.0 == conn && k.1 == db));
        cache.tables.retain(|k, _| !(k.0 == conn && k.1.db == db));
        self.retry_loads(conn);
    }

    pub fn retry_loads(&mut self, conn: ConnId) {
        let c = format!("c/{conn}");
        let d = format!("d/t/{conn}/");
        self.load_errors
            .retain(|k, _| !(k.starts_with(&c) || k.starts_with(&d)));
    }

    /// Set up a named demo state (screenshots, tests, `--scene`). Uses the demo session.
    pub fn apply_scene(&mut self, scene: &str) {
        let staging_orders = ObjRef::new(2, "shop", "", "orders");
        let live = |table: &str| ObjRef::new(1, "shop", "", table);
        let erp = |table: &str| ObjRef::new(3, "ErpShop", "dbo", table);
        if scene == "empty" {
            return;
        }
        for id in [1, 2, 3] {
            self.connect(id);
        }
        self.expanded
            .extend(["c/2/shop".to_string(), "c/2/shop//tables".into()]);
        self.pump();
        // Common base: a few tabs open, orders of the staging shop selected.
        self.open_design(ObjRef::new(2, "shop", "", "customers"));
        self.open_query(
            2,
            "shop".into(),
            "SELECT status, COUNT(*) AS orders, SUM(total) AS revenue\nFROM orders\nGROUP BY status;".into(),
        );
        self.open_data(staging_orders.clone());
        self.tree_sel = Some(App::table_key(&staging_orders));
        self.pump();
        if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
            d.cursor = Some((3, 2));
        }
        match scene {
            "edits" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.edits.insert((1, 2), Some("shipped".into()));
                    d.edits.insert((1, 6), Some("2026-12-15 09:30:00".into()));
                    d.edits.insert((4, 7), Some("Bitte nicht vor 10 Uhr liefern".into()));
                    d.deleted.insert(6);
                    d.new_rows.push(vec![
                        None,
                        Some(Some("42".into())),
                        Some(Some("new".into())),
                        Some(Some("19.90".into())),
                        Some(Some("EUR".into())),
                        Some(Some("2026-12-15 10:00:00".into())),
                        Some(None),
                        None,
                    ]);
                    d.cursor = Some((4, 7));
                }
                self.run("data.apply");
            }
            "newrow" => {
                // A new row half filled in, the date cell open with its calendar.
                self.run("data.addRow");
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    let n = d.page_rows();
                    if let Some(row) = d.new_rows.first_mut() {
                        for (c, v) in [(1, "42"), (2, "new"), (3, "19.90")] {
                            if let Some(cell) = row.get_mut(c) {
                                *cell = Some(Some(v.into()));
                            }
                        }
                    }
                    d.edits.insert((2, 2), Some("shipped".into()));
                    d.cursor = Some((n, 5));
                    d.editing = Some((n, 5, "2026-12-18 09:30:00".into()));
                }
            }
            "filter" => {
                if let Some(Tab::Data(d)) = self.tabs.get_mut(self.active) {
                    d.filter_open = true;
                    d.filter = "status = 'cancelled'".into();
                    d.applied_filter = d.filter.clone();
                    d.reload();
                }
                self.pump();
            }
            "query" | "history" => {
                self.open_query(
                    2,
                    "shop".into(),
                    "-- Umsatz je Status, nur bezahlte und versendete Bestellungen\nSELECT status, COUNT(*) AS orders, SUM(total) AS revenue\nFROM orders\nWHERE status IN ('paid', 'shipped')\nGROUP BY status;\n\nSELECT o.id, o.total, c.email\nFROM orders o\nJOIN customers c ON c.id = o.customer_id\nWHERE o.created_at >= '2026-12-01'\nORDER BY o.total DESC\nLIMIT 50;".into(),
                );
                self.run("query.runAll");
                self.pump();
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.cursor = q.text.find("o.total DESC").unwrap_or(0);
                    q.result_tab = 1;
                }
                if scene == "history" {
                    self.show_bottom(BottomTab::History);
                }
            }
            "complete" => {
                // The base already described `orders`, so its columns are known.
                self.open_query(2, "shop".into(), "SELECT id, total, cu\nFROM orders".into());
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.cursor = "SELECT id, total, cu".len();
                }
                self.open_completion(true);
            }
            "mssql" => {
                self.expanded.extend([
                    "c/3/ErpShop".to_string(),
                    "c/3/ErpShop/dbo".into(),
                    "c/3/ErpShop/dbo/tables".into(),
                ]);
                self.open_query(
                    3,
                    "ErpShop".into(),
                    "SET NOCOUNT ON;\nGO\n\n-- Neueste Bestellungen mit Kunde\nSELECT TOP 100 o.[id], o.[total], o.[currency], c.[email]\nFROM [dbo].[orders] AS o\nJOIN [dbo].[customers] AS c ON c.[id] = o.[customer_id]\nWHERE o.[status] = N'paid'\nORDER BY o.[created_at] DESC;".into(),
                );
                self.run("query.runAll");
                self.tree_sel = Some(App::table_key(&erp("orders")));
                self.pump();
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.result_tab = 0;
                }
            }
            "explain" => {
                self.open_query(1, "shop".into(), "SELECT * FROM orders WHERE customer_id = 42;".into());
                self.run("query.explain");
                self.pump();
            }
            "design" => {
                self.open_design(staging_orders.clone());
                self.pump();
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    if let Some(c) = d.columns.get_mut(7) {
                        c.ty = "varchar(500)".into();
                        c.comment = "Customer note shown on the packing slip".into();
                    }
                    d.columns.push(ColumnInfo {
                        name: "tracking_code".into(),
                        ty: "varchar(64)".into(),
                        nullable: true,
                        default: "NULL".into(),
                        pk: false,
                        auto: false,
                        comment: String::new(),
                    });
                    d.selected = Some(8);
                }
            }
            "ddl" => {
                self.open_design(erp("orders"));
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    d.section = DesignSection::Ddl;
                }
                self.pump();
            }
            "connect" => {
                let mut f = ConnForm::new(dbcraft_core::DbKind::MsSql);
                f.name = "ERP Test".into();
                f.host = "sql02.corp.example".into();
                f.user = "erp_dev".into();
                f.password = "secret".into();
                f.database = "ErpShop".into();
                f.folder = "Firma".into();
                f.mark = Mark::Green;
                self.dialog = Some(Dialog::Connection(Box::new(f)));
            }
            "ssh" | "agents" => {
                if let Some(c) = self.conn(1) {
                    let mut f = ConnForm::from_conn(c);
                    f.section = if scene == "ssh" {
                        ConnSection::Ssh
                    } else {
                        ConnSection::Agents
                    };
                    self.dialog = Some(Dialog::Connection(Box::new(f)));
                }
            }
            "drop" => {
                self.expanded
                    .extend(["c/1/shop".to_string(), "c/1/shop//tables".into()]);
                self.open_data(live("orders"));
                self.tree_sel = Some(App::table_key(&live("orders")));
                self.pump();
                self.dialog = Some(Dialog::Drop {
                    obj: live("orders"),
                    typed: "ord".into(),
                });
            }
            "live" => {
                self.expanded
                    .extend(["c/1/shop".to_string(), "c/1/shop//tables".into()]);
                self.open_data(live("customers"));
                self.tree_sel = Some(App::table_key(&live("customers")));
                self.pump();
            }
            "readonly" => {
                self.open_data(ObjRef::new(2, "shop", "", "audit_log"));
                self.pump();
            }
            "palette" => {
                self.palette = Some(Palette {
                    query: "ord".into(),
                    selected: 0,
                });
            }
            "export" => self.run("table.export"),
            "jobs" => {
                self.seed_jobs();
                self.show_bottom(BottomTab::Jobs);
            }
            "log" => self.show_bottom(BottomTab::Log),
            "password" => {
                self.dialog = Some(Dialog::Password {
                    conn: 4,
                    password: String::new(),
                    save: true,
                });
            }
            "settings" => {
                self.run("app.settings");
                if let Some(Dialog::Settings(f)) = self.dialog.as_mut() {
                    f.store = dbcraft_engine::store::PasswordStore::Vault;
                }
            }
            "opentx" => {
                self.open_query(
                    3,
                    "ErpShop".into(),
                    "UPDATE dbo.orders SET note = N'Rückruf' WHERE id = 42;".into(),
                );
                if let Some(Tab::Query(q)) = self.tabs.get_mut(self.active) {
                    q.autocommit = false;
                }
                self.run("query.runAll");
                self.pump();
                self.close_tab(self.active);
            }
            "saved" => {
                for (name, sql) in [
                    (
                        "Umsatz je Status",
                        "SELECT status, SUM(total) AS revenue\nFROM orders\nGROUP BY status;",
                    ),
                    ("Offene Bestellungen", "SELECT * FROM orders WHERE status = 'new';"),
                ] {
                    let p = json!({"conn": 2, "name": name, "db": "shop", "sql": sql});
                    self.exec("saved.save", p);
                }
                self.expanded.insert("q/2".into());
                if let Some(id) = self.s.saved.first().map(|q| q.id) {
                    self.open_saved(id);
                }
                self.run("query.runAll");
                self.pump();
                self.show_bottom(BottomTab::History);
            }
            "savequery" => {
                self.open_query(2, "shop".into(), "SELECT * FROM customers WHERE country = 'AT';".into());
                self.run("query.save");
            }
            "tls" => {
                let mut f = ConnForm::new(dbcraft_core::DbKind::MariaDb);
                f.name = "Kunde Server".into();
                f.host = "db.kunde.example".into();
                f.user = "app".into();
                f.section = ConnSection::Tls;
                f.tls = dbcraft_core::TlsMode::Required;
                let tls = trf("{tls}, certificate not checked", &[("tls", "TLS 1.3")]);
                f.test_result = Some(Ok(format!("MariaDB 11.8.6 · {tls}")));
                self.dialog = Some(Dialog::Connection(Box::new(f)));
            }
            _ => {}
        }
        // Connection states settle in the background; nothing should be left running.
        if matches!(self.s.conn_state(4), ConnState::Connecting) {
            self.pump();
        }
    }

    fn seed_jobs(&mut self) {
        self.jobs = vec![
            Job {
                label: trf("Export {table} to CSV", &[("table", "shop.orders")]),
                detail: tr("~/Exports/orders.csv (simulated until M7)").into(),
                progress: 0.62,
                speed: 0.0,
                state: JobState::Running,
            },
            Job {
                label: trf("SQL dump of {db}", &[("db", "shop")]),
                detail: tr("~/Backups/shop-2026-12-15.sql (simulated until M7)").into(),
                progress: 1.0,
                speed: 0.0,
                state: JobState::Done,
            },
            Job {
                label: trf(
                    "Import {file} into {table}",
                    &[("file", "kunden.csv"), ("table", "customers")],
                ),
                detail: tr("Row 214: duplicate entry for uq_customers_email. Rolled back.").into(),
                progress: 0.31,
                speed: 0.0,
                state: JobState::Failed,
            },
        ];
    }
}
