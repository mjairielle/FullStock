//! Glue from the front door to `services-rs` and the pure-Rust Axum routes.

use std::collections::HashMap;
use std::sync::OnceLock;

use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use tower::ServiceExt;

static CACHED_ROUTER: OnceLock<Router> = OnceLock::new();

/// `route` is the route as wired (`GET /users/{id}`, or `*`), `params` its path parameters.
pub async fn handle(_route: &str, _params: HashMap<String, String>, req: Request) -> Response {
    if let Some(router) = CACHED_ROUTER.get() {
        return router
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| match e {});
    }
    let state = match fullstock::routes::get_global_state() {
        Some(s) => s.clone(),
        None => fullstock::routes::init_global_state()
            .await
            .expect("app state initialization"),
    };
    let router = CACHED_ROUTER.get_or_init(|| fullstock::routes::app_router(state));
    router
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|e| match e {})
}
