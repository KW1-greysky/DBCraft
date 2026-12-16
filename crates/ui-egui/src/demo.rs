//! Fake connections, schemas and rows for the clickdummy. Deterministic (no randomness), so
//! screenshots and tests always show the same data. Nothing here talks to a database.

use dbcraft_sql::Dialect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbKind {
    MySql,
    MariaDb,
    MsSql,
}

impl DbKind {
    pub const ALL: [DbKind; 3] = [DbKind::MySql, DbKind::MariaDb, DbKind::MsSql];

    pub fn label(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::MsSql => "SQL Server",
        }
    }

    pub fn dialect(self) -> Dialect {
        match self {
            Self::MySql | Self::MariaDb => Dialect::MySql,
            Self::MsSql => Dialect::MsSql,
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::MySql | Self::MariaDb => 3306,
            Self::MsSql => 1433,
        }
    }

    /// T-SQL databases have schemas (dbo, sales …); MySQL databases are the schema.
    pub fn has_schemas(self) -> bool {
        self == Self::MsSql
    }
}

/// Marker colour of a connection. Never the only signal: production also shows text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Red,
    Amber,
    Green,
    Blue,
}

#[derive(Clone, Debug)]
pub struct Connection {
    pub name: String,
    pub kind: DbKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub version: String,
    pub production: bool,
    pub mark: Mark,
    pub tls: bool,
    /// SSH tunnel host, if any.
    pub ssh: Option<String>,
    pub online: bool,
    pub folder: Option<String>,
    /// Agents may use this connection (MCP), and how.
    pub agent: AgentAccess,
    pub databases: Vec<Database>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAccess {
    None,
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Debug)]
pub struct Database {
    pub name: String,
    pub schemas: Vec<Schema>,
}

#[derive(Clone, Debug)]
pub struct Schema {
    /// Empty for MySQL (the database is the schema).
    pub name: String,
    pub tables: Vec<Table>,
    pub views: Vec<String>,
    pub procedures: Vec<String>,
    pub functions: Vec<String>,
    pub triggers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub rows: u64,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub default: String,
    pub pk: bool,
    pub auto: bool,
    pub comment: String,
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
}

#[derive(Clone, Debug)]
pub struct ForeignKey {
    pub name: String,
    pub column: String,
    pub ref_table: String,
    pub ref_column: String,
    pub on_delete: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    /// Exact decimal, kept as text (never via f64).
    Dec(String),
    Text(String),
    DateTime(String),
    Bool(bool),
    Bytes(u64),
}

impl Cell {
    pub fn display(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Int(v) => v.to_string(),
            Self::Dec(s) | Self::Text(s) | Self::DateTime(s) => s.clone(),
            Self::Bool(b) => if *b { "1" } else { "0" }.into(),
            Self::Bytes(n) => format!("[BLOB {}]", dbcraft_i18n::fmt_size(*n)),
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::Int(_) | Self::Dec(_) | Self::Bool(_))
    }
}

fn col(name: &str, ty: &str, nullable: bool, default: &str) -> Column {
    Column {
        name: name.into(),
        ty: ty.into(),
        nullable,
        default: default.into(),
        pk: false,
        auto: false,
        comment: String::new(),
    }
}

fn id_col(ty: &str) -> Column {
    Column {
        pk: true,
        auto: true,
        ..col("id", ty, false, "")
    }
}

fn shop_tables(kind: DbKind) -> Vec<Table> {
    let ms = kind == DbKind::MsSql;
    let (int, big, text, dt, dec, boolean, blob) = if ms {
        (
            "int",
            "bigint",
            "nvarchar(255)",
            "datetime2",
            "decimal(10,2)",
            "bit",
            "varbinary(max)",
        )
    } else {
        (
            "int unsigned",
            "bigint unsigned",
            "varchar(255)",
            "datetime",
            "decimal(10,2)",
            "tinyint(1)",
            "mediumblob",
        )
    };
    let now = if ms { "SYSDATETIME()" } else { "CURRENT_TIMESTAMP" };
    vec![
        Table {
            name: "customers".into(),
            rows: 18_204,
            columns: vec![
                id_col(int),
                col("email", text, false, ""),
                col(
                    "first_name",
                    if ms { "nvarchar(100)" } else { "varchar(100)" },
                    false,
                    "",
                ),
                col(
                    "last_name",
                    if ms { "nvarchar(100)" } else { "varchar(100)" },
                    false,
                    "",
                ),
                col("country", "char(2)", false, "'DE'"),
                col("newsletter", boolean, false, "0"),
                col("password_hash", "varchar(255)", false, ""),
                col("created_at", dt, false, now),
            ],
            indexes: vec![
                Index {
                    name: "PRIMARY".into(),
                    columns: vec!["id".into()],
                    unique: true,
                },
                Index {
                    name: "uq_customers_email".into(),
                    columns: vec!["email".into()],
                    unique: true,
                },
            ],
            foreign_keys: vec![],
            comment: "Registered shop customers".into(),
        },
        Table {
            name: "orders".into(),
            rows: 48_213,
            columns: vec![
                id_col(big),
                col("customer_id", int, false, ""),
                col(
                    "status",
                    if ms {
                        "varchar(20)"
                    } else {
                        "enum('new','paid','shipped','cancelled')"
                    },
                    false,
                    "'new'",
                ),
                col("total", dec, false, "0.00"),
                col("currency", "char(3)", false, "'EUR'"),
                col("created_at", dt, false, now),
                col("shipped_at", dt, true, "NULL"),
                col("note", if ms { "nvarchar(max)" } else { "text" }, true, "NULL"),
            ],
            indexes: vec![
                Index {
                    name: "PRIMARY".into(),
                    columns: vec!["id".into()],
                    unique: true,
                },
                Index {
                    name: "ix_orders_customer".into(),
                    columns: vec!["customer_id".into()],
                    unique: false,
                },
                Index {
                    name: "ix_orders_status_created".into(),
                    columns: vec!["status".into(), "created_at".into()],
                    unique: false,
                },
            ],
            foreign_keys: vec![ForeignKey {
                name: "fk_orders_customer".into(),
                column: "customer_id".into(),
                ref_table: "customers".into(),
                ref_column: "id".into(),
                on_delete: "RESTRICT".into(),
            }],
            comment: "One row per checkout".into(),
        },
        Table {
            name: "order_items".into(),
            rows: 131_877,
            columns: vec![
                id_col(big),
                col("order_id", big, false, ""),
                col("product_id", int, false, ""),
                col("quantity", "smallint", false, "1"),
                col("price", dec, false, ""),
            ],
            indexes: vec![Index {
                name: "PRIMARY".into(),
                columns: vec!["id".into()],
                unique: true,
            }],
            foreign_keys: vec![
                ForeignKey {
                    name: "fk_items_order".into(),
                    column: "order_id".into(),
                    ref_table: "orders".into(),
                    ref_column: "id".into(),
                    on_delete: "CASCADE".into(),
                },
                ForeignKey {
                    name: "fk_items_product".into(),
                    column: "product_id".into(),
                    ref_table: "products".into(),
                    ref_column: "id".into(),
                    on_delete: "RESTRICT".into(),
                },
            ],
            comment: String::new(),
        },
        Table {
            name: "products".into(),
            rows: 2_315,
            columns: vec![
                id_col(int),
                col("sku", "varchar(32)", false, ""),
                col("name", text, false, ""),
                col("price", dec, false, ""),
                col("stock", int, false, "0"),
                col("active", boolean, false, "1"),
                col("image", blob, true, "NULL"),
            ],
            indexes: vec![Index {
                name: "PRIMARY".into(),
                columns: vec!["id".into()],
                unique: true,
            }],
            foreign_keys: vec![],
            comment: String::new(),
        },
        Table {
            name: "audit_log".into(),
            rows: 2_904_118,
            columns: vec![
                col("event_time", dt, false, now),
                col("actor", "varchar(64)", false, ""),
                col("action", "varchar(64)", false, ""),
                col("payload", if ms { "nvarchar(max)" } else { "json" }, true, "NULL"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            comment: "No primary key: read-only in the grid".into(),
        },
    ]
}

fn shop_schema(kind: DbKind, name: &str) -> Schema {
    Schema {
        name: name.into(),
        tables: shop_tables(kind),
        views: vec!["v_open_orders".into(), "v_revenue_by_month".into()],
        procedures: vec!["close_month".into()],
        functions: vec!["order_total".into()],
        triggers: vec!["trg_orders_audit".into()],
    }
}

fn mysql_db(name: &str, kind: DbKind) -> Database {
    Database {
        name: name.into(),
        schemas: vec![shop_schema(kind, "")],
    }
}

fn empty_db(name: &str) -> Database {
    Database {
        name: name.into(),
        schemas: vec![Schema {
            name: String::new(),
            tables: vec![],
            views: vec![],
            procedures: vec![],
            functions: vec![],
            triggers: vec![],
        }],
    }
}

pub fn connections() -> Vec<Connection> {
    vec![
        Connection {
            name: "Shop Live".into(),
            kind: DbKind::MariaDb,
            host: "db.shop.example".into(),
            port: 3306,
            user: "shop_admin".into(),
            version: "MariaDB 11.4.4".into(),
            production: true,
            mark: Mark::Red,
            tls: true,
            ssh: Some("bastion.shop.example".into()),
            online: true,
            folder: Some("Kunde Shop".into()),
            agent: AgentAccess::ReadOnly,
            databases: vec![mysql_db("shop", DbKind::MariaDb), empty_db("shop_archive")],
        },
        Connection {
            name: "Shop Staging".into(),
            kind: DbKind::MariaDb,
            host: "staging.shop.example".into(),
            port: 3306,
            user: "shop_dev".into(),
            version: "MariaDB 11.4.4".into(),
            production: false,
            mark: Mark::Amber,
            tls: true,
            ssh: None,
            online: true,
            folder: Some("Kunde Shop".into()),
            agent: AgentAccess::ReadWrite,
            databases: vec![mysql_db("shop", DbKind::MariaDb)],
        },
        Connection {
            name: "ERP".into(),
            kind: DbKind::MsSql,
            host: "sql01.corp.example".into(),
            port: 1433,
            user: "erp_reader".into(),
            version: "SQL Server 2022 (16.0.4165)".into(),
            production: true,
            mark: Mark::Blue,
            tls: true,
            ssh: None,
            online: true,
            folder: Some("Firma".into()),
            agent: AgentAccess::ReadOnly,
            databases: vec![Database {
                name: "ErpShop".into(),
                schemas: vec![shop_schema(DbKind::MsSql, "dbo"), {
                    let mut s = shop_schema(DbKind::MsSql, "sales");
                    s.tables.truncate(2);
                    s.views.clear();
                    s
                }],
            }],
        },
        Connection {
            name: "Lokal".into(),
            kind: DbKind::MySql,
            host: "127.0.0.1".into(),
            port: 3306,
            user: "root".into(),
            version: "MySQL 8.4.3".into(),
            production: false,
            mark: Mark::None,
            tls: false,
            ssh: None,
            online: false,
            folder: None,
            agent: AgentAccess::None,
            databases: vec![mysql_db("wordpress", DbKind::MySql)],
        },
    ]
}

/// Small deterministic hash so every (table, column, row) gets a stable value.
fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

fn seed(table: &str, col: &str, row: u64) -> u64 {
    let mut h = 1469598103934665603u64;
    for b in table.bytes().chain([0]).chain(col.bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(1099511628211);
    }
    mix(h ^ row.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

const FIRST: [&str; 16] = [
    "Anna", "Ben", "Clara", "David", "Elif", "Finn", "Greta", "Hannes", "Ida", "Jonas", "Kerstin", "Lukas", "Mila",
    "Noah", "Olga", "Paul",
];
const LAST: [&str; 12] = [
    "Müller",
    "Schmidt",
    "Schneider",
    "Fischer",
    "Weber",
    "Meyer",
    "Wagner",
    "Becker",
    "Hoffmann",
    "Schulz",
    "Koch",
    "Yılmaz",
];
const PRODUCTS: [&str; 10] = [
    "Kaffeebecher",
    "Notizbuch A5",
    "Rucksack",
    "Trinkflasche",
    "Stirnlampe",
    "Wanderkarte",
    "Thermoskanne",
    "Regenjacke",
    "Socken (3er)",
    "Taschenmesser",
];

fn date(seed: u64, base_day: u64) -> String {
    let day = base_day + seed % 330;
    let (m, d) = (1 + (day / 28) % 12, 1 + day % 28);
    format!(
        "2026-{m:02}-{d:02} {:02}:{:02}:{:02}",
        seed % 24,
        (seed >> 8) % 60,
        (seed >> 16) % 60
    )
}

/// The value of one cell of a demo table. `row` counts from 0 in primary key order.
pub fn cell(table: &str, column: &str, row: u64) -> Cell {
    let s = seed(table, column, row);
    let id = row + 1;
    match (table, column) {
        (_, "id") => Cell::Int(id as i64),
        ("customers", "email") => {
            let f = FIRST[(seed(table, "first_name", row) % 16) as usize].to_lowercase();
            Cell::Text(format!("{f}.{id}@example.org"))
        }
        (_, "first_name") => Cell::Text(FIRST[(s % 16) as usize].into()),
        (_, "last_name") => Cell::Text(LAST[(s % 12) as usize].into()),
        (_, "country") => Cell::Text(["DE", "DE", "DE", "AT", "CH", "NL"][(s % 6) as usize].into()),
        (_, "newsletter") | (_, "active") => Cell::Bool(!s.is_multiple_of(3)),
        (_, "password_hash") => Cell::Text(format!("$argon2id$v=19$m=19456,t=2,p=1${:016x}", s)),
        ("orders", "customer_id") => Cell::Int((s % 18_204 + 1) as i64),
        ("orders", "status") => {
            Cell::Text(["new", "paid", "paid", "shipped", "shipped", "cancelled"][(s % 6) as usize].into())
        }
        ("orders", "total") => Cell::Dec(format!("{}.{:02}", 5 + s % 480, (s >> 7) % 100)),
        (_, "currency") => Cell::Text(if s.is_multiple_of(11) { "CHF" } else { "EUR" }.into()),
        (_, "created_at") | (_, "event_time") => Cell::DateTime(date(s, row / 160)),
        ("orders", "shipped_at") => {
            if s.is_multiple_of(3) {
                Cell::Null
            } else {
                Cell::DateTime(date(s, row / 160 + 2))
            }
        }
        ("orders", "note") => match s % 7 {
            0 => Cell::Text("Bitte klingeln, Hinterhaus".into()),
            1 => Cell::Text(String::new()),
            2 => Cell::Text("Geschenkverpackung".into()),
            _ => Cell::Null,
        },
        ("order_items", "order_id") => Cell::Int((row / 3 + 1) as i64),
        ("order_items", "product_id") => Cell::Int((s % 2_315 + 1) as i64),
        (_, "quantity") => Cell::Int((1 + s % 4) as i64),
        (_, "price") => Cell::Dec(format!("{}.{:02}", 2 + s % 120, [0, 49, 90, 95, 99][(s % 5) as usize])),
        (_, "sku") => Cell::Text(format!("SKU-{:05}", id * 7)),
        ("products", "name") => Cell::Text(PRODUCTS[(s % 10) as usize].into()),
        (_, "stock") => Cell::Int((s % 250) as i64),
        (_, "image") => {
            if s.is_multiple_of(4) {
                Cell::Null
            } else {
                Cell::Bytes(20_000 + s % 900_000)
            }
        }
        (_, "actor") => Cell::Text(["web", "cron", "admin:lena", "api:erp"][(s % 4) as usize].into()),
        (_, "action") => Cell::Text(["order.create", "order.pay", "stock.update", "login"][(s % 4) as usize].into()),
        (_, "payload") => Cell::Text(format!(
            "{{\"order\": {}, \"ip\": \"203.0.113.{}\"}}",
            s % 48_000,
            s % 250
        )),
        _ => Cell::Text(format!("{column} {id}")),
    }
}

/// Saved query history entries (newest first): (time, connection, statement, duration ms, rows).
pub fn history() -> Vec<(&'static str, &'static str, &'static str, u32, &'static str)> {
    vec![
        (
            "14:32:08",
            "Shop Staging",
            "SELECT status, COUNT(*) FROM orders GROUP BY status",
            12,
            "4 rows",
        ),
        (
            "14:30:51",
            "Shop Staging",
            "UPDATE orders SET note = 'Geschenkverpackung' WHERE id = 1007",
            3,
            "1 row affected",
        ),
        (
            "14:12:40",
            "ERP",
            "SELECT TOP 100 * FROM dbo.orders ORDER BY created_at DESC",
            41,
            "100 rows",
        ),
        (
            "13:58:02",
            "Shop Live",
            "EXPLAIN SELECT * FROM orders WHERE customer_id = 42",
            2,
            "2 rows",
        ),
        (
            "11:04:17",
            "Shop Live",
            "SELECT * FROM customers WHERE email LIKE '%@example.org'",
            188,
            "1 000 rows (limited)",
        ),
    ]
}

/// Protocol log: (time, connection, text). Values of secrets are already redacted.
pub fn log() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            "14:32:08",
            "Shop Staging",
            "SELECT status, COUNT(*) FROM `orders` GROUP BY status",
        ),
        (
            "14:31:02",
            "Shop Staging",
            "SELECT * FROM `shop`.`orders` ORDER BY `id` LIMIT 1000 OFFSET 0",
        ),
        ("14:30:59", "Shop Staging", "SHOW FULL COLUMNS FROM `shop`.`orders`"),
        (
            "14:30:58",
            "Shop Staging",
            "Connected: MariaDB 11.4.4, TLS 1.3 (TLS_AES_256_GCM_SHA384)",
        ),
        (
            "14:12:40",
            "ERP",
            "SELECT TOP 100 * FROM [dbo].[orders] ORDER BY [created_at] DESC",
        ),
        ("14:12:39", "ERP", "Connected: SQL Server 2022, encrypted (TLS 1.2)"),
        (
            "13:57:55",
            "Shop Live",
            "SSH tunnel: bastion.shop.example:22 -> db.shop.example:3306 (key ~/.ssh/id_ed25519)",
        ),
        ("13:57:54", "Shop Live", "Login shop_admin, password: ********"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_stable_and_typed() {
        assert_eq!(cell("orders", "id", 0), Cell::Int(1));
        assert_eq!(cell("orders", "total", 5), cell("orders", "total", 5));
        assert!(matches!(cell("orders", "total", 5), Cell::Dec(_)));
        assert!((0..50).any(|r| cell("orders", "shipped_at", r) == Cell::Null));
    }

    #[test]
    fn every_demo_table_has_columns_and_mssql_has_schemas() {
        for c in connections() {
            for d in &c.databases {
                for s in &d.schemas {
                    assert_eq!(s.name.is_empty(), !c.kind.has_schemas(), "{}", c.name);
                    for t in &s.tables {
                        assert!(!t.columns.is_empty(), "{}", t.name);
                    }
                }
            }
        }
    }
}
