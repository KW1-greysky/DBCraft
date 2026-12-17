//! Demo session: four connections served by the in-memory driver (no server needed).
//! Used by `dbcraft --demo`, `dbcraft-cli --demo`, screenshots and tests.

use dbcraft_core::{AgentAccess, ConnConfig, DbKind, Mark, SshAuth, SshConfig, TlsMode};

use crate::Session;

pub fn connections() -> Vec<ConnConfig> {
    let mut live = ConnConfig::new(1, "Shop Live", DbKind::MariaDb, "db.shop.example", "shop_admin");
    live.database = "shop".into();
    live.folder = "Kunde Shop".into();
    live.production = true;
    live.mark = Mark::Red;
    live.ssh = Some(SshConfig {
        host: "bastion.shop.example".into(),
        port: 22,
        user: "deploy".into(),
        auth: SshAuth::Key,
        key_file: "~/.ssh/id_ed25519".into(),
    });
    live.agent = AgentAccess::ReadOnly;
    live.agent_login = "shop_agent".into();
    live.demo = Some("shop_live".into());

    let mut staging = ConnConfig::new(2, "Shop Staging", DbKind::MariaDb, "staging.shop.example", "shop_dev");
    staging.database = "shop".into();
    staging.folder = "Kunde Shop".into();
    staging.mark = Mark::Amber;
    staging.agent = AgentAccess::ReadWrite;
    staging.demo = Some("shop_staging".into());

    let mut erp = ConnConfig::new(3, "ERP", DbKind::MsSql, "sql01.corp.example", "erp_reader");
    erp.database = "ErpShop".into();
    erp.folder = "Firma".into();
    erp.production = true;
    erp.mark = Mark::Blue;
    erp.agent = AgentAccess::ReadOnly;
    erp.demo = Some("erp".into());

    let mut local = ConnConfig::new(4, "Lokal", DbKind::MySql, "127.0.0.1", "root");
    local.database = "wordpress".into();
    local.tls = TlsMode::Off;
    local.demo = Some("wordpress".into());

    vec![live, staging, erp, local]
}

pub fn session() -> Session {
    let mut s = Session::new();
    s.conns = connections();
    s
}
