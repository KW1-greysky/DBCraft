//! The bridge between the UI and the engine: issue loads for what is visible (tree nodes,
//! tabs), file finished requests into the tabs, and run demo scenes.
//!
//! The GUI calls [`App::update`] once per frame and never waits. Scenes and tests call
//! [`App::pump`], which waits until everything visible is loaded.

use std::time::Duration;

use dbcraft_core::{ColumnInfo, ConnId, DesignColumn, IndexInfo, Mark, Outcome, TableDesign};
use dbcraft_engine::{ConnState, Event, Reply, ReqState, StmtResult};
use dbcraft_i18n::{tr, trf};
use serde_json::{Value as Json, json};

use crate::app::{
    App, BottomTab, ConnForm, ConnSection, DesignSection, Dialog, Follow, MsgKind, ObjRef, Palette, QResult, StructOp,
    Tab,
};

impl App {
    /// Once per frame: collect engine results and start loads for what is shown.
    pub fn update(&mut self) -> bool {
        let busy = self.s.tick();
        self.process_events();
        self.load_tree();
        self.load_tabs();
        self.frame_count += 1;
        self.load_diagram();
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

    /// The visible diagram shows its kept state at once and reads the tables again: when it is
    /// opened, after structure changes made here, and when it comes back into view later.
    fn load_diagram(&mut self) {
        let frame = self.frame_count;
        let Some(Tab::Diagram(d)) = self.tabs.get_mut(self.active) else {
            return;
        };
        let back = d.seen + 1 < frame;
        d.seen = frame;
        let (conn, db, schema) = (d.conn, d.db.clone(), d.schema.clone());
        if !self.s.is_open(conn) {
            return;
        }
        let changes = self.s.schema_changes(conn, &db);
        if let Some((at, then)) = d.asked
            && (then != changes || back && at.elapsed() >= crate::app::DIAGRAM_AGE)
        {
            d.wanted = true;
        }
        if d.req.is_some() || !d.wanted {
            return;
        }
        d.wanted = false;
        d.asked = Some((std::time::Instant::now(), changes));
        d.error = None;
        if d.data.is_none()
            && let Some(kept) = self.s.cached_diagram(conn, &db, &schema)
        {
            let mut view = crate::diagram::View::new(&kept.data);
            view.place(&kept.data, &kept.places);
            d.view = Some(view);
            d.kept = Some(crate::diagram::read_at(kept.read_at));
            d.data = Some(kept.data);
        }
        let params = json!({"conn": conn, "db": db, "schema": schema});
        match self.s.execute("diagram.load", &params) {
            Ok(r) => d.req = r.get("request").and_then(Json::as_u64),
            Err(e) => d.error = Some(e.0),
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

    pub(crate) fn describe(&mut self, obj: &ObjRef) {
        self.ensure(format!("d/{}", App::table_key(obj)), "table.describe", obj.params());
    }

    fn load_tabs(&mut self) {
        // A data tab whose table description is gone (the engine drops it after DDL in the same
        // database, "Refresh" in the tree drops it too) loads the description and its page
        // again. With pending changes only the description: they are kept by row position, a
        // new page would put them on other rows (its own table cannot change meanwhile).
        let missing: Vec<(usize, ObjRef, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, t)| match t {
                Tab::Data(d) if !d.stale && d.req.is_none() && d.error.is_none() && self.table(&d.obj).is_none() => {
                    Some((i, d.obj.clone(), d.pending() > 0))
                }
                _ => None,
            })
            .collect();
        for (i, obj, pending) in missing {
            if pending {
                self.describe(&obj);
            } else if let Some(Tab::Data(d)) = self.tabs.get_mut(i) {
                d.stale = true;
            }
        }
        for i in 0..self.tabs.len() {
            let (obj, needs_table) = match self.tabs.get(i) {
                Some(Tab::Data(d)) if d.stale && d.req.is_none() => (d.obj.clone(), true),
                Some(Tab::Design(d)) if d.original.is_none() && !d.is_new => (d.obj.clone(), true),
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
                        d.design = TableDesign::from_table(&t);
                        d.original = Some(t);
                        d.selected = None;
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
            if d.section != DesignSection::Ddl || d.is_new || d.ddl.is_some() || d.ddl_req.is_some() {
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
                // Never over another dialog; the settings and the Help menu still offer it.
                Event::UpdateAvailable | Event::UpdateReady => {
                    if matches!(
                        self.dialog,
                        None | Some(Dialog::Update | Dialog::Updates | Dialog::Settings(_))
                    ) {
                        self.dialog = Some(Dialog::Update);
                    }
                }
                // Ask for the password, unless another dialog is open (then the next try asks).
                Event::NeedPassword(id) if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::Password {
                        conn: id,
                        password: String::new(),
                        save: true,
                        ssh: None,
                    });
                }
                Event::NeedSshSecret {
                    conn,
                    passphrase,
                    wrong,
                } if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::Password {
                        conn,
                        password: String::new(),
                        save: false,
                        ssh: Some(crate::app::SshAsk { passphrase, wrong }),
                    });
                }
                // A host key question goes over the connection dialog (connection test) too;
                // the connection dialog comes back afterwards.
                Event::SshHostKey {
                    conn,
                    host,
                    port,
                    key_type,
                    fingerprint,
                    expected,
                } if self.dialog.is_none() || matches!(self.dialog, Some(Dialog::Connection(_))) => {
                    if let Some(Dialog::Connection(f)) = self.dialog.take() {
                        self.parked_form = Some(f);
                    }
                    self.dialog = Some(Dialog::HostKey(Box::new(crate::app::HostKeyAsk {
                        conn,
                        host,
                        port,
                        key_type,
                        fingerprint,
                        expected,
                        checked: false,
                    })));
                }
                Event::NeedSshSecret { .. } | Event::SshHostKey { .. } => {}
                Event::VaultLocked(id) if self.dialog.is_none() => {
                    self.dialog = Some(Dialog::VaultUnlock {
                        conn: Some(id),
                        master: String::new(),
                        error: None,
                    });
                }
                Event::NeedPassword(_) | Event::VaultLocked(_) => {}
                Event::RequestDone(req) => self.request_done(req),
                Event::JobDone(id) => {
                    use dbcraft_engine::jobs::JobState;
                    // A file loaded into a cell: tabs of that table without changes show it.
                    if let Some(obj) = self.blob_loads.remove(&id)
                        && self.s.jobs.get(id).is_some_and(|j| j.state == JobState::Done)
                    {
                        for tab in &mut self.tabs {
                            if let Tab::Data(d) = tab
                                && d.obj == obj
                                && d.pending() == 0
                            {
                                d.reload();
                            }
                        }
                    }
                    if let Some(j) = self.s.jobs.get(id) {
                        let text = match &j.state {
                            JobState::Done => format!("{}: {}", j.label, j.summary),
                            JobState::Failed(e) => format!("{}: {e}", j.label),
                            _ => trf("{job}: cancelled", &[("job", &j.label)]),
                        };
                        self.notify(text);
                    }
                }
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
        let follow = self.follow.remove(&req);
        if let Some(Follow::Cell) = follow {
            // The full value for the open value editor.
            if let Some(Dialog::Value(v)) = self.dialog.as_mut()
                && v.req == Some(req)
            {
                v.req = None;
                let first = match &state {
                    ReqState::Done(Reply::Statements(list)) => match list.first().map(|s| &s.outcome) {
                        Some(Ok(Outcome::Rows(rs))) => Ok(rs.rows.first().and_then(|r| r.first()).cloned()),
                        Some(Err(e)) => Err(e.message.clone()),
                        _ => Err(tr("Unexpected answer").to_string()),
                    },
                    ReqState::Failed(e) => Err(e.clone()),
                    _ => Err(tr("Unexpected answer").to_string()),
                };
                match first {
                    Ok(Some(dbcraft_core::Value::Bytes { len, head })) => {
                        v.blob = Some((len, head));
                        v.editable = false;
                    }
                    Ok(Some(val)) if !val.is_null() => v.text = val.display(),
                    Ok(_) => v.text = String::new(),
                    Err(e) => {
                        v.error = Some(e);
                        v.editable = false;
                    }
                }
            }
            return;
        }
        if let Some(Follow::Structure(op)) = follow {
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
            if !ok {
                self.notify(trf("Not done: {error}", &[("error", &error)]));
                return;
            }
            let mut msg = match &op {
                StructOp::DropTable(o) => trf("Table {table} dropped", &[("table", &o.table)]),
                StructOp::Truncate(o) => trf("Table {table} emptied", &[("table", &o.table)]),
                StructOp::Rename { obj, name } => trf(
                    "Table {table} renamed to {name}",
                    &[("table", &obj.table), ("name", name.trim())],
                ),
                StructOp::NewDb { name, .. } => trf("Database {db} created", &[("db", name.trim())]),
                StructOp::DropDb { name, .. } => trf("Database {db} dropped", &[("db", name)]),
            };
            if self.demo(op.conn()) {
                msg = format!("{msg} {}", tr("(demo database: nothing was changed)"));
            } else {
                self.follow_structure(&op);
            }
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
        if self.compare_answer(req, &state) {
            return;
        }
        let Some(i) = self.tabs.iter().position(|t| match t {
            Tab::Data(d) => d.req == Some(req) || d.apply_req == Some(req),
            Tab::Query(q) => q.req == Some(req),
            Tab::Design(d) => d.ddl_req == Some(req) || d.apply_req == Some(req),
            Tab::Diagram(d) => d.req == Some(req),
            Tab::Compare(_) | Tab::DataSync(_) => false,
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
                            d.rows = Some(std::sync::Arc::new(rs));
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
            Some(Tab::Diagram(d)) if d.req == Some(req) => {
                d.req = None;
                match state {
                    ReqState::Done(Reply::DiagramView(data)) => {
                        d.kept = None;
                        // Unchanged: nothing on screen moves.
                        if d.data.as_ref() != Some(&data) {
                            let mut view = crate::diagram::View::new(&data);
                            if let (Some(old), Some(before)) = (&d.data, &d.view) {
                                view.keep(&data, old, before);
                            }
                            d.view = Some(view);
                            d.data = Some(data);
                        }
                    }
                    ReqState::Failed(e) => d.error = Some(e),
                    _ => d.error = Some(tr("Unexpected answer").into()),
                }
            }
            Some(Tab::Diagram(_) | Tab::Compare(_) | Tab::DataSync(_)) => {}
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
                        // The table now has the designed name (new or renamed).
                        d.obj.table = d.design.path.table.trim().to_string();
                        d.is_new = false;
                        d.ddl = None;
                        if demo {
                            // The demo database does not change: keep the edits visible as saved.
                            let mut t = d.design.to_table();
                            t.path = d.obj.path();
                            d.design = TableDesign::from_table(&t);
                            d.original = Some(t);
                        } else {
                            // Load what the server has now.
                            d.original = None;
                        }
                    }
                    Ok(list) => {
                        let failed = list.iter().position(|s| s.outcome.is_err()).unwrap_or(0);
                        let e = list
                            .iter()
                            .find_map(|s| s.outcome.as_ref().err().map(|e| e.message.clone()))
                            .unwrap_or_default();
                        if failed == 0 {
                            notice = Some(trf("Not saved: {error}", &[("error", &e)]));
                        } else {
                            // DDL is not transactional: the statements before the error took
                            // effect. Show the server's state again.
                            notice = Some(trf(
                                "Saved only in part ({n} statements ran), then: {error}",
                                &[("n", &failed.to_string()), ("error", &e)],
                            ));
                            if !d.is_new {
                                d.original = None;
                                d.ddl = None;
                            }
                        }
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

    /// Tabs follow a structure change that worked: tabs of a dropped table or database close,
    /// tabs of a renamed table take the new name, emptied tables reload.
    fn follow_structure(&mut self, op: &StructOp) {
        let gone = |tab: &Tab| -> bool {
            let obj = match tab {
                Tab::Data(d) => &d.obj,
                Tab::Design(d) if !d.is_new => &d.obj,
                _ => return false,
            };
            match op {
                StructOp::DropTable(o) => obj == o,
                StructOp::DropDb { conn, name } => obj.conn == *conn && obj.db == *name,
                _ => false,
            }
        };
        let before = self.tabs.len();
        let active_gone = self.tabs.get(self.active).is_some_and(gone);
        self.tabs.retain(|t| !gone(t));
        if self.tabs.len() != before {
            self.active = if active_gone {
                self.tabs.len().saturating_sub(1)
            } else {
                self.active.min(self.tabs.len().saturating_sub(1))
            };
        }
        for tab in &mut self.tabs {
            match (tab, op) {
                (Tab::Data(d), StructOp::Rename { obj, name }) if d.obj == *obj => {
                    d.obj.table = name.trim().to_string();
                    d.clear_changes();
                    d.reload();
                }
                (Tab::Design(d), StructOp::Rename { obj, name }) if d.obj == *obj => {
                    d.obj.table = name.trim().to_string();
                    d.original = None;
                    d.ddl = None;
                }
                (Tab::Data(d), StructOp::Truncate(obj)) if d.obj == *obj => {
                    d.clear_changes();
                    d.page = 0;
                    d.reload();
                }
                _ => {}
            }
        }
        if let StructOp::DropDb { conn, name } | StructOp::NewDb { conn, name, .. } = op {
            // The engine forgot only the database list: a database created again under the
            // same name must not show the old objects.
            self.refresh_db(*conn, name.trim());
            let key = format!("c/{conn}/{}", name.trim());
            self.expanded.retain(|k| !k.starts_with(&key));
            if self.tree_sel.as_deref().is_some_and(|k| k.starts_with(&key)) {
                self.tree_sel = Some(format!("c/{conn}"));
            }
        }
    }

    /// Forget what is cached about one database; the tree loads it again while it is shown.
    pub fn refresh_db(&mut self, conn: ConnId, db: &str) {
        let cache = &mut self.s.cache;
        cache.schemas.remove(&(conn, db.to_string()));
        cache.objects.retain(|k, _| !(k.0 == conn && k.1 == db));
        cache.tables.retain(|k, _| !(k.0 == conn && k.1.db == db));
        self.retry_loads(conn);
    }

    /// Clear remembered load errors of a connection (retry on the next frame).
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
            "compare" => self.compare_scene(),
            "datasync" => self.data_sync_scene(),
            "datasyncstart" => self.open_data_sync(),
            "datasyncapply" => {
                self.data_sync_scene();
                self.dialog = Some(Dialog::DataApply { typed: String::new() });
            }
            "comparestart" => self.open_compare(),
            "compareapply" => {
                self.compare_scene();
                self.dialog = Some(Dialog::CompareApply { typed: String::new() });
            }
            "erd" => {
                self.open_diagram(2, "shop", "");
                self.pump();
            }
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
            // Production connection 1: the query asks before writing; red frame around the tab.
            "prodrun" => {
                self.open_query(
                    1,
                    "shop".into(),
                    "SELECT COUNT(*) FROM orders WHERE status = 'new';\n\nUPDATE orders SET status = 'cancelled'\nWHERE status = 'new' AND created_at < '2026-01-01';\n\nDELETE FROM order_items WHERE order_id NOT IN (SELECT id FROM orders);".into(),
                );
                self.run("query.runAll");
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
            "design" | "designix" | "designfk" => {
                self.open_design(staging_orders.clone());
                self.pump();
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    // note: longer and with a comment; tracking_code: new, after shipped_at.
                    if let Some(c) = d.design.columns.iter_mut().find(|c| c.column.name == "note") {
                        c.column.ty = "varchar(500)".into();
                        c.column.comment = "Customer note shown on the packing slip".into();
                    }
                    let at = d
                        .design
                        .columns
                        .iter()
                        .position(|c| c.column.name == "shipped_at")
                        .map_or(d.design.columns.len(), |p| p + 1);
                    d.design.columns.insert(
                        at,
                        DesignColumn {
                            was: None,
                            column: ColumnInfo {
                                name: "tracking_code".into(),
                                ty: "varchar(64)".into(),
                                nullable: true,
                                ..ColumnInfo::default()
                            },
                        },
                    );
                    d.design.indexes.push(IndexInfo {
                        name: "uq_orders_tracking".into(),
                        columns: vec!["tracking_code".into()],
                        unique: true,
                        ..IndexInfo::default()
                    });
                    d.selected = Some(at);
                    match scene {
                        "designix" => {
                            d.section = DesignSection::Indexes;
                            d.selected = Some(d.design.indexes.len() - 1);
                        }
                        "designfk" => {
                            d.section = DesignSection::ForeignKeys;
                            d.selected = Some(0);
                        }
                        _ => {}
                    }
                }
                self.pump();
            }
            "value" | "blob" => {
                self.open_data(ObjRef::new(2, "shop", "", "products"));
                self.pump();
                let row = match self.active_tab() {
                    Some(Tab::Data(d)) if scene == "blob" => d.rows.as_ref().and_then(|rs| {
                        rs.rows
                            .iter()
                            .position(|r| matches!(r.get(6), Some(dbcraft_core::Value::Bytes { .. })))
                    }),
                    _ => Some(0),
                };
                let col = if scene == "blob" { 6 } else { 2 };
                if let Some(row) = row {
                    self.open_value(self.active, row, col);
                }
                if let Some(Dialog::Value(v)) = self.dialog.as_mut()
                    && scene == "value"
                {
                    v.text = "{\"de\": \"Wanderschuh\", \"en\": \"Hiking shoe\", \"sizes\": [38, 39, 40]}".into();
                }
            }
            // Connection 1 is production: the checked UPDATE and the confirmation.
            "blobload" => {
                let obj = ObjRef::new(1, "shop", "", "products");
                self.open_data(obj.clone());
                self.pump();
                let mut f = crate::app::BlobForm::new(obj, serde_json::json!({"id": 7}), "image", "mediumblob", true);
                f.path = "~/Downloads/wanderschuh.png".into();
                f.statement = Some("UPDATE `products` SET `image` = <wanderschuh.png, 1.2 MB> WHERE `id` = 7".into());
                self.dialog = Some(Dialog::Blob(Box::new(f)));
            }
            "newdb" => {
                self.structure(StructOp::NewDb {
                    conn: 2,
                    name: "shop_archive_2026".into(),
                    charset: "utf8mb4".into(),
                    collation: "utf8mb4_unicode_ci".into(),
                });
            }
            "rename" => {
                self.structure(StructOp::Rename {
                    obj: staging_orders.clone(),
                    name: "orders_2026".into(),
                });
            }
            "newtable" => {
                self.new_table(2, "shop", "");
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    d.design.path.table = "tags".into();
                    for (name, ty, nullable) in [("label", "varchar(50)", false), ("color", "char(7)", true)] {
                        d.design.columns.push(DesignColumn {
                            was: None,
                            column: ColumnInfo {
                                name: name.into(),
                                ty: ty.into(),
                                nullable,
                                ..ColumnInfo::default()
                            },
                        });
                    }
                    d.design.indexes.push(IndexInfo {
                        name: "uq_tags_label".into(),
                        columns: vec!["label".into()],
                        unique: true,
                        ..IndexInfo::default()
                    });
                    d.selected = Some(1);
                }
            }
            "designms" => {
                // SQL Server: a comment (extended property) and a moved column, which SQL Server
                // cannot do (shown as a problem).
                self.open_design(erp("orders"));
                self.pump();
                if let Some(Tab::Design(d)) = self.tabs.get_mut(self.active) {
                    if let Some(c) = d.design.columns.get_mut(1) {
                        c.column.comment = "Kundennummer aus dem ERP".into();
                    }
                    if d.design.columns.len() > 2 {
                        d.design.columns.swap(1, 2);
                    }
                    d.design.comment = "Aufträge".into();
                    d.selected = Some(2);
                }
                self.pump();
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
            "updateconsent" => self.dialog = Some(Dialog::UpdateConsent),
            "updates" => self.dialog = Some(Dialog::Updates),
            "updatefailed" => self.dialog = Some(Dialog::UpdateFailed),
            "update" | "updateready" => {
                use dbcraft_engine::{InstallStatus, UpdateStatus};
                self.s.update.status = UpdateStatus::Available {
                    version: "9.0.0".into(),
                    date: "2027-01-31".into(),
                    notes: "Release notes of the new version.\n\n- Something new\n- Something fixed".into(),
                };
                if scene == "updateready" {
                    self.s.update.install = InstallStatus::Ready;
                }
                self.dialog = Some(Dialog::Update);
            }
            "sqlite" => {
                let mut f = ConnForm::new(dbcraft_core::DbKind::Sqlite);
                f.name = "Notes".into();
                f.file = "~/data/notes.sqlite".into();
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
                self.dialog = Some(Dialog::Structure {
                    op: StructOp::DropTable(live("orders")),
                    typed: "ord".into(),
                    checked: false,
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
            "dump" => {
                self.expanded
                    .extend(["c/1/shop".to_string(), "c/1/shop//tables".into()]);
                self.tree_sel = Some(App::table_key(&ObjRef::new(1, "shop", "", "orders")));
                self.run("db.dump");
            }
            // Connection 1 is production: the dialog asks for the check.
            "runfile" => {
                let mut f = crate::app::RunFileForm::new(1, "shop");
                f.path = "~/Downloads/migration-2026-12.sql".into();
                self.dialog = Some(Dialog::RunFile(Box::new(f)));
            }
            // Connection 3 is production SQL Server: identity question and the check.
            "import" => {
                let mut f = crate::app::ImportForm::new(crate::app::ObjRef::new(3, "ErpShop", "dbo", "orders"));
                f.path = "~/Downloads/bestellungen.csv".into();
                let rows: Vec<Vec<String>> = (0..12)
                    .map(|i| {
                        vec![
                            (1001 + i).to_string(),
                            (40 + i * 7).to_string(),
                            ["paid", "new", "shipped"][i % 3].to_string(),
                            format!("{}.{:02}", 19 + i * 13, (i * 37) % 100),
                            if i % 4 == 0 {
                                String::new()
                            } else {
                                format!("Lieferung {}", i + 1)
                            },
                            format!("2026-12-{:02}", 1 + i),
                        ]
                    })
                    .collect();
                f.preview = Some(crate::app::ImportPreview {
                    delimiter: ";".into(),
                    source: ["id", "customer_id", "status", "total", "note", "Bestelldatum"]
                        .map(String::from)
                        .to_vec(),
                    columns: vec![
                        Some("id".into()),
                        Some("customer_id".into()),
                        Some("status".into()),
                        Some("total".into()),
                        Some("note".into()),
                        None,
                    ],
                    table_columns: ["id", "customer_id", "status", "total", "note", "created_at"]
                        .map(String::from)
                        .to_vec(),
                    rows,
                    more: true,
                    identity: Some("id".into()),
                    error: None,
                });
                self.dialog = Some(Dialog::Import(Box::new(f)));
            }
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
                    ssh: None,
                });
            }
            // Connection 1 of the demo has an SSH tunnel.
            "sshpassword" => {
                self.dialog = Some(Dialog::Password {
                    conn: 1,
                    password: String::new(),
                    save: false,
                    ssh: Some(crate::app::SshAsk {
                        passphrase: true,
                        wrong: true,
                    }),
                });
            }
            "hostkey" | "hostkeychanged" => {
                let changed = scene == "hostkeychanged";
                self.dialog = Some(Dialog::HostKey(Box::new(crate::app::HostKeyAsk {
                    conn: 1,
                    host: "bastion.example.com".into(),
                    port: 22,
                    key_type: "ssh-ed25519".into(),
                    fingerprint: "SHA256:Xq2Jx0b9RqQm6v1nC8bWZ3kq0dH4p9sYtLrE7uM2fGc".into(),
                    expected: changed.then(|| "SHA256:7hK1pVd0mQ3sZr8yLx5cN2wB9tE4fJ6gUaO1iR0kHnM".into()),
                    checked: false,
                })));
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
                // Connection 3 is production: confirm the UPDATE as the user would.
                if let Some(Dialog::ConfirmRun { tab, mut params, .. }) = self.dialog.take() {
                    params["confirmed"] = json!(true);
                    self.send_query(tab, &params);
                }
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

    /// Job list entries for the screenshot scene (display only; nothing runs).
    fn seed_jobs(&mut self) {
        use dbcraft_engine::jobs::{JobInfo, JobState, Progress};
        let job = |id: u64, kind: &'static str, label: String, path: &str, state: JobState| JobInfo {
            id,
            conn: 2,
            kind,
            label,
            path: path.into(),
            state,
            progress: Progress::default(),
            summary: String::new(),
            error_log: String::new(),
            started: None,
            ended: None,
            ms: 0,
        };
        let mut dump = job(
            901,
            "dump",
            trf("SQL dump of {db}", &[("db", "shop")]),
            "~/Downloads/shop-2026-12-19.sql",
            JobState::Done,
        );
        dump.summary = trf("{rows} rows, {size}", &[("rows", "48210"), ("size", "12.4 MB")]);
        let failed = job(
            902,
            "import",
            trf("Import into {table}", &[("table", "shop.customers")]),
            "~/Downloads/kunden.csv",
            JobState::Failed(format!(
                "{}: Duplicate entry 'a@example.com' for key 'uq_customers_email'. {}",
                trf("Lines {from}-{to}", &[("from", "2"), ("to", "1841")]),
                tr("Nothing was imported (rolled back).")
            )),
        );
        let mut running = job(
            903,
            "export",
            trf("Export {table}", &[("table", "shop.orders")]),
            "~/Downloads/orders.csv",
            JobState::Running,
        );
        running.progress = Progress {
            rows: 62_000,
            bytes: 5_400_000,
            total_rows: Some(100_000),
            ..Progress::default()
        };
        let mut script = job(
            904,
            "sqlfile",
            trf("Run {file}", &[("file", "migration.sql")]),
            "~/Downloads/migration.sql",
            JobState::Done,
        );
        script.summary = format!(
            "{} · {}",
            trf("{n} statements, {rows} rows changed", &[("n", "214"), ("rows", "1830")]),
            trf("{n} failed", &[("n", "2")])
        );
        script.progress.errors = 2;
        script.error_log = "~/Downloads/migration.sql.errors.log".into();
        self.s.jobs.list = vec![dump, failed, script, running];
    }
}
