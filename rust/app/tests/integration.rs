use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

use fullstock::auth::{
    SessionData, hash_password, sign_session, verify_csrf, verify_password, verify_session,
};
use fullstock::db::{SaleRow, SkuRow, build_db_config, connect, new_store_cache};
use fullstock::routes::{AppState, app_router, compute_abc_analysis};
use fullstock::templates::TemplateEngine;

async fn test_app() -> axum::Router {
    let db = connect(Some("sqlite:///:memory:"))
        .await
        .expect("sqlite memory");
    db.init_db().await.expect("init db");
    let state = Arc::new(AppState {
        db,
        templates: TemplateEngine::new(),
        secret_key: b"rust-integration-test-secret".to_vec(),
        force_https: false,
        google_client_id: None,
        google_client_secret: None,
        store_cache: new_store_cache(),
    });
    app_router(state)
}

fn extract_csrf(html: &str) -> String {
    if let Some(idx) = html.find("name=\"csrf-token\" content=\"") {
        let rest = &html[idx + "name=\"csrf-token\" content=\"".len()..];
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    if let Some(idx) = html.find("name=\"csrf_token\" value=\"") {
        let rest = &html[idx + "name=\"csrf_token\" value=\"".len()..];
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    panic!("missing csrf token in html");
}

fn extract_session_cookie(resp: &axum::response::Response) -> String {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|s| {
            let pair = s.split(';').next()?.trim();
            pair.starts_with("session=").then(|| pair.to_string())
        })
        .expect("missing session cookie")
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    csrf_header: Option<&str>,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    if let Some(t) = csrf_header {
        builder = builder.header("X-CSRFToken", t);
    }
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    let req = builder
        .body(Body::from(body.to_string()))
        .expect("valid request");
    let resp = app.clone().oneshot(req).await.expect("router response");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[test]
fn verifies_python_werkzeug_hashes() {
    let py_scrypt = "scrypt:32768:8:1$OpgLmncO5UXfwLqp$f67130106a559a3b10bd3016d6705692296180f868458fe8efcfff01c3c026f3cc3692d99781d92af270f98b50bf4359e6deefef6bfa1b2d3744cfdd42bfb063";
    let py_pbkdf2 = "pbkdf2:sha256:600000$fRk5Gc5vEjGL47SJ$02fd36251aae220b2cf1d6689ee45377dc822f0dcdeb47fec764f6dcca45faab";
    assert!(verify_password(py_scrypt, "demo1234"));
    assert!(!verify_password(py_scrypt, "wrongpw"));
    assert!(verify_password(py_pbkdf2, "demo1234"));
    assert!(!verify_password(py_pbkdf2, "wrongpw"));

    let own = hash_password("secret-pw");
    assert!(own.starts_with("scrypt:32768:8:1$"));
    assert!(verify_password(&own, "secret-pw"));
    assert!(!verify_password(&own, "nope"));
}

#[test]
fn session_signing_and_csrf_validation() {
    let secret = b"unit-secret";
    let mut sess = SessionData::default();
    sess.init_authenticated("USR001", "Alice", Some("STR001".into()));
    let signed = sign_session(&sess, secret);
    let decoded = verify_session(&signed, secret).expect("valid signature");
    assert_eq!(decoded.user_id.as_deref(), Some("USR001"));
    assert!(verify_csrf(&decoded, Some(&sess.csrf_token)));
    assert!(!verify_csrf(&decoded, Some("bad-token")));
    assert!(!verify_csrf(&decoded, None));

    let tampered = format!("{signed}x");
    assert!(verify_session(&tampered, secret).is_none());
}

#[test]
fn postgres_url_normalization_matches_supabase_rules() {
    let tx = build_db_config(Some(
        "postgres://u:p@aws-1-ap-southeast-2.pooler.supabase.com:6543/postgres?pgbouncer=true",
    ));
    assert!(!tx.is_sqlite);
    assert!(tx.is_tx_pooler);
    assert!(!tx.pool_pre_ping);
    assert!(tx.url.starts_with("postgresql://"));
    assert!(!tx.url.contains("pgbouncer"));
    assert!(tx.url.contains("sslmode=require"));

    let local = build_db_config(Some("postgresql://postgres:pw@localhost:5432/fullstock"));
    assert!(!local.is_sqlite);
    assert!(!local.is_tx_pooler);
    assert!(local.pool_pre_ping);
    assert!(!local.url.contains("sslmode"));
}

#[tokio::test]
async fn gen_id_rollover_and_abc_classification() {
    let db = connect(Some("sqlite:///:memory:")).await.expect("sqlite");
    db.init_db().await.expect("init");
    for sid in ["SKU009", "SKU999", "SKU_BAD"] {
        db.insert_sku(&SkuRow {
            sku_id: sid.into(),
            store_id: "STR001".into(),
            product_name: sid.into(),
            category: Some("cat".into()),
            unit_cost: 10.0,
            order_cost: 10.0,
            hold_cost_annual: 5.0,
            lead_time_days: 7,
        })
        .await
        .expect("insert sku");
    }
    assert_eq!(db.gen_id("SKU", "skus").await.expect("gen_id"), "SKU1000");

    let now = Utc::now();
    let skus = vec![
        SkuRow {
            sku_id: "A".into(),
            store_id: "S".into(),
            product_name: "Alpha".into(),
            category: None,
            unit_cost: 100.0,
            order_cost: 0.0,
            hold_cost_annual: 0.0,
            lead_time_days: 7,
        },
        SkuRow {
            sku_id: "B".into(),
            store_id: "S".into(),
            product_name: "Beta".into(),
            category: None,
            unit_cost: 10.0,
            order_cost: 0.0,
            hold_cost_annual: 0.0,
            lead_time_days: 7,
        },
        SkuRow {
            sku_id: "C".into(),
            store_id: "S".into(),
            product_name: "Zero".into(),
            category: None,
            unit_cost: 50.0,
            order_cost: 0.0,
            hold_cost_annual: 0.0,
            lead_time_days: 7,
        },
    ];
    let sales = vec![
        SaleRow {
            sale_id: "1".into(),
            sku_id: "A".into(),
            store_id: "S".into(),
            qty_sold: 9,
            sale_date: (now - Duration::days(2)).to_rfc3339(),
        },
        SaleRow {
            sale_id: "2".into(),
            sku_id: "B".into(),
            store_id: "S".into(),
            qty_sold: 10,
            sale_date: (now - Duration::days(2)).to_rfc3339(),
        },
        SaleRow {
            sale_id: "3".into(),
            sku_id: "C".into(),
            store_id: "S".into(),
            qty_sold: 5,
            sale_date: (now - Duration::days(60)).to_rfc3339(),
        },
    ];
    let abc = compute_abc_analysis(&skus, &sales, 30, now);
    assert_eq!(abc[0]["sku_id"], "A");
    assert_eq!(abc[0]["category"], "A");
    assert_eq!(abc[1]["sku_id"], "B");
    assert_eq!(abc[1]["category"], "B");
    assert_eq!(abc[2]["sku_id"], "C");
    assert_eq!(abc[2]["revenue"], 0.0);
    assert_eq!(abc[2]["category"], "C");
}

#[tokio::test]
async fn end_to_end_authenticated_workflow_and_idor_guard() {
    let app = test_app().await;

    // 1. Register user + store
    let (st, hdrs, reg_html) = send(&app, Method::GET, "/register", None, None, None, "").await;
    assert_eq!(st, StatusCode::OK);
    let reg_csrf = extract_csrf(&reg_html);
    let mut reg_cookie = extract_session_cookie(
        &axum::response::Response::builder()
            .header(
                header::SET_COOKIE,
                hdrs.get(header::SET_COOKIE).expect("cookie").clone(),
            )
            .body(Body::empty())
            .expect("resp"),
    );

    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("csrf_token", &reg_csrf)
        .append_pair("name", "Astrid Lindholm")
        .append_pair("email", "astrid@example.com")
        .append_pair("password", "password123")
        .append_pair("confirm_password", "password123")
        .finish();
    let (st, hdrs, _) = send(
        &app,
        Method::POST,
        "/register",
        Some(&reg_cookie),
        None,
        Some("application/x-www-form-urlencoded"),
        &form,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/dashboard")
    );
    reg_cookie = hdrs
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .expect("auth cookie")
        .to_string();

    // 2. Load pages & verify inline hydration + CSRF
    let (st, _, dash_html) = send(
        &app,
        Method::GET,
        "/dashboard",
        Some(&reg_cookie),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(dash_html.contains("Inventory Overview"));
    assert!(dash_html.contains("window.__FULLSTOCK_INIT__"));
    let csrf = extract_csrf(&dash_html);

    let (st, _, stocks_html) = send(
        &app,
        Method::GET,
        "/stocks",
        Some(&reg_cookie),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(stocks_html.contains("window.__FULLSTOCK_INIT__"));

    let (st, _, analytics_html) = send(
        &app,
        Method::GET,
        "/analytics",
        Some(&reg_cookie),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(analytics_html.contains("window.__FULLSTOCK_INIT__"));

    // 3. Reject missing CSRF on API POST
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/refresh",
        Some(&reg_cookie),
        None,
        Some("application/json"),
        "{}",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Create SKU, sell, restock, update, refresh
    let (st, _, body) = send(
        &app,
        Method::POST,
        "/api/sku/new",
        Some(&reg_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({
            "product_name": "Mechanical Keyboard",
            "category": "Peripherals",
            "unit_cost": 80.0,
            "order_cost": 40.0,
            "hold_cost_annual": 12.0,
            "lead_time_days": 5,
            "qty_on_hand": 25
        })
        .to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let created: Value = serde_json::from_str(&body).expect("json");
    let sku_id = created["sku_id"].as_str().expect("sku_id").to_string();

    let (st, _, body) = send(
        &app,
        Method::POST,
        "/api/sku/restock",
        Some(&reg_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({ "sku_id": sku_id, "qty_to_add": 10 }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json")["new_qty"],
        35
    );

    let (st, _, body) = send(
        &app,
        Method::POST,
        "/api/sku/sell",
        Some(&reg_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({ "sku_id": sku_id, "qty_to_sell": 5 }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json")["new_qty"],
        30
    );

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/sku/update",
        Some(&reg_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({ "sku_id": sku_id, "product_name": "Keyboard Pro", "qty_on_hand": 28 }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/refresh",
        Some(&reg_cookie),
        Some(&csrf),
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Analytics endpoints & audit log
    for path in [
        "/api/summary",
        "/api/alerts",
        "/api/stocks",
        "/api/analytics/sales_history?period=30",
        "/api/analytics/abc?period=30",
        "/api/analytics/dead_stock",
        "/api/analytics/forecast",
        "/api/audit",
    ] {
        let (st, _, body) = send(&app, Method::GET, path, Some(&reg_cookie), None, None, "").await;
        assert_eq!(st, StatusCode::OK, "failed on {path}");
        if path == "/api/audit" {
            let logs: Value = serde_json::from_str(&body).expect("audit json");
            let arr = logs.as_array().expect("audit array");
            assert!(arr.iter().any(|l| {
                l["details"]
                    .as_str()
                    .is_some_and(|d| d.contains("Keyboard Pro") || d.contains(&sku_id))
            }));
        }
    }

    let (st, _, audit_html) = send(
        &app,
        Method::GET,
        "/audit",
        Some(&reg_cookie),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(audit_html.contains("Keyboard Pro") || audit_html.contains(&sku_id));

    // 6. Add second store -> IDOR 404 check -> switch back -> delete SKU -> logout
    let store_form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("csrf_token", &csrf)
        .append_pair("store_name", "Second Warehouse")
        .append_pair("location", "Cebu")
        .finish();
    let (st, hdrs, _) = send(
        &app,
        Method::POST,
        "/add-store",
        Some(&reg_cookie),
        None,
        Some("application/x-www-form-urlencoded"),
        &store_form,
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    let store2_cookie = hdrs
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .expect("store2 cookie")
        .to_string();

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/sku/delete",
        Some(&store2_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({ "sku_id": sku_id }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Switch back to STR002 (default store created on register after seeded STR001 doesn't exist -> STR001)
    let (st, hdrs, _) = send(
        &app,
        Method::GET,
        "/switch-store/STR001",
        Some(&store2_cookie),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    let store1_cookie = hdrs
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .expect("store1 cookie")
        .to_string();

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/sku/delete",
        Some(&store1_cookie),
        Some(&csrf),
        Some("application/json"),
        &json!({ "sku_id": sku_id }).to_string(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, hdrs, _) = send(
        &app,
        Method::POST,
        "/logout",
        Some(&store1_cookie),
        Some(&csrf),
        None,
        "",
    )
    .await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(
        hdrs.get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/login")
    );
}
