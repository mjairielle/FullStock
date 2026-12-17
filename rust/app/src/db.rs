use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{PgPool, Row, SqlitePool};
use tokio::sync::RwLock;
use url::Url;

use crate::auth::hash_password;

const DEFAULT_SQLITE_URL: &str = "sqlite:///data/local.db";
const STORE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub enum Db {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbConfig {
    pub url: String,
    pub is_sqlite: bool,
    pub is_tx_pooler: bool,
    pub pool_pre_ping: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRow {
    pub user_id: String,
    pub name: String,
    pub email: String,
    pub password_hash: Option<String>,
    pub oauth_provider: Option<String>,
    pub oauth_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreRow {
    pub store_id: String,
    pub user_id: String,
    pub store_name: String,
    pub location: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkuRow {
    pub sku_id: String,
    pub store_id: String,
    pub product_name: String,
    pub category: Option<String>,
    pub unit_cost: f64,
    pub order_cost: f64,
    pub hold_cost_annual: f64,
    pub lead_time_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockRow {
    pub sku_id: String,
    pub store_id: String,
    pub qty_on_hand: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaleRow {
    pub sale_id: String,
    pub sku_id: String,
    pub store_id: String,
    pub qty_sold: i64,
    pub sale_date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricRow {
    pub sku_id: String,
    pub store_id: String,
    pub timestamp: Option<String>,
    pub daily_demand_simple: f64,
    pub daily_demand_weighted: f64,
    pub safety_stock: f64,
    pub eoq: f64,
    pub rop: f64,
    pub days_of_cover: f64,
    pub trend_14d: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRow {
    pub sku_id: String,
    pub store_id: String,
    pub product_name: String,
    pub qty_on_hand: i64,
    pub rop: f64,
    pub eoq: f64,
    pub days_of_cover: f64,
    pub trend_14d: f64,
    pub severity: String,
    pub should_buy: bool,
    pub qty_to_buy: i64,
    pub low_demand_flag: bool,
    pub reason: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockJoinedRow {
    pub sku_id: String,
    pub product_name: String,
    pub category: String,
    pub unit_cost: f64,
    pub lead_time_days: i64,
    pub qty_on_hand: i64,
    pub rop: f64,
    pub eoq: f64,
    pub safety_stock: f64,
    pub daily_demand: f64,
    pub days_of_cover: f64,
    pub trend_14d: f64,
    pub severity: String,
    pub metric_timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SummaryOut {
    pub total_skus: i64,
    pub critical: i64,
    pub warning: i64,
    pub info: i64,
    pub ok: i64,
    pub total_stock_value: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditLogView {
    pub log_id: String,
    pub user_id: String,
    pub store_id: String,
    pub action: String,
    pub details: String,
    pub timestamp: String,
    pub username: String,
}

pub type StoreCache = Arc<RwLock<HashMap<String, (Instant, Vec<StoreRow>)>>>;

pub fn new_store_cache() -> StoreCache {
    Arc::new(RwLock::new(HashMap::new()))
}

pub fn utc_now_iso() -> String {
    let dt = Utc::now();
    if dt.timestamp_subsec_nanos() == 0 {
        dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
    }
}

pub fn build_db_config(raw_url: Option<&str>) -> DbConfig {
    let trimmed = raw_url.unwrap_or("").trim();
    let raw = if trimmed.is_empty() {
        DEFAULT_SQLITE_URL
    } else {
        trimmed
    };
    if raw.starts_with("sqlite") {
        return DbConfig {
            url: raw.to_string(),
            is_sqlite: true,
            is_tx_pooler: false,
            pool_pre_ping: false,
        };
    }

    let normalized = if let Some(rest) = raw.strip_prefix("postgres://") {
        format!("postgresql://{rest}")
    } else {
        raw.to_string()
    };

    let Ok(mut parsed) = Url::parse(&normalized) else {
        return DbConfig {
            url: normalized,
            is_sqlite: false,
            is_tx_pooler: false,
            pool_pre_ping: true,
        };
    };

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let is_supabase = host.ends_with(".supabase.co") || host.ends_with(".supabase.com");
    let query_pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let pgbouncer_val = query_pairs
        .iter()
        .find(|(k, _)| k == "pgbouncer")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    let is_tx_pooler =
        parsed.port() == Some(6543) || matches!(pgbouncer_val.as_str(), "1" | "true" | "yes");

    let mut filtered: Vec<(String, String)> = query_pairs
        .into_iter()
        .filter(|(k, _)| k != "pgbouncer")
        .collect();
    if is_supabase && !filtered.iter().any(|(k, _)| k == "sslmode") {
        filtered.push(("sslmode".into(), "require".into()));
    }

    if filtered.is_empty() {
        parsed.set_query(None);
    } else {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &filtered {
            ser.append_pair(k, v);
        }
        parsed.set_query(Some(&ser.finish()));
    }

    DbConfig {
        url: parsed.into(),
        is_sqlite: false,
        is_tx_pooler,
        pool_pre_ping: !is_tx_pooler,
    }
}

fn sqlite_connect_target(url: &str) -> String {
    if url == "sqlite:///:memory:" || url == "sqlite::memory:" {
        return "sqlite::memory:".to_string();
    }
    if let Some(path) = url.strip_prefix("sqlite:///")
        && !path.is_empty()
        && path != ":memory:"
    {
        if let Some(parent) = Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        return format!("sqlite://{path}");
    }
    url.to_string()
}

pub async fn connect(raw_url: Option<&str>) -> Result<Db, sqlx::Error> {
    let cfg = build_db_config(raw_url);
    if cfg.is_sqlite {
        let target = sqlite_connect_target(&cfg.url);
        let opts = SqliteConnectOptions::from_str(&target)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        let max_conns = if target == "sqlite::memory:" { 1 } else { 5 };
        let pool = SqlitePoolOptions::new()
            .max_connections(max_conns)
            .connect_with(opts)
            .await?;
        return Ok(Db::Sqlite(pool));
    }

    let mut opts = PgConnectOptions::from_str(&cfg.url)?;
    if cfg.is_tx_pooler {
        // Keep a persistent pool while disabling prepared statement cache for Supavisor tx mode.
        opts = opts.statement_cache_capacity(0);
    }
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .idle_timeout(Duration::from_secs(300))
        .acquire_timeout(Duration::from_secs(15))
        .test_before_acquire(cfg.pool_pre_ping)
        .connect_with(opts)
        .await?;
    Ok(Db::Postgres(pool))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round_ties_even() / 100.0
}

fn sev_rank(sev: &str) -> i32 {
    match sev {
        "critical" => 0,
        "warning" => 1,
        "info" => 2,
        "ok" => 3,
        _ => 99,
    }
}

fn sku_to_json(sku: &SkuRow) -> Value {
    json!({
        "sku_id": sku.sku_id,
        "store_id": sku.store_id,
        "product_name": sku.product_name,
        "category": sku.category,
        "unit_cost": sku.unit_cost,
        "order_cost": sku.order_cost,
        "hold_cost_annual": sku.hold_cost_annual,
        "lead_time_days": sku.lead_time_days,
    })
}

fn sale_to_json(sale: &SaleRow) -> Value {
    json!({
        "sale_id": sale.sale_id,
        "sku_id": sale.sku_id,
        "store_id": sale.store_id,
        "qty_sold": sale.qty_sold,
        "sale_date": sale.sale_date,
    })
}

fn metric_to_json(m: &MetricRow) -> Value {
    json!({
        "sku_id": m.sku_id,
        "store_id": m.store_id,
        "timestamp": m.timestamp,
        "daily_demand_simple": m.daily_demand_simple,
        "daily_demand_weighted": m.daily_demand_weighted,
        "safety_stock": m.safety_stock,
        "eoq": m.eoq,
        "rop": m.rop,
        "days_of_cover": m.days_of_cover,
        "trend_14d": m.trend_14d,
    })
}

fn json_f64(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn json_i64(v: &Value, key: &str) -> i64 {
    v.get(key)
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn json_bool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn json_str(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn metric_from_json(sku_id: &str, store_id: &str, v: &Value) -> MetricRow {
    MetricRow {
        sku_id: sku_id.to_string(),
        store_id: store_id.to_string(),
        timestamp: Some(json_str(v, "timestamp")),
        daily_demand_simple: json_f64(v, "daily_demand_simple"),
        daily_demand_weighted: json_f64(v, "daily_demand_weighted"),
        safety_stock: json_f64(v, "safety_stock"),
        eoq: json_f64(v, "eoq"),
        rop: json_f64(v, "rop"),
        days_of_cover: json_f64(v, "days_of_cover"),
        trend_14d: json_f64(v, "trend_14d"),
    }
}

pub fn alert_from_json(v: &Value) -> AlertRow {
    AlertRow {
        sku_id: json_str(v, "sku_id"),
        store_id: json_str(v, "store_id"),
        product_name: json_str(v, "product_name"),
        qty_on_hand: json_i64(v, "qty_on_hand"),
        rop: json_f64(v, "rop"),
        eoq: json_f64(v, "eoq"),
        days_of_cover: json_f64(v, "days_of_cover"),
        trend_14d: json_f64(v, "trend_14d"),
        severity: json_str(v, "severity"),
        should_buy: json_bool(v, "should_buy"),
        qty_to_buy: json_i64(v, "qty_to_buy"),
        low_demand_flag: json_bool(v, "low_demand_flag"),
        reason: json_str(v, "reason"),
        timestamp: json_str(v, "timestamp"),
    }
}

fn is_fresh_metric(ts_opt: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(ts) = ts_opt else {
        return false;
    };
    let s = ts.trim();
    let norm = if s.ends_with("+00:00Z") {
        s[..s.len() - 1].to_string()
    } else if let Some(prefix) = s.strip_suffix('Z') {
        format!("{prefix}+00:00")
    } else {
        s.to_string()
    };
    DateTime::parse_from_rfc3339(&norm)
        .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds() < 3600)
        .unwrap_or(false)
}

impl Db {
    pub async fn init_db(&self) -> Result<(), sqlx::Error> {
        let stmts: Vec<&str> = match self {
            Db::Sqlite(_) => vec![
                "CREATE TABLE IF NOT EXISTS users (user_id VARCHAR(20) PRIMARY KEY, name VARCHAR(100) NOT NULL, email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255), oauth_provider VARCHAR(50), oauth_id VARCHAR(255), created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_users_email ON users (email)",
                "CREATE TABLE IF NOT EXISTS stores (store_id VARCHAR(20) PRIMARY KEY, user_id VARCHAR(20) NOT NULL, store_name VARCHAR(100) NOT NULL, location VARCHAR(100), created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_stores_user_id ON stores (user_id)",
                "CREATE TABLE IF NOT EXISTS skus (sku_id VARCHAR(20) PRIMARY KEY, store_id VARCHAR(20) NOT NULL, product_name VARCHAR(150) NOT NULL, category VARCHAR(100), unit_cost FLOAT DEFAULT 0, order_cost FLOAT DEFAULT 0, hold_cost_annual FLOAT DEFAULT 0, lead_time_days INTEGER DEFAULT 7, created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_skus_store_id ON skus (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_skus_category ON skus (category)",
                "CREATE TABLE IF NOT EXISTS stock (id INTEGER PRIMARY KEY AUTOINCREMENT, stock_id VARCHAR(20), sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, qty_on_hand INTEGER DEFAULT 0, created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_stock_sku_id ON stock (sku_id)",
                "CREATE INDEX IF NOT EXISTS idx_stock_store_id ON stock (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_stock_sku_store ON stock (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS sales_log (sale_id VARCHAR(20) PRIMARY KEY, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, qty_sold INTEGER NOT NULL, sale_date VARCHAR(50) NOT NULL, created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_sales_sku_id ON sales_log (sku_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_store_id ON sales_log (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_date ON sales_log (sale_date)",
                "CREATE INDEX IF NOT EXISTS idx_sales_sku_store ON sales_log (sku_id, store_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_store_date ON sales_log (store_id, sale_date)",
                "CREATE TABLE IF NOT EXISTS metrics (id INTEGER PRIMARY KEY AUTOINCREMENT, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, timestamp VARCHAR(50), daily_demand_simple FLOAT DEFAULT 0, daily_demand_weighted FLOAT DEFAULT 0, safety_stock FLOAT DEFAULT 0, eoq FLOAT DEFAULT 0, rop FLOAT DEFAULT 0, days_of_cover FLOAT DEFAULT 0, trend_14d FLOAT DEFAULT 0)",
                "CREATE INDEX IF NOT EXISTS idx_metrics_store_id ON metrics (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_metrics_sku_store ON metrics (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS alerts (id INTEGER PRIMARY KEY AUTOINCREMENT, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, product_name VARCHAR(150), qty_on_hand INTEGER DEFAULT 0, rop FLOAT DEFAULT 0, eoq FLOAT DEFAULT 0, days_of_cover FLOAT DEFAULT 0, trend_14d FLOAT DEFAULT 0, severity VARCHAR(20), should_buy BOOLEAN DEFAULT 0, qty_to_buy INTEGER DEFAULT 0, low_demand_flag BOOLEAN DEFAULT 0, reason VARCHAR(255), timestamp VARCHAR(50))",
                "CREATE INDEX IF NOT EXISTS idx_alerts_store_id ON alerts (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_alerts_sku_store ON alerts (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS audit_log (log_id VARCHAR(20) PRIMARY KEY, user_id VARCHAR(20) NOT NULL, store_id VARCHAR(20), action VARCHAR(50) NOT NULL, details TEXT, timestamp VARCHAR(50), created_at DATETIME, updated_at DATETIME)",
                "CREATE INDEX IF NOT EXISTS idx_audit_user_id ON audit_log (user_id)",
                "CREATE INDEX IF NOT EXISTS idx_audit_store_id ON audit_log (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_audit_store_ts ON audit_log (store_id, timestamp, created_at)",
            ],
            Db::Postgres(_) => vec![
                "CREATE TABLE IF NOT EXISTS users (user_id VARCHAR(20) PRIMARY KEY, name VARCHAR(100) NOT NULL, email VARCHAR(255) NOT NULL UNIQUE, password_hash VARCHAR(255), oauth_provider VARCHAR(50), oauth_id VARCHAR(255), created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_users_email ON users (email)",
                "CREATE TABLE IF NOT EXISTS stores (store_id VARCHAR(20) PRIMARY KEY, user_id VARCHAR(20) NOT NULL, store_name VARCHAR(100) NOT NULL, location VARCHAR(100), created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_stores_user_id ON stores (user_id)",
                "CREATE TABLE IF NOT EXISTS skus (sku_id VARCHAR(20) PRIMARY KEY, store_id VARCHAR(20) NOT NULL, product_name VARCHAR(150) NOT NULL, category VARCHAR(100), unit_cost DOUBLE PRECISION DEFAULT 0, order_cost DOUBLE PRECISION DEFAULT 0, hold_cost_annual DOUBLE PRECISION DEFAULT 0, lead_time_days INTEGER DEFAULT 7, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_skus_store_id ON skus (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_skus_category ON skus (category)",
                "CREATE TABLE IF NOT EXISTS stock (id INTEGER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, stock_id VARCHAR(20), sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, qty_on_hand INTEGER DEFAULT 0, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_stock_sku_id ON stock (sku_id)",
                "CREATE INDEX IF NOT EXISTS idx_stock_store_id ON stock (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_stock_sku_store ON stock (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS sales_log (sale_id VARCHAR(20) PRIMARY KEY, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, qty_sold INTEGER NOT NULL, sale_date VARCHAR(50) NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_sales_sku_id ON sales_log (sku_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_store_id ON sales_log (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_date ON sales_log (sale_date)",
                "CREATE INDEX IF NOT EXISTS idx_sales_sku_store ON sales_log (sku_id, store_id)",
                "CREATE INDEX IF NOT EXISTS idx_sales_store_date ON sales_log (store_id, sale_date)",
                "CREATE TABLE IF NOT EXISTS metrics (id INTEGER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, timestamp VARCHAR(50), daily_demand_simple DOUBLE PRECISION DEFAULT 0, daily_demand_weighted DOUBLE PRECISION DEFAULT 0, safety_stock DOUBLE PRECISION DEFAULT 0, eoq DOUBLE PRECISION DEFAULT 0, rop DOUBLE PRECISION DEFAULT 0, days_of_cover DOUBLE PRECISION DEFAULT 0, trend_14d DOUBLE PRECISION DEFAULT 0)",
                "CREATE INDEX IF NOT EXISTS idx_metrics_store_id ON metrics (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_metrics_sku_store ON metrics (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS alerts (id INTEGER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, sku_id VARCHAR(20) NOT NULL, store_id VARCHAR(20) NOT NULL, product_name VARCHAR(150), qty_on_hand INTEGER DEFAULT 0, rop DOUBLE PRECISION DEFAULT 0, eoq DOUBLE PRECISION DEFAULT 0, days_of_cover DOUBLE PRECISION DEFAULT 0, trend_14d DOUBLE PRECISION DEFAULT 0, severity VARCHAR(20), should_buy BOOLEAN DEFAULT FALSE, qty_to_buy INTEGER DEFAULT 0, low_demand_flag BOOLEAN DEFAULT FALSE, reason VARCHAR(255), timestamp VARCHAR(50))",
                "CREATE INDEX IF NOT EXISTS idx_alerts_store_id ON alerts (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_alerts_sku_store ON alerts (sku_id, store_id)",
                "CREATE TABLE IF NOT EXISTS audit_log (log_id VARCHAR(20) PRIMARY KEY, user_id VARCHAR(20) NOT NULL, store_id VARCHAR(20), action VARCHAR(50) NOT NULL, details TEXT, timestamp VARCHAR(50), created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
                "CREATE INDEX IF NOT EXISTS idx_audit_user_id ON audit_log (user_id)",
                "CREATE INDEX IF NOT EXISTS idx_audit_store_id ON audit_log (store_id)",
                "CREATE INDEX IF NOT EXISTS idx_audit_store_ts ON audit_log (store_id, timestamp, created_at)",
            ],
        };

        for sql in stmts {
            match self {
                Db::Sqlite(pool) => {
                    sqlx::query(sql).execute(pool).await?;
                }
                Db::Postgres(pool) => {
                    sqlx::query(sql).execute(pool).await?;
                }
            }
        }
        Ok(())
    }

    pub async fn has_any_users(&self) -> Result<bool, sqlx::Error> {
        let count: i64 = match self {
            Db::Sqlite(pool) => sqlx::query_scalar("SELECT 1 FROM users LIMIT 1")
                .fetch_optional(pool)
                .await?
                .unwrap_or(0),
            Db::Postgres(pool) => sqlx::query_scalar("SELECT 1 FROM users LIMIT 1")
                .fetch_optional(pool)
                .await?
                .unwrap_or(0),
        };
        Ok(count == 1)
    }

    pub async fn has_any_alerts(&self, store_id: &str) -> Result<bool, sqlx::Error> {
        let found: i64 = match self {
            Db::Sqlite(pool) => {
                sqlx::query_scalar("SELECT 1 FROM alerts WHERE store_id = ? LIMIT 1")
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await?
                    .unwrap_or(0)
            }
            Db::Postgres(pool) => {
                sqlx::query_scalar("SELECT 1 FROM alerts WHERE store_id = $1 LIMIT 1")
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await?
                    .unwrap_or(0)
            }
        };
        Ok(found == 1)
    }

    pub async fn seed_test_data(&self) -> Result<(), sqlx::Error> {
        if self.has_any_users().await? {
            return Ok(());
        }
        let user_id = self.gen_id("USR", "users").await?;
        let pw_hash = hash_password("demo1234");
        self.create_user(
            &user_id,
            "Demo User",
            "demo@test.com",
            Some(&pw_hash),
            None,
            None,
        )
        .await?;

        let store_id = self.gen_id("STR", "stores").await?;
        self.create_store(&store_id, &user_id, "Demo Store", "Manila")
            .await?;

        let sku_base: usize = self.gen_id("SKU", "skus").await?[3..].parse().unwrap_or(1);
        let names = ["Wireless Mouse", "Mechanical Keyboard", "LED Monitor"];
        let mut sku_ids = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let sid = format!("SKU{:03}", sku_base + i);
            let row = SkuRow {
                sku_id: sid.clone(),
                store_id: store_id.clone(),
                product_name: (*name).to_string(),
                category: Some("electronics".to_string()),
                unit_cost: 100.0 + (i as f64 * 50.0),
                order_cost: 50.0,
                hold_cost_annual: 25.0,
                lead_time_days: 7,
            };
            self.insert_sku(&row).await?;
            sku_ids.push(sid);
        }
        for (i, sid) in sku_ids.iter().enumerate() {
            self.insert_stock(sid, &store_id, 75 + (i as i64 * 35))
                .await?;
        }
        let mut sal_num: usize = self.gen_id("SAL", "sales_log").await?[3..]
            .parse()
            .unwrap_or(1);
        let now = Utc::now();
        for day_offset in 0..30_i64 {
            let sale_date = (now - ChronoDuration::days(day_offset))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            for (idx, sid) in sku_ids.iter().enumerate() {
                if (day_offset + idx as i64) % 3 != 0 {
                    let sale_id = format!("SAL{sal_num:03}");
                    self.insert_sale(
                        &sale_id,
                        sid,
                        &store_id,
                        3 + ((day_offset + idx as i64) % 6),
                        &sale_date,
                    )
                    .await?;
                    sal_num += 1;
                }
            }
        }
        Ok(())
    }

    pub async fn gen_id(&self, prefix: &str, table: &str) -> Result<String, sqlx::Error> {
        let col = match table {
            "users" => "user_id",
            "stores" => "store_id",
            "skus" => "sku_id",
            "stock" => "stock_id",
            "sales_log" => "sale_id",
            "audit_log" => "log_id",
            _ => return Ok(format!("{prefix}001")),
        };
        let like_pat = format!("{prefix}%");
        let vals: Vec<Option<String>> = match self {
            Db::Sqlite(pool) => {
                let sql = format!("SELECT {col} FROM {table} WHERE {col} LIKE ?");
                sqlx::query_scalar(&sql)
                    .bind(&like_pat)
                    .fetch_all(pool)
                    .await?
            }
            Db::Postgres(pool) => {
                let sql = format!("SELECT {col} FROM {table} WHERE {col} LIKE $1");
                sqlx::query_scalar(&sql)
                    .bind(&like_pat)
                    .fetch_all(pool)
                    .await?
            }
        };
        let max_num = vals
            .into_iter()
            .flatten()
            .filter_map(|v| v.strip_prefix(prefix)?.parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        Ok(format!("{prefix}{:03}", max_num + 1))
    }

    pub async fn get_user_by_email(&self, email: &str) -> Result<Option<UserRow>, sqlx::Error> {
        let q = "SELECT user_id, name, email, password_hash, oauth_provider, oauth_id FROM users WHERE email = ";
        match self {
            Db::Sqlite(pool) => {
                let row = sqlx::query(&format!("{q}?"))
                    .bind(email)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| UserRow {
                    user_id: r.get("user_id"),
                    name: r.get("name"),
                    email: r.get("email"),
                    password_hash: r.get("password_hash"),
                    oauth_provider: r.get("oauth_provider"),
                    oauth_id: r.get("oauth_id"),
                }))
            }
            Db::Postgres(pool) => {
                let row = sqlx::query(&format!("{q}$1"))
                    .bind(email)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| UserRow {
                    user_id: r.get("user_id"),
                    name: r.get("name"),
                    email: r.get("email"),
                    password_hash: r.get("password_hash"),
                    oauth_provider: r.get("oauth_provider"),
                    oauth_id: r.get("oauth_id"),
                }))
            }
        }
    }

    pub async fn create_user(
        &self,
        user_id: &str,
        name: &str,
        email: &str,
        password_hash: Option<&str>,
        oauth_provider: Option<&str>,
        oauth_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO users (user_id, name, email, password_hash, oauth_provider, oauth_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(user_id).bind(name).bind(email).bind(password_hash).bind(oauth_provider).bind(oauth_id).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO users (user_id, name, email, password_hash, oauth_provider, oauth_id, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
                    .bind(user_id).bind(name).bind(email).bind(password_hash).bind(oauth_provider).bind(oauth_id).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn get_stores_for_user(&self, user_id: &str) -> Result<Vec<StoreRow>, sqlx::Error> {
        let q = "SELECT store_id, user_id, store_name, location FROM stores WHERE user_id = ";
        match self {
            Db::Sqlite(pool) => {
                let rows = sqlx::query(&format!("{q}?"))
                    .bind(user_id)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| StoreRow {
                        store_id: r.get("store_id"),
                        user_id: r.get("user_id"),
                        store_name: r.get("store_name"),
                        location: r.get("location"),
                    })
                    .collect())
            }
            Db::Postgres(pool) => {
                let rows = sqlx::query(&format!("{q}$1"))
                    .bind(user_id)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| StoreRow {
                        store_id: r.get("store_id"),
                        user_id: r.get("user_id"),
                        store_name: r.get("store_name"),
                        location: r.get("location"),
                    })
                    .collect())
            }
        }
    }

    pub async fn get_stores_cached(
        &self,
        user_id: &str,
        cache: &StoreCache,
    ) -> Result<Vec<StoreRow>, sqlx::Error> {
        {
            let guard = cache.read().await;
            if let Some((at, stores)) = guard.get(user_id)
                && at.elapsed() < STORE_CACHE_TTL
            {
                return Ok(stores.clone());
            }
        }
        let stores = self.get_stores_for_user(user_id).await?;
        let mut guard = cache.write().await;
        guard.insert(user_id.to_string(), (Instant::now(), stores.clone()));
        Ok(stores)
    }

    pub async fn invalidate_store_cache(cache: &StoreCache, user_id: &str) {
        cache.write().await.remove(user_id);
    }

    pub async fn get_store(&self, store_id: &str) -> Result<Option<StoreRow>, sqlx::Error> {
        let q = "SELECT store_id, user_id, store_name, location FROM stores WHERE store_id = ";
        match self {
            Db::Sqlite(pool) => {
                let row = sqlx::query(&format!("{q}?"))
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| StoreRow {
                    store_id: r.get("store_id"),
                    user_id: r.get("user_id"),
                    store_name: r.get("store_name"),
                    location: r.get("location"),
                }))
            }
            Db::Postgres(pool) => {
                let row = sqlx::query(&format!("{q}$1"))
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| StoreRow {
                    store_id: r.get("store_id"),
                    user_id: r.get("user_id"),
                    store_name: r.get("store_name"),
                    location: r.get("location"),
                }))
            }
        }
    }

    pub async fn create_store(
        &self,
        store_id: &str,
        user_id: &str,
        store_name: &str,
        location: &str,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO stores (store_id, user_id, store_name, location, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)")
                    .bind(store_id).bind(user_id).bind(store_name).bind(location).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO stores (store_id, user_id, store_name, location, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6)")
                    .bind(store_id).bind(user_id).bind(store_name).bind(location).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn add_audit_log(
        &self,
        user_id: &str,
        store_id: &str,
        action: &str,
        details: &str,
    ) -> Result<(), sqlx::Error> {
        let log_id = self.gen_id("LOG", "audit_log").await?;
        let now = Utc::now();
        let ts = now.format("%Y-%m-%d %H:%M:%S").to_string();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO audit_log (log_id, user_id, store_id, action, details, timestamp, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&log_id).bind(user_id).bind(store_id).bind(action).bind(details).bind(&ts).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO audit_log (log_id, user_id, store_id, action, details, timestamp, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
                    .bind(&log_id).bind(user_id).bind(store_id).bind(action).bind(details).bind(&ts).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn get_audit_logs_with_users(
        &self,
        store_id: &str,
    ) -> Result<Vec<AuditLogView>, sqlx::Error> {
        let base = "SELECT a.log_id, a.user_id, COALESCE(a.store_id, '') AS store_id, a.action, COALESCE(a.details, '') AS details, COALESCE(a.timestamp, '') AS timestamp, COALESCE(u.name, a.user_id) AS username FROM audit_log a LEFT JOIN users u ON u.user_id = a.user_id WHERE a.store_id = ";
        let tail = " ORDER BY COALESCE(a.timestamp, '') ASC, a.created_at ASC";
        match self {
            Db::Sqlite(pool) => {
                let rows = sqlx::query(&format!("{base}?{tail}"))
                    .bind(store_id)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| AuditLogView {
                        log_id: r.get("log_id"),
                        user_id: r.get("user_id"),
                        store_id: r.get("store_id"),
                        action: r.get("action"),
                        details: r.get("details"),
                        timestamp: r.get("timestamp"),
                        username: r.get("username"),
                    })
                    .collect())
            }
            Db::Postgres(pool) => {
                let rows = sqlx::query(&format!("{base}$1{tail}"))
                    .bind(store_id)
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| AuditLogView {
                        log_id: r.get("log_id"),
                        user_id: r.get("user_id"),
                        store_id: r.get("store_id"),
                        action: r.get("action"),
                        details: r.get("details"),
                        timestamp: r.get("timestamp"),
                        username: r.get("username"),
                    })
                    .collect())
            }
        }
    }

    pub async fn get_summary(&self, store_id: &str) -> Result<SummaryOut, sqlx::Error> {
        let sku_fut = async {
            let sql = "SELECT COUNT(*) AS cnt, COALESCE(SUM(CAST(COALESCE(st.qty_on_hand, 0) AS DOUBLE PRECISION) * COALESCE(s.unit_cost, 0.0)), 0.0) AS val FROM skus s LEFT JOIN stock st ON st.sku_id = s.sku_id AND st.store_id = s.store_id WHERE s.store_id = ";
            match self {
                Db::Sqlite(pool) => {
                    let r = sqlx::query(&format!("{sql}?"))
                        .bind(store_id)
                        .fetch_one(pool)
                        .await?;
                    Ok::<(i64, f64), sqlx::Error>((r.get::<i64, _>("cnt"), r.get::<f64, _>("val")))
                }
                Db::Postgres(pool) => {
                    let r = sqlx::query(&format!("{sql}$1"))
                        .bind(store_id)
                        .fetch_one(pool)
                        .await?;
                    Ok::<(i64, f64), sqlx::Error>((r.get::<i64, _>("cnt"), r.get::<f64, _>("val")))
                }
            }
        };
        let alert_fut = async {
            let sql = "SELECT COALESCE(severity, '') AS severity, COUNT(*) AS cnt FROM alerts WHERE store_id = ";
            let tail = " GROUP BY severity";
            let rows = match self {
                Db::Sqlite(pool) => sqlx::query(&format!("{sql}?{tail}"))
                    .bind(store_id)
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|r| (r.get::<String, _>("severity"), r.get::<i64, _>("cnt")))
                    .collect::<Vec<_>>(),
                Db::Postgres(pool) => sqlx::query(&format!("{sql}$1{tail}"))
                    .bind(store_id)
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|r| (r.get::<String, _>("severity"), r.get::<i64, _>("cnt")))
                    .collect::<Vec<_>>(),
            };
            Ok::<Vec<(String, i64)>, sqlx::Error>(rows)
        };
        let ((total_skus, val), counts) = tokio::try_join!(sku_fut, alert_fut)?;
        let (mut critical, mut warning, mut info, mut ok) = (0, 0, 0, 0);
        for (sev, cnt) in counts {
            match sev.as_str() {
                "critical" => critical += cnt,
                "warning" => warning += cnt,
                "info" => info += cnt,
                "ok" => ok += cnt,
                _ => {}
            }
        }
        Ok(SummaryOut {
            total_skus,
            critical,
            warning,
            info,
            ok,
            total_stock_value: round2(val),
        })
    }

    pub async fn get_alerts(&self, store_id: &str) -> Result<Vec<AlertRow>, sqlx::Error> {
        let q = "SELECT sku_id, store_id, COALESCE(product_name, '') AS product_name, COALESCE(qty_on_hand, 0) AS qty_on_hand, COALESCE(rop, 0.0) AS rop, COALESCE(eoq, 0.0) AS eoq, COALESCE(days_of_cover, 0.0) AS days_of_cover, COALESCE(trend_14d, 0.0) AS trend_14d, COALESCE(severity, 'info') AS severity, COALESCE(should_buy, false) AS should_buy, COALESCE(qty_to_buy, 0) AS qty_to_buy, COALESCE(low_demand_flag, false) AS low_demand_flag, COALESCE(reason, '') AS reason, COALESCE(timestamp, '') AS timestamp FROM alerts WHERE store_id = ";
        let mut list: Vec<AlertRow> = match self {
            Db::Sqlite(pool) => sqlx::query(&format!("{q}?"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| AlertRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    qty_on_hand: r.get("qty_on_hand"),
                    rop: r.get("rop"),
                    eoq: r.get("eoq"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                    severity: r.get("severity"),
                    should_buy: r.get("should_buy"),
                    qty_to_buy: r.get("qty_to_buy"),
                    low_demand_flag: r.get("low_demand_flag"),
                    reason: r.get("reason"),
                    timestamp: r.get("timestamp"),
                })
                .collect(),
            Db::Postgres(pool) => sqlx::query(&format!("{q}$1"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| AlertRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    qty_on_hand: r.get("qty_on_hand"),
                    rop: r.get("rop"),
                    eoq: r.get("eoq"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                    severity: r.get("severity"),
                    should_buy: r.get("should_buy"),
                    qty_to_buy: r.get("qty_to_buy"),
                    low_demand_flag: r.get("low_demand_flag"),
                    reason: r.get("reason"),
                    timestamp: r.get("timestamp"),
                })
                .collect(),
        };
        list.sort_by_key(|a| sev_rank(&a.severity));
        Ok(list)
    }

    pub async fn get_skus(&self, store_id: &str) -> Result<Vec<SkuRow>, sqlx::Error> {
        let q = "SELECT sku_id, store_id, product_name, category, COALESCE(unit_cost, 0.0) AS unit_cost, COALESCE(order_cost, 0.0) AS order_cost, COALESCE(hold_cost_annual, 0.0) AS hold_cost_annual, CAST(COALESCE(lead_time_days, 7) AS BIGINT) AS lead_time_days FROM skus WHERE store_id = ";
        match self {
            Db::Sqlite(pool) => Ok(sqlx::query(&format!("{q}?"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| SkuRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    order_cost: r.get("order_cost"),
                    hold_cost_annual: r.get("hold_cost_annual"),
                    lead_time_days: r.get("lead_time_days"),
                })
                .collect()),
            Db::Postgres(pool) => Ok(sqlx::query(&format!("{q}$1"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| SkuRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    order_cost: r.get("order_cost"),
                    hold_cost_annual: r.get("hold_cost_annual"),
                    lead_time_days: r.get("lead_time_days"),
                })
                .collect()),
        }
    }

    pub async fn get_sku(
        &self,
        sku_id: &str,
        store_id: &str,
    ) -> Result<Option<SkuRow>, sqlx::Error> {
        let q = "SELECT sku_id, store_id, product_name, category, COALESCE(unit_cost, 0.0) AS unit_cost, COALESCE(order_cost, 0.0) AS order_cost, COALESCE(hold_cost_annual, 0.0) AS hold_cost_annual, CAST(COALESCE(lead_time_days, 7) AS BIGINT) AS lead_time_days FROM skus WHERE sku_id = ";
        match self {
            Db::Sqlite(pool) => Ok(sqlx::query(&format!("{q}? AND store_id = ?"))
                .bind(sku_id)
                .bind(store_id)
                .fetch_optional(pool)
                .await?
                .map(|r| SkuRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    order_cost: r.get("order_cost"),
                    hold_cost_annual: r.get("hold_cost_annual"),
                    lead_time_days: r.get("lead_time_days"),
                })),
            Db::Postgres(pool) => Ok(sqlx::query(&format!("{q}$1 AND store_id = $2"))
                .bind(sku_id)
                .bind(store_id)
                .fetch_optional(pool)
                .await?
                .map(|r| SkuRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    order_cost: r.get("order_cost"),
                    hold_cost_annual: r.get("hold_cost_annual"),
                    lead_time_days: r.get("lead_time_days"),
                })),
        }
    }

    pub async fn get_stock_rows(&self, store_id: &str) -> Result<Vec<StockRow>, sqlx::Error> {
        let q = "SELECT sku_id, store_id, CAST(COALESCE(qty_on_hand, 0) AS BIGINT) AS qty_on_hand FROM stock WHERE store_id = ";
        match self {
            Db::Sqlite(pool) => Ok(sqlx::query(&format!("{q}?"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| StockRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    qty_on_hand: r.get("qty_on_hand"),
                })
                .collect()),
            Db::Postgres(pool) => Ok(sqlx::query(&format!("{q}$1"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| StockRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    qty_on_hand: r.get("qty_on_hand"),
                })
                .collect()),
        }
    }

    pub async fn get_stock_qty(
        &self,
        sku_id: &str,
        store_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let q = "SELECT CAST(COALESCE(qty_on_hand, 0) AS BIGINT) FROM stock WHERE sku_id = ";
        match self {
            Db::Sqlite(pool) => {
                sqlx::query_scalar(&format!("{q}? AND store_id = ? LIMIT 1"))
                    .bind(sku_id)
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await
            }
            Db::Postgres(pool) => {
                sqlx::query_scalar(&format!("{q}$1 AND store_id = $2 LIMIT 1"))
                    .bind(sku_id)
                    .bind(store_id)
                    .fetch_optional(pool)
                    .await
            }
        }
    }

    pub async fn get_sales(
        &self,
        store_id: &str,
        sku_id: Option<&str>,
        since_iso: Option<&str>,
    ) -> Result<Vec<SaleRow>, sqlx::Error> {
        match self {
            Db::Sqlite(pool) => {
                let mut sql = String::from(
                    "SELECT sale_id, sku_id, store_id, CAST(qty_sold AS BIGINT) AS qty_sold, sale_date FROM sales_log WHERE store_id = ?",
                );
                if sku_id.is_some() {
                    sql.push_str(" AND sku_id = ?");
                }
                if since_iso.is_some() {
                    sql.push_str(" AND sale_date >= ?");
                }
                let mut q = sqlx::query(&sql).bind(store_id);
                if let Some(s) = sku_id {
                    q = q.bind(s);
                }
                if let Some(c) = since_iso {
                    q = q.bind(c);
                }
                Ok(q.fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|r| SaleRow {
                        sale_id: r.get("sale_id"),
                        sku_id: r.get("sku_id"),
                        store_id: r.get("store_id"),
                        qty_sold: r.get("qty_sold"),
                        sale_date: r.get("sale_date"),
                    })
                    .collect())
            }
            Db::Postgres(pool) => {
                let mut sql = String::from(
                    "SELECT sale_id, sku_id, store_id, CAST(qty_sold AS BIGINT) AS qty_sold, sale_date FROM sales_log WHERE store_id = $1",
                );
                let mut idx = 2;
                if sku_id.is_some() {
                    sql.push_str(&format!(" AND sku_id = ${idx}"));
                    idx += 1;
                }
                if since_iso.is_some() {
                    sql.push_str(&format!(" AND sale_date >= ${idx}"));
                }
                let mut q = sqlx::query(&sql).bind(store_id);
                if let Some(s) = sku_id {
                    q = q.bind(s);
                }
                if let Some(c) = since_iso {
                    q = q.bind(c);
                }
                Ok(q.fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|r| SaleRow {
                        sale_id: r.get("sale_id"),
                        sku_id: r.get("sku_id"),
                        store_id: r.get("store_id"),
                        qty_sold: r.get("qty_sold"),
                        sale_date: r.get("sale_date"),
                    })
                    .collect())
            }
        }
    }

    pub async fn get_metrics_for_store(
        &self,
        store_id: &str,
    ) -> Result<Vec<MetricRow>, sqlx::Error> {
        let q = "SELECT sku_id, store_id, timestamp, COALESCE(daily_demand_simple, 0.0) AS daily_demand_simple, COALESCE(daily_demand_weighted, 0.0) AS daily_demand_weighted, COALESCE(safety_stock, 0.0) AS safety_stock, COALESCE(eoq, 0.0) AS eoq, COALESCE(rop, 0.0) AS rop, COALESCE(days_of_cover, 0.0) AS days_of_cover, COALESCE(trend_14d, 0.0) AS trend_14d FROM metrics WHERE store_id = ";
        match self {
            Db::Sqlite(pool) => Ok(sqlx::query(&format!("{q}?"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| MetricRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    timestamp: r.get("timestamp"),
                    daily_demand_simple: r.get("daily_demand_simple"),
                    daily_demand_weighted: r.get("daily_demand_weighted"),
                    safety_stock: r.get("safety_stock"),
                    eoq: r.get("eoq"),
                    rop: r.get("rop"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                })
                .collect()),
            Db::Postgres(pool) => Ok(sqlx::query(&format!("{q}$1"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| MetricRow {
                    sku_id: r.get("sku_id"),
                    store_id: r.get("store_id"),
                    timestamp: r.get("timestamp"),
                    daily_demand_simple: r.get("daily_demand_simple"),
                    daily_demand_weighted: r.get("daily_demand_weighted"),
                    safety_stock: r.get("safety_stock"),
                    eoq: r.get("eoq"),
                    rop: r.get("rop"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                })
                .collect()),
        }
    }

    pub async fn get_stocks_joined(
        &self,
        store_id: &str,
    ) -> Result<Vec<StockJoinedRow>, sqlx::Error> {
        let q = "SELECT s.sku_id, s.product_name, COALESCE(s.category, '') AS category, COALESCE(s.unit_cost, 0.0) AS unit_cost, CAST(COALESCE(s.lead_time_days, 7) AS BIGINT) AS lead_time_days, CAST(COALESCE(st.qty_on_hand, 0) AS BIGINT) AS qty_on_hand, COALESCE(m.rop, 0.0) AS rop, COALESCE(m.eoq, 0.0) AS eoq, COALESCE(m.safety_stock, 0.0) AS safety_stock, COALESCE(m.daily_demand_simple, 0.0) AS daily_demand, COALESCE(m.days_of_cover, 0.0) AS days_of_cover, COALESCE(m.trend_14d, 0.0) AS trend_14d, COALESCE(a.severity, 'info') AS severity, m.timestamp AS metric_timestamp FROM skus s LEFT JOIN stock st ON st.sku_id = s.sku_id AND st.store_id = s.store_id LEFT JOIN metrics m ON m.sku_id = s.sku_id AND m.store_id = s.store_id LEFT JOIN alerts a ON a.sku_id = s.sku_id AND a.store_id = s.store_id WHERE s.store_id = ";
        let rows: Vec<StockJoinedRow> = match self {
            Db::Sqlite(pool) => sqlx::query(&format!("{q}?"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| StockJoinedRow {
                    sku_id: r.get("sku_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    lead_time_days: r.get("lead_time_days"),
                    qty_on_hand: r.get("qty_on_hand"),
                    rop: r.get("rop"),
                    eoq: r.get("eoq"),
                    safety_stock: r.get("safety_stock"),
                    daily_demand: r.get("daily_demand"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                    severity: r.get("severity"),
                    metric_timestamp: r.get("metric_timestamp"),
                })
                .collect(),
            Db::Postgres(pool) => sqlx::query(&format!("{q}$1"))
                .bind(store_id)
                .fetch_all(pool)
                .await?
                .into_iter()
                .map(|r| StockJoinedRow {
                    sku_id: r.get("sku_id"),
                    product_name: r.get("product_name"),
                    category: r.get("category"),
                    unit_cost: r.get("unit_cost"),
                    lead_time_days: r.get("lead_time_days"),
                    qty_on_hand: r.get("qty_on_hand"),
                    rop: r.get("rop"),
                    eoq: r.get("eoq"),
                    safety_stock: r.get("safety_stock"),
                    daily_demand: r.get("daily_demand"),
                    days_of_cover: r.get("days_of_cover"),
                    trend_14d: r.get("trend_14d"),
                    severity: r.get("severity"),
                    metric_timestamp: r.get("metric_timestamp"),
                })
                .collect(),
        };
        let now = Utc::now();
        if rows
            .iter()
            .any(|r| !is_fresh_metric(r.metric_timestamp.as_deref(), now))
        {
            let refreshed = self.refresh_all_metrics(store_id).await?;
            let map: HashMap<String, MetricRow> = refreshed
                .into_iter()
                .map(|m| (m.sku_id.clone(), m))
                .collect();
            return Ok(rows
                .into_iter()
                .map(|mut r| {
                    if let Some(m) = map.get(&r.sku_id) {
                        r.rop = m.rop;
                        r.eoq = m.eoq;
                        r.safety_stock = m.safety_stock;
                        r.daily_demand = m.daily_demand_simple;
                        r.days_of_cover = m.days_of_cover;
                        r.trend_14d = m.trend_14d;
                    }
                    r
                })
                .collect());
        }
        Ok(rows)
    }

    pub async fn insert_sku(&self, sku: &SkuRow) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        let cat = sku.category.as_deref().unwrap_or("");
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO skus (sku_id, store_id, product_name, category, unit_cost, order_cost, hold_cost_annual, lead_time_days, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&sku.sku_id).bind(&sku.store_id).bind(&sku.product_name).bind(cat)
                    .bind(sku.unit_cost).bind(sku.order_cost).bind(sku.hold_cost_annual).bind(sku.lead_time_days).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO skus (sku_id, store_id, product_name, category, unit_cost, order_cost, hold_cost_annual, lead_time_days, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
                    .bind(&sku.sku_id).bind(&sku.store_id).bind(&sku.product_name).bind(cat)
                    .bind(sku.unit_cost).bind(sku.order_cost).bind(sku.hold_cost_annual).bind(sku.lead_time_days as i32).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn insert_stock(
        &self,
        sku_id: &str,
        store_id: &str,
        qty_on_hand: i64,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO stock (sku_id, store_id, qty_on_hand, created_at, updated_at) VALUES (?, ?, ?, ?, ?)")
                    .bind(sku_id).bind(store_id).bind(qty_on_hand).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO stock (sku_id, store_id, qty_on_hand, created_at, updated_at) VALUES ($1, $2, $3, $4, $5)")
                    .bind(sku_id).bind(store_id).bind(qty_on_hand as i32).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn update_stock_qty(
        &self,
        sku_id: &str,
        store_id: &str,
        new_qty: i64,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("UPDATE stock SET qty_on_hand = ?, updated_at = ? WHERE sku_id = ? AND store_id = ?")
                    .bind(new_qty).bind(now).bind(sku_id).bind(store_id)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("UPDATE stock SET qty_on_hand = $1, updated_at = $2 WHERE sku_id = $3 AND store_id = $4")
                    .bind(new_qty as i32).bind(now).bind(sku_id).bind(store_id)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn update_sku_fields(
        &self,
        sku_id: &str,
        store_id: &str,
        product_name: Option<&str>,
        category: Option<&str>,
        unit_cost: Option<f64>,
    ) -> Result<(), sqlx::Error> {
        let Some(existing) = self.get_sku(sku_id, store_id).await? else {
            return Ok(());
        };
        let name = product_name.unwrap_or(&existing.product_name);
        let cat = category.or(existing.category.as_deref());
        let cost = unit_cost.unwrap_or(existing.unit_cost);
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("UPDATE skus SET product_name = ?, category = ?, unit_cost = ?, updated_at = ? WHERE sku_id = ? AND store_id = ?")
                    .bind(name).bind(cat).bind(cost).bind(now).bind(sku_id).bind(store_id)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("UPDATE skus SET product_name = $1, category = $2, unit_cost = $3, updated_at = $4 WHERE sku_id = $5 AND store_id = $6")
                    .bind(name).bind(cat).bind(cost).bind(now).bind(sku_id).bind(store_id)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn insert_sale(
        &self,
        sale_id: &str,
        sku_id: &str,
        store_id: &str,
        qty_sold: i64,
        sale_date: &str,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        match self {
            Db::Sqlite(pool) => {
                sqlx::query("INSERT INTO sales_log (sale_id, sku_id, store_id, qty_sold, sale_date, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
                    .bind(sale_id).bind(sku_id).bind(store_id).bind(qty_sold).bind(sale_date).bind(now).bind(now)
                    .execute(pool).await?;
            }
            Db::Postgres(pool) => {
                sqlx::query("INSERT INTO sales_log (sale_id, sku_id, store_id, qty_sold, sale_date, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7)")
                    .bind(sale_id).bind(sku_id).bind(store_id).bind(qty_sold as i32).bind(sale_date).bind(now).bind(now)
                    .execute(pool).await?;
            }
        }
        Ok(())
    }

    pub async fn delete_sku_cascade(
        &self,
        sku_id: &str,
        store_id: &str,
    ) -> Result<(), sqlx::Error> {
        for table in ["skus", "stock", "metrics", "alerts"] {
            match self {
                Db::Sqlite(pool) => {
                    let sql = format!("DELETE FROM {table} WHERE sku_id = ? AND store_id = ?");
                    sqlx::query(&sql)
                        .bind(sku_id)
                        .bind(store_id)
                        .execute(pool)
                        .await?;
                }
                Db::Postgres(pool) => {
                    let sql = format!("DELETE FROM {table} WHERE sku_id = $1 AND store_id = $2");
                    sqlx::query(&sql)
                        .bind(sku_id)
                        .bind(store_id)
                        .execute(pool)
                        .await?;
                }
            }
        }
        Ok(())
    }

    pub async fn replace_metrics_for_sku(
        &self,
        sku_id: &str,
        store_id: &str,
        m: &MetricRow,
    ) -> Result<(), sqlx::Error> {
        match self {
            Db::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM metrics WHERE sku_id = ? AND store_id = ?")
                    .bind(sku_id)
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO metrics (sku_id, store_id, timestamp, daily_demand_simple, daily_demand_weighted, safety_stock, eoq, rop, days_of_cover, trend_14d) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&m.sku_id).bind(&m.store_id).bind(&m.timestamp)
                    .bind(m.daily_demand_simple).bind(m.daily_demand_weighted).bind(m.safety_stock)
                    .bind(m.eoq).bind(m.rop).bind(m.days_of_cover).bind(m.trend_14d)
                    .execute(&mut *tx).await?;
                tx.commit().await?;
            }
            Db::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM metrics WHERE sku_id = $1 AND store_id = $2")
                    .bind(sku_id)
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO metrics (sku_id, store_id, timestamp, daily_demand_simple, daily_demand_weighted, safety_stock, eoq, rop, days_of_cover, trend_14d) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
                    .bind(&m.sku_id).bind(&m.store_id).bind(&m.timestamp)
                    .bind(m.daily_demand_simple).bind(m.daily_demand_weighted).bind(m.safety_stock)
                    .bind(m.eoq).bind(m.rop).bind(m.days_of_cover).bind(m.trend_14d)
                    .execute(&mut *tx).await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    pub async fn replace_metrics_for_store(
        &self,
        store_id: &str,
        rows: &[MetricRow],
    ) -> Result<(), sqlx::Error> {
        match self {
            Db::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM metrics WHERE store_id = ?")
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                for m in rows {
                    sqlx::query("INSERT INTO metrics (sku_id, store_id, timestamp, daily_demand_simple, daily_demand_weighted, safety_stock, eoq, rop, days_of_cover, trend_14d) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                        .bind(&m.sku_id).bind(&m.store_id).bind(&m.timestamp)
                        .bind(m.daily_demand_simple).bind(m.daily_demand_weighted).bind(m.safety_stock)
                        .bind(m.eoq).bind(m.rop).bind(m.days_of_cover).bind(m.trend_14d)
                        .execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
            Db::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM metrics WHERE store_id = $1")
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                for m in rows {
                    sqlx::query("INSERT INTO metrics (sku_id, store_id, timestamp, daily_demand_simple, daily_demand_weighted, safety_stock, eoq, rop, days_of_cover, trend_14d) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)")
                        .bind(&m.sku_id).bind(&m.store_id).bind(&m.timestamp)
                        .bind(m.daily_demand_simple).bind(m.daily_demand_weighted).bind(m.safety_stock)
                        .bind(m.eoq).bind(m.rop).bind(m.days_of_cover).bind(m.trend_14d)
                        .execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }

    pub async fn replace_alerts_for_store(
        &self,
        store_id: &str,
        rows: &[AlertRow],
    ) -> Result<(), sqlx::Error> {
        match self {
            Db::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM alerts WHERE store_id = ?")
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                for a in rows {
                    sqlx::query("INSERT INTO alerts (sku_id, store_id, product_name, qty_on_hand, rop, eoq, days_of_cover, trend_14d, severity, should_buy, qty_to_buy, low_demand_flag, reason, timestamp) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                        .bind(&a.sku_id).bind(&a.store_id).bind(&a.product_name).bind(a.qty_on_hand)
                        .bind(a.rop).bind(a.eoq).bind(a.days_of_cover).bind(a.trend_14d)
                        .bind(&a.severity).bind(a.should_buy).bind(a.qty_to_buy).bind(a.low_demand_flag)
                        .bind(&a.reason).bind(&a.timestamp)
                        .execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
            Db::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("DELETE FROM alerts WHERE store_id = $1")
                    .bind(store_id)
                    .execute(&mut *tx)
                    .await?;
                for a in rows {
                    sqlx::query("INSERT INTO alerts (sku_id, store_id, product_name, qty_on_hand, rop, eoq, days_of_cover, trend_14d, severity, should_buy, qty_to_buy, low_demand_flag, reason, timestamp) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)")
                        .bind(&a.sku_id).bind(&a.store_id).bind(&a.product_name).bind(a.qty_on_hand as i32)
                        .bind(a.rop).bind(a.eoq).bind(a.days_of_cover).bind(a.trend_14d)
                        .bind(&a.severity).bind(a.should_buy).bind(a.qty_to_buy as i32).bind(a.low_demand_flag)
                        .bind(&a.reason).bind(&a.timestamp)
                        .execute(&mut *tx).await?;
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }

    pub async fn calc_and_persist_sku_metrics(
        &self,
        sku_id: &str,
        store_id: &str,
        sku_opt: Option<&SkuRow>,
        sales_opt: Option<&[SaleRow]>,
        qty_opt: Option<i64>,
    ) -> Result<MetricRow, sqlx::Error> {
        let owned_sku;
        let sku_ref = match sku_opt {
            Some(s) => Some(s),
            None => {
                owned_sku = self.get_sku(sku_id, store_id).await?;
                owned_sku.as_ref()
            }
        };
        let cutoff = (Utc::now() - ChronoDuration::days(31))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let owned_sales;
        let sales_slice = match sales_opt {
            Some(s) => s,
            None => {
                owned_sales = self
                    .get_sales(store_id, Some(sku_id), Some(&cutoff))
                    .await?;
                &owned_sales
            }
        };
        let qty = match qty_opt {
            Some(q) => q,
            None => self.get_stock_qty(sku_id, store_id).await?.unwrap_or(0),
        };
        let sku_json = sku_ref.map(sku_to_json).unwrap_or_else(|| json!({}));
        let sales_json: Vec<Value> = sales_slice.iter().map(sale_to_json).collect();
        let computed = services_rs::port::calc_all_metrics(
            json!(sku_id),
            json!(store_id),
            Some(sku_json),
            Some(Value::Array(sales_json)),
            Some(json!(qty)),
            false,
        )
        .unwrap_or_else(|_| json!({}));
        let row = metric_from_json(sku_id, store_id, &computed);
        self.replace_metrics_for_sku(sku_id, store_id, &row).await?;
        Ok(row)
    }

    pub async fn refresh_all_metrics(&self, store_id: &str) -> Result<Vec<MetricRow>, sqlx::Error> {
        let cutoff = (Utc::now() - ChronoDuration::days(31))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let (skus, stocks, sales) = tokio::try_join!(
            self.get_skus(store_id),
            self.get_stock_rows(store_id),
            self.get_sales(store_id, None, Some(&cutoff)),
        )?;
        if skus.is_empty() {
            self.replace_metrics_for_store(store_id, &[]).await?;
            return Ok(Vec::new());
        }
        let stock_map: HashMap<String, i64> = stocks
            .into_iter()
            .map(|s| (s.sku_id, s.qty_on_hand))
            .collect();
        let mut sales_by_sku: HashMap<String, Vec<Value>> = HashMap::new();
        for s in sales {
            sales_by_sku
                .entry(s.sku_id.clone())
                .or_default()
                .push(sale_to_json(&s));
        }
        let mut all = Vec::with_capacity(skus.len());
        for sku in &skus {
            let sku_sales = sales_by_sku.remove(&sku.sku_id).unwrap_or_default();
            let qty = *stock_map.get(&sku.sku_id).unwrap_or(&0);
            let computed = services_rs::port::calc_all_metrics(
                json!(sku.sku_id),
                json!(store_id),
                Some(sku_to_json(sku)),
                Some(Value::Array(sku_sales)),
                Some(json!(qty)),
                false,
            )
            .unwrap_or_else(|_| json!({}));
            all.push(metric_from_json(&sku.sku_id, store_id, &computed));
        }
        self.replace_metrics_for_store(store_id, &all).await?;
        Ok(all)
    }

    pub async fn run_all_alerts(&self, store_id: &str) -> Result<Vec<AlertRow>, sqlx::Error> {
        let (skus, stocks, existing_metrics) = tokio::try_join!(
            self.get_skus(store_id),
            self.get_stock_rows(store_id),
            self.get_metrics_for_store(store_id),
        )?;
        let stock_map: HashMap<String, i64> = stocks
            .into_iter()
            .map(|s| (s.sku_id, s.qty_on_hand))
            .collect();
        let now = Utc::now();
        let mut fresh_metrics: HashMap<String, MetricRow> = existing_metrics
            .into_iter()
            .filter(|m| is_fresh_metric(m.timestamp.as_deref(), now))
            .map(|m| (m.sku_id.clone(), m))
            .collect();
        if skus.iter().any(|s| !fresh_metrics.contains_key(&s.sku_id)) {
            let refreshed = self.refresh_all_metrics(store_id).await?;
            fresh_metrics = refreshed
                .into_iter()
                .map(|m| (m.sku_id.clone(), m))
                .collect();
        }
        let mut alerts = Vec::with_capacity(skus.len());
        for sku in &skus {
            let qty = *stock_map.get(&sku.sku_id).unwrap_or(&0);
            let m_json = fresh_metrics.get(&sku.sku_id).map(metric_to_json);
            if let Ok(val) = services_rs::port::build_alert(
                json!(sku.sku_id),
                json!(store_id),
                Some(sku_to_json(sku)),
                Some(json!(qty)),
                m_json,
            ) && !val.is_null()
            {
                alerts.push(alert_from_json(&val));
            }
        }
        alerts.sort_by_key(|a| sev_rank(&a.severity));
        self.replace_alerts_for_store(store_id, &alerts).await?;
        Ok(alerts)
    }
}
