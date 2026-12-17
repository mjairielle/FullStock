use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use flate2::Compression;
use flate2::write::GzEncoder;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes as HyperBytes;
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use minijinja::context;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;

use crate::auth::{
    SessionData, build_set_cookie, extract_cookie, hash_password, is_valid_email, random_token,
    verify_csrf, verify_password, verify_session,
};
use crate::db::{Db, StoreCache, StoreRow, new_store_cache, utc_now_iso};
use crate::templates::TemplateEngine;

const CSP_HEADER: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' cdn.tailwindcss.com cdn.jsdelivr.net unpkg.com; style-src 'self' 'unsafe-inline' fonts.googleapis.com cdn.tailwindcss.com; font-src 'self' fonts.gstatic.com; img-src 'self' data:; connect-src 'self'";

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub templates: Arc<TemplateEngine>,
    pub secret_key: Vec<u8>,
    pub force_https: bool,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub store_cache: StoreCache,
}

static GLOBAL_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

pub async fn init_global_state() -> Result<Arc<AppState>, sqlx::Error> {
    if let Some(s) = GLOBAL_STATE.get() {
        return Ok(Arc::clone(s));
    }
    let state = build_state_from_env().await?;
    let _ = GLOBAL_STATE.set(Arc::clone(&state));
    Ok(Arc::clone(GLOBAL_STATE.get().unwrap_or(&state)))
}

pub fn get_global_state() -> Option<&'static Arc<AppState>> {
    GLOBAL_STATE.get()
}

pub async fn build_state_from_env() -> Result<Arc<AppState>, sqlx::Error> {
    let _ = dotenvy::dotenv();
    let db_url = std::env::var("DATABASE_URL").ok();
    let db = crate::db::connect(db_url.as_deref()).await?;
    db.init_db().await?;
    if let Err(e) = db.seed_test_data().await {
        eprintln!("Startup seed failed: {e}");
    }
    let secret = std::env::var("SECRET_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| random_token(64));
    let force_https = std::env::var("FORCE_HTTPS").ok().as_deref() == Some("1");
    let google_client_id = std::env::var("GOOGLE_CLIENT_ID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let google_client_secret = std::env::var("GOOGLE_CLIENT_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty());
    Ok(Arc::new(AppState {
        db,
        templates: TemplateEngine::new(),
        secret_key: secret.into_bytes(),
        force_https,
        google_client_id,
        google_client_secret,
        store_cache: new_store_cache(),
    }))
}

pub fn app_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health_check))
        .route("/", get(index))
        .route("/login", get(login_get).post(login_post))
        .route("/register", get(register_get).post(register_post))
        .route("/login/google", get(login_google))
        .route("/login/google/callback", get(authorize_google))
        .route("/logout", post(logout_post))
        .route("/switch-store/{store_id}", get(switch_store))
        .route("/add-store", get(add_store_get).post(add_store_post))
        .route("/dashboard", get(dashboard_page))
        .route("/stocks", get(stocks_page))
        .route("/add-item", get(add_item_page))
        .route("/audit", get(audit_page))
        .route("/analytics", get(analytics_page))
        .route("/api/summary", get(api_summary))
        .route("/api/alerts", get(api_alerts))
        .route("/api/refresh", post(api_refresh))
        .route("/api/stocks", get(api_stocks))
        .route("/api/sku/new", post(api_sku_new))
        .route("/api/sku/sell", post(api_sku_sell))
        .route("/api/sku/restock", post(api_sku_restock))
        .route("/api/sku/update", post(api_sku_update))
        .route("/api/sku/delete", post(api_sku_delete))
        .route("/api/analytics/sales_history", get(api_sales_history))
        .route("/api/analytics/abc", get(api_abc_analysis))
        .route("/api/analytics/dead_stock", get(api_dead_stock))
        .route("/api/analytics/forecast", get(api_forecast))
        .route("/api/audit", get(api_audit))
        .route("/static/{*path}", get(serve_static))
        .fallback(not_found_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_and_slash_middleware,
        ))
        .with_state(state)
}

async fn security_and_slash_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let accepts_gzip = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    let uri = req.uri();
    let path = uri.path();
    let mut resp = if path.contains("//") {
        let mut collapsed = String::with_capacity(path.len());
        let mut prev_slash = false;
        for ch in path.chars() {
            if ch == '/' {
                if !prev_slash {
                    collapsed.push(ch);
                }
                prev_slash = true;
            } else {
                prev_slash = false;
                collapsed.push(ch);
            }
        }
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("127.0.0.1");
        let scheme = if state.force_https { "https" } else { "http" };
        let target = match uri.query() {
            Some(q) => format!("{scheme}://{host}{collapsed}?{q}"),
            None => format!("{scheme}://{host}{collapsed}"),
        };
        let body = format!(
            "<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n<p>You should be redirected automatically to the target URL: <a href=\"{target}\">{target}</a>. If not, click the link.\n"
        );
        Response::builder()
            .status(StatusCode::PERMANENT_REDIRECT)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::LOCATION, &target)
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::PERMANENT_REDIRECT.into_response())
    } else {
        next.run(req).await
    };

    let h = resp.headers_mut();
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(CSP_HEADER),
    );
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("browsing-topics=()"),
    );
    h.insert(
        "referrer-policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
    let is_html = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/html"));
    if is_html && !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    if accepts_gzip && !resp.headers().contains_key(header::CONTENT_ENCODING) {
        let (mut parts, body) = resp.into_parts();
        if let Ok(bytes) = axum::body::to_bytes(body, 16 * 1024 * 1024).await {
            if bytes.len() >= 512 {
                let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
                if enc.write_all(&bytes).is_ok()
                    && let Ok(compressed) = enc.finish()
                {
                    parts
                        .headers
                        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                    parts.headers.remove(header::CONTENT_LENGTH);
                    return Response::from_parts(parts, Body::from(compressed));
                }
            }
            return Response::from_parts(parts, Body::from(bytes));
        }
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    resp
}

fn not_found_response() -> Response {
    let body = "<!doctype html>\n<html lang=en>\n<title>404 Not Found</title>\n<h1>Not Found</h1>\n<p>The requested URL was not found on the server. If you entered the URL manually please check your spelling and try again.</p>\n";
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::NOT_FOUND.into_response())
}

async fn not_found_handler() -> Response {
    not_found_response()
}

fn redirect_302(location: &str, set_cookie: Option<String>, vary_cookie: bool) -> Response {
    let body = format!(
        "<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n<p>You should be redirected automatically to the target URL: <a href=\"{location}\">{location}</a>. If not, click the link.\n"
    );
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::LOCATION, location);
    if vary_cookie {
        builder = builder.header(header::VARY, "Cookie");
    }
    if let Some(cookie) = set_cookie {
        builder = builder.header(header::SET_COOKIE, cookie);
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::FOUND.into_response())
}

fn html_response(status: StatusCode, html: String, set_cookie: Option<String>) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::VARY, "Cookie");
    if let Some(cookie) = set_cookie {
        builder = builder.header(header::SET_COOKIE, cookie);
    }
    builder
        .body(Body::from(html))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn err_json(msg: &str, status: StatusCode) -> Response {
    (status, Json(json!({ "status": "error", "error": msg }))).into_response()
}

fn load_session(state: &AppState, headers: &HeaderMap) -> SessionData {
    let raw = extract_cookie(
        headers.get(header::COOKIE).and_then(|v| v.to_str().ok()),
        "session",
    );
    raw.and_then(|val| verify_session(val, &state.secret_key))
        .unwrap_or_default()
}

async fn resolve_store_id(state: &AppState, session: &mut SessionData) -> Option<String> {
    if let Some(sid) = &session.store_id
        && !sid.is_empty()
    {
        return Some(sid.clone());
    }
    let uid = session.user_id.as_deref()?;
    let stores = state
        .db
        .get_stores_cached(uid, &state.store_cache)
        .await
        .ok()?;
    let first = stores.first()?.store_id.clone();
    session.store_id = Some(first.clone());
    Some(first)
}

async fn get_user_stores(state: &AppState, session: &SessionData) -> Vec<StoreRow> {
    let Some(uid) = session.user_id.as_deref() else {
        return Vec::new();
    };
    state
        .db
        .get_stores_cached(uid, &state.store_cache)
        .await
        .unwrap_or_default()
}

fn render_page(
    state: &AppState,
    template: &str,
    session: &SessionData,
    user_stores: &[StoreRow],
    extra: minijinja::Value,
    status: StatusCode,
    set_cookie: Option<String>,
) -> Response {
    match state
        .templates
        .render(template, session, user_stores, extra)
    {
        Ok(html) => html_response(status, html, set_cookie),
        Err(e) => {
            eprintln!("Template render error ({template}): {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Template error").into_response()
        }
    }
}

fn csrf_error_response(state: &AppState, path: &str, session: &SessionData) -> Response {
    if path.starts_with("/api/") {
        return err_json(
            "Session expired or invalid security token. Please refresh and try again.",
            StatusCode::BAD_REQUEST,
        );
    }
    let msg = "Your session expired or was reset. Please try again.";
    if path == "/register" {
        return render_page(
            state,
            "auth/register.html",
            session,
            &[],
            context! { error => msg },
            StatusCode::BAD_REQUEST,
            None,
        );
    }
    if path == "/add-store" && session.user_id.is_some() {
        return render_page(
            state,
            "pages/add_store.html",
            session,
            &[],
            context! { error => msg },
            StatusCode::BAD_REQUEST,
            None,
        );
    }
    render_page(
        state,
        "auth/login.html",
        session,
        &[],
        context! { error => msg },
        StatusCode::BAD_REQUEST,
        None,
    )
}

async fn health_check() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({ "status": "healthy", "timestamp": utc_now_iso() })),
    )
}

async fn index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let session = load_session(&state, &headers);
    let target = if session.user_id.is_some() {
        "/dashboard"
    } else {
        "/login"
    };
    redirect_302(target, None, true)
}

async fn login_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    let changed = session.ensure_csrf();
    let cookie = changed.then(|| build_set_cookie(&session, &state.secret_key, state.force_https));
    render_page(
        &state,
        "auth/login.html",
        &session,
        &[],
        context! {},
        StatusCode::OK,
        cookie,
    )
}

async fn login_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let mut session = load_session(&state, &headers);
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    if !verify_csrf(&session, form.get("csrf_token").map(String::as_str)) {
        return csrf_error_response(&state, "/login", &session);
    }
    let email = form
        .get("email")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let password = form.get("password").map(String::as_str).unwrap_or("");
    if email.is_empty() || password.is_empty() {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Email and password are required." },
            StatusCode::OK,
            None,
        );
    }
    let Ok(Some(user)) = state.db.get_user_by_email(&email).await else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Invalid email or password." },
            StatusCode::OK,
            None,
        );
    };
    let pw_hash = user.password_hash.as_deref().unwrap_or("");
    if pw_hash.is_empty() {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "This account uses Google Sign-In. Please use the Google button below." },
            StatusCode::OK,
            None,
        );
    }
    if !verify_password(pw_hash, password) {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Invalid email or password." },
            StatusCode::OK,
            None,
        );
    }
    complete_login(
        &state,
        &mut session,
        &user.user_id,
        &user.name,
        "User logged in.",
    )
    .await
}

async fn complete_login(
    state: &AppState,
    session: &mut SessionData,
    user_id: &str,
    user_name: &str,
    detail: &str,
) -> Response {
    let stores = state
        .db
        .get_stores_for_user(user_id)
        .await
        .unwrap_or_default();
    let store_id = stores.first().map(|s| s.store_id.clone());
    session.init_authenticated(user_id, user_name, store_id.clone());
    let _ = state
        .db
        .add_audit_log(user_id, store_id.as_deref().unwrap_or(""), "LOGIN", detail)
        .await;
    let cookie = build_set_cookie(session, &state.secret_key, state.force_https);
    redirect_302("/dashboard", Some(cookie), true)
}

async fn register_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    let changed = session.ensure_csrf();
    let cookie = changed.then(|| build_set_cookie(&session, &state.secret_key, state.force_https));
    render_page(
        &state,
        "auth/register.html",
        &session,
        &[],
        context! {},
        StatusCode::OK,
        cookie,
    )
}

async fn register_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let mut session = load_session(&state, &headers);
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    if !verify_csrf(&session, form.get("csrf_token").map(String::as_str)) {
        return csrf_error_response(&state, "/register", &session);
    }
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    let email = form
        .get("email")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let password = form.get("password").map(String::as_str).unwrap_or("");
    let confirm = form
        .get("confirm_password")
        .map(String::as_str)
        .unwrap_or("");

    let err_msg = if name.is_empty() || email.is_empty() || password.is_empty() {
        Some("All fields are required.")
    } else if password.len() < 8 {
        Some("Password must be at least 8 characters.")
    } else if password != confirm {
        Some("Passwords do not match.")
    } else if !is_valid_email(&email) {
        Some("Please enter a valid email address.")
    } else {
        None
    };
    if let Some(msg) = err_msg {
        return render_page(
            &state,
            "auth/register.html",
            &session,
            &[],
            context! { error => msg },
            StatusCode::OK,
            None,
        );
    }
    if matches!(state.db.get_user_by_email(&email).await, Ok(Some(_))) {
        return render_page(
            &state,
            "auth/register.html",
            &session,
            &[],
            context! { error => "Email already exists." },
            StatusCode::OK,
            None,
        );
    }
    let pw_hash = hash_password(password);
    create_user_with_store(
        &state,
        &mut session,
        NewUser {
            name,
            email: &email,
            password_hash: Some(&pw_hash),
            oauth_provider: None,
            oauth_id: None,
            detail: "User registered.",
        },
    )
    .await
}

struct NewUser<'a> {
    name: &'a str,
    email: &'a str,
    password_hash: Option<&'a str>,
    oauth_provider: Option<&'a str>,
    oauth_id: Option<&'a str>,
    detail: &'a str,
}

async fn create_user_with_store(
    state: &AppState,
    session: &mut SessionData,
    u: NewUser<'_>,
) -> Response {
    let Ok(user_id) = state.db.gen_id("USR", "users").await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    };
    if state
        .db
        .create_user(
            &user_id,
            u.name,
            u.email,
            u.password_hash,
            u.oauth_provider,
            u.oauth_id,
        )
        .await
        .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    }
    let Ok(store_id) = state.db.gen_id("STR", "stores").await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    };
    let store_name = format!("{}'s Store", u.name);
    if state
        .db
        .create_store(&store_id, &user_id, &store_name, "Default")
        .await
        .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    }
    Db::invalidate_store_cache(&state.store_cache, &user_id).await;
    session.init_authenticated(&user_id, u.name, Some(store_id.clone()));
    let _ = state
        .db
        .add_audit_log(&user_id, &store_id, "REGISTER", u.detail)
        .await;
    let cookie = build_set_cookie(session, &state.secret_key, state.force_https);
    redirect_302("/dashboard", Some(cookie), true)
}

async fn oauth_https_json(
    method: Method,
    url: &str,
    bearer: Option<&str>,
    form_body: Option<String>,
) -> Option<Value> {
    #[expect(deprecated, reason = "hyper-rustls 0.27 ring default provider")]
    let https = HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_only()
        .enable_http1()
        .build();
    let client: Client<_, Full<HyperBytes>> = Client::builder(TokioExecutor::new()).build(https);
    let mut builder = hyper::Request::builder().method(method).uri(url);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let body = match form_body {
        Some(s) => {
            builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Full::new(HyperBytes::from(s))
        }
        None => Full::new(HyperBytes::new()),
    };
    let req = builder.body(body).ok()?;
    let resp = client.request(req).await.ok()?;
    let collected = resp.into_body().collect().await.ok()?;
    serde_json::from_slice(&collected.to_bytes()).ok()
}

fn oauth_redirect_uri(state: &AppState, headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(if state.force_https { "https" } else { "http" });
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1");
    format!("{proto}://{host}/login/google/callback")
}

async fn login_google(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    let (Some(cid), Some(_csec)) = (&state.google_client_id, &state.google_client_secret) else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google OAuth is not configured on the server." },
            StatusCode::OK,
            None,
        );
    };
    session.ensure_csrf();
    let oauth_state = random_token(24);
    session.oauth_state = Some(oauth_state.clone());
    let redirect_uri = oauth_redirect_uri(&state, &headers);
    let mut auth_url =
        url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth").expect("valid url");
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", cid)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("state", &oauth_state);
    let cookie = build_set_cookie(&session, &state.secret_key, state.force_https);
    redirect_302(auth_url.as_str(), Some(cookie), true)
}

#[derive(Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

async fn authorize_google(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<OAuthCallbackQuery>,
) -> Response {
    let mut session = load_session(&state, &headers);
    let (Some(cid), Some(csec)) = (&state.google_client_id, &state.google_client_secret) else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google sign-in failed. Please try again." },
            StatusCode::OK,
            None,
        );
    };
    let expected_state = session.oauth_state.take();
    if q.code.as_deref().unwrap_or("").is_empty() || expected_state.as_deref() != q.state.as_deref()
    {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google sign-in failed. Please try again." },
            StatusCode::OK,
            None,
        );
    }

    let redirect_uri = oauth_redirect_uri(&state, &headers);
    let form_body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", q.code.as_deref().unwrap_or(""))
        .append_pair("client_id", cid)
        .append_pair("client_secret", csec)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("grant_type", "authorization_code")
        .finish();
    let Some(tok_json) = oauth_https_json(
        Method::POST,
        "https://oauth2.googleapis.com/token",
        None,
        Some(form_body),
    )
    .await
    else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google sign-in failed. Please try again." },
            StatusCode::OK,
            None,
        );
    };
    let Some(access_token) = tok_json.get("access_token").and_then(Value::as_str) else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google sign-in failed. Please try again." },
            StatusCode::OK,
            None,
        );
    };
    let Some(user_info) = oauth_https_json(
        Method::GET,
        "https://openidconnect.googleapis.com/v1/userinfo",
        Some(access_token),
        None,
    )
    .await
    else {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Google sign-in failed. Please try again." },
            StatusCode::OK,
            None,
        );
    };

    if user_info.get("email_verified") == Some(&Value::Bool(false)) {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Your Google email address is not verified." },
            StatusCode::OK,
            None,
        );
    }
    let email = user_info
        .get("email")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if email.is_empty() {
        return render_page(
            &state,
            "auth/login.html",
            &session,
            &[],
            context! { error => "Could not retrieve email from Google." },
            StatusCode::OK,
            None,
        );
    }
    let default_name = email.split('@').next().unwrap_or("User").to_string();
    let name = user_info
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_name);
    let oauth_id = user_info.get("sub").and_then(Value::as_str).unwrap_or("");

    match state.db.get_user_by_email(&email).await {
        Ok(Some(user)) => {
            if user.oauth_provider.as_deref() != Some("google") {
                return render_page(
                    &state,
                    "auth/login.html",
                    &session,
                    &[],
                    context! { error => "This email is registered with a password. Please use the normal login form." },
                    StatusCode::OK,
                    None,
                );
            }
            complete_login(
                &state,
                &mut session,
                &user.user_id,
                &user.name,
                "User logged in via Google OAuth.",
            )
            .await
        }
        Ok(None) => {
            create_user_with_store(
                &state,
                &mut session,
                NewUser {
                    name,
                    email: &email,
                    password_hash: None,
                    oauth_provider: Some("google"),
                    oauth_id: Some(oauth_id),
                    detail: "User registered via Google OAuth.",
                },
            )
            .await
        }
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response(),
    }
}

async fn logout_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let mut session = load_session(&state, &headers);
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let submitted = headers
        .get("x-csrftoken")
        .and_then(|v| v.to_str().ok())
        .or_else(|| form.get("csrf_token").map(String::as_str));
    if !verify_csrf(&session, submitted) {
        return csrf_error_response(&state, "/logout", &session);
    }
    if let Some(uid) = &session.user_id {
        let _ = state
            .db
            .add_audit_log(
                uid,
                session.store_id.as_deref().unwrap_or(""),
                "LOGOUT",
                "User logged out.",
            )
            .await;
    }
    session.clear();
    let cookie = build_set_cookie(&session, &state.secret_key, state.force_https);
    redirect_302("/login", Some(cookie), true)
}

async fn switch_store(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(store_id): AxumPath<String>,
) -> Response {
    let mut session = load_session(&state, &headers);
    let Some(uid) = session.user_id.clone() else {
        return redirect_302("/login", None, true);
    };
    let mut cookie = None;
    if let Ok(Some(store)) = state.db.get_store(&store_id).await
        && store.user_id == uid
    {
        session.store_id = Some(store_id);
        cookie = Some(build_set_cookie(
            &session,
            &state.secret_key,
            state.force_https,
        ));
    }
    redirect_302("/dashboard", cookie, true)
}

async fn add_store_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let changed = session.ensure_csrf();
    let stores = get_user_stores(&state, &session).await;
    let cookie = changed.then(|| build_set_cookie(&session, &state.secret_key, state.force_https));
    render_page(
        &state,
        "pages/add_store.html",
        &session,
        &stores,
        context! {},
        StatusCode::OK,
        cookie,
    )
}

async fn add_store_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let mut session = load_session(&state, &headers);
    let Some(uid) = session.user_id.clone() else {
        return redirect_302("/login", None, true);
    };
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    if !verify_csrf(&session, form.get("csrf_token").map(String::as_str)) {
        return csrf_error_response(&state, "/add-store", &session);
    }
    let stores = get_user_stores(&state, &session).await;
    let store_name = form.get("store_name").map(|s| s.trim()).unwrap_or("");
    let location = form.get("location").map(|s| s.trim()).unwrap_or("");
    if store_name.is_empty() || location.is_empty() {
        return render_page(
            &state,
            "pages/add_store.html",
            &session,
            &stores,
            context! { error => "All fields are required." },
            StatusCode::OK,
            None,
        );
    }
    let Ok(store_id) = state.db.gen_id("STR", "stores").await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    };
    if state
        .db
        .create_store(&store_id, &uid, store_name, location)
        .await
        .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Database error").into_response();
    }
    Db::invalidate_store_cache(&state.store_cache, &uid).await;
    session.store_id = Some(store_id.clone());
    let _ = state
        .db
        .add_audit_log(
            &uid,
            &store_id,
            "CREATE_STORE",
            &format!("Created store: {store_name}"),
        )
        .await;
    let cookie = build_set_cookie(&session, &state.secret_key, state.force_https);
    redirect_302("/dashboard", Some(cookie), true)
}

pub fn safe_inline_json(val: &Value) -> String {
    serde_json::to_string(val)
        .unwrap_or_else(|_| "null".into())
        .replace("</", "<\\/")
}

async fn dashboard_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return html_response(StatusCode::OK, "No store available.".into(), None);
    };
    if matches!(state.db.has_any_alerts(&store_id).await, Ok(false)) {
        let _ = state.db.run_all_alerts(&store_id).await;
    }
    let (stores_res, summary_res, alerts_res) = tokio::join!(
        get_user_stores(&state, &session),
        state.db.get_summary(&store_id),
        state.db.get_alerts(&store_id),
    );
    let init_json = match (summary_res, alerts_res) {
        (Ok(summary), Ok(alerts)) => Some(safe_inline_json(&json!({
            "summary": summary,
            "alerts": alerts,
        }))),
        _ => None,
    };
    render_page(
        &state,
        "pages/app.html",
        &session,
        &stores_res,
        context! {
            initial_tab => "dashboard",
            initial_data_json => init_json,
            logs => Vec::<crate::db::AuditLogView>::new(),
        },
        StatusCode::OK,
        None,
    )
}

async fn render_stocks_backed_tab(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    initial_tab: &str,
) -> Response {
    let mut session = load_session(state, headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let store_id = resolve_store_id(state, &mut session).await;
    let (stores, init_json) = match store_id {
        Some(sid) => {
            let (stores, stocks_res) = tokio::join!(
                get_user_stores(state, &session),
                state.db.get_stocks_joined(&sid),
            );
            let j = stocks_res.ok().map(|rows| {
                safe_inline_json(&json!({
                    "stocks": rows.iter().map(stock_joined_to_json).collect::<Vec<_>>(),
                }))
            });
            (stores, j)
        }
        None => (get_user_stores(state, &session).await, None),
    };
    render_page(
        state,
        "pages/app.html",
        &session,
        &stores,
        context! {
            initial_tab => initial_tab,
            initial_data_json => init_json,
            logs => Vec::<crate::db::AuditLogView>::new(),
        },
        StatusCode::OK,
        None,
    )
}

async fn stocks_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    render_stocks_backed_tab(&state, &headers, "stocks").await
}

async fn add_item_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let _ = resolve_store_id(&state, &mut session).await;
    let stores = get_user_stores(&state, &session).await;
    render_page(
        &state,
        "pages/app.html",
        &session,
        &stores,
        context! {
            initial_tab => "add-item",
            initial_data_json => Value::Null,
            logs => Vec::<crate::db::AuditLogView>::new(),
        },
        StatusCode::OK,
        None,
    )
}

async fn audit_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let store_id = resolve_store_id(&state, &mut session)
        .await
        .unwrap_or_default();
    let (stores, logs) = tokio::join!(
        get_user_stores(&state, &session),
        state.db.get_audit_logs_with_users(&store_id),
    );
    let logs = logs.unwrap_or_default();
    render_page(
        &state,
        "pages/app.html",
        &session,
        &stores,
        context! {
            initial_tab => "audit",
            initial_data_json => Value::Null,
            logs => logs,
        },
        StatusCode::OK,
        None,
    )
}

async fn analytics_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    render_stocks_backed_tab(&state, &headers, "analytics").await
}

async fn api_audit(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    match state.db.get_audit_logs_with_users(&store_id).await {
        Ok(mut logs) => {
            logs.reverse();
            Json(logs).into_response()
        }
        Err(_) => err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn stock_joined_to_json(r: &crate::db::StockJoinedRow) -> Value {
    json!({
        "sku_id": r.sku_id,
        "product_name": r.product_name,
        "category": r.category,
        "unit_cost": r.unit_cost,
        "lead_time_days": r.lead_time_days,
        "qty_on_hand": r.qty_on_hand,
        "rop": r.rop,
        "eoq": r.eoq,
        "safety_stock": r.safety_stock,
        "daily_demand": r.daily_demand,
        "days_of_cover": r.days_of_cover,
        "trend_14d": r.trend_14d,
        "severity": r.severity,
    })
}

async fn api_summary(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!({ "total_skus": 0, "critical": 0, "warning": 0, "info": 0, "ok": 0, "total_stock_value": 0.0 })).into_response();
    };
    match state.db.get_summary(&store_id).await {
        Ok(summary) => Json(summary).into_response(),
        Err(_) => err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn api_alerts(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    match state.db.get_alerts(&store_id).await {
        Ok(alerts) => Json(alerts).into_response(),
        Err(_) => err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn api_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if !verify_csrf(
        &session,
        headers.get("x-csrftoken").and_then(|v| v.to_str().ok()),
    ) {
        return csrf_error_response(&state, "/api/refresh", &session);
    }
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    if let Some(store_id) = resolve_store_id(&state, &mut session).await
        && (state.db.refresh_all_metrics(&store_id).await.is_err()
            || state.db.run_all_alerts(&store_id).await.is_err())
    {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    }
    Json(json!({ "status": "ok", "refreshed_at": utc_now_iso() })).into_response()
}

async fn api_stocks(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    match state.db.get_stocks_joined(&store_id).await {
        Ok(rows) => Json(Value::Array(
            rows.iter().map(stock_joined_to_json).collect(),
        ))
        .into_response(),
        Err(_) => err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn parse_json_obj(body: &[u8]) -> Option<serde_json::Map<String, Value>> {
    serde_json::from_slice::<Value>(body)
        .ok()?
        .as_object()
        .cloned()
}

fn parse_int_val(val: Option<&Value>, field: &str, min_val: i64) -> Result<i64, String> {
    let Some(v) = val else {
        return Err(format!("Invalid {field}"));
    };
    let num = match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64
                {
                    f as i64
                } else {
                    return Err(format!("Invalid {field}"));
                }
            } else {
                return Err(format!("Invalid {field}"));
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Err(format!("Invalid {field}"));
            }
            t.parse::<i64>().map_err(|_| format!("Invalid {field}"))?
        }
        _ => return Err(format!("Invalid {field}")),
    };
    if num < min_val {
        return Err(format!("{field} must be >= {min_val}"));
    }
    Ok(num)
}

fn parse_float_val(val: Option<&Value>, field: &str, min_val: f64) -> Result<f64, String> {
    let Some(v) = val else {
        return Err(format!("Invalid {field}"));
    };
    let num = match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| format!("Invalid {field}"))?,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Err(format!("Invalid {field}"));
            }
            t.parse::<f64>().map_err(|_| format!("Invalid {field}"))?
        }
        _ => return Err(format!("Invalid {field}")),
    };
    if !num.is_finite() {
        return Err(format!("Invalid {field}"));
    }
    if num < min_val {
        return Err(format!("{field} must be >= {}", min_val as i64));
    }
    Ok(num)
}

fn parse_opt_int(
    data: &serde_json::Map<String, Value>,
    field: &str,
    default: i64,
    min_val: i64,
) -> Result<i64, String> {
    match data.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) if s.is_empty() => Ok(default),
        v => parse_int_val(v, field, min_val),
    }
}

fn parse_opt_float(
    data: &serde_json::Map<String, Value>,
    field: &str,
    default: f64,
    min_val: f64,
) -> Result<f64, String> {
    match data.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) if s.is_empty() => Ok(default),
        v => parse_float_val(v, field, min_val),
    }
}

fn require_sku_auth(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    body: &[u8],
    need_sku_id: bool,
) -> Result<(SessionData, String, serde_json::Map<String, Value>, String), Response> {
    let mut session = load_session(state, headers);
    if !verify_csrf(
        &session,
        headers.get("x-csrftoken").and_then(|v| v.to_str().ok()),
    ) {
        return Err(csrf_error_response(state, path, &session));
    }
    if session.user_id.is_none() {
        return Err(redirect_302("/login", None, true));
    }
    let Some(data) = parse_json_obj(body) else {
        return Err(err_json("Invalid JSON payload", StatusCode::BAD_REQUEST));
    };
    let uid = session.user_id.clone().unwrap_or_default();
    let store_id = session.store_id.clone().unwrap_or_default();
    if store_id.is_empty() {
        return Err(err_json("No store selected", StatusCode::BAD_REQUEST));
    }
    let sku_id = if need_sku_id {
        match data.get("sku_id").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return Err(err_json("SKU ID is required", StatusCode::BAD_REQUEST)),
        }
    } else {
        String::new()
    };
    session.user_id = Some(uid);
    Ok((session, store_id, data, sku_id))
}

async fn api_sku_new(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (mut session, store_id, data, _) =
        match require_sku_auth(&state, &headers, "/api/sku/new", &body, false) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let Some(store_id) = (if store_id.is_empty() {
        resolve_store_id(&state, &mut session).await
    } else {
        Some(store_id)
    }) else {
        return err_json("No store selected", StatusCode::BAD_REQUEST);
    };
    let product_name = data
        .get("product_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if product_name.is_empty() {
        return err_json("Product name is required", StatusCode::BAD_REQUEST);
    }
    let qty_on_hand = match parse_opt_int(&data, "qty_on_hand", 0, 0) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let unit_cost = match parse_opt_float(&data, "unit_cost", 0.0, 0.0) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let order_cost = match parse_opt_float(&data, "order_cost", 0.0, 0.0) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let hold_cost_annual = match parse_opt_float(&data, "hold_cost_annual", 0.0, 0.0) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let lead_time_days = match parse_opt_int(&data, "lead_time_days", 7, 1) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let category = data
        .get("category")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let Ok(sku_id) = state.db.gen_id("SKU", "skus").await else {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    };
    let sku_row = crate::db::SkuRow {
        sku_id: sku_id.clone(),
        store_id: store_id.clone(),
        product_name: product_name.to_string(),
        category: Some(category.to_string()),
        unit_cost,
        order_cost,
        hold_cost_annual,
        lead_time_days,
    };
    if state.db.insert_sku(&sku_row).await.is_err()
        || state
            .db
            .insert_stock(&sku_id, &store_id, qty_on_hand)
            .await
            .is_err()
    {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    }
    let _ = state
        .db
        .calc_and_persist_sku_metrics(
            &sku_id,
            &store_id,
            Some(&sku_row),
            Some(&[]),
            Some(qty_on_hand),
        )
        .await;
    let _ = state.db.run_all_alerts(&store_id).await;
    let uid = session.user_id.as_deref().unwrap_or("");
    let _ = state
        .db
        .add_audit_log(
            uid,
            &store_id,
            "CREATE",
            &format!("Added new SKU: {sku_id} ({product_name}) with {qty_on_hand} units."),
        )
        .await;
    Json(json!({ "status": "ok", "sku_id": sku_id })).into_response()
}

async fn api_sku_sell(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (session, store_id, data, sku_id) =
        match require_sku_auth(&state, &headers, "/api/sku/sell", &body, true) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let qty = match parse_int_val(data.get("qty_to_sell"), "qty_to_sell", 1) {
        Ok(v) => v,
        Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
    };
    let Ok(Some(current_qty)) = state.db.get_stock_qty(&sku_id, &store_id).await else {
        return err_json("SKU not found", StatusCode::NOT_FOUND);
    };
    if qty > current_qty {
        return err_json("Not enough stock", StatusCode::BAD_REQUEST);
    }
    let new_qty = current_qty - qty;
    let Ok(sale_id) = state.db.gen_id("SAL", "sales_log").await else {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    };
    if state
        .db
        .update_stock_qty(&sku_id, &store_id, new_qty)
        .await
        .is_err()
        || state
            .db
            .insert_sale(&sale_id, &sku_id, &store_id, qty, &utc_now_iso())
            .await
            .is_err()
    {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    }
    let _ = state
        .db
        .calc_and_persist_sku_metrics(&sku_id, &store_id, None, None, Some(new_qty))
        .await;
    let _ = state.db.run_all_alerts(&store_id).await;
    let uid = session.user_id.as_deref().unwrap_or("");
    let _ = state
        .db
        .add_audit_log(
            uid,
            &store_id,
            "SALE",
            &format!("Sold {qty} units of SKU: {sku_id}. New total: {new_qty}."),
        )
        .await;
    Json(json!({ "status": "ok", "new_qty": new_qty })).into_response()
}

async fn api_sku_restock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (session, store_id, data, sku_id) =
        match require_sku_auth(&state, &headers, "/api/sku/restock", &body, true) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let qty = match parse_int_val(data.get("qty_to_add"), "qty_to_add", 1) {
        Ok(v) => v,
        Err(_) => return err_json("Quantity must be greater than 0", StatusCode::BAD_REQUEST),
    };
    let Ok(Some(current_qty)) = state.db.get_stock_qty(&sku_id, &store_id).await else {
        return err_json("SKU not found", StatusCode::NOT_FOUND);
    };
    let new_qty = current_qty + qty;
    if state
        .db
        .update_stock_qty(&sku_id, &store_id, new_qty)
        .await
        .is_err()
    {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    }
    let _ = state
        .db
        .calc_and_persist_sku_metrics(&sku_id, &store_id, None, None, Some(new_qty))
        .await;
    let _ = state.db.run_all_alerts(&store_id).await;
    let uid = session.user_id.as_deref().unwrap_or("");
    let _ = state
        .db
        .add_audit_log(
            uid,
            &store_id,
            "RESTOCK",
            &format!("Restocked SKU: {sku_id} by {qty}. New total: {new_qty}."),
        )
        .await;
    Json(json!({ "status": "ok", "new_qty": new_qty })).into_response()
}

async fn api_sku_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (session, store_id, data, sku_id) =
        match require_sku_auth(&state, &headers, "/api/sku/update", &body, true) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let Ok(Some(_sku)) = state.db.get_sku(&sku_id, &store_id).await else {
        return err_json("SKU not found", StatusCode::NOT_FOUND);
    };
    let product_name = if let Some(raw) = data.get("product_name") {
        let name = raw.as_str().map(str::trim).unwrap_or("");
        if name.is_empty() {
            return err_json("Product name cannot be empty", StatusCode::BAD_REQUEST);
        }
        Some(name.to_string())
    } else {
        None
    };
    let category = data
        .get("category")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string());
    let unit_cost = if data.contains_key("unit_cost") {
        match parse_float_val(data.get("unit_cost"), "unit_cost", 0.0) {
            Ok(v) => Some(v),
            Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
        }
    } else {
        None
    };
    let qty_on_hand = if data.contains_key("qty_on_hand") {
        match parse_int_val(data.get("qty_on_hand"), "qty_on_hand", 0) {
            Ok(v) => Some(v),
            Err(e) => return err_json(&e, StatusCode::BAD_REQUEST),
        }
    } else {
        None
    };

    if product_name.is_some() || category.is_some() || unit_cost.is_some() {
        let _ = state
            .db
            .update_sku_fields(
                &sku_id,
                &store_id,
                product_name.as_deref(),
                category.as_deref(),
                unit_cost,
            )
            .await;
    }
    if let Some(q) = qty_on_hand {
        let _ = state.db.update_stock_qty(&sku_id, &store_id, q).await;
    }
    let _ = state
        .db
        .calc_and_persist_sku_metrics(&sku_id, &store_id, None, None, qty_on_hand)
        .await;
    let _ = state.db.run_all_alerts(&store_id).await;
    let uid = session.user_id.as_deref().unwrap_or("");
    let _ = state
        .db
        .add_audit_log(
            uid,
            &store_id,
            "UPDATE",
            &format!("Updated details for SKU: {sku_id}."),
        )
        .await;
    Json(json!({ "status": "ok" })).into_response()
}

async fn api_sku_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (session, store_id, _data, sku_id) =
        match require_sku_auth(&state, &headers, "/api/sku/delete", &body, true) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let Ok(Some(_)) = state.db.get_sku(&sku_id, &store_id).await else {
        return err_json("SKU not found", StatusCode::NOT_FOUND);
    };
    if state
        .db
        .delete_sku_cascade(&sku_id, &store_id)
        .await
        .is_err()
    {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    }
    let uid = session.user_id.as_deref().unwrap_or("");
    let _ = state
        .db
        .add_audit_log(
            uid,
            &store_id,
            "DELETE",
            &format!("Deleted SKU: {sku_id} from inventory."),
        )
        .await;
    Json(json!({ "status": "ok" })).into_response()
}

#[derive(Deserialize)]
struct PeriodQuery {
    period: Option<i64>,
}

fn clamp_period(q: &PeriodQuery) -> i64 {
    q.period.unwrap_or(30).clamp(1, 365)
}

fn sales_cutoff_iso(days: i64) -> String {
    let cutoff = Utc::now() - Duration::days(days + 1);
    cutoff.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn parse_iso_utc_str(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let norm = if s.ends_with("+00:00Z") {
        s[..s.len() - 1].to_string()
    } else if let Some(prefix) = s.strip_suffix('Z') {
        format!("{prefix}+00:00")
    } else {
        s.to_string()
    };
    DateTime::parse_from_rfc3339(&norm)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

async fn api_sales_history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PeriodQuery>,
) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!({ "dates": [], "quantities": [] })).into_response();
    };
    let period = clamp_period(&q);
    let end_date = Utc::now();
    let start_date = end_date - Duration::days(period);
    let cutoff = sales_cutoff_iso(period);
    let sales = state
        .db
        .get_sales(&store_id, None, Some(&cutoff))
        .await
        .unwrap_or_default();
    let mut daily: HashMap<String, i64> = HashMap::new();
    for s in sales {
        if let Some(dt) = parse_iso_utc_str(&s.sale_date)
            && dt >= start_date
            && dt <= end_date
        {
            *daily.entry(dt.format("%Y-%m-%d").to_string()).or_insert(0) += s.qty_sold;
        }
    }
    let mut dates = Vec::with_capacity((period + 1) as usize);
    let mut quantities = Vec::with_capacity((period + 1) as usize);
    for i in 0..=period {
        let d = (start_date + Duration::days(i))
            .format("%Y-%m-%d")
            .to_string();
        quantities.push(*daily.get(&d).unwrap_or(&0));
        dates.push(d);
    }
    Json(json!({ "dates": dates, "quantities": quantities })).into_response()
}

pub fn compute_abc_analysis(
    skus: &[crate::db::SkuRow],
    sales: &[crate::db::SaleRow],
    period: i64,
    now: DateTime<Utc>,
) -> Vec<Value> {
    let start_date = now - Duration::days(period);
    let sku_map: HashMap<&str, &crate::db::SkuRow> =
        skus.iter().map(|s| (s.sku_id.as_str(), s)).collect();
    let mut sku_rev: HashMap<&str, f64> = HashMap::new();
    for s in sales {
        if let Some(sku) = sku_map.get(s.sku_id.as_str())
            && let Some(dt) = parse_iso_utc_str(&s.sale_date)
            && dt >= start_date
            && dt <= now
        {
            *sku_rev.entry(s.sku_id.as_str()).or_insert(0.0) +=
                (s.qty_sold as f64) * sku.unit_cost * 1.5;
        }
    }
    let mut sorted: Vec<&crate::db::SkuRow> = skus.iter().collect();
    sorted.sort_by(|a, b| {
        let ra = sku_rev.get(a.sku_id.as_str()).copied().unwrap_or(0.0);
        let rb = sku_rev.get(b.sku_id.as_str()).copied().unwrap_or(0.0);
        rb.total_cmp(&ra)
    });
    let total_rev: f64 = sku_rev.values().sum();
    let mut cum = 0.0;
    sorted
        .into_iter()
        .map(|s| {
            let rev = sku_rev.get(s.sku_id.as_str()).copied().unwrap_or(0.0);
            let category = if total_rev <= 0.0 || rev <= 0.0 {
                "C"
            } else {
                let prior_pct = cum / total_rev;
                if prior_pct < 0.8 {
                    "A"
                } else if prior_pct < 0.95 {
                    "B"
                } else {
                    "C"
                }
            };
            cum += rev;
            let rounded = (rev * 100.0).round_ties_even() / 100.0;
            json!({
                "sku_id": s.sku_id,
                "product_name": s.product_name,
                "revenue": rounded,
                "category": category,
            })
        })
        .collect()
}

async fn api_abc_analysis(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PeriodQuery>,
) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    let period = clamp_period(&q);
    let cutoff = sales_cutoff_iso(period);
    let Ok((skus, sales)) = tokio::try_join!(
        state.db.get_skus(&store_id),
        state.db.get_sales(&store_id, None, Some(&cutoff)),
    ) else {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    };
    Json(compute_abc_analysis(&skus, &sales, period, Utc::now())).into_response()
}

async fn api_dead_stock(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    let cutoff = sales_cutoff_iso(30);
    let Ok((skus, recent_sales, stock_rows)) = tokio::try_join!(
        state.db.get_skus(&store_id),
        state.db.get_sales(&store_id, None, Some(&cutoff)),
        state.db.get_stock_rows(&store_id),
    ) else {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    };
    let now = Utc::now();
    let recent_skus: HashSet<String> = recent_sales
        .into_iter()
        .filter(|s| parse_iso_utc_str(&s.sale_date).is_some_and(|dt| (now - dt).num_days() < 30))
        .map(|s| s.sku_id)
        .collect();
    let sku_map: HashMap<String, crate::db::SkuRow> =
        skus.into_iter().map(|s| (s.sku_id.clone(), s)).collect();
    let dead: Vec<Value> = stock_rows
        .into_iter()
        .filter(|st| st.qty_on_hand > 0 && !recent_skus.contains(&st.sku_id))
        .filter_map(|st| {
            let sku = sku_map.get(&st.sku_id)?;
            Some(json!({
                "sku_id": st.sku_id,
                "product_name": sku.product_name,
                "qty_on_hand": st.qty_on_hand,
                "capital_tied_up": (st.qty_on_hand as f64) * sku.unit_cost,
            }))
        })
        .collect();
    Json(dead).into_response()
}

async fn api_forecast(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let mut session = load_session(&state, &headers);
    if session.user_id.is_none() {
        return redirect_302("/login", None, true);
    }
    let Some(store_id) = resolve_store_id(&state, &mut session).await else {
        return Json(json!([])).into_response();
    };
    let Ok((skus, metrics, sales)) = tokio::try_join!(
        state.db.get_skus(&store_id),
        state.db.get_metrics_for_store(&store_id),
        state.db.get_sales(&store_id, None, None),
    ) else {
        return err_json("Database error", StatusCode::INTERNAL_SERVER_ERROR);
    };
    let now = Utc::now();
    let mut fresh_map: HashMap<String, Value> = HashMap::new();
    for m in metrics {
        if let Some(ts) = m.timestamp.as_deref().and_then(parse_iso_utc_str)
            && (now - ts).num_seconds() < 3600
        {
            fresh_map.insert(
                m.sku_id.clone(),
                json!({
                    "daily_demand_simple": m.daily_demand_simple,
                    "trend_14d": m.trend_14d,
                }),
            );
        }
    }
    let mut sales_by_sku: HashMap<String, Vec<Value>> = HashMap::new();
    for s in sales {
        sales_by_sku
            .entry(s.sku_id.clone())
            .or_default()
            .push(json!({
                "sale_date": s.sale_date,
                "qty_sold": s.qty_sold,
            }));
    }
    let out: Vec<Value> = skus
        .into_iter()
        .map(|sku| {
            let s_list = sales_by_sku.remove(&sku.sku_id).unwrap_or_default();
            let m_opt = fresh_map.get(&sku.sku_id).cloned().or_else(|| {
                let sku_json = json!({
                    "sku_id": sku.sku_id,
                    "store_id": sku.store_id,
                    "product_name": sku.product_name,
                    "category": sku.category,
                    "unit_cost": sku.unit_cost,
                    "order_cost": sku.order_cost,
                    "hold_cost_annual": sku.hold_cost_annual,
                    "lead_time_days": sku.lead_time_days,
                });
                services_rs::port::calc_all_metrics(
                    json!(sku.sku_id),
                    json!(store_id),
                    Some(sku_json),
                    Some(Value::Array(s_list.clone())),
                    Some(json!(0)),
                    false,
                )
                .ok()
            });
            let pred = services_rs::port::predict_demand(
                json!(sku.sku_id),
                json!(store_id),
                14,
                Some(Value::Array(s_list)),
                m_opt,
            )
            .ok()
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
            json!({
                "sku_id": sku.sku_id,
                "product_name": sku.product_name,
                "predicted_14d": pred,
                "message": format!("Machine Learning predicts {pred} units needed."),
            })
        })
        .collect();
    Json(out).into_response()
}

async fn serve_static(
    State(state): State<Arc<AppState>>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let rel = path.trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") || rel.contains('\\') {
        return not_found_response();
    }
    let static_root = &state.templates.static_dir;
    let Ok(root_canon) = std::fs::canonicalize(static_root) else {
        return not_found_response();
    };
    let target: PathBuf = root_canon.join(rel);
    let Ok(file_canon) = std::fs::canonicalize(&target) else {
        return not_found_response();
    };
    if !file_canon.starts_with(&root_canon) || !file_canon.is_file() {
        return not_found_response();
    }
    let Ok(bytes) = tokio::fs::read(&file_canon).await else {
        return not_found_response();
    };
    let filename = file_canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("asset");
    let content_type = match file_canon.extension().and_then(|e| e.to_str()) {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    let expires = (Utc::now() + Duration::seconds(86400))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename={filename}"),
        )
        .header(header::CONTENT_TYPE, content_type)
        .header(header::EXPIRES, expires)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| not_found_response())
}
