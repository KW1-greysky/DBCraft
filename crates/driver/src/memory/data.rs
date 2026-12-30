//! Demo data sets. Deterministic: the same (table, column, row) always gives the same value,
//! so screenshots and tests are stable. Rows are generated on demand, never stored.

use dbcraft_core::{ColumnInfo, DbKind, ForeignKeyInfo, IndexInfo, ObjectPath, TableInfo, Value};

pub struct Schema {
    pub name: String,
    pub tables: Vec<TableInfo>,
    pub views: Vec<String>,
    pub procedures: Vec<String>,
    pub functions: Vec<String>,
    pub triggers: Vec<String>,
}

pub struct Database {
    pub name: String,
    pub schemas: Vec<Schema>,
}

pub struct Dataset {
    pub version: String,
    pub tls: Option<String>,
    pub databases: Vec<Database>,
}

impl Dataset {
    pub fn table(&self, path: &ObjectPath) -> Option<&TableInfo> {
        self.databases
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(&path.db))?
            .schemas
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&path.schema))?
            .tables
            .iter()
            .find(|t| t.path.table.eq_ignore_ascii_case(&path.table))
    }

    /// All tables of a database (any schema), for name lookup in statements.
    pub fn tables_in(&self, db: &str) -> Vec<&TableInfo> {
        self.databases
            .iter()
            .filter(|d| d.name.eq_ignore_ascii_case(db))
            .flat_map(|d| d.schemas.iter().flat_map(|s| s.tables.iter()))
            .collect()
    }
}

fn col(name: &str, ty: &str, nullable: bool, default: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        ty: ty.into(),
        nullable,
        default: default.into(),
        ..ColumnInfo::default()
    }
}

fn id_col(ty: &str) -> ColumnInfo {
    ColumnInfo {
        pk: true,
        auto: true,
        ..col("id", ty, false, "")
    }
}

fn index(name: &str, cols: &[&str], unique: bool) -> IndexInfo {
    IndexInfo {
        options: Vec::new(),
        tail: String::new(),
        name: name.into(),
        columns: cols.iter().map(|c| c.to_string()).collect(),
        unique,
        primary: name == "PRIMARY",
        kind: String::new(),
    }
}

fn fk(name: &str, column: &str, table: &str, on_delete: &str) -> ForeignKeyInfo {
    ForeignKeyInfo {
        name: name.into(),
        columns: vec![column.into()],
        ref_table: table.into(),
        ref_columns: vec!["id".into()],
        on_delete: on_delete.into(),
        on_update: "RESTRICT".into(),
        ref_schema: String::new(),
    }
}

fn shop_tables(kind: DbKind, db: &str, schema: &str) -> Vec<TableInfo> {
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
    let name100 = if ms { "nvarchar(100)" } else { "varchar(100)" };
    let long_text = if ms { "nvarchar(max)" } else { "text" };
    let p = |t: &str| ObjectPath::new(db, schema, t);
    vec![
        TableInfo {
            path: p("customers"),
            rows_estimate: 18_204,
            columns: vec![
                id_col(int),
                col("email", text, false, ""),
                col("first_name", name100, false, ""),
                col("last_name", name100, false, ""),
                col("country", "char(2)", false, "'DE'"),
                col("newsletter", boolean, false, "0"),
                col("password_hash", "varchar(255)", false, ""),
                col("created_at", dt, false, now),
            ],
            indexes: vec![
                index("PRIMARY", &["id"], true),
                index("uq_customers_email", &["email"], true),
            ],
            foreign_keys: vec![],
            checks: vec![],
            comment: "Registered shop customers".into(),
            rebuild_blocked: String::new(),
        },
        TableInfo {
            path: p("orders"),
            rows_estimate: 48_213,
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
                col("note", long_text, true, "NULL"),
            ],
            indexes: vec![
                index("PRIMARY", &["id"], true),
                index("ix_orders_customer", &["customer_id"], false),
                index("ix_orders_status_created", &["status", "created_at"], false),
            ],
            foreign_keys: vec![fk("fk_orders_customer", "customer_id", "customers", "RESTRICT")],
            checks: vec![dbcraft_core::CheckInfo {
                column: false,
                name: "chk_orders_total".into(),
                expr: "`total` >= 0".into(),
            }],
            comment: "One row per checkout".into(),
            rebuild_blocked: String::new(),
        },
        TableInfo {
            path: p("order_items"),
            rows_estimate: 131_877,
            columns: vec![
                id_col(big),
                col("order_id", big, false, ""),
                col("product_id", int, false, ""),
                col("quantity", "smallint", false, "1"),
                col("price", dec, false, ""),
            ],
            indexes: vec![index("PRIMARY", &["id"], true)],
            foreign_keys: vec![
                fk("fk_items_order", "order_id", "orders", "CASCADE"),
                fk("fk_items_product", "product_id", "products", "RESTRICT"),
            ],
            checks: vec![],
            comment: String::new(),
            rebuild_blocked: String::new(),
        },
        TableInfo {
            path: p("products"),
            rows_estimate: 2_315,
            columns: vec![
                id_col(int),
                col("sku", "varchar(32)", false, ""),
                col("name", text, false, ""),
                col("price", dec, false, ""),
                col("stock", int, false, "0"),
                col("active", boolean, false, "1"),
                col("image", blob, true, "NULL"),
            ],
            indexes: vec![index("PRIMARY", &["id"], true)],
            foreign_keys: vec![],
            checks: vec![],
            comment: String::new(),
            rebuild_blocked: String::new(),
        },
        TableInfo {
            path: p("audit_log"),
            rows_estimate: 2_904_118,
            columns: vec![
                col("event_time", dt, false, now),
                col("actor", "varchar(64)", false, ""),
                col("action", "varchar(64)", false, ""),
                col("payload", if ms { "nvarchar(max)" } else { "json" }, true, "NULL"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            checks: vec![],
            comment: "No primary key: read-only in the grid".into(),
            rebuild_blocked: String::new(),
        },
    ]
}

fn shop_schema(kind: DbKind, db: &str, schema: &str) -> Schema {
    Schema {
        name: schema.into(),
        tables: shop_tables(kind, db, schema),
        views: vec!["v_open_orders".into(), "v_revenue_by_month".into()],
        procedures: vec!["close_month".into()],
        functions: vec!["order_total".into()],
        triggers: vec!["trg_orders_audit".into()],
    }
}

fn empty_schema(name: &str) -> Schema {
    Schema {
        name: name.into(),
        tables: vec![],
        views: vec![],
        procedures: vec![],
        functions: vec![],
        triggers: vec![],
    }
}

/// Demo data sets by name: `shop_live`, `shop_staging`, `erp`, `wordpress`.
pub fn dataset(name: &str, kind: DbKind) -> Option<Dataset> {
    let tls = Some("TLS 1.3".to_string());
    Some(match name {
        "shop_live" => Dataset {
            version: "MariaDB 11.4.4".into(),
            tls,
            databases: vec![
                Database {
                    name: "shop".into(),
                    schemas: vec![shop_schema(kind, "shop", "")],
                },
                Database {
                    name: "shop_archive".into(),
                    schemas: vec![empty_schema("")],
                },
            ],
        },
        "shop_staging" => Dataset {
            version: "MariaDB 11.4.4".into(),
            tls,
            databases: vec![Database {
                name: "shop".into(),
                schemas: vec![shop_schema(kind, "shop", "")],
            }],
        },
        "erp" => {
            let mut sales = shop_schema(kind, "ErpShop", "sales");
            sales.tables.truncate(2);
            sales.views.clear();
            Dataset {
                version: "SQL Server 2022 (16.0.4165)".into(),
                tls: Some("TLS 1.2".into()),
                databases: vec![Database {
                    name: "ErpShop".into(),
                    schemas: vec![shop_schema(kind, "ErpShop", "dbo"), sales],
                }],
            }
        }
        "wordpress" => Dataset {
            version: "MySQL 8.4.3".into(),
            tls: None,
            databases: vec![Database {
                name: "wordpress".into(),
                schemas: vec![shop_schema(kind, "wordpress", "")],
            }],
        },
        _ => return None,
    })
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

fn pick<'a>(list: &[&'a str], s: u64) -> &'a str {
    list.get((s % list.len().max(1) as u64) as usize).copied().unwrap_or("")
}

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

/// Value of one cell; `row` counts from 0 in primary key order (id = row + 1).
pub fn cell(table: &str, column: &str, row: u64) -> Value {
    let table = table.to_ascii_lowercase();
    let column = column.to_ascii_lowercase();
    let (table, column) = (table.as_str(), column.as_str());
    let s = seed(table, column, row);
    let id = row + 1;
    match (table, column) {
        (_, "id") => Value::Int(id as i64),
        ("customers", "email") => {
            let f = pick(&FIRST, seed(table, "first_name", row)).to_lowercase();
            Value::Text(format!("{f}.{id}@example.org"))
        }
        (_, "first_name") => Value::Text(pick(&FIRST, s).into()),
        (_, "last_name") => Value::Text(pick(&LAST, s).into()),
        (_, "country") => Value::Text(pick(&["DE", "DE", "DE", "AT", "CH", "NL"], s).into()),
        (_, "newsletter") | (_, "active") => Value::Bool(!s.is_multiple_of(3)),
        (_, "password_hash") => Value::Text(format!("$argon2id$v=19$m=19456,t=2,p=1${s:016x}")),
        ("orders", "customer_id") => Value::Int((s % 18_204 + 1) as i64),
        ("orders", "status") => {
            Value::Text(pick(&["new", "paid", "paid", "shipped", "shipped", "cancelled"], s).into())
        }
        ("orders", "total") => Value::Dec(format!("{}.{:02}", 5 + s % 480, (s >> 7) % 100)),
        (_, "currency") => Value::Text(if s.is_multiple_of(11) { "CHF" } else { "EUR" }.into()),
        (_, "created_at") | (_, "event_time") => Value::DateTime(date(s, row / 160)),
        ("orders", "shipped_at") => {
            if s.is_multiple_of(3) {
                Value::Null
            } else {
                Value::DateTime(date(s, row / 160 + 2))
            }
        }
        ("orders", "note") => match s % 7 {
            0 => Value::Text("Bitte klingeln, Hinterhaus".into()),
            1 => Value::Text(String::new()),
            2 => Value::Text("Geschenkverpackung".into()),
            _ => Value::Null,
        },
        ("order_items", "order_id") => Value::Int((row / 3 + 1) as i64),
        ("order_items", "product_id") => Value::Int((s % 2_315 + 1) as i64),
        (_, "quantity") => Value::Int((1 + s % 4) as i64),
        (_, "price") => Value::Dec(format!("{}.{:02}", 2 + s % 120, [0, 49, 90, 95, 99][(s % 5) as usize])),
        (_, "sku") => Value::Text(format!("SKU-{:05}", id * 7)),
        ("products", "name") => Value::Text(pick(&PRODUCTS, s).into()),
        (_, "stock") => Value::Int((s % 250) as i64),
        (_, "image") => {
            if s.is_multiple_of(4) {
                Value::Null
            } else {
                Value::Bytes {
                    len: 20_000 + s % 900_000,
                    head: vec![0x89, b'P', b'N', b'G'],
                }
            }
        }
        (_, "actor") => Value::Text(pick(&["web", "cron", "admin:lena", "api:erp"], s).into()),
        (_, "action") => Value::Text(pick(&["order.create", "order.pay", "stock.update", "login"], s).into()),
        (_, "payload") => Value::Text(format!(
            "{{\"order\": {}, \"ip\": \"203.0.113.{}\"}}",
            s % 48_000,
            s % 250
        )),
        _ => Value::Text(format!("{column} {id}")),
    }
}
